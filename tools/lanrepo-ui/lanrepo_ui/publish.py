"""把 APK 投进仓库。

优先复用已经装好的 lanpub（它带 aapt 预检：递增/新包/重复/撞车），
lanpub 不在 PATH 上时退回 scripts/lan-repo.ps1 的 add 动作（没有预检，只有入仓）。
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

VERDICTS = ("递增", "新包", "重复", "撞车", "落后")


def _candidate_bin(name: str) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    local = Path(os.environ.get("USERPROFILE", "")) / ".local" / "bin" / f"{name}.exe"
    if local.is_file():
        return str(local)
    return None


def find_lanpub() -> str | None:
    return _candidate_bin("lanpub")


def find_fdroid() -> str | None:
    return _candidate_bin("fdroid")


def ensure_android_home() -> str | None:
    """aapt 预检要 ANDROID_HOME。托盘启动的进程没有继承终端的环境变量，这里补上。"""
    existing = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if existing and Path(existing).is_dir():
        return existing
    local = Path(os.environ.get("LOCALAPPDATA", "")) / "Android" / "Sdk"
    if local.is_dir():
        os.environ["ANDROID_HOME"] = str(local)
        os.environ.setdefault("ANDROID_SDK_ROOT", str(local))
        return str(local)
    return None


def parse_verdict(lines: list[str]) -> str:
    """从预检输出里挑出结论（最后一行的 -> XXX）。"""
    for line in reversed(lines):
        if "->" in line:
            tail = line.rsplit("->", 1)[1].strip()
            for verdict in VERDICTS:
                if verdict in tail:
                    return verdict
            if tail:
                return tail
    return ""


def publish_apk(root: Path, apk: Path, on_line=None) -> dict:
    """把一个 APK 投进仓库，边跑边把输出喂给 on_line。

    返回 {"ok", "exitCode", "verdict", "lines", "command"}。
    """
    emit = on_line if on_line is not None else (lambda _line: None)
    ensure_android_home()

    lanpub = find_lanpub()
    if lanpub:
        cmd = [lanpub, "add", str(apk)]
    else:
        script = root / "scripts" / "lan-repo.ps1"
        if not script.is_file():
            raise RuntimeError(f"找不到 {script}，也没有 lanpub 可用")
        cmd = [
            "powershell.exe", "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass",
            "-File", str(script), "-Action", "add", str(apk),
        ]

    lines: list[str] = []
    # 托盘是 pythonw 起的，没有控制台；子进程是控制台程序，
    # 不加 CREATE_NO_WINDOW 的话 Windows 会给它分配一个可见的黑框窗口。
    flags = (getattr(subprocess, "CREATE_NO_WINDOW", 0)
             | getattr(subprocess, "DETACHED_PROCESS", 0))
    try:
        proc = subprocess.Popen(
            cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, encoding="utf-8", errors="replace", bufsize=1,
            creationflags=flags,
        )
    except OSError as err:
        raise RuntimeError(f"起不来发布命令：{err}") from err

    assert proc.stdout is not None
    for raw in proc.stdout:
        line = raw.rstrip("\r\n")
        lines.append(line)
        emit(line)
    code = proc.wait()

    return {
        "ok": code == 0,
        "exitCode": code,
        "verdict": parse_verdict(lines),
        "lines": lines,
        "command": " ".join(cmd),
    }
