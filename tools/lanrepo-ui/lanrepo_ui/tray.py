"""Windows 托盘图标。

一个进程两件事：起 HTTP 服务 + 在托盘里常驻。
菜单里的"启动/停止服务"真的能停（服务跑在本进程的一个线程里），
所以托盘图标退出时服务也一起没了，不会留一个孤儿进程占着 8080。
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import webbrowser
from pathlib import Path

import pystray
from pystray import Menu, MenuItem

from .icon import make_icon_image
from .server import RepoService

RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
VALUE_NAME = "lanrepo-ui"

_MUTEX_HANDLE = None


def acquire_single_instance() -> bool:
    """抢一个命名互斥体，保证同一个用户下只有一个托盘图标。

    已经有人跑着就返回 False（调用方应该直接退出，而不是再开一个图标）。
    """
    global _MUTEX_HANDLE
    if os.name != "nt":
        return True
    try:
        import ctypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.CreateMutexW.restype = ctypes.c_void_p
        kernel32.CreateMutexW.argtypes = [ctypes.c_void_p, ctypes.c_bool, ctypes.c_wchar_p]
        handle = kernel32.CreateMutexW(None, False, "Local\\lanrepo-ui-tray")
        if not handle:
            return True
        # 183 = ERROR_ALREADY_EXISTS
        if ctypes.get_last_error() == 183:
            kernel32.CloseHandle(handle)
            return False
        _MUTEX_HANDLE = handle   # 必须留住句柄，释放了互斥体就没意义了
        return True
    except Exception:  # noqa: BLE001 - 抢不到锁不该让程序起不来
        return True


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
                command = subprocess.list2cmdline(autostart_command(root))
                winreg.SetValueEx(key, VALUE_NAME, 0, winreg.REG_SZ, command)
            else:
                try:
                    winreg.DeleteValue(key, VALUE_NAME)
                except FileNotFoundError:
                    pass
        return True
    except OSError:
        return False


def copy_to_clipboard(text: str) -> bool:
    """Windows 上最省事、最不挑终端的做法：喂给 clip.exe。"""
    try:
        subprocess.run(["clip"], input=text.encode("utf-16-le"), check=True)
        return True
    except (OSError, subprocess.SubprocessError):
        return False


class TrayApp:
    def __init__(self, root: Path, port: int = 8080, start_service: bool = True):
        self.service = RepoService(root, port)
        self.icon: pystray.Icon | None = None
        self._should_start = start_service

    # ---- 菜单 -------------------------------------------------------------

    def _menu(self) -> Menu:
        running = self.service.running
        return Menu(
            MenuItem("打开管理界面", self.open_ui, default=True),
            MenuItem("复制局域网地址", self.copy_lan_url),
            Menu.SEPARATOR,
            MenuItem(f"服务：{'运行中' if running else '已停止'}", None, enabled=False),
            MenuItem("停止服务" if running else "启动服务", self.toggle_service),
            Menu.SEPARATOR,
            MenuItem("开机自启", self.toggle_autostart, checked=lambda _item: autostart_enabled()),
            MenuItem("退出", self.quit),
        )

    def _refresh(self) -> None:
        if self.icon is None:
            return
        self.icon.icon = make_icon_image(64, running=self.service.running)
        self.icon.update_menu()

    def _notify(self, message: str) -> None:
        if self.icon is None:
            return
        try:
            self.icon.notify(message, "ObtainAPK 局域网仓库")
        except Exception:  # noqa: BLE001 - 气泡提示失败无所谓
            pass

    # ---- 动作 -------------------------------------------------------------

    def open_ui(self, _icon=None, _item=None) -> None:
        webbrowser.open(self.service.urls()["local"] + "/")

    def copy_lan_url(self, _icon=None, _item=None) -> None:
        urls = self.service.urls()["lan"]
        text = urls[0] if urls else self.service.urls()["local"]
        if copy_to_clipboard(text):
            self._notify(f"已复制：{text}")

    def toggle_service(self, _icon=None, _item=None) -> None:
        if self.service.running:
            self.service.stop()
            self._notify("服务已停止")
        else:
            try:
                self.service.start()
            except RuntimeError as err:
                self._notify(str(err).splitlines()[0])
                return
            self._notify("服务已启动")
        self._refresh()

    def toggle_autostart(self, _icon=None, _item=None) -> None:
        enable = not autostart_enabled()
        if set_autostart(enable, self.service.root):
            self._notify("开机自启已" + ("打开" if enable else "关闭"))
        else:
            self._notify("改不了开机自启设置")
        self._refresh()

    def quit(self, _icon=None, _item=None) -> None:
        self.service.stop()
        if self.icon is not None:
            self.icon.stop()

    # ---- 入口 -------------------------------------------------------------

    def run(self) -> int:
        if not acquire_single_instance():
            print("托盘图标已经在运行了（双击了两次？），这次就不重复开。")
            return 0
        if self._should_start:
            try:
                self.service.start()
            except RuntimeError as err:
                print(f"服务起不来：{err}")
                print("仍然会开托盘图标，可以从菜单里重试。")
        self.icon = pystray.Icon(
            "lanrepo",
            make_icon_image(64, running=self.service.running),
            "ObtainAPK 局域网仓库",
            self._menu(),
        )
        try:
            self.icon.run()
        finally:
            self.service.stop()
        return 0
