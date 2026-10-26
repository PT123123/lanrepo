"""本机局域网 IPv4 地址。

跟 scripts/serve.ps1 里 Get-LanIp 同一套判断：只认 192.168 / 10 / 172 三段私有地址，
多个网卡时优先 Wi-Fi（手机通常连的是 Wi-Fi 那张网）。
"""

from __future__ import annotations

import re
import socket
import subprocess
import threading
import time

PS_SCRIPT = (
    "Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue | "
    "Where-Object { $_.IPAddress -notlike '127.*' -and "
    "($_.IPAddress -like '192.168.*' -or $_.IPAddress -like '10.*' -or $_.IPAddress -like '172.*') } | "
    "ForEach-Object { \"$($_.InterfaceAlias)`t$($_.IPAddress)\" }"
)


class LanAddresses:
    """带缓存的网卡地址探测。

    调 PowerShell 不便宜（每次 ~300ms），所以缓存 30 秒，
    界面上每 8 秒轮询一次状态也不会把机器打热。
    """

    def __init__(self, ttl: float = 30.0):
        self._ttl = ttl
        self._lock = threading.Lock()
        self._ips: list[str] = []
        self._fetched_at = 0.0

    def refresh(self) -> list[str]:
        with self._lock:
            ips = self._probe()
            self._ips = ips
            self._fetched_at = time.monotonic()
            return list(ips)

    def current(self) -> list[str]:
        with self._lock:
            if self._ips and (time.monotonic() - self._fetched_at) < self._ttl:
                return list(self._ips)
        return self.refresh()

    def _probe(self) -> list[str]:
        entries = self._probe_powershell()
        if not entries:
            entries = self._probe_hostname()
        if not entries:
            return []

        wifi = [ip for alias, ip in entries if re.search(r"(?i)wlan|wi-?fi", alias)]
        chosen = wifi or [ip for _, ip in entries]

        seen: set[str] = set()
        ordered: list[str] = []
        for ip in chosen:
            if ip not in seen:
                seen.add(ip)
                ordered.append(ip)
        return ordered

    @staticmethod
    def _probe_powershell() -> list[tuple[str, str]]:
        try:
            # 托盘是 pythonw 起的，没有控制台；不加 CREATE_NO_WINDOW
            # 的话子进程会拿到一个可见的控制台窗口（闪黑框）。
            flags = (getattr(subprocess, "CREATE_NO_WINDOW", 0)
                     | getattr(subprocess, "DETACHED_PROCESS", 0))
            proc = subprocess.run(
                ["powershell.exe", "-NoLogo", "-NoProfile", "-Command", PS_SCRIPT],
                capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=15,
                creationflags=flags,
            )
        except (OSError, subprocess.SubprocessError):
            return []
        entries: list[tuple[str, str]] = []
        for line in (proc.stdout or "").splitlines():
            if "\t" in line:
                alias, ip = line.split("\t", 1)
                alias, ip = alias.strip(), ip.strip()
                if ip:
                    entries.append((alias, ip))
        return entries

    @staticmethod
    def _probe_hostname() -> list[tuple[str, str]]:
        """PowerShell 不可用时的兜底：问系统自己的 hostname。"""
        try:
            infos = socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET)
        except OSError:
            return []
        entries = []
        for info in infos:
            ip = info[4][0]
            if ip.startswith("127."):
                continue
            entries.append(("hostname", ip))
        return entries
