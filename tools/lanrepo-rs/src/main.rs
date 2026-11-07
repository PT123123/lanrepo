//! lanrepo —— 局域网 F-Droid 仓库的服务端 + Windows 托盘图标。
//!
//! 单进程、单二进制：不依赖 Python 运行时，也不拉任何常驻子进程。
//!
//! 编译成 GUI 子系统（`windows_subsystem = "windows"`）：计划任务登录拉起、
//! 看门狗每 5 分钟跑一次，都不许弹控制台黑框。代价是进程默认没有 std 句柄，
//! 所以 `main()` 第一步做 `ensure_stdio()`：
//!
//! - 从终端启动 → 接到父进程控制台，`lanrepo status` 照常能看输出；
//! - 从计划任务 / 双击启动 → std 指到 NUL，`println!` 静默丢弃（也不 panic）；
//! - 已经带句柄（管道 / 重定向）→ 原样保留，`lanrepo status > x.json` 照常工作。
//!
//! 子命令：
//!
//! ```text
//! lanrepo tray              起托盘图标 + HTTP 服务（常驻）
//! lanrepo serve             只起 HTTP 服务（前台）
//! lanrepo status            打印状态 JSON
//! lanrepo open              用默认浏览器打开管理界面
//! lanrepo autostart status  看开机自启状态
//! lanrepo autostart enable  打开开机自启
//! lanrepo autostart disable 关掉开机自启
//! lanrepo autostart start   立刻拉起托盘
//! lanrepo watchdog          看门狗：托盘不在就拉回来
//! ```

#![windows_subsystem = "windows"]

mod apkicon;
mod autostart;
mod config;
mod firewall;
mod icon;
mod instance;
mod mdns;
mod netinfo;
mod publish;
mod repo;
mod server;
mod tray;
mod web;

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::server::RepoService;
use crate::tray::{TrayAction, TrayApp};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    ensure_stdio();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

/// GUI 子系统进程默认没有 std 句柄，`println!` 一写就 panic。
/// 这里按需把句柄补上，规则见模块头注释。
fn ensure_stdio() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    unsafe {
        // 父进程有控制台（从终端启动）就接上去；没有（计划任务/双击）就落空。
        let attached = AttachConsole(ATTACH_PARENT_PROCESS).is_ok();

        for (id, console_name) in [
            (STD_INPUT_HANDLE, "CONIN$"),
            (STD_OUTPUT_HANDLE, "CONOUT$"),
            (STD_ERROR_HANDLE, "CONOUT$"),
        ] {
            // 已经有句柄的（管道 / 重定向）不动，保住 `> x.json` 和被调用方捕获输出的能力。
            let has_handle = match GetStdHandle(id) {
                Ok(h) => !h.is_invalid() && !h.0.is_null(),
                Err(_) => false,
            };
            if has_handle {
                continue;
            }
            let path = if attached { console_name } else { "NUL" };
            let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
            else {
                continue;
            };
            let handle = HANDLE(file.as_raw_handle());
            let _ = SetStdHandle(id, handle);
            // 句柄交给进程级 std 表，File 本身故意泄漏，保证句柄一直有效。
            std::mem::forget(file);
        }
    }
}

fn run(args: &[String]) -> i32 {
    let command = args.first().map(|s| s.as_str()).unwrap_or("tray");
    let repo = parse_repo(args);

    match command {
        "tray" => cmd_tray(repo.as_deref()),
        "serve" | "ui" => cmd_serve(repo.as_deref()),
        "status" | "json" => cmd_status(repo.as_deref()),
        "open" => cmd_open(),
        "autostart" => {
            let sub = args.get(1).map(|s| s.as_str()).unwrap_or("status");
            cmd_autostart(sub)
        }
        "watchdog" => cmd_watchdog(),
        "icontest" => {
            // 调试用：lanrepo icontest <apk 路径>，打印图标提取结果
            let Some(apk) = args.get(1) else {
                eprintln!("用法：lanrepo icontest <apk>");
                return 2;
            };
            match crate::apkicon::extract_from_apk(std::path::Path::new(apk)) {
                Some(a) => {
                    println!("OK ext={} bytes={}", a.ext, a.data.len());
                    0
                }
                None => {
                    println!("FAIL 提取不出图标");
                    1
                }
            }
        }
        "--version" | "-V" | "version" => {
            println!("lanrepo {VERSION}");
            0
        }
        "--help" | "-h" | "help" => {
            print_help();
            0
        }
        other => {
            eprintln!("未知子命令：{other}");
            print_help();
            2
        }
    }
}

fn parse_repo(args: &[String]) -> Option<std::path::PathBuf> {
    let idx = args.iter().position(|a| a == "--repo")?;
    args.get(idx + 1).map(std::path::PathBuf::from)
}

fn print_help() {
    println!(
        "lanrepo {VERSION}
局域网 F-Droid 仓库的服务端 + Windows 托盘图标

用法：
  lanrepo tray [--repo <路径>]        起托盘图标 + HTTP 服务（常驻）
  lanrepo serve [--repo <路径>]       只起 HTTP 服务（前台）
  lanrepo status [--repo <路径>]      打印状态 JSON
  lanrepo open                       用默认浏览器打开管理界面
  lanrepo autostart status|enable|disable|start
  lanrepo watchdog                    看门狗：托盘不在就拉回来

默认端口 8080，可用 --port <端口> 指定。"
    );
}

// ---------------------------------------------------------------------------
// 子命令
// ---------------------------------------------------------------------------

fn cmd_tray(repo: Option<&std::path::Path>) -> i32 {
    if !instance::acquire_single_instance() {
        println!("托盘图标已经在运行了（双击了两次？），这次就不重复开。");
        return 0;
    }

    let root = config::resolve_repo_root(repo);
    config::write_repo_root(&root);
    let port = port_from_args();

    // 绑定端口前先把防火墙规则补齐（缺了才提权一次），
    // 这样服务一监听系统就有规则可查，不会弹「允许访问」。
    firewall::ensure_rules(port);

    let service = Arc::new(RepoService::new(root.clone(), port, "0.0.0.0"));

    // 开机自启默认开着：跟设置里的默认值对齐。
    sync_autostart(&service);

    if let Err(e) = server::serve(Arc::clone(&service)) {
        eprintln!("服务起不来：{e}");
        eprintln!("仍然会开托盘图标，可以从菜单里重试。");
    }

    let app = Arc::new(TrayApp::new(Arc::clone(&service)));
    if let Err(e) = app.install() {
        eprintln!("{e}");
        return 1;
    }

    run_message_loop(app)
}

fn cmd_serve(repo: Option<&std::path::Path>) -> i32 {
    let root = config::resolve_repo_root(repo);
    config::write_repo_root(&root);
    let port = port_from_args();
    firewall::ensure_rules(port);
    let service = Arc::new(RepoService::new(root, port, "0.0.0.0"));
    if let Err(e) = server::serve(service) {
        eprintln!("服务起不来：{e}");
        return 1;
    }
    println!("服务已启动：http://127.0.0.1:{port}/");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

fn cmd_status(repo: Option<&std::path::Path>) -> i32 {
    let root = config::resolve_repo_root(repo);
    let service = RepoService::new(root, port_from_args(), "0.0.0.0");
    let status = service.status();
    println!(
        "{}",
        serde_json::to_string_pretty(&status).unwrap_or_default()
    );
    0
}

/// 用默认浏览器打开管理界面。
fn cmd_open() -> i32 {
    let url = format!("http://127.0.0.1:{}/", port_from_args());
    let ok = std::process::Command::new("cmd")
        .args(["/C", "start", "", &url])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .is_ok();
    if ok {
        println!("已在浏览器打开 {url}");
        0
    } else {
        eprintln!("打不开浏览器，手动访问 {url}");
        1
    }
}

fn cmd_autostart(sub: &str) -> i32 {
    match sub {
        "enable" => {
            let ok = autostart::set_autostart(true);
            let _ = config::write_settings(&config::Settings { autostart: true });
            println!("{}", if ok { "开机自启已打开" } else { "开机自启打开失败" });
            if ok {
                0
            } else {
                1
            }
        }
        "disable" => {
            let ok = autostart::set_autostart(false);
            let _ = config::write_settings(&config::Settings { autostart: false });
            println!(
                "{}",
                if ok { "开机自启已关闭" } else { "开机自启关闭失败" }
            );
            if ok {
                0
            } else {
                1
            }
        }
        "start" => {
            if autostart::start_now() {
                println!("托盘图标已通过计划任务启动（开机自启托管，常驻）。");
                0
            } else {
                eprintln!("计划任务启动失败。");
                1
            }
        }
        "status" | _ => {
            let state = autostart::task_state(config::TASK_NAME);
            let watchdog = autostart::task_state(config::WATCHDOG_TASK_NAME);
            println!("开机自启：{}", if autostart::autostart_enabled() { "已开启" } else { "已关闭" });
            println!("主任务 {}：{:?}", config::TASK_NAME, state);
            println!("看门狗 {}：{:?}", config::WATCHDOG_TASK_NAME, watchdog);
            0
        }
    }
}

/// 看门狗：托盘不在就把它拉回来。
///
/// 计划任务自身的「失败后重启」只对任务**自己失败**（返回非零）生效；
/// 被强杀属于「被终止」，不触发重启。看门狗补的就是这个洞。
fn cmd_watchdog() -> i32 {
    if instance::tray_running() {
        return 0;
    }
    // 托盘不在 —— 看主任务是不是被判死。
    match autostart::task_state(config::TASK_NAME) {
        autostart::TaskState::Missing | autostart::TaskState::Disabled => {
            // 没开自启就别擅自拉起。
            return 0;
        }
        _ => {}
    }
    if autostart::start_now() {
        0
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// 托盘消息循环
// ---------------------------------------------------------------------------

fn run_message_loop(app: Arc<TrayApp>) -> i32 {
    use windows::Win32::UI::WindowsAndMessaging::*;

    let quit = Arc::new(AtomicBool::new(false));
    app.quit.store(false, Ordering::SeqCst);

    let mut msg = MSG::default();
    unsafe {
        loop {
            // 用 PeekMessage 而不是 GetMessage，这样菜单事件（muda 的接收器）
            // 和定时器都能被处理，同时不阻塞在消息队列上。
            let result = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE);
            if result.as_bool() {
                if msg.message == WM_QUIT {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // 处理托盘菜单/点击事件。
            while let Ok(event) = muda::MenuEvent::receiver().try_recv() {
                if app.handle_menu_event(&event) {
                    quit.store(true, Ordering::SeqCst);
                }
            }
            while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
                app.handle_tray_event(&event);
            }

            // 处理托盘动作。
            for action in app.take_actions() {
                match action {
                    TrayAction::Open => open_ui(&app.service),
                    TrayAction::CopyUrl => copy_lan_url(&app.service),
                    TrayAction::ToggleService => toggle_service(&app),
                    TrayAction::ToggleAutostart => toggle_autostart(&app),
                    TrayAction::Quit => quit.store(true, Ordering::SeqCst),
                }
            }

            if quit.load(Ordering::SeqCst) {
                break;
            }

            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    0
}

fn open_ui(service: &Arc<RepoService>) {
    let url = format!("http://127.0.0.1:{}/", service.port);
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", &url])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
}

fn copy_lan_url(service: &Arc<RepoService>) {
    let urls = service.urls();
    let text = urls["lan"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", service.port));
    copy_to_clipboard(&text);
}

/// Windows 上最省事、最不挑终端的做法：喂给 clip.exe。
///
/// 本进程是 GUI 子系统，控制台子进程不再有现成控制台可继承，
/// 不加 CREATE_NO_WINDOW 的话每次复制都会闪一个黑框。
fn copy_to_clipboard(text: &str) -> bool {
    use std::io::Write;
    let mut child = match std::process::Command::new("clip")
        .stdin(std::process::Stdio::piped())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let mut utf16: Vec<u8> = text
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        utf16.extend_from_slice(&[0, 0]);
        let _ = stdin.write_all(&utf16);
    }
    let _ = child.wait();
    true
}

/// 服务启停是「真」的：服务跑在本进程的一个线程里，停了端口就释放。
///
/// 停止靠 `stop_flag`：HTTP 线程看到标志就退出循环、drop 掉 listener，端口随之释放。
/// 启动时先把标志清掉，再起一个新线程。
fn toggle_service(app: &Arc<TrayApp>) {
    let service = &app.service;
    if service.running() {
        service.stop();
        eprintln!("服务已停止");
    } else if let Err(e) = service.restart() {
        eprintln!("服务起不来：{e}");
    }
    app.refresh();
}

fn toggle_autostart(app: &Arc<TrayApp>) {
    let enable = !autostart::autostart_enabled();
    let ok = autostart::set_autostart(enable);
    let _ = config::write_settings(&config::Settings { autostart: enable });
    if !ok {
        eprintln!("改不了开机自启设置");
    }
    app.refresh();
}

/// 让计划任务和设置里的默认值一致。
fn sync_autostart(service: &Arc<RepoService>) {
    let want = config::read_settings().autostart;
    if want && !autostart::autostart_enabled() {
        let _ = autostart::set_autostart(true);
    } else if !want && autostart::autostart_enabled() {
        let _ = autostart::set_autostart(false);
    }
    let _ = service;
}

fn port_from_args() -> u16 {
    let args: Vec<String> = std::env::args().collect();
    if let Some(idx) = args.iter().position(|a| a == "--port") {
        if let Some(value) = args.get(idx + 1) {
            if let Ok(port) = value.parse::<u16>() {
                return port;
            }
        }
    }
    8080
}

/// 抑制未使用告警（Mutex 导入留着方便后续加日志）。
#[allow(dead_code)]
fn _unused(_: &Mutex<u8>) {}
