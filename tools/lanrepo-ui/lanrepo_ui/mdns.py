"""mDNS 广播：告诉手机「这个 IP 上有仓库」。

复用 scripts/mdns-responder.ps1（仓库里已有的那个 DNS-SD 响应器），
这里只管拉起和收掉它。手机端 ObtainAPK 的自动发现靠 _obtainapk._tcp.local。
"""

from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path


class MdnsAdvertiser:
    def __init__(self, root: Path):
        self.root = root
        self.process: subprocess.Popen | None = None

    @property
    def running(self) -> bool:
        return self.process is not None and self.process.poll() is None

    def start(self, address: str, port: int) -> bool:
        script = self.root / "scripts" / "mdns-responder.ps1"
        if os.name != "nt" or not script.is_file():
            return False
        cmd = [
            "powershell.exe", "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass",
            "-File", str(script), "-Address", address, "-Port", str(port),
        ]
        # CREATE_NO_WINDOW：别给托盘后台弹一个控制台窗口出来。
        # DETACHED_PROCESS：让它不跟父进程的控制台关联。
        flags = (getattr(subprocess, "CREATE_NO_WINDOW", 0)
                 | getattr(subprocess, "DETACHED_PROCESS", 0))
        try:
            self.process = subprocess.Popen(
                cmd, creationflags=flags, close_fds=True,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
        except OSError:
            self.process = None
            return False
        time.sleep(0.3)
        if self.process.poll() is not None:
            self.process = None
            return False
        return True

    def stop(self) -> None:
        process, self.process = self.process, None
        if process is None or process.poll() is not None:
            return
        try:
            process.terminate()
            process.wait(timeout=5)
        except (OSError, subprocess.SubprocessError):
            try:
                process.kill()
            except OSError:
                pass
