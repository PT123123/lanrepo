//! 开机自启：交给 Windows 计划任务托管。
//!
//! 为什么不用注册表 Run 键：Run 键启动的进程挂在 explorer 进程树里，
//! 会话一收就被回收。必须交给系统服务（计划任务）托管。
//!
//! 这里直接用 Task Scheduler 的 COM 接口（`ITaskService`），不调 PowerShell ——
//! Python 版每次查状态都要拉一个 powershell.exe，既慢又会弹控制台窗口。
//!
//! 两个任务：
//!
//! | 任务 | 触发 | 作用 |
//! |---|---|---|
//! | `ObtainAPK-LanRepo` | 登录时 | 主任务，跑 `lanrepo.exe tray` |
//! | `ObtainAPK-LanRepo-Watchdog` | 每 5 分钟 | 看门狗，主任务不在就拉回来 |
//!
//! 看门狗为什么必需：计划任务自身的「失败后重启」只对任务**自己失败**
//! （返回非零）生效；被 `Stop-Process` 强杀属于「被终止」，不触发重启。

use windows::core::Interface;
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ITaskService, TASK_ACTION_EXEC, TASK_ACTION_TYPE, TASK_CREATE_OR_UPDATE,
    TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_LUA, TASK_TRIGGER_DAILY,
    TASK_TRIGGER_LOGON, TASK_TRIGGER_TYPE2,
};
use windows::Win32::System::Variant::VARIANT;

use crate::config::{TASK_NAME, WATCHDOG_INTERVAL_MINUTES, WATCHDOG_TASK_NAME};

/// 任务要执行的命令行（常量，不带 `--repo`）。
///
/// 仓库根从 `%LOCALAPPDATA%\lanrepo\config.json` 读，
/// 这样仓库挪位置不用改任务定义。
pub fn autostart_command() -> Vec<String> {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "lanrepo.exe".to_string());
    vec![exe, "tray".into()]
}

pub fn watchdog_command() -> Vec<String> {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "lanrepo.exe".to_string());
    vec![exe, "watchdog".into()]
}

/// 给界面看的自启方式说明。
pub fn autostart_commandline() -> String {
    let cmd = autostart_command();
    format!(
        "{}（由系统计划任务 {} 托管，意外退出也会被拉回来）",
        cmd.join(" "),
        TASK_NAME
    )
}

fn com() -> Option<ITaskService> {
    unsafe {
        // COM 已经在同一线程初始化过时会返回 S_FALSE，也算成功。
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let service: Result<ITaskService, _> = CoCreateInstance(
            &windows::Win32::System::TaskScheduler::TaskScheduler,
            None,
            CLSCTX_INPROC_SERVER,
        );
        let service = service.ok()?;
        // 必须先 Connect，否则后续 GetFolder/GetTask 可能拿不到东西。
        let _ = service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        );
        Some(service)
    }
}

fn task_folder(
    service: &ITaskService,
) -> Option<windows::Win32::System::TaskScheduler::ITaskFolder> {
    unsafe { service.GetFolder(&windows::core::BSTR::from("\\")).ok() }
}

/// 任务当前状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Missing,
    Disabled,
    Ready,
    Running,
    Unknown,
}

pub fn task_state(name: &str) -> TaskState {
    let Some(service) = com() else {
        return TaskState::Unknown;
    };
    let Some(folder) = task_folder(&service) else {
        return TaskState::Unknown;
    };
    unsafe {
        let Ok(task) = folder.GetTask(&windows::core::BSTR::from(name)) else {
            return TaskState::Missing;
        };
        let Ok(enabled) = task.Enabled() else {
            return TaskState::Unknown;
        };
        if !enabled.as_bool() {
            return TaskState::Disabled;
        }
        let Ok(state) = task.State() else {
            return TaskState::Unknown;
        };
        match state {
            windows::Win32::System::TaskScheduler::TASK_STATE_RUNNING => TaskState::Running,
            windows::Win32::System::TaskScheduler::TASK_STATE_READY => TaskState::Ready,
            windows::Win32::System::TaskScheduler::TASK_STATE_DISABLED => TaskState::Disabled,
            _ => TaskState::Unknown,
        }
    }
}

/// 开机自启是否已启用（主任务存在且没被禁用）。
pub fn autostart_enabled() -> bool {
    !matches!(
        task_state(TASK_NAME),
        TaskState::Missing | TaskState::Disabled
    )
}

/// 注册（或注销）主任务和看门狗。
pub fn set_autostart(enabled: bool) -> bool {
    if enabled {
        register_main_task() && register_watchdog_task()
    } else {
        delete_task(TASK_NAME) && delete_task(WATCHDOG_TASK_NAME)
    }
}

fn delete_task(name: &str) -> bool {
    let Some(service) = com() else {
        return false;
    };
    let Some(folder) = task_folder(&service) else {
        return false;
    };
    unsafe {
        folder
            .DeleteTask(&windows::core::BSTR::from(name), 0)
            .is_ok()
    }
}

/// 构造主任务：登录时启动，跑 `lanrepo.exe tray`。
fn register_main_task() -> bool {
    let Some(service) = com() else {
        return false;
    };
    let Some(folder) = task_folder(&service) else {
        return false;
    };

    unsafe {
        let Ok(definition) = service.NewTask(0) else {
            eprintln!("[autostart] NewTask 失败");
            return false;
        };

        // 触发器：登录时。
        let Ok(triggers) = definition.Triggers() else {
            eprintln!("[autostart] 取 Triggers 失败");
            return false;
        };
        let Ok(logon) = triggers.Create(TASK_TRIGGER_TYPE2(TASK_TRIGGER_LOGON.0)) else {
            eprintln!("[autostart] 创建登录触发器失败");
            return false;
        };
        let _ = logon.SetEnabled(VARIANT_TRUE);
        // 登录触发器必须带上「在哪个用户登录时触发」。
        // 少了这一步，Task Scheduler 建不出对应的 ACL，
        // RegisterTaskDefinition 会直接返回 0x80070005（拒绝访问）。
        if let Ok(logon_trigger) =
            logon.cast::<windows::Win32::System::TaskScheduler::ILogonTrigger>()
        {
            if let Some(user) = current_user_name() {
                let _ = logon_trigger.SetUserId(&windows::core::BSTR::from(user));
            }
        }

        // 动作：执行 lanrepo.exe tray。
        let Ok(actions) = definition.Actions() else {
            eprintln!("[autostart] 取 Actions 失败");
            return false;
        };
        let Ok(action) = actions.Create(TASK_ACTION_TYPE(TASK_ACTION_EXEC.0)) else {
            eprintln!("[autostart] 创建 Exec 动作失败");
            return false;
        };
        let Ok(exec) = action.cast::<IExecAction>() else {
            eprintln!("[autostart] 动作 cast 成 IExecAction 失败");
            return false;
        };
        let cmd = autostart_command();
        if let Err(e) = exec.SetPath(&windows::core::BSTR::from(
            cmd.first().map(|s| s.as_str()).unwrap_or(""),
        )) {
            eprintln!("[autostart] SetPath 失败：{e}");
            return false;
        }
        if let Err(e) = exec.SetArguments(&windows::core::BSTR::from(
            cmd.get(1).map(|s| s.as_str()).unwrap_or(""),
        )) {
            eprintln!("[autostart] SetArguments 失败：{e}");
            return false;
        }
        let _ = exec.SetWorkingDirectory(&windows::core::BSTR::from(
            crate::config::config_dir().to_string_lossy().as_ref(),
        ));

        // 主体：以当前用户身份、交互式运行（托盘图标才看得见）。
        let Ok(principal) = definition.Principal() else {
            eprintln!("[autostart] 取 Principal 失败");
            return false;
        };
        let _ = principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN);
        let _ = principal.SetRunLevel(TASK_RUNLEVEL_LUA);
        if let Some(user) = current_user_name() {
            let _ = principal.SetUserId(&windows::core::BSTR::from(user));
        }

        // 设置：不限运行时长，失败就重启。
        let Ok(settings) = definition.Settings() else {
            return false;
        };
        let _ = settings.SetExecutionTimeLimit(&windows::core::BSTR::from("PT0S"));
        let _ = settings.SetRestartCount(999);
        let _ = settings.SetRestartInterval(&windows::core::BSTR::from("PT1M"));
        let _ = settings.SetStartWhenAvailable(VARIANT_TRUE);
        let _ = settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW);

        let Some(folder) = task_folder(&service) else {
            eprintln!("[autostart] 取根文件夹失败");
            return false;
        };
        // logonType = TASK_LOGON_INTERACTIVE_TOKEN 时，userId 变体里必须带上用户名，
        // 否则注册会返回 0x80070005（拒绝访问）。
        let user_variant = VARIANT::from(current_user_name().unwrap_or_default().as_str());
        let registered = folder.RegisterTaskDefinition(
            &windows::core::BSTR::from(TASK_NAME),
            &definition,
            TASK_CREATE_OR_UPDATE.0,
            &user_variant,
            &VARIANT::default(),
            TASK_LOGON_INTERACTIVE_TOKEN,
            &VARIANT::default(),
        );
        match registered {
            Ok(task) => {
                let _ = task.SetEnabled(VARIANT_TRUE);
                true
            }
            Err(e) => {
                eprintln!("[autostart] RegisterTaskDefinition 失败：{e}");
                false
            }
        }
    }
}

/// 构造看门狗：每 5 分钟跑一次 `lanrepo.exe watchdog`。
fn register_watchdog_task() -> bool {
    let Some(service) = com() else {
        return false;
    };
    let Some(folder) = task_folder(&service) else {
        return false;
    };

    unsafe {
        let Ok(definition) = service.NewTask(0) else {
            return false;
        };

        let Ok(triggers) = definition.Triggers() else {
            return false;
        };
        // 「每 N 分钟」在 COM 里是「每天触发 + 重复间隔」。
        let Ok(daily) = triggers.Create(TASK_TRIGGER_TYPE2(TASK_TRIGGER_DAILY.0)) else {
            return false;
        };
        let _ = daily.SetEnabled(VARIANT_TRUE);
        let _ = daily.SetStartBoundary(&windows::core::BSTR::from(next_minute_iso()));
        let Ok(repetition) = daily.Repetition() else {
            return false;
        };
        let _ = repetition.SetInterval(&windows::core::BSTR::from(format!(
            "PT{}M",
            WATCHDOG_INTERVAL_MINUTES
        )));
        let _ = repetition.SetDuration(&windows::core::BSTR::from("P3650D"));
        let _ = repetition.SetStopAtDurationEnd(VARIANT_FALSE);

        let Ok(actions) = definition.Actions() else {
            return false;
        };
        let Ok(action) = actions.Create(TASK_ACTION_TYPE(TASK_ACTION_EXEC.0)) else {
            return false;
        };
        let Ok(exec) = action.cast::<IExecAction>() else {
            return false;
        };
        let cmd = watchdog_command();
        if exec
            .SetPath(&windows::core::BSTR::from(
                cmd.first().map(|s| s.as_str()).unwrap_or(""),
            ))
            .is_err()
        {
            return false;
        }
        if exec
            .SetArguments(&windows::core::BSTR::from(
                cmd.get(1).map(|s| s.as_str()).unwrap_or(""),
            ))
            .is_err()
        {
            return false;
        }
        let _ = exec.SetWorkingDirectory(&windows::core::BSTR::from(
            crate::config::config_dir().to_string_lossy().as_ref(),
        ));

        let Ok(principal) = definition.Principal() else {
            return false;
        };
        let _ = principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN);
        let _ = principal.SetRunLevel(TASK_RUNLEVEL_LUA);
        if let Some(user) = current_user_name() {
            let _ = principal.SetUserId(&windows::core::BSTR::from(user));
        }

        let Ok(settings) = definition.Settings() else {
            return false;
        };
        let _ = settings.SetExecutionTimeLimit(&windows::core::BSTR::from("PT0S"));
        let _ = settings.SetStartWhenAvailable(VARIANT_TRUE);

        let Some(folder) = task_folder(&service) else {
            eprintln!("[autostart] 看门狗：取根文件夹失败");
            return false;
        };
        let user_variant = VARIANT::from(current_user_name().unwrap_or_default().as_str());
        let registered = folder.RegisterTaskDefinition(
            &windows::core::BSTR::from(WATCHDOG_TASK_NAME),
            &definition,
            TASK_CREATE_OR_UPDATE.0,
            &user_variant,
            &VARIANT::default(),
            TASK_LOGON_INTERACTIVE_TOKEN,
            &VARIANT::default(),
        );
        match registered {
            Ok(task) => {
                let _ = task.SetEnabled(VARIANT_TRUE);
                true
            }
            Err(e) => {
                eprintln!("[autostart] 看门狗注册失败：{e}");
                false
            }
        }
    }
}

fn next_minute_iso() -> String {
    let now = chrono::Local::now();
    let next = now + chrono::Duration::minutes(1);
    next.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// 当前用户名（`DOMAIN\user` 或 `user`）。
fn current_user_name() -> Option<String> {
    use windows::Win32::System::WindowsProgramming::GetUserNameW;
    unsafe {
        let mut size: u32 = 0;
        // 第一次只为拿长度。
        let _ = GetUserNameW(None, &mut size);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u16; size as usize];
        GetUserNameW(Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut size).ok()?;
        let text = String::from_utf16_lossy(&buf[..size.saturating_sub(1) as usize]);
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }
}

/// 立即启动托盘（走计划任务，这样不受调用方进程树影响）。
pub fn start_now() -> bool {
    let Some(service) = com() else {
        return false;
    };
    let Some(folder) = task_folder(&service) else {
        return false;
    };
    unsafe {
        let Ok(task) = folder.GetTask(&windows::core::BSTR::from(TASK_NAME)) else {
            return false;
        };
        let _ = task.Run(&VARIANT::default());
        true
    }
}

/// 看门狗用的探测：主任务在跑吗？
pub fn main_task_running() -> bool {
    task_state(TASK_NAME) == TaskState::Running
}
