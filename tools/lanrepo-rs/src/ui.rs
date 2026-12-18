//! 原生管理界面（Slint + 软件渲染，没有 webview）。
//!
//! 生命周期刻意做成「用完即走」：托盘里点「打开管理界面」时由 `lanrepo win`
//! 起一个独立进程，窗口关掉进程就退，内存全还给系统。常驻的只有托盘那一个进程。
//!
//! 线程分工：
//! - 主线程：Slint 事件循环，只画界面；
//! - `lanrepo-ui-data` 线程：读索引 / 扫进程 / 跑动作（复制、启动、改开机自启），
//!   再把结果推回事件循环。界面线程里没有任何磁盘或子进程调用，不会卡帧。

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, SystemTime};

use slint::{Color, ModelRc, VecModel};

slint::include_modules!();

/// 后台线程的轮询间隔：界面开着的时候每 10 秒把状态、进程、索引重读一遍。
const TICK: Duration = Duration::from_secs(10);

/// 界面 → 后台线程的动作。
enum Cmd {
    Refresh,
    Search { tab: i32, query: String },
    SelectTab,
    Copy(String),
    Open(String),
    Start(String),
    Autostart(bool),
}

/// 启动窗口。返回进程退出码。
pub fn run(root: PathBuf, port: u16) -> i32 {
    // 同一个人只开一个窗口：再点托盘就把这次的进程直接退掉，别叠一堆窗口。
    if !crate::instance::acquire_window_instance() {
        return 0;
    }

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(error) => {
            eprintln!("建窗口失败：{error}");
            return 1;
        }
    };

    let (tx, rx) = channel::<Cmd>();
    {
        let tx = tx.clone();
        ui.on_refresh(move || {
            let _ = tx.send(Cmd::Refresh);
        });
    }
    {
        let tx = tx.clone();
        ui.on_copy(move |text| {
            let _ = tx.send(Cmd::Copy(text.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_open_path(move |path| {
            let _ = tx.send(Cmd::Open(path.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_start_app(move |path| {
            let _ = tx.send(Cmd::Start(path.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_set_autostart(move |on| {
            let _ = tx.send(Cmd::Autostart(on));
        });
    }
    {
        // 切标签页时顺便现扫一次，别拿几分钟前的运行状态糊弄人。
        let tx = tx.clone();
        ui.on_select_tab(move |_tab| {
            let _ = tx.send(Cmd::SelectTab);
        });
    }
    {
        let tx = tx.clone();
        ui.on_search_changed(move |query, tab| {
            let _ = tx.send(Cmd::Search {
                tab,
                query: query.to_string(),
            });
        });
    }
    ui.set_version(crate::VERSION.into());

    let weak = ui.as_weak();
    if let Err(error) = std::thread::Builder::new()
        .name("lanrepo-ui-data".into())
        .spawn(move || worker(weak, root, port, rx))
    {
        eprintln!("起不了数据线程：{error}");
        return 1;
    }

    match ui.run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("界面异常退出：{error}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// 后台线程：读数据 + 执行动作
// ---------------------------------------------------------------------------

struct PkgRow {
    name: String,
    id: String,
    version: String,
    size: String,
    arch: String,
    versions: i32,
    versions_label: String,
    initial: String,
    hue_a: Color,
    hue_b: Color,
    apk_path: String,
}

struct AppRow {
    name: String,
    id: String,
    version: String,
    status: String,
    kind: i32,
    description: String,
    running: bool,
    pid: String,
    autostart: String,
    install_dir: String,
    main_exe: String,
    can_start: bool,
}

/// 一次完整的界面数据。
struct Snapshot {
    service_running: bool,
    repo_root: String,
    lan_url: String,
    lan_hint: String,
    local_url: String,
    mdns_hint: String,
    pkg_count: String,
    desk_count: String,
    stat_packages: String,
    stat_builds: String,
    stat_size: String,
    stat_updated: String,
    autostart_on: bool,
    autostart_hint: String,
    autostart_command: String,
    running_count: i32,
    running_badge: String,
    notice: String,
    packages: Vec<PkgRow>,
    apps: Vec<AppRow>,
}

/// 索引解析缓存：文件（mtime + 大小）没变就不重读 index-v2.json。
struct IndexCache {
    stamp: Option<(SystemTime, u64)>,
    packages: Vec<crate::repo::Package>,
}

fn worker(ui: slint::Weak<AppWindow>, root: PathBuf, port: u16, rx: Receiver<Cmd>) {
    let mut index = IndexCache {
        stamp: None,
        packages: Vec::new(),
    };
    let mut pkg_query = String::new();
    let mut desk_query = String::new();
    let mut notice = String::new();
    // 开机自启状态要跑 schtasks，不能每轮都问，只在启动和切换后更新。
    let mut autostart_on = crate::autostart::autostart_enabled();

    let mut first = true;
    loop {
        let mut cmds = Vec::new();
        if !first {
            match rx.recv_timeout(TICK) {
                Ok(cmd) => cmds.push(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        first = false;

        let mut wanted = cmds.is_empty();
        for cmd in cmds {
            match cmd {
                Cmd::Refresh | Cmd::SelectTab => wanted = true,
                Cmd::Search { tab, query } => {
                    if tab == 2 {
                        desk_query = query;
                    } else {
                        pkg_query = query;
                    }
                    wanted = true;
                }
                Cmd::Copy(text) => {
                    crate::copy_to_clipboard(&text);
                    notice = format!("已复制 {text}");
                    wanted = true;
                }
                Cmd::Open(path) => {
                    if !path.is_empty() {
                        crate::server::reveal_path(Path::new(&path));
                        notice = format!("已在资源管理器里定位 {path}");
                    }
                    wanted = true;
                }
                Cmd::Start(path) => {
                    if path.is_empty() {
                        continue;
                    }
                    match start_exe(Path::new(&path)) {
                        Ok(()) => notice = format!("已启动 {path}"),
                        Err(error) => notice = format!("启动失败：{error}"),
                    }
                    wanted = true;
                }
                Cmd::Autostart(on) => {
                    let ok = crate::autostart::set_autostart(on);
                    let _ =
                        crate::config::write_settings(&crate::config::Settings { autostart: on });
                    autostart_on = ok && on;
                    notice = if ok {
                        format!("开机自启已{}", if on { "打开" } else { "关闭" })
                    } else {
                        "改不动开机自启（计划任务受系统保护）".to_string()
                    };
                    wanted = true;
                }
            }
        }
        if !wanted {
            continue;
        }

        let snapshot = collect(
            &root,
            port,
            &mut index,
            autostart_on,
            &pkg_query,
            &desk_query,
            notice.clone(),
        );
        let alive = ui.upgrade_in_event_loop(move |ui| apply(&ui, snapshot));
        if alive.is_err() {
            // 窗口已经关了，后台线程也没必要活着。
            break;
        }
    }
}

fn apply(ui: &AppWindow, snap: Snapshot) {
    ui.set_service_running(snap.service_running);
    ui.set_repo_root(snap.repo_root.into());
    ui.set_lan_url(snap.lan_url.into());
    ui.set_lan_hint(snap.lan_hint.into());
    ui.set_local_url(snap.local_url.into());
    ui.set_mdns_hint(snap.mdns_hint.into());
    ui.set_pkg_count(snap.pkg_count.into());
    ui.set_desk_count(snap.desk_count.into());
    ui.set_stat_packages(snap.stat_packages.into());
    ui.set_stat_builds(snap.stat_builds.into());
    ui.set_stat_size(snap.stat_size.into());
    ui.set_stat_updated(snap.stat_updated.into());
    ui.set_autostart_on(snap.autostart_on);
    ui.set_autostart_hint(snap.autostart_hint.into());
    ui.set_autostart_command(snap.autostart_command.into());
    ui.set_running_count(snap.running_count);
    ui.set_running_badge(snap.running_badge.into());
    ui.set_notice(snap.notice.into());

    let packages: Vec<PkgData> = snap
        .packages
        .into_iter()
        .map(|p| PkgData {
            name: p.name.into(),
            id: p.id.into(),
            version: p.version.into(),
            size: p.size.into(),
            arch: p.arch.into(),
            versions: p.versions,
            versions_label: p.versions_label.into(),
            initial: p.initial.into(),
            hue_a: p.hue_a,
            hue_b: p.hue_b,
            apk_path: p.apk_path.into(),
        })
        .collect();
    ui.set_packages(ModelRc::new(VecModel::from(packages)));

    let apps: Vec<DeskData> = snap
        .apps
        .into_iter()
        .map(|a| DeskData {
            name: a.name.into(),
            id: a.id.into(),
            version: a.version.into(),
            status: a.status.into(),
            kind: a.kind,
            description: a.description.into(),
            running: a.running,
            pid: a.pid.into(),
            autostart: a.autostart.into(),
            install_dir: a.install_dir.into(),
            main_exe: a.main_exe.into(),
            can_start: a.can_start,
        })
        .collect();
    ui.set_apps(ModelRc::new(VecModel::from(apps)));
}

// ---------------------------------------------------------------------------
// 数据采集
// ---------------------------------------------------------------------------

fn collect(
    root: &Path,
    port: u16,
    index: &mut IndexCache,
    autostart_on: bool,
    pkg_query: &str,
    desk_query: &str,
    notice: String,
) -> Snapshot {
    let packages = load_index(root, index);
    let stats = crate::repo::repo_stats(root);
    let build_count: usize = packages.iter().map(|p| p.versions.len()).sum();

    let pkg_filter = pkg_query.trim().to_lowercase();
    let mut rows: Vec<PkgRow> = packages
        .iter()
        .filter(|p| {
            pkg_filter.is_empty()
                || p.name.to_lowercase().contains(&pkg_filter)
                || p.id.to_lowercase().contains(&pkg_filter)
        })
        .map(|p| pkg_row(root, p))
        .collect();
    if !pkg_filter.is_empty() {
        rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }

    let desk = crate::desktop::catalog_json(root);
    let desk_filter = desk_query.trim().to_lowercase();
    let (mut apps, desk_error, running_count, desk_total) = desk_rows(&desk);
    if !desk_filter.is_empty() {
        apps.retain(|a| {
            a.name.to_lowercase().contains(&desk_filter)
                || a.id.to_lowercase().contains(&desk_filter)
                || a.description.to_lowercase().contains(&desk_filter)
        });
    }

    let running = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(150),
    )
    .is_ok();

    let ips = crate::netinfo::probe();
    let lan_url = ips
        .first()
        .map(|ip| format!("http://{ip}:{port}"))
        .unwrap_or_else(|| "没有检测到局域网地址".to_string());
    let lan_hint = if ips.len() > 1 {
        format!("本机还有 {} 个可用地址，切网卡后自动更新", ips.len() - 1)
    } else if ips.is_empty() {
        "连的是 192.168 / 10 / 172 网段才会显示；检查一下网络连接".to_string()
    } else {
        "切网卡或重连 Wi-Fi 后会自动更新".to_string()
    };
    let mdns_hint = format!(
        "自动发现 {} · {}",
        "_obtainapk._tcp.local",
        if running {
            "已广播"
        } else {
            "服务停了就没广播"
        }
    );

    let desk_count = match desk_error {
        Some(error) => format!("软件目录读不出来：{error}"),
        None if !desk_filter.is_empty() => format!("{} / {} 个", apps.len(), desk_total),
        None => format!(
            "{} 个 · {} 个已部署 · {} 个运行中",
            desk_total,
            apps.iter().filter(|a| a.kind == 0).count(),
            running_count
        ),
    };

    Snapshot {
        service_running: running,
        repo_root: root.to_string_lossy().to_string(),
        lan_url,
        lan_hint,
        local_url: format!("http://127.0.0.1:{port}"),
        mdns_hint,
        pkg_count: if pkg_filter.is_empty() {
            format!("{} 个应用", packages.len())
        } else {
            format!("{} / {} 个", rows.len(), packages.len())
        },
        desk_count,
        stat_packages: packages.len().to_string(),
        stat_builds: build_count.to_string(),
        stat_size: fmt_bytes(stats.total_bytes),
        stat_updated: fmt_time(stats.index_updated.as_deref()),
        autostart_on,
        autostart_hint: if autostart_on {
            "已开启：登录 Windows 后自动拉起托盘和仓库服务".to_string()
        } else {
            "已关闭：下次登录不会自动启动".to_string()
        },
        autostart_command: crate::autostart::autostart_commandline(),
        running_count,
        running_badge: if running_count > 0 {
            format!("{running_count} 在跑")
        } else {
            String::new()
        },
        notice,
        packages: rows,
        apps,
    }
}

/// 读 index-v2.json（按 mtime + 大小缓存）。
fn load_index(root: &Path, index: &mut IndexCache) -> Vec<crate::repo::Package> {
    let file = root.join("repo").join("index-v2.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())));
    if let (Some(cached), Some(now)) = (index.stamp, stamp) {
        if cached == now {
            return index.packages.clone();
        }
    }
    let packages = crate::repo::load_packages(root);
    index.stamp = stamp;
    index.packages = packages.clone();
    packages
}

fn pkg_row(root: &Path, pkg: &crate::repo::Package) -> PkgRow {
    let latest = pkg.latest();
    let hash = hue_of(&pkg.id);
    let label = if pkg.name.trim().is_empty() {
        pkg.id.clone()
    } else {
        pkg.name.clone()
    };
    PkgRow {
        name: label.clone(),
        id: pkg.id.clone(),
        version: latest
            .map(|v| v.version_name.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "—".to_string()),
        size: fmt_bytes(latest.map(|v| v.size).unwrap_or(0)),
        arch: latest.map(|v| v.nativecode.join(" · ")).unwrap_or_default(),
        versions: pkg.versions.len() as i32,
        versions_label: format!("{} 个版本", pkg.versions.len()),
        initial: label
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string(),
        hue_a: hsl(hash as f32, 0.58, 0.46),
        hue_b: hsl(((hash + 38) % 360) as f32, 0.58, 0.34),
        apk_path: latest
            .map(|v| {
                root.join("repo")
                    .join(v.file.trim_start_matches('/'))
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_default(),
    }
}

fn desk_rows(catalog: &serde_json::Value) -> (Vec<AppRow>, Option<String>, i32, usize) {
    #[derive(serde::Deserialize)]
    struct Auto {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        enabled: bool,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct App {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        status: String,
        #[serde(default)]
        version: String,
        #[serde(default)]
        install_dir: Option<String>,
        #[serde(default)]
        running: bool,
        #[serde(default)]
        pid: Vec<u32>,
        #[serde(default)]
        autostart: Vec<Auto>,
        #[serde(default)]
        main_exe_path: String,
    }
    #[derive(serde::Deserialize)]
    struct Catalog {
        #[serde(default)]
        apps: Vec<App>,
        #[serde(default)]
        error: Option<String>,
    }

    let Ok(catalog) = serde_json::from_value::<Catalog>(catalog.clone()) else {
        return (Vec::new(), Some("目录 JSON 解析失败".to_string()), 0, 0);
    };
    let total = catalog.apps.len();
    let mut running_count = 0;
    let apps = catalog
        .apps
        .iter()
        .map(|app| {
            if app.running {
                running_count += 1;
            }
            let status = match app.status.as_str() {
                "installed" => "已部署",
                "source" => "仅源码",
                _ => "未找到",
            };
            let kind = match app.status.as_str() {
                "installed" => 0,
                "source" => 1,
                _ => 2,
            };
            let auto = if app.autostart.is_empty() {
                String::new()
            } else {
                app.autostart
                    .iter()
                    .map(|a| {
                        let kind_label = match a.kind.as_str() {
                            "scheduled-task" => "计划任务",
                            "run-key" => "注册表 Run",
                            "startup-folder" => "启动文件夹",
                            other => other,
                        };
                        format!(
                            "{kind_label} · {}（{}）",
                            a.name,
                            if a.enabled { "启用" } else { "已禁用" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("  ")
            };
            let main_exe = app.main_exe_path.clone();
            AppRow {
                name: if app.name.is_empty() {
                    app.id.clone()
                } else {
                    app.name.clone()
                },
                id: app.id.clone(),
                version: app.version.clone(),
                status: status.to_string(),
                kind,
                description: app.description.clone(),
                running: app.running,
                pid: app
                    .pid
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                autostart: auto,
                install_dir: app.install_dir.clone().unwrap_or_default(),
                can_start: kind == 0 && !main_exe.is_empty(),
                main_exe,
            }
        })
        .collect();
    (apps, catalog.error, running_count, total)
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn start_exe(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(path)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| e.to_string())?;
    // 进程表刚变过，丢掉 5 秒进程快照缓存，界面下一轮就能看到「运行中」。
    crate::workshop::invalidate();
    Ok(())
}

fn hue_of(id: &str) -> u32 {
    id.bytes().fold(0u32, |acc, b| (acc * 31 + b as u32) % 360)
}

/// HSL → Color（首字母色块用，和原来网页的 hsl() 观感一致）。
fn hsl(h: f32, s: f32, l: f32) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color::from_rgb_f32(r + m, g + m, b + m)
}

fn fmt_bytes(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut i = 0;
    while value >= 1024.0 && i < units.len() - 1 {
        value /= 1024.0;
        i += 1;
    }
    let text = if i == 0 {
        format!("{value:.0}")
    } else if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    format!("{text} {}", units[i])
}

fn fmt_time(iso: Option<&str>) -> String {
    let Some(iso) = iso else {
        return "—".to_string();
    };
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        Err(_) => iso.to_string(),
    }
}
