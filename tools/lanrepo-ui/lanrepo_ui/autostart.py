"""Windows 开机自启（登录时自动拉起托盘 + 仓库服务）。

只用注册表 HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run：
不需要管理员权限，也不会在任务管理器里多出一个「启动项」条目。

这个模块故意不 import pystray —— 服务端（server.py）也要用它，
不想因为读个注册表就把托盘依赖拖进来。
"""

from __future__ import annotations

import shutil
import subprocess
import sys
from pathlib import Path

RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
VALUE_NAME = "lanrepo-ui"


def autostart_command(root: Path | None = None) -> list[str]:
    """开机自启要跑的命令。

    优先用 pythonw.exe —— 它不弹控制台窗口，登录时不会闪一个黑框出来。
    全局参数（--repo）必须放在子命令前面。
    """
    args: list[str] = []
    pythonw = Path(sys.executable).with_name("pythonw.exe")
    if pythonw.is_file():
        args += [str(pythonw), "-m", "lanrepo_ui"]
    else:
        exe = shutil.which("lanrepo-ui")
        args += [exe] if exe else [sys.executable, "-m", "lanrepo_ui"]
    if root:
        args += ["--repo", str(root)]
    args += ["tray"]
    return args


def autostart_commandline(root: Path | None = None) -> str:
    return subprocess.list2cmdline(autostart_command(root))


def autostart_enabled() -> bool:
    try:
        import winreg
    except ImportError:
        return False
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
            winreg.QueryValueEx(key, VALUE_NAME)
        return True
    except OSError:
        return False


def set_autostart(enabled: bool, root: Path | None = None) -> bool:
    try:
        import winreg
    except ImportError:
        return False
    try:
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
            if enabled:
                winreg.SetValueEx(key, VALUE_NAME, 0, winreg.REG_SZ, autostart_commandline(root))
            else:
                try:
                    winreg.DeleteValue(key, VALUE_NAME)
                except FileNotFoundError:
                    pass
        return True
    except OSError:
        return False
