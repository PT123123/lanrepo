"""HTTP 服务：仓库静态文件 + 管理界面 + 上传 API。

同一个端口上三件事并存，手机端和浏览器端互不干扰：

    /                       管理界面（HTML）
    /api/status             状态 JSON（界面轮询它）
    /api/upload             上传 APK（只有本机能调）
    /index-v2.json          F-Droid 索引（手机读这个）
    /<包名>_<versionCode>.apk  APK 本体（手机下载这个）

静态文件那一层自己实现了 Range —— Android 的 DownloadManager 靠它显示下载进度，
没有 Range 的话大包会退化成"一次性下载"甚至被系统判失败。
"""

from __future__ import annotations

import json
import mimetypes
import os
import socket
import sys
import threading
import time
import uuid
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit

from . import __version__
from .autostart import autostart_commandline, autostart_enabled, set_autostart
from .config import read_settings, write_settings
from .mdns import MdnsAdvertiser
from .netinfo import LanAddresses
from .publish import find_fdroid, find_lanpub, publish_apk
from .repo import load_packages, repo_stats

WEB_DIR = Path(__file__).parent / "web"
MAX_UPLOAD = 6 * 1024 * 1024 * 1024  # 单个 APK 上限 6 GB
CHUNK = 1 << 16

EXTRA_TYPES = {
    ".apk": "application/vnd.android.package-archive",
    ".apkm": "application/vnd.android.package-archive",
    ".apks": "application/vnd.android.package-archive",
    ".xml": "application/xml; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".png": "image/png",
    ".svg": "image/svg+xml",
    ".webmanifest": "application/manifest+json",
}


class Job:
    """一次上传 + 入仓的任务。"""

    def __init__(self, filename: str):
        self.id = uuid.uuid4().hex[:12]
        self.filename = filename
        self.state = "pending"      # pending / running / done / error
        self.lines: list[str] = []
        self.verdict = ""
        self.error = ""
        self.exit_code = -1
        self.created = time.time()

    def to_dict(self) -> dict:
        return {
            "id": self.id,
            "filename": self.filename,
            "state": self.state,
            "lines": self.lines,
            "verdict": self.verdict,
            "error": self.error,
            "exitCode": self.exit_code,
        }


class RepoService:
    """服务状态 + 任务队列。HTTP 处理器通过 self.server.service 拿它。"""

    # 开机自启状态的缓存秒数：Web 界面每 8 秒轮询一次，
    # 每次都去问 Windows 计划任务太频繁了。
    AUTOSTART_CACHE_TTL = 30.0

    def __init__(self, root: Path, port: int = 8080, host: str = "0.0.0.0"):
        self.root = root
        self.repo_dir = root / "repo"
        self.port = port
        self.host = host
        self.started_at: float | None = None
        self.jobs: dict[str, Job] = {}
        self._lock = threading.Lock()
        self.lan = LanAddresses()
        self.mdns = MdnsAdvertiser(root)
        self.log_lines: list[str] = []
        self._httpd: ThreadingHTTPServer | None = None
        self._autostart_cache: tuple[float, bool] | None = None

    # ---- 生命周期 ---------------------------------------------------------

    def start(self) -> None:
        if self._httpd is not None:
            return
        RepoHandler.log_lines = self.log_lines
        try:
            httpd = RepoHTTPServer((self.host, self.port), RepoHandler)
        except OSError as err:
            raise RuntimeError(self._port_error_message(err)) from err
        httpd.service = self  # type: ignore[attr-defined]
        self._httpd = httpd
        self.started_at = time.time()
        thread = threading.Thread(target=httpd.serve_forever, name="lanrepo-http", daemon=True)
        thread.start()
        self._start_mdns()

    def _start_mdns(self) -> None:
        """广播 _obtainapk._tcp.local，手机才能自动发现这个仓库。"""
        for ip in self.lan.current():
            if self.mdns.start(ip, self.port):
                break

    def stop(self) -> None:
        self.mdns.stop()
        httpd, self._httpd = self._httpd, None
        if httpd is not None:
            httpd.shutdown()
            httpd.server_close()
        self.started_at = None

    @property
    def running(self) -> bool:
        return self._httpd is not None

    def _port_error_message(self, err: OSError) -> str:
        if getattr(err, "errno", None) in (48, 98, 10048):  # EADDRINUSE
            return (
                f"端口 {self.port} 已经被占用了。\n"
                f"  多半是旧的 `just lan serve`（caddy）还在跑，先停掉它：\n"
                f"      Get-NetTCPConnection -LocalPort {self.port} | "
                f"Select-Object -ExpandProperty OwningProcess | "
                f"ForEach-Object {{ Stop-Process -Id $_ -Force }}"
            )
        return f"服务起不来：{err}"

    # ---- 任务 -------------------------------------------------------------

    def create_job(self, filename: str) -> Job:
        job = Job(filename)
        with self._lock:
            self.jobs[job.id] = job
        return job

    def get_job(self, job_id: str) -> Job | None:
        with self._lock:
            return self.jobs.get(job_id)

    def run_job(self, job: Job, apk_path: Path) -> None:
        job.state = "running"
        try:
            result = publish_apk(self.root, apk_path, job.lines.append)
            job.verdict = result["verdict"]
            job.exit_code = result["exitCode"]
            job.state = "done" if result["ok"] else "error"
            if not result["ok"]:
                job.error = "入仓命令返回非零退出码"
        except Exception as err:  # noqa: BLE001 - 任务失败不能拖垮服务
            job.state = "error"
            job.error = str(err)
        finally:
            try:
                apk_path.unlink(missing_ok=True)
                parent = apk_path.parent
                if parent.name.startswith("upload-"):
                    parent.rmdir()
            except OSError:
                pass

    # ---- 状态 -------------------------------------------------------------

    def urls(self) -> dict:
        ips = self.lan.current()
        port = self.port
        return {
            "ips": ips,
            "lan": [f"http://{ip}:{port}" for ip in ips],
            "local": f"http://127.0.0.1:{port}",
            "mdns": f"_obtainapk._tcp.local:{port}",
            "mdnsRunning": self.mdns.running,
        }

    # ---- 设置 -------------------------------------------------------------

    def settings(self, fresh: bool = False) -> dict:
        """当前设置。

        `autostartActive` 要去问 Windows 计划任务，是个 PowerShell 调用，
        不便宜。Web 界面每 8 秒轮询一次 /api/status，每次都问一遍
        太浪费，所以缓存一小会儿（改了设置时用 fresh=True 强制刷新）。
        """
        values = read_settings()
        active = self._autostart_active(fresh)
        return {
            "autostart": bool(values.get("autostart", True)),
            "autostartActive": active,
            "autostartCommand": autostart_commandline(self.root),
        }

    def _autostart_active(self, fresh: bool = False) -> bool:
        now = time.time()
        if not fresh and self._autostart_cache is not None:
            cached_at, cached = self._autostart_cache
            if now - cached_at < self.AUTOSTART_CACHE_TTL:
                return cached
        active = autostart_enabled()
        self._autostart_cache = (now, active)
        return active

    def update_settings(self, patch: dict) -> dict:
        """改设置。目前只有开机自启一项，它要同时动配置和计划任务。"""
        if "autostart" in patch:
            want = bool(patch["autostart"])
            write_settings({"autostart": want})
            set_autostart(want, self.root)
            self._autostart_cache = None      # 强制下次重新问
        return self.settings(fresh=True)

    def status(self) -> dict:
        packages = load_packages(self.root)
        stats = repo_stats(self.root)
        urls = self.urls()
        uptime = None
        if self.started_at:
            uptime = int(time.time() - self.started_at)

        return {
            "version": __version__,
            "service": {
                "running": self.running,
                "port": self.port,
                "uptimeSeconds": uptime,
                "startedAt": (
                    datetime.fromtimestamp(self.started_at, timezone.utc).astimezone().isoformat(timespec="seconds")
                    if self.started_at else None
                ),
            },
            "repo": {
                "root": str(self.root),
                "packageCount": len(packages),
                "buildCount": sum(len(p.versions) for p in packages),
                **stats,
            },
            "tools": {
                "lanpub": bool(find_lanpub()),
                "fdroid": bool(find_fdroid()),
                "androidHome": os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT") or "",
            },
            "network": urls,
            "settings": self.settings(),
            "packages": [p.to_dict() for p in packages],
        }


class RepoHTTPServer(ThreadingHTTPServer):
    """线程化 HTTP 服务器。

    客户端自己掐断连接（手机端、浏览器复用 keep-alive 时很常见）在 socketserver
    看来是「处理请求时抛异常」，默认会把整页栈打到 stderr —— 托盘没有控制台，
    这些噪音会污染日志。这里直接吞掉。
    """

    daemon_threads = True

    def handle_error(self, request, client_address):
        exc = sys.exc_info()[1]
        if isinstance(exc, (BrokenPipeError, ConnectionResetError, ConnectionAbortedError)):
            return
        super().handle_error(request, client_address)


class RepoHandler(BaseHTTPRequestHandler):
    server_version = f"lanrepo-ui/{__version__}"
    protocol_version = "HTTP/1.1"
    log_lines: list[str] = []

    # ---- 工具 -------------------------------------------------------------

    @property
    def service(self) -> RepoService:
        return self.server.service  # type: ignore[attr-defined]

    def log_message(self, fmt: str, *args) -> None:
        line = f"{self.log_date_time_string()} {fmt % args}"
        RepoHandler.log_lines.append(line)
        del RepoHandler.log_lines[:-500]

    def _send(self, status: int, body: bytes, content_type: str,
              headers: dict | None = None, send_body: bool = True) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        if send_body and body:
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                pass

    def _json(self, status: int, payload: dict) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self._send(status, body, "application/json; charset=utf-8",
                   {"Cache-Control": "no-store"})

    def _not_found(self) -> None:
        self._send(404, b"404 Not Found", "text/plain; charset=utf-8")

    def _is_loopback(self) -> bool:
        host = self.client_address[0] if self.client_address else ""
        return host in ("127.0.0.1", "::1", "::ffff:127.0.0.1") or host.startswith("127.")

    # ---- 路由 -------------------------------------------------------------

    def do_GET(self) -> None:
        self._handle_get(send_body=True)

    def do_HEAD(self) -> None:
        self._handle_get(send_body=False)

    def _handle_get(self, send_body: bool) -> None:
        parts = urlsplit(self.path)
        path = unquote(parts.path)

        if path in ("/", "/index.html"):
            self._serve_web_file("index.html", send_body)
            return
        if path.startswith("/static/"):
            self._serve_web_file(path[len("/static/"):], send_body)
            return
        if path == "/api/status":
            self._json(200, self.service.status())
            return
        if path == "/api/packages":
            self._json(200, {"packages": [p.to_dict() for p in load_packages(self.service.root)]})
            return
        if path == "/api/settings":
            self._json(200, self.service.settings())
            return
        if path.startswith("/api/job/"):
            job_id = path[len("/api/job/"):]
            job = self.service.get_job(job_id)
            if job is None:
                self._json(404, {"error": "没有这个任务"})
            else:
                self._json(200, job.to_dict())
            return
        if path == "/favicon.ico":
            icon = self.service.repo_dir / "icon.png"
            if icon.is_file():
                self._serve_file(icon, send_body)
            else:
                self._send(204, b"", "image/x-icon")
            return

        self._serve_repo_path(path, send_body)

    def do_POST(self) -> None:
        parts = urlsplit(self.path)
        path = unquote(parts.path)
        if path == "/api/upload":
            self._handle_upload(parts.query)
            return
        if path == "/api/settings":
            self._handle_settings()
            return
        self._not_found()

    def _handle_settings(self) -> None:
        """改设置（目前只有开机自启）。

        动的是这台电脑自己的注册表，所以只接受本机请求。
        """
        if not self._is_loopback():
            self._json(403, {"error": "改设置只接受来自本机的请求"})
            return
        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            length = 0
        patch: dict = {}
        if length > 0:
            try:
                payload = json.loads(self.rfile.read(length).decode("utf-8"))
            except (OSError, ValueError, UnicodeDecodeError) as err:
                self._json(400, {"error": f"请求体不是合法 JSON：{err}"})
                return
            if not isinstance(payload, dict):
                self._json(400, {"error": "请求体应该是一个对象"})
                return
            patch = payload
        self._json(200, self.service.update_settings(patch))

    # ---- 静态资源 ---------------------------------------------------------

    def _serve_web_file(self, relative: str, send_body: bool) -> None:
        relative = relative.strip("/")
        if not relative:
            self._not_found()
            return
        target = (WEB_DIR / relative).resolve()
        try:
            target.relative_to(WEB_DIR.resolve())
        except ValueError:
            self._not_found()
            return
        if not target.is_file():
            self._not_found()
            return
        content_type = EXTRA_TYPES.get(target.suffix.lower()) or \
            mimetypes.guess_type(target.name)[0] or "application/octet-stream"
        if content_type.startswith("text/") or content_type.endswith("javascript"):
            content_type += "; charset=utf-8"
        self._send(200, target.read_bytes(), content_type,
                   {"Cache-Control": "no-cache"}, send_body)

    def _resolve_repo_path(self, path: str) -> Path | None:
        """把 URL 路径映射到 repo/ 里的文件，挡住 ../ 穿越。"""
        relative = path.lstrip("/")
        if not relative:
            return None
        target = (self.service.repo_dir / relative).resolve()
        try:
            target.relative_to(self.service.repo_dir.resolve())
        except ValueError:
            return None
        return target if target.is_file() else None

    def _serve_repo_path(self, path: str, send_body: bool) -> None:
        target = self._resolve_repo_path(path)
        if target is None:
            self._not_found()
            return
        self._serve_file(target, send_body)

    def _serve_file(self, target: Path, send_body: bool) -> None:
        try:
            stat = target.stat()
        except OSError:
            self._not_found()
            return

        size = stat.st_size
        content_type = EXTRA_TYPES.get(target.suffix.lower()) or \
            mimetypes.guess_type(target.name)[0] or "application/octet-stream"
        headers = {
            "Accept-Ranges": "bytes",
            "Last-Modified": self.date_time_string(int(stat.st_mtime)),
        }
        if target.suffix.lower() == ".apk":
            headers["Cache-Control"] = "public, max-age=31536000, immutable"
        elif target.name in ("index.xml", "index-v2.json"):
            headers["Cache-Control"] = "no-cache"
        else:
            headers["Cache-Control"] = "public, max-age=300"

        start, end = 0, size - 1
        status = 200
        range_header = self.headers.get("Range")
        if range_header:
            parsed = self._parse_range(range_header, size)
            if parsed is None:
                self._send(416, b"", "text/plain; charset=utf-8",
                           {"Content-Range": f"bytes */{size}"}, send_body)
                return
            start, end = parsed
            status = 206
            headers["Content-Range"] = f"bytes {start}-{end}/{size}"

        length = max(0, end - start + 1)
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(length))
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()

        if not send_body or length == 0:
            return

        try:
            with target.open("rb") as handle:
                handle.seek(start)
                remaining = length
                while remaining > 0:
                    chunk = handle.read(min(CHUNK, remaining))
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    remaining -= len(chunk)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except OSError:
            pass

    @staticmethod
    def _parse_range(header: str, size: int) -> tuple[int, int] | None:
        """只支持单段 Range —— Android DownloadManager 用的就是这种。"""
        if not header.lower().startswith("bytes="):
            return None
        spec = header.split("=", 1)[1].strip()
        if "," in spec:
            return None
        if "-" not in spec:
            return None
        raw_start, raw_end = spec.split("-", 1)
        raw_start, raw_end = raw_start.strip(), raw_end.strip()
        if raw_start == "":
            if raw_end == "":
                return None
            length = int(raw_end)
            if length <= 0:
                return None
            start = max(0, size - length)
            end = size - 1
        else:
            start = int(raw_start)
            end = int(raw_end) if raw_end else size - 1
        if size == 0 or start >= size or start > end:
            return None
        return start, min(end, size - 1)

    # ---- 上传 -------------------------------------------------------------

    def _handle_upload(self, query: str) -> None:
        if not self._is_loopback():
            self._json(403, {"error": "上传只接受来自本机的请求（局域网只读）"})
            return

        try:
            length = int(self.headers.get("Content-Length") or 0)
        except ValueError:
            length = 0
        if length <= 0:
            self._json(411, {"error": "请求体是空的"})
            return
        if length > MAX_UPLOAD:
            self._json(413, {"error": "文件太大了"})
            return

        raw_name = parse_qs(query).get("filename", ["app.apk"])[0]
        filename = os.path.basename(raw_name) or "app.apk"
        if not filename.lower().endswith((".apk", ".apkm", ".apks")):
            self._json(400, {"error": "只接受 Android 包（.apk/.apkm/.apks）"})
            return

        upload_dir = self.service.root / "tmp" / f"upload-{int(time.time())}-{uuid.uuid4().hex[:8]}"
        upload_dir.mkdir(parents=True, exist_ok=True)
        target = upload_dir / filename

        try:
            with target.open("wb") as handle:
                remaining = length
                while remaining > 0:
                    chunk = self.rfile.read(min(CHUNK, remaining))
                    if not chunk:
                        break
                    handle.write(chunk)
                    remaining -= len(chunk)
        except OSError as err:
            self._json(500, {"error": f"存文件失败：{err}"})
            return

        job = self.service.create_job(filename)
        threading.Thread(target=self.service.run_job, args=(job, target),
                         name=f"lanrepo-upload-{job.id}", daemon=True).start()
        self._json(202, {"job": job.id, "filename": filename, "bytes": length})


def check_port_free(port: int, host: str = "127.0.0.1") -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.settimeout(0.5)
        return sock.connect_ex((host, port)) != 0
