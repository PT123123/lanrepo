"""Windows 开机自启 + 常驻保活。

**为什么不用注册表 Run 键**：Run 键启动的进程一样挂在 explorer 的进程树里，
会话一收（注销、或者从别人的终端里起的）就跟着没了，托管进程得交给系统。

**用 Task Scheduler**，两个任务：

    1. `ObtainAPK-LanRepo` —— 主任务
       触发器 = 用户登录时；主体 LogonType = Interactive（进程跑在交互会话里，
       托盘图标才看得见）；ExecutionTimeLimit = 无限，不会被系统掐掉。

    2. `ObtainAPK-LanRepo-Watchdog` —— 看门狗
       每 5 分钟跑一次 `lanrepo-ui watchdog`：托盘不在就把主任务拉起来。

为什么还要看门狗：主任务设了「失败后重新启动」，但那只对**任务自己失败**
（返回非零）生效；被 `Stop-Process` 强杀属于「被终止」，不触发重启。
看门狗补的就是这个洞。

任务的命令行是**常量**（`<pythonw> -m lanrepo_ui tray`），
仓库根目录由 %LOCALAPPDATA%\\lanrepo\\config.json 里的 repo_root 决定，
工作目录也固定成 %LOCALAPPDATA%\\lanrepo。仓库挪位置不用改任务定义，
也就不会出现「注册时把正在跑的自己杀掉」这种事。
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

from .config import user_config_path

TASK_NAME = "ObtainAPK-LanRepo"
WATCHDOG_TASK_NAME = "ObtainAPK-LanRepo-Watchdog"
WATCHDOG_INTERVAL_MINUTES = 5


# ---------------------------------------------------------------- 任务命令

def _pythonw() -> Path:
    """找 pythonw.exe —— 优先当前解释器旁边的。"""
    pythonw = Path(sys.executable).with_name("pythonw.exe")
    if pythonw.is_file():
        return pythonw
    fallback = Path(sys.executable).with_name("python.exe")
    return fallback if fallback.is_file() else Path(sys.executable)


def autostart_command(root: Path | None = None) -> list[str]:
    """开机自启要跑的命令。

    全局参数（--repo）必须放在子命令前面。
    不带 --repo：仓库根从用户级配置里读，任务定义因此保持常量。
    """
    return [str(_pythonw()), "-m", "lanrepo_ui", "tray"]


def watchdog_command(root: Path | None = None) -> list[str]:
    """看门狗任务的命令。"""
    return [str(_pythonw()), "-m", "lanrepo_ui", "watchdog"]


def autostart_commandline(root: Path | None = None) -> str:
    return subprocess.list2cmdline(autostart_command(root))


def task_working_dir() -> Path:
    """任务的工作目录：%LOCALAPPDATA%\\lanrepo（配置所在处，常量）。"""
    return user_config_path().parent


# ---------------------------------------------------------------- PowerShell

def _run_powershell(script: str, extra_env: dict | None = None) -> subprocess.CompletedProcess:
    """跑一段 PowerShell。

    **必须带 CREATE_NO_WINDOW**：托盘是 pythonw 起的，本身没有控制台。
    子进程 powershell.exe 是控制台程序，Windows 会给它分配一个
    **新的可见控制台窗口** —— 表现就是屏幕上不停闪 CMD 黑框。
    DETACHED_PROCESS 用来确保它不跟父进程的控制台关联。
    """
    env = os.environ.copy()
    if extra_env:
        env.update(extra_env)
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0) | getattr(subprocess, "DETACHED_PROCESS", 0)
    return subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        env=env,
        capture_output=True,
        text=True,
        errors="replace",
        creationflags=flags,
    )


# 脚本正文只含 ASCII，路径和用户名全靠环境变量传进去 ——
# 免得中文路径 / 特殊字符在命令行里被 PowerShell 再解析一遍。
_REGISTER_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
$name = $env:LANREPO_TASK_NAME
$exe  = $env:LANREPO_TASK_EXE
$arg  = $env:LANREPO_TASK_ARG
$wd   = $env:LANREPO_TASK_WD
$user = $env:LANREPO_TASK_USER
$a = New-ScheduledTaskAction -Execute $exe -Argument $arg -WorkingDirectory $wd
$t = New-ScheduledTaskTrigger -AtLogOn -User $user
$p = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$s = New-ScheduledTaskSettingsSet `
      -RestartCount 999 `
      -RestartInterval (New-TimeSpan -Minutes 1) `
      -ExecutionTimeLimit ([TimeSpan]::Zero) `
      -AllowStartIfOnBatteries `
      -DontStopIfGoingOnBatteries `
      -StartWhenAvailable `
      -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $name -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null
"""

_STOP_SCRIPT = r"""
$ErrorActionPreference = 'SilentlyContinue'
Stop-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
"""

_UNREGISTER_SCRIPT = r"""
$ErrorActionPreference = 'SilentlyContinue'
Stop-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
Unregister-ScheduledTask -TaskName $env:LANREPO_TASK_NAME -Confirm:$false
"""

_QUERY_SCRIPT = r"""
$ErrorActionPreference = 'SilentlyContinue'
$t = Get-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
if ($null -eq $t) { exit 1 }
if ($t.State -eq 'Disabled') { exit 2 }
exit 0
"""

# 输出任务状态文本：Running / Ready / Disabled / Missing
_STATE_SCRIPT = r"""
$ErrorActionPreference = 'SilentlyContinue'
$t = Get-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
if ($null -eq $t) { Write-Output 'Missing'; exit 0 }
Write-Output ([string]$t.State)
"""

_START_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
Start-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
"""

# 看门狗：每 N 分钟跑一次。触发器用「一次 + 重复」而不是 AtLogOn ——
# AtLogOn 不支持重复间隔。计划任务本身跨重启保留，注销再登录后照样在跑。
_REGISTER_WATCHDOG_SCRIPT = r"""
$ErrorActionPreference = 'Stop'
$name = $env:LANREPO_TASK_NAME
$exe  = $env:LANREPO_TASK_EXE
$arg  = $env:LANREPO_TASK_ARG
$wd   = $env:LANREPO_TASK_WD
$user = $env:LANREPO_TASK_USER
$mins = [int]$env:LANREPO_WATCHDOG_MINUTES
$a = New-ScheduledTaskAction -Execute $exe -Argument $arg -WorkingDirectory $wd
$t = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) `
      -RepetitionInterval (New-TimeSpan -Minutes $mins) `
      -RepetitionDuration (New-TimeSpan -Days 3650)
$p = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$s = New-ScheduledTaskSettingsSet `
      -AllowStartIfOnBatteries `
      -DontStopIfGoingOnBatteries `
      -StartWhenAvailable `
      -MultipleInstances IgnoreNew `
      -ExecutionTimeLimit (New-TimeSpan -Minutes 10)
Register-ScheduledTask -TaskName $name -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null
"""

_UNREGISTER_WATCHDOG_SCRIPT = r"""
$ErrorActionPreference = 'SilentlyContinue'
Stop-ScheduledTask -TaskName $env:LANREPO_TASK_NAME
Unregister-ScheduledTask -TaskName $env:LANREPO_TASK_NAME -Confirm:$false
"""


def _current_user() -> str:
    domain = os.environ.get("USERDOMAIN") or ""
    name = os.environ.get("USERNAME") or ""
    return f"{domain}\\{name}" if domain else name


def _task_state(name: str) -> str:
    """任务状态：Running / Ready / Disabled / Missing。"""
    result = _run_powershell(_STATE_SCRIPT, {"LANREPO_TASK_NAME": name})
    return (result.stdout or "").strip() or "Unknown"


def _task_env(command: list[str]) -> dict:
    return {
        "LANREPO_TASK_EXE": command[0],
        "LANREPO_TASK_ARG": " ".join(command[1:]),
        "LANREPO_TASK_WD": str(task_working_dir()),
        "LANREPO_TASK_USER": _current_user(),
    }


# ---------------------------------------------------------------- 对外接口

def autostart_enabled() -> bool:
    """主任务存在且没被禁用。"""
    if os.name != "nt":
        return False
    result = _run_powershell(_QUERY_SCRIPT, {"LANREPO_TASK_NAME": TASK_NAME})
    return result.returncode == 0


def watchdog_enabled() -> bool:
    if os.name != "nt":
        return False
    result = _run_powershell(_QUERY_SCRIPT, {"LANREPO_TASK_NAME": WATCHDOG_TASK_NAME})
    return result.returncode == 0


def set_autostart(enabled: bool, root: Path | None = None) -> bool:
    """开/关开机自启（主任务 + 看门狗一起管）。

    开着的时候顺带把主任务启动一次，让它马上接管服务
    （本机已经有一个托盘实例的话，第二个会被单实例互斥体挡掉，
    任务照样处于「已注册」状态）。

    **注册时不能杀正在跑的实例**：托盘进程自己就住在主任务里，
    把它杀了等于自杀。所以任务在跑的时候只启动、不重新注册
    （任务定义是常量，重新注册也没有内容上的变化）。
    """
    if os.name != "nt":
        return False
    if enabled:
        env = {"LANREPO_TASK_NAME": TASK_NAME}
        env.update(_task_env(autostart_command(root)))
        # 任务在跑就别重新注册了 —— Register-ScheduledTask -Force 会把
        # 正在跑的实例一起干掉，而托盘进程自己就住在主任务里（等于自杀）。
        # 任务定义本来就是常量，不重新注册也不会有内容上的差别。
        if _task_state(TASK_NAME) != "Running":
            if _run_powershell(_REGISTER_SCRIPT, env).returncode != 0:
                return False

        wd_env = {"LANREPO_TASK_NAME": WATCHDOG_TASK_NAME}
        wd_env.update(_task_env(watchdog_command(root)))
        wd_env["LANREPO_WATCHDOG_MINUTES"] = str(WATCHDOG_INTERVAL_MINUTES)
        _run_powershell(_REGISTER_WATCHDOG_SCRIPT, wd_env)

        _run_powershell(_START_SCRIPT, env)
        return True

    _run_powershell(_UNREGISTER_SCRIPT, {"LANREPO_TASK_NAME": TASK_NAME})
    _run_powershell(_UNREGISTER_WATCHDOG_SCRIPT, {"LANREPO_TASK_NAME": WATCHDOG_TASK_NAME})
    return True


def start_now() -> bool:
    """立刻让计划任务跑起来（进程归 Task Scheduler 托管，不会被回收）。"""
    if os.name != "nt":
        return False
    result = _run_powershell(_START_SCRIPT, {"LANREPO_TASK_NAME": TASK_NAME})
    return result.returncode == 0
