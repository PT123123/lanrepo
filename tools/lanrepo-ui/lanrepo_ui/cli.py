"""lanrepo-ui 命令行。

    lanrepo-ui serve   前台起服务（UI + 仓库文件），Ctrl+C 停
    lanrepo-ui tray    托盘图标 + 服务（常驻）
    lanrepo-ui status  打印当前状态
    lanrepo-ui open    用默认浏览器打开管理界面
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import webbrowser
from pathlib import Path

from . import __version__
from .config import resolve_repo_root
from .publish import ensure_android_home, find_fdroid, find_lanpub
from .repo import load_packages, repo_stats
from .server import RepoService


def _service_urls(service: RepoService) -> dict:
    return service.urls()


def cmd_serve(args) -> int:
    root = resolve_repo_root(args.repo)
    ensure_android_home()
    service = RepoService(root, args.port, args.host)
    try:
        service.start()
    except RuntimeError as err:
        print(f"==> {err}")
        return 1

    urls = _service_urls(service)
    print("==> 局域网仓库服务已启动")
    print(f"    管理界面 : {urls['local']}/")
    for url in urls["lan"]:
        print(f"    手机端   : {url}")
    print(f"    仓库目录 : {service.repo_dir}")
    print(f"    索引     : {urls['local']}/index-v2.json、/index.xml")
    if urls["mdnsRunning"]:
        print("    已广播   : _obtainapk._tcp.local（手机能自动发现）")
    else:
        print("    未广播   : _obtainapk._tcp.local（手机需手动填地址）")
    print("    Ctrl+C 停")
    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        print("\n==> 停了")
    finally:
        service.stop()
    return 0


def cmd_tray(args) -> int:
    root = resolve_repo_root(args.repo)
    ensure_android_home()

    if args.background:
        # 静默拉起一份不带控制台的自己，然后立刻把控制权还给终端
        return _spawn_hidden_tray(root, args.port)

    from .tray import TrayApp

    app = TrayApp(root, args.port, start_service=not args.no_service)
    return app.run()


def _spawn_hidden_tray(root: Path, port: int) -> int:
    """后台起托盘：优先用 pythonw.exe，起不来就用 CREATE_NO_WINDOW。"""
    import subprocess

    from .autostart import autostart_enabled, start_now

    # 开机自启已经注册成计划任务的话，直接让系统来起 ——
    # 那样进程归 Task Scheduler 托管，不会跟着当前终端的会话一起被回收。
    # （用 detached 子进程起的托盘，终端一关就没了。）
    if autostart_enabled() and start_now():
        print("托盘图标已通过计划任务启动（开机自启托管，常驻）。")
        return 0

    pythonw = Path(sys.executable).with_name("pythonw.exe")
    interpreter = pythonw if pythonw.is_file() else Path(sys.executable)
    cmd = [str(interpreter), "-m", "lanrepo_ui", "--repo", str(root), "tray", "--port", str(port)]
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0) | getattr(subprocess, "DETACHED_PROCESS", 0)
    try:
        # stdout/stderr 必须重定向走：子进程要是继承了终端的管道，
        # 调用方的 shell 会一直等不到 EOF，看起来就像命令卡住不动了。
        subprocess.Popen(
            cmd,
            creationflags=flags,
            close_fds=True,
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except OSError as err:
        print(f"后台起托盘失败：{err}")
        return 1
    print("托盘图标已在后台启动。")
    return 0


def cmd_status(args) -> int:
    root = resolve_repo_root(args.repo)
    service = RepoService(root, args.port)
    status = service.status()
    stats = repo_stats(root)
    packages = load_packages(root)

    print(f"仓库根     : {root}")
    print(f"仓库目录   : {stats['repoDir']}")
    print(f"包 / 构建  : {len(packages)} / {sum(len(p.versions) for p in packages)}")
    print(f"APK 体积   : {stats['totalBytes'] / 1024 / 1024:.1f} MB（{stats['apkCount']} 个）")
    print(f"索引更新   : {stats['indexUpdated'] or '还没有索引'}")
    print(f"工具链     : lanpub={'有' if find_lanpub() else '没装'} "
          f"fdroid={'有' if find_fdroid() else '没装'}")
    urls = service.urls()
    print(f"本机地址   : {urls['local']}/")
    for url in urls["lan"]:
        print(f"手机端     : {url}")
    return 0


def cmd_open(args) -> int:
    root = resolve_repo_root(args.repo)
    service = RepoService(root, args.port)
    url = service.urls()["local"] + "/"
    webbrowser.open(url)
    print(f"打开 {url}")
    return 0


def cmd_json(args) -> int:
    root = resolve_repo_root(args.repo)
    service = RepoService(root, args.port)
    print(json.dumps(service.status(), ensure_ascii=False, indent=2))
    return 0


def cmd_watchdog(args) -> int:
    """看门狗：托盘不在就把主计划任务拉起来。

    由计划任务 `ObtainAPK-LanRepo-Watchdog` 每 5 分钟调一次。
    之所以需要它：主任务的「失败后重新启动」只对任务自己失败生效，
    被 Stop-Process 强杀属于「被终止」，不触发重启。
    """
    from .autostart import start_now
    from .tray import tray_running

    if tray_running():
        return 0
    if start_now():
        print("托盘不在，已通过计划任务拉起。")
        return 0
    print("拉起失败（主计划任务可能没注册）。")
    return 1


def cmd_autostart(args) -> int:
    """管理开机自启（计划任务）。

        lanrepo-ui autostart status   看状态
        lanrepo-ui autostart enable   注册任务并立刻启动
        lanrepo-ui autostart disable  注销任务
        lanrepo-ui autostart start    立刻启动（不改动注册状态）
    """
    from .autostart import (
        TASK_NAME,
        WATCHDOG_TASK_NAME,
        autostart_commandline,
        autostart_enabled,
        set_autostart,
        start_now,
        watchdog_enabled,
    )

    action = args.action
    if action == "status":
        enabled = autostart_enabled()
        print(f"主任务     : {TASK_NAME}（{'已开启' if enabled else '未开启'}）")
        print(f"看门狗     : {WATCHDOG_TASK_NAME}（{'已开启' if watchdog_enabled() else '未开启'}）")
        print(f"任务命令   : {autostart_commandline()}")
        return 0 if enabled else 1
    if action == "enable":
        root = resolve_repo_root(getattr(args, "repo", None))
        if set_autostart(True, root):
            print("开机自启已开启，任务已启动。")
            return 0
        print("注册开机自启失败。")
        return 1
    if action == "disable":
        if set_autostart(False):
            print("开机自启已关闭。")
            return 0
        print("关闭开机自启失败。")
        return 1
    if action == "start":
        if start_now():
            print("已通过计划任务启动托盘。")
            return 0
        print("启动失败（计划任务可能还没注册，先跑 autostart enable）。")
        return 1
    return 1


def main(argv: list[str] | None = None) -> int:
    # 中文 Windows 的控制台是 GBK，个别字符可能编不出来，别让一次打印崩掉整个命令
    try:
        sys.stdout.reconfigure(errors="replace")
        sys.stderr.reconfigure(errors="replace")
    except (AttributeError, ValueError):
        pass

    parser = argparse.ArgumentParser(
        prog="lanrepo-ui",
        description="局域网 F-Droid 仓库的 Web 管理界面与托盘图标",
    )
    parser.add_argument("--version", action="version", version=f"lanrepo-ui {__version__}")
    parser.add_argument("--repo", help="lanrepo 仓库根目录（默认从配置里找）")
    sub = parser.add_subparsers(dest="command", required=True)

    p_serve = sub.add_parser("serve", help="前台起服务（管理界面 + 仓库文件）")
    p_serve.add_argument("--port", type=int, default=8080)
    p_serve.add_argument("--host", default="0.0.0.0")
    p_serve.set_defaults(func=cmd_serve)

    p_tray = sub.add_parser("tray", help="托盘图标 + 服务")
    p_tray.add_argument("--port", type=int, default=8080)
    p_tray.add_argument("--no-service", action="store_true", help="只开图标，不起服务")
    p_tray.add_argument("--background", action="store_true", help="静默在后台启动托盘")
    p_tray.set_defaults(func=cmd_tray)

    p_status = sub.add_parser("status", help="打印仓库和服务状态")
    p_status.add_argument("--port", type=int, default=8080)
    p_status.set_defaults(func=cmd_status)

    p_open = sub.add_parser("open", help="用浏览器打开管理界面")
    p_open.add_argument("--port", type=int, default=8080)
    p_open.set_defaults(func=cmd_open)

    p_json = sub.add_parser("json", help="打印完整状态 JSON")
    p_json.add_argument("--port", type=int, default=8080)
    p_json.set_defaults(func=cmd_json)

    p_auto = sub.add_parser("autostart", help="管理开机自启（Windows 计划任务）")
    p_auto.add_argument("action", choices=["status", "enable", "disable", "start"])
    # SUPPRESS：不写 --repo 时不要用 None 覆盖掉全局那个的值
    p_auto.add_argument("--repo", default=argparse.SUPPRESS, help="lanrepo 仓库根目录")
    p_auto.set_defaults(func=cmd_autostart)

    p_wd = sub.add_parser("watchdog", help="看门狗：托盘不在就把它拉回来")
    p_wd.set_defaults(func=cmd_watchdog)

    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())
