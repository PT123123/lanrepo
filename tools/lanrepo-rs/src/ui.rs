//! 原生管理界面（Slint + 软件渲染，没有 webview）。
//!
//! 生命周期刻意做成「用完即走」：托盘里点「打开管理界面」时由 `lanrepo win`
//! 起一个独立进程，窗口关掉进程就退，内存全还给系统。常驻的只有托盘那一个进程。
//!
//! 线程分工：
//! - 主线程：Slint 事件循环，只画界面；
//! - `lanrepo-ui-data` 线程：读索引 / 扫进程 / 抠图标 / 跑动作（复制、启动、改开机自启），
//!   再把结果推回事件循环。界面线程里没有任何磁盘或子进程调用，不会卡帧。

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use slint::{Color, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

slint::include_modules!();

/// 后台线程的轮询间隔：界面开着的时候每 10 秒把状态、进程、索引重读一遍。
const TICK: Duration = Duration::from_secs(10);

/// 界面 → 后台线程的动作。
enum Cmd {
    Refresh,
    Search { tab: i32, query: String },
    SelectTab(i32),
    Copy(String),
    Open(String),
    Start(String),
    Autostart(bool),
    OpenDeskDetail(String),
    OpenPkgDetail(String),
    OpenSettings,
    OpenSort,
    OpenVariants(String),
    CloseDetail,
    SetSortMode(String),
    SetHideUninstalled(bool),
    MoveDesk(String, i32),
    ResetDeskOrder,
}

/// 电脑端列表排序方式。
#[derive(Clone, Copy, PartialEq)]
enum DeskSort {
    Custom,
    Name,
    Recent,
}

impl DeskSort {
    fn as_str(self) -> &'static str {
        match self {
            DeskSort::Custom => "custom",
            DeskSort::Name => "name",
            DeskSort::Recent => "recent",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "name" => DeskSort::Name,
            "recent" => DeskSort::Recent,
            _ => DeskSort::Custom,
        }
    }
}

/// 电脑端列表的显示偏好（排序方式 / 隐藏未安装 / 自定义顺序）。
#[derive(Clone)]
struct Prefs {
    sort: DeskSort,
    hide_uninstalled: bool,
    order: Vec<String>,
}

impl Prefs {
    fn from_settings(settings: &crate::config::Settings) -> Self {
        Self {
            sort: DeskSort::parse(&settings.desk_sort),
            hide_uninstalled: settings.hide_uninstalled,
            order: settings.desk_order.clone(),
        }
    }
}

fn save_prefs(prefs: &Prefs) {
    let mut settings = crate::config::read_settings();
    settings.desk_sort = prefs.sort.as_str().to_string();
    settings.hide_uninstalled = prefs.hide_uninstalled;
    settings.desk_order = prefs.order.clone();
    let _ = crate::config::write_settings(&settings);
}

// ---------------------------------------------------------------------------
// 列表文字缓存（%LOCALAPPDATA%\lanrepo\ui-cache.json）
//
// 列表里的名称、版本、包名这些文字很小，托盘在后台持续维护一份；
// 界面打开时先同步读它把列表秒画出来，图标和实时运行状态再由后台线程慢慢补。
// ---------------------------------------------------------------------------

const CACHE_SCHEMA: u32 = 2;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CachePkg {
    name: String,
    id: String,
    version: String,
    size: String,
    arch: String,
    versions: i32,
    versions_label: String,
    initial: String,
    apk_path: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CacheApp {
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
    #[serde(default)]
    family: String,
    #[serde(default)]
    updated: i64,
    #[serde(default)]
    updated_label: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct UiCache {
    schema: u32,
    root: String,
    autostart_on: bool,
    packages: Vec<CachePkg>,
    apps: Vec<CacheApp>,
}

impl CachePkg {
    fn from_item(p: &PkgItem) -> Self {
        Self {
            name: p.name.clone(),
            id: p.id.clone(),
            version: p.version.clone(),
            size: p.size.clone(),
            arch: p.arch.clone(),
            versions: p.versions,
            versions_label: p.versions_label.clone(),
            initial: p.initial.clone(),
            apk_path: p.apk_path.clone(),
        }
    }

    fn to_item(&self, icons: &HashMap<String, Option<IconEntry>>) -> PkgItem {
        let hash = hue_of(&self.id);
        let icon = icons.get(&self.apk_path).and_then(|o| o.clone());
        PkgItem {
            name: self.name.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            size: self.size.clone(),
            arch: self.arch.clone(),
            versions: self.versions,
            versions_label: self.versions_label.clone(),
            initial: self.initial.clone(),
            hue_a: hsl(hash as f32, 0.58, 0.46),
            hue_b: hsl(((hash + 38) % 360) as f32, 0.58, 0.34),
            icon_path: self.apk_path.clone(),
            apk_path: self.apk_path.clone(),
            icon,
        }
    }
}

impl CacheApp {
    fn from_item(a: &DeskItem) -> Self {
        Self {
            name: a.name.clone(),
            id: a.id.clone(),
            version: a.version.clone(),
            status: a.status.clone(),
            kind: a.kind,
            description: a.description.clone(),
            running: a.running,
            pid: a.pid.clone(),
            autostart: a.autostart.clone(),
            install_dir: a.install_dir.clone(),
            main_exe: a.main_exe.clone(),
            can_start: a.can_start,
            family: a.family.clone(),
            updated: a.updated,
            updated_label: a.updated_label.clone(),
        }
    }

    fn to_item(&self, icons: &HashMap<String, Option<IconEntry>>) -> DeskItem {
        let icon = icons.get(&self.main_exe).and_then(|o| o.clone());
        DeskItem {
            name: self.name.clone(),
            id: self.id.clone(),
            version: self.version.clone(),
            status: self.status.clone(),
            kind: self.kind,
            description: self.description.clone(),
            running: self.running,
            pid: self.pid.clone(),
            autostart: self.autostart.clone(),
            install_dir: self.install_dir.clone(),
            main_exe: self.main_exe.clone(),
            can_start: self.can_start,
            family: if self.family.is_empty() {
                family_key(&self.id)
            } else {
                self.family.clone()
            },
            other_versions: 0,
            updated: self.updated,
            updated_label: self.updated_label.clone(),
            icon_path: self.main_exe.clone(),
            icon,
        }
    }
}

fn cache_file() -> PathBuf {
    crate::config::config_dir().join("ui-cache.json")
}

fn norm_root(path: &str) -> String {
    path.replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn load_cache(root: &Path) -> Option<UiCache> {
    let text = std::fs::read_to_string(cache_file()).ok()?;
    let cache: UiCache = serde_json::from_str(&text).ok()?;
    if cache.schema != CACHE_SCHEMA {
        return None;
    }
    if norm_root(&cache.root) != norm_root(&root.to_string_lossy()) {
        return None;
    }
    Some(cache)
}

fn save_cache(root: &Path, packages: &[PkgItem], apps: &[DeskItem], autostart_on: bool) {
    let cache = UiCache {
        schema: CACHE_SCHEMA,
        root: root.to_string_lossy().to_string(),
        autostart_on,
        packages: packages.iter().map(CachePkg::from_item).collect(),
        apps: apps.iter().map(CacheApp::from_item).collect(),
    };
    let Ok(text) = serde_json::to_string(&cache) else {
        return;
    };
    let dir = crate::config::config_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // 托盘线程和窗口线程可能同时写，各自用带 pid 的临时文件再原子替换
    let tmp = dir.join(format!("ui-cache.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, cache_file());
    }
}

/// 托盘常驻时在后台持续维护列表文字缓存：启动先刷一次，之后文件有变化或每 2 分钟刷一次。
pub fn spawn_cache_refresher(root: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("lanrepo-ui-cache".into())
        .spawn(move || {
            let mut last_stamp: Option<(Option<(SystemTime, u64)>, Option<(SystemTime, u64)>)> =
                None;
            let mut last_full: Option<Instant> = None;
            loop {
                let stamp = (
                    file_stamp(&root.join("repo").join("index-v2.json")),
                    file_stamp(&root.join("desktop").join("catalog.json")),
                );
                let due = last_full.map_or(true, |t| t.elapsed() >= Duration::from_secs(120));
                if last_stamp != Some(stamp) || due {
                    refresh_cache(&root);
                    last_stamp = Some(stamp);
                    last_full = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_secs(15));
            }
        });
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 重新生成列表文字缓存（不含图标；图标由窗口自己按需提取）。
pub fn refresh_cache(root: &Path) {
    let icons: HashMap<String, Option<IconEntry>> = HashMap::new();
    let packages = crate::repo::load_packages(root);
    let all_pkgs: Vec<PkgItem> = packages.iter().map(|p| pkg_item(root, p, &icons)).collect();
    let desk = crate::desktop::catalog_json(root);
    let (all_apps, desk_error, _, _) = desk_rows(&desk, &icons);
    if desk_error.is_none() {
        save_cache(
            root,
            &all_pkgs,
            &all_apps,
            crate::autostart::autostart_enabled(),
        );
    }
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

    // 窗口显示之前先把关键状态摆正，避免第一帧闪一下「服务已停止」。
    ui.set_version(crate::VERSION.into());
    ui.set_repo_root(root.to_string_lossy().to_string().into());
    ui.set_service_running(service_up(port));

    // 秒开：先用上一次的列表文字缓存画出第一帧（不含图标和最新进程状态），
    // 图标、实时运行状态交给后台线程随后补上。
    let prefs = Prefs::from_settings(&crate::config::read_settings());
    let cache = load_cache(&root);
    if let Some(cache) = &cache {
        let no_icons: HashMap<String, Option<IconEntry>> = HashMap::new();
        let snap = snapshot_from_cache(
            &root,
            port,
            cache,
            &no_icons,
            String::new(),
            cache.autostart_on,
            &prefs,
            None,
        );
        apply(&ui, snap);
    }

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
        let tx = tx.clone();
        ui.on_select_tab(move |tab| {
            let _ = tx.send(Cmd::SelectTab(tab));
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
    {
        let tx = tx.clone();
        ui.on_open_desk_detail(move |id| {
            let _ = tx.send(Cmd::OpenDeskDetail(id.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_open_pkg_detail(move |id| {
            let _ = tx.send(Cmd::OpenPkgDetail(id.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_close_detail(move || {
            let _ = tx.send(Cmd::CloseDetail);
        });
    }
    {
        let tx = tx.clone();
        ui.on_open_settings(move || {
            let _ = tx.send(Cmd::OpenSettings);
        });
    }
    {
        let tx = tx.clone();
        ui.on_open_sort(move || {
            let _ = tx.send(Cmd::OpenSort);
        });
    }
    {
        let tx = tx.clone();
        ui.on_open_variants(move |key| {
            let _ = tx.send(Cmd::OpenVariants(key.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_set_sort_mode(move |mode| {
            let _ = tx.send(Cmd::SetSortMode(mode.to_string()));
        });
    }
    {
        let tx = tx.clone();
        ui.on_set_hide_uninstalled(move |hide| {
            let _ = tx.send(Cmd::SetHideUninstalled(hide));
        });
    }
    {
        let tx = tx.clone();
        ui.on_move_desk(move |key, delta| {
            let _ = tx.send(Cmd::MoveDesk(key.to_string(), delta));
        });
    }
    {
        let tx = tx.clone();
        ui.on_reset_desk_order(move || {
            let _ = tx.send(Cmd::ResetDeskOrder);
        });
    }

    let weak = ui.as_weak();
    if let Err(error) = std::thread::Builder::new()
        .name("lanrepo-ui-data".into())
        .spawn(move || worker(weak, root, port, rx, cache, prefs))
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

// ---------------------------------------------------------------------------
// 图标数据：后台线程只准备「可 Send 的原始数据」，真正建 Image 在界面线程做
// （slint::Image 不能跨线程传）。界面线程按 id 缓存解码结果，不重复解码。
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum IconSource {
    Rgba {
        width: u32,
        height: u32,
        bytes: Arc<Vec<u8>>,
    },
    Encoded {
        bytes: Arc<Vec<u8>>,
        format: &'static str,
    },
}

#[derive(Clone)]
struct IconEntry {
    id: u64,
    source: IconSource,
}

thread_local! {
    static ICON_CACHE: RefCell<HashMap<u64, Option<Image>>> = RefCell::new(HashMap::new());
}

fn resolve_icon(entry: &Option<IconEntry>) -> (bool, Image) {
    let Some(entry) = entry else {
        return (false, Image::default());
    };
    ICON_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(hit) = map.get(&entry.id) {
            return match hit {
                Some(img) => (true, img.clone()),
                None => (false, Image::default()),
            };
        }
        let decoded = match &entry.source {
            IconSource::Rgba {
                width,
                height,
                bytes,
            } => {
                let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(*width, *height);
                if buffer.as_bytes().len() == bytes.len() {
                    buffer.make_mut_bytes().copy_from_slice(bytes);
                    Some(Image::from_rgba8(buffer))
                } else {
                    None
                }
            }
            IconSource::Encoded { bytes, format } => {
                Image::load_from_data(bytes, Some(format)).ok()
            }
        };
        map.insert(entry.id, decoded.clone());
        match decoded {
            Some(img) => (true, img),
            None => (false, Image::default()),
        }
    })
}

#[derive(Clone)]
struct PkgItem {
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
    icon_path: String,
    icon: Option<IconEntry>,
}

#[derive(Clone)]
struct DeskItem {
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
    /// 同系列分组键（例如 anki-qt / anki-gpui 都属于 anki）。
    family: String,
    /// 同系列里除自己以外的其他版本数量，> 0 时卡片显示「查看其他版本」。
    other_versions: i32,
    /// 最近更新时间（Unix 秒）与显示文案。
    updated: i64,
    updated_label: String,
    icon_path: String,
    icon: Option<IconEntry>,
}

/// 排序管理页的一行（同一系列合并成一行）。
struct SortEntry {
    key: String,
    name: String,
    hint: String,
    can_up: bool,
    can_down: bool,
}

/// 一次完整的界面数据。
struct Snapshot {
    service_running: bool,
    repo_root: String,
    lan_url: String,
    mdns_hint: String,
    pkg_count: String,
    desk_count: String,
    autostart_on: bool,
    autostart_hint: String,
    notice: String,
    packages: Vec<PkgItem>,
    apps: Vec<DeskItem>,
    sort_mode: String,
    hide_uninstalled: bool,
    sort_rows: Vec<SortEntry>,
    family_title: String,
    family_rows: Vec<DeskItem>,
    detail_kind: i32,
    detail_desk: DeskItem,
    detail_pkg: PkgItem,
}

/// 索引解析缓存：文件（mtime + 大小）没变就不重读 index-v2.json。
struct IndexCache {
    stamp: Option<(SystemTime, u64)>,
    packages: Vec<crate::repo::Package>,
}

fn worker(
    ui: slint::Weak<AppWindow>,
    root: PathBuf,
    port: u16,
    rx: Receiver<Cmd>,
    initial_cache: Option<UiCache>,
    mut prefs: Prefs,
) {
    let mut index = IndexCache {
        stamp: None,
        packages: Vec::new(),
    };
    let mut pkg_query = String::new();
    let mut desk_query = String::new();
    let mut notice = String::new();
    // 开机自启状态走任务计划 COM 查询，不便宜，只在启动和切换后更新。
    let mut autostart_on = crate::autostart::autostart_enabled();
    // 当前页面：(1 = 电脑端详情, 2 = 手机端详情, 3 = 设置, 4 = 排序管理, 5 = 同系列其他版本)
    let mut detail: Option<(i32, String)> = None;
    // 从同系列页进详情时记住来源，返回时回到同系列页。
    let mut return_detail: Option<(i32, String)> = None;
    // 最近一次快照里电脑端系列的自定义顺序，供排序页上下移动使用。
    let mut last_order: Vec<String> = prefs.order.clone();
    // 图标缓存：路径 → 图（失败也记住，别每轮重抠）
    let mut icons: HashMap<String, Option<IconEntry>> = HashMap::new();
    let mut next_icon_id: u64 = 1;

    // 缓存里的路径已经够抠图标了，先把图标抠出来推一帧，
    // 不用等下面第一轮 collect 里的 schtasks 进程/自启扫描。
    if let Some(cache) = &initial_cache {
        let snap = snapshot_from_cache(
            &root,
            port,
            cache,
            &icons,
            notice.clone(),
            autostart_on,
            &prefs,
            None,
        );
        let pending = pending_icons(&snap, &icons);
        if !pending.is_empty() {
            load_icons(pending, &mut icons, &mut next_icon_id);
            let snap = snapshot_from_cache(
                &root,
                port,
                cache,
                &icons,
                notice.clone(),
                autostart_on,
                &prefs,
                None,
            );
            if ui
                .upgrade_in_event_loop(move |ui| apply(&ui, snap))
                .is_err()
            {
                return;
            }
        }
    }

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
                Cmd::Refresh => wanted = true,
                Cmd::SelectTab(_tab) => {
                    detail = None;
                    return_detail = None;
                    wanted = true;
                }
                Cmd::OpenDeskDetail(id) => {
                    if detail.as_ref().map(|(kind, _)| *kind) == Some(5) {
                        return_detail = detail.clone();
                    } else {
                        return_detail = None;
                    }
                    detail = Some((1, id));
                    wanted = true;
                }
                Cmd::OpenPkgDetail(id) => {
                    detail = Some((2, id));
                    return_detail = None;
                    wanted = true;
                }
                Cmd::OpenSettings => {
                    detail = Some((3, String::new()));
                    return_detail = None;
                    wanted = true;
                }
                Cmd::OpenSort => {
                    detail = Some((4, String::new()));
                    return_detail = None;
                    wanted = true;
                }
                Cmd::OpenVariants(key) => {
                    detail = Some((5, key));
                    return_detail = None;
                    wanted = true;
                }
                Cmd::CloseDetail => {
                    match detail.as_ref().map(|(kind, _)| *kind) {
                        Some(1) if return_detail.is_some() => {
                            detail = return_detail.take();
                        }
                        Some(4) => {
                            detail = Some((3, String::new()));
                            return_detail = None;
                        }
                        _ => {
                            detail = None;
                            return_detail = None;
                        }
                    }
                    wanted = true;
                }
                Cmd::SetSortMode(mode) => {
                    prefs.sort = DeskSort::parse(&mode);
                    save_prefs(&prefs);
                    wanted = true;
                }
                Cmd::SetHideUninstalled(hide) => {
                    prefs.hide_uninstalled = hide;
                    save_prefs(&prefs);
                    wanted = true;
                }
                Cmd::MoveDesk(key, delta) => {
                    if let Some(pos) = last_order.iter().position(|k| k == &key) {
                        let max = last_order.len().saturating_sub(1) as i32;
                        let target = (pos as i32 + delta).clamp(0, max) as usize;
                        if target != pos {
                            let moved = last_order.remove(pos);
                            last_order.insert(target, moved);
                            prefs.order = last_order.clone();
                            save_prefs(&prefs);
                            wanted = true;
                        }
                    }
                }
                Cmd::ResetDeskOrder => {
                    prefs.order.clear();
                    last_order.clear();
                    save_prefs(&prefs);
                    wanted = true;
                }
                Cmd::Search { tab, query } => {
                    if tab == 0 {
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
                    crate::config::write_autostart(on);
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
            detail.as_ref(),
            &icons,
            &prefs,
        );
        last_order = snapshot.sort_rows.iter().map(|r| r.key.clone()).collect();
        if prefs.order.is_empty() && !last_order.is_empty() {
            // 首次采集后把当前实际顺序记下来，排序页移动时才有完整基准。
            prefs.order = last_order.clone();
        }
        let pending = pending_icons(&snapshot, &icons);
        let alive = ui.upgrade_in_event_loop(move |ui| apply(&ui, snapshot));
        if alive.is_err() {
            break;
        }
        if pending.is_empty() {
            continue;
        }

        // 图标在后台线程慢慢抠（解压 APK / 读 exe 资源），好了再把新快照推上去。
        load_icons(pending, &mut icons, &mut next_icon_id);
        let snapshot = collect(
            &root,
            port,
            &mut index,
            autostart_on,
            &pkg_query,
            &desk_query,
            notice.clone(),
            detail.as_ref(),
            &icons,
            &prefs,
        );
        last_order = snapshot.sort_rows.iter().map(|r| r.key.clone()).collect();
        if prefs.order.is_empty() && !last_order.is_empty() {
            prefs.order = last_order.clone();
        }
        let alive = ui.upgrade_in_event_loop(move |ui| apply(&ui, snapshot));
        if alive.is_err() {
            break;
        }
    }
}

/// 按路径批量抠图标，结果放进缓存（失败也记成 None，避免反复重抠）。
fn load_icons(
    pending: Vec<String>,
    icons: &mut HashMap<String, Option<IconEntry>>,
    next_icon_id: &mut u64,
) {
    for path in pending {
        if icons.contains_key(&path) {
            continue;
        }
        let entry = load_icon(&path).map(|source| {
            let id = *next_icon_id;
            *next_icon_id += 1;
            IconEntry { id, source }
        });
        icons.insert(path, entry);
    }
}

/// 快照里还没抠过图标的路径（去重）。
fn pending_icons(snap: &Snapshot, icons: &HashMap<String, Option<IconEntry>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |path: &str| {
        if !path.is_empty() && !icons.contains_key(path) && !out.iter().any(|p| p == path) {
            out.push(path.to_string());
        }
    };
    for p in &snap.packages {
        push(&p.icon_path);
    }
    for a in &snap.apps {
        push(&a.icon_path);
    }
    for a in &snap.family_rows {
        push(&a.icon_path);
    }
    out
}

/// 设法拿到一个图标的原始数据。apk 里提取，exe 走 Win32。
fn load_icon(path: &str) -> Option<IconSource> {
    let file = Path::new(path);
    if !file.is_file() {
        return None;
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".exe") {
        let rgba = crate::exeicon::exe_icon(file)?;
        return Some(IconSource::Rgba {
            width: rgba.width,
            height: rgba.height,
            bytes: Arc::new(rgba.bytes),
        });
    }
    let asset = crate::apkicon::extract_from_apk(file)?;
    let format: &'static str = match asset.ext {
        "png" => "png",
        "svg" => "svg",
        "webp" => "webp",
        _ => return None,
    };
    Some(IconSource::Encoded {
        bytes: Arc::new(asset.data),
        format,
    })
}

fn to_pkg_data(p: PkgItem) -> PkgData {
    let (has_icon, icon) = resolve_icon(&p.icon);
    PkgData {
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
        has_icon,
        icon,
    }
}

fn to_desk_data(a: DeskItem) -> DeskData {
    let (has_icon, icon) = resolve_icon(&a.icon);
    DeskData {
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
        family: a.family.into(),
        other_versions: a.other_versions,
        updated: a.updated_label.into(),
        has_icon,
        icon,
    }
}

fn apply(ui: &AppWindow, snap: Snapshot) {
    ui.set_service_running(snap.service_running);
    ui.set_repo_root(snap.repo_root.into());
    ui.set_lan_url(snap.lan_url.into());
    ui.set_mdns_hint(snap.mdns_hint.into());
    ui.set_pkg_count(snap.pkg_count.into());
    ui.set_desk_count(snap.desk_count.into());
    ui.set_autostart_on(snap.autostart_on);
    ui.set_autostart_hint(snap.autostart_hint.into());
    ui.set_notice(snap.notice.into());

    let packages: Vec<PkgData> = snap.packages.into_iter().map(to_pkg_data).collect();
    // 双列：两两一组，单数个的右边留空
    let mut pkg_rows = Vec::with_capacity(packages.len().div_ceil(2));
    let mut iter = packages.into_iter();
    while let Some(left) = iter.next() {
        let right = iter.next();
        pkg_rows.push(PkgRow {
            left,
            right: right.clone().unwrap_or_else(empty_pkg_data),
            has_right: right.is_some(),
        });
    }
    ui.set_pkg_rows(ModelRc::new(VecModel::from(pkg_rows)));

    let apps: Vec<DeskData> = snap.apps.into_iter().map(to_desk_data).collect();
    let mut desk_rows = Vec::with_capacity(apps.len().div_ceil(2));
    let mut iter = apps.into_iter();
    while let Some(left) = iter.next() {
        let right = iter.next();
        desk_rows.push(DeskRow {
            left,
            right: right.clone().unwrap_or_else(empty_desk_data),
            has_right: right.is_some(),
        });
    }
    ui.set_desk_rows(ModelRc::new(VecModel::from(desk_rows)));

    ui.set_sort_mode(snap.sort_mode.into());
    ui.set_hide_uninstalled(snap.hide_uninstalled);
    let sort_items: Vec<SortItem> = snap
        .sort_rows
        .into_iter()
        .map(|s| SortItem {
            key: s.key.into(),
            name: s.name.into(),
            hint: s.hint.into(),
            can_up: s.can_up,
            can_down: s.can_down,
        })
        .collect();
    ui.set_sort_rows(ModelRc::new(VecModel::from(sort_items)));

    ui.set_family_title(snap.family_title.into());
    let family: Vec<DeskData> = snap.family_rows.into_iter().map(to_desk_data).collect();
    let mut family_rows = Vec::with_capacity(family.len().div_ceil(2));
    let mut iter = family.into_iter();
    while let Some(left) = iter.next() {
        let right = iter.next();
        family_rows.push(DeskRow {
            left,
            right: right.clone().unwrap_or_else(empty_desk_data),
            has_right: right.is_some(),
        });
    }
    ui.set_family_rows(ModelRc::new(VecModel::from(family_rows)));

    ui.set_detail_kind(snap.detail_kind);
    ui.set_detail_desk(to_desk_data(snap.detail_desk));
    ui.set_detail_pkg(to_pkg_data(snap.detail_pkg));
}

fn empty_pkg_data() -> PkgData {
    PkgData {
        name: "".into(),
        id: "".into(),
        version: "".into(),
        size: "".into(),
        arch: "".into(),
        versions: 0,
        versions_label: "".into(),
        initial: "".into(),
        hue_a: Color::from_rgb_u8(0, 0, 0),
        hue_b: Color::from_rgb_u8(0, 0, 0),
        apk_path: "".into(),
        has_icon: false,
        icon: Image::default(),
    }
}

fn empty_desk_data() -> DeskData {
    DeskData {
        name: "".into(),
        id: "".into(),
        version: "".into(),
        status: "".into(),
        kind: 2,
        description: "".into(),
        running: false,
        pid: "".into(),
        autostart: "".into(),
        install_dir: "".into(),
        main_exe: "".into(),
        can_start: false,
        family: "".into(),
        other_versions: 0,
        updated: "".into(),
        has_icon: false,
        icon: Image::default(),
    }
}

// ---------------------------------------------------------------------------
// 数据采集
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn collect(
    root: &Path,
    port: u16,
    index: &mut IndexCache,
    autostart_on: bool,
    pkg_query: &str,
    desk_query: &str,
    notice: String,
    detail: Option<&(i32, String)>,
    icons: &HashMap<String, Option<IconEntry>>,
    prefs: &Prefs,
) -> Snapshot {
    let packages = load_index(root, index);
    let all_pkgs: Vec<PkgItem> = packages.iter().map(|p| pkg_item(root, p, icons)).collect();

    let desk = crate::desktop::catalog_json(root);
    let (all_apps, desk_error, _running_count, _desk_total) = desk_rows(&desk, icons);

    // 最新列表文字写回缓存，下次窗口打开直接秒出。
    if desk_error.is_none() {
        save_cache(root, &all_pkgs, &all_apps, autostart_on);
    }

    finish_snapshot(
        root,
        port,
        &all_pkgs,
        &all_apps,
        packages.len(),
        desk_error,
        autostart_on,
        pkg_query,
        desk_query,
        notice,
        detail,
        prefs,
    )
}

/// 用缓存拼一份快照（可选带上图标），不碰 index / 进程扫描，秒回。
#[allow(clippy::too_many_arguments)]
fn snapshot_from_cache(
    root: &Path,
    port: u16,
    cache: &UiCache,
    icons: &HashMap<String, Option<IconEntry>>,
    notice: String,
    autostart_on: bool,
    prefs: &Prefs,
    detail: Option<&(i32, String)>,
) -> Snapshot {
    let all_pkgs: Vec<PkgItem> = cache.packages.iter().map(|p| p.to_item(icons)).collect();
    let all_apps: Vec<DeskItem> = cache.apps.iter().map(|a| a.to_item(icons)).collect();
    let pkg_total = all_pkgs.len();
    finish_snapshot(
        root,
        port,
        &all_pkgs,
        &all_apps,
        pkg_total,
        None,
        autostart_on,
        "",
        "",
        notice,
        detail,
        prefs,
    )
}

/// 同系列分组键：`anki-qt` / `anki-gpui` → `anki`，`tmop-slint` → `tmop`。
fn family_key(id: &str) -> String {
    id.split('-').next().unwrap_or(id).to_ascii_lowercase()
}

/// 同系列所有版本名字的最长公共前缀（按词边界截断），如 Anki Qt / Anki GPUI → Anki。
fn family_title(apps: &[DeskItem]) -> String {
    let Some(first) = apps.first() else {
        return String::new();
    };
    if apps.len() <= 1 {
        return first.name.clone();
    }
    let mut prefix: Vec<char> = first.name.chars().collect();
    for app in &apps[1..] {
        let chars: Vec<char> = app.name.chars().collect();
        let n = prefix
            .iter()
            .zip(chars.iter())
            .take_while(|(a, b)| a == b)
            .count();
        prefix.truncate(n);
        if prefix.is_empty() {
            return first.name.clone();
        }
    }
    let text: String = prefix.into_iter().collect();
    let trimmed =
        text.trim_end_matches(|c: char| c.is_whitespace() || c == '-' || c == '_' || c == '·');
    if trimmed.is_empty() {
        first.name.clone()
    } else {
        trimmed.to_string()
    }
}

/// 同系列里优先显示哪个版本：运行中 > 已部署 > 第一个。
fn pick_primary(apps: &[DeskItem]) -> usize {
    apps.iter()
        .position(|a| a.running && a.kind == 0)
        .or_else(|| apps.iter().position(|a| a.kind == 0))
        .unwrap_or(0)
}

/// 按 family 归并，保持首次出现顺序。
fn group_families(apps: &[DeskItem]) -> Vec<(String, String, Vec<DeskItem>)> {
    let mut groups: Vec<(String, Vec<DeskItem>)> = Vec::new();
    for app in apps {
        let key = if app.family.is_empty() {
            family_key(&app.id)
        } else {
            app.family.clone()
        };
        if let Some((_, list)) = groups.iter_mut().find(|(k, _)| *k == key) {
            list.push(app.clone());
        } else {
            groups.push((key, vec![app.clone()]));
        }
    }
    groups
        .into_iter()
        .map(|(key, list)| {
            let title = family_title(&list);
            (key, title, list)
        })
        .collect()
}

/// 已保存顺序里认识的排前面，其余新应用按目录顺序接在后面。
fn effective_order(keys: &[String], saved: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(keys.len());
    for key in saved {
        if keys.contains(key) && !out.contains(key) {
            out.push(key.clone());
        }
    }
    for key in keys {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

fn matches_query(app: &DeskItem, filter: &str) -> bool {
    filter.is_empty()
        || app.name.to_lowercase().contains(filter)
        || app.id.to_lowercase().contains(filter)
        || app.description.to_lowercase().contains(filter)
}

/// 统一做搜索过滤、分组、排序、计数、详情查找，拼成最终快照。
#[allow(clippy::too_many_arguments)]
fn finish_snapshot(
    root: &Path,
    port: u16,
    all_pkgs: &[PkgItem],
    all_apps: &[DeskItem],
    packages_total: usize,
    desk_error: Option<String>,
    autostart_on: bool,
    pkg_query: &str,
    desk_query: &str,
    notice: String,
    detail: Option<&(i32, String)>,
    prefs: &Prefs,
) -> Snapshot {
    let pkg_filter = pkg_query.trim().to_lowercase();
    let mut rows: Vec<PkgItem> = all_pkgs
        .iter()
        .filter(|p| {
            pkg_filter.is_empty()
                || p.name.to_lowercase().contains(&pkg_filter)
                || p.id.to_lowercase().contains(&pkg_filter)
        })
        .cloned()
        .collect();
    if !pkg_filter.is_empty() {
        rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }

    let desk_filter = desk_query.trim().to_lowercase();
    let families = group_families(all_apps);
    let family_keys: Vec<String> = families.iter().map(|(key, _, _)| key.clone()).collect();
    let fam_order = effective_order(&family_keys, &prefs.order);
    let total_groups = families.len();

    // 每个同系列合并成一张卡：有已部署版本时只显示它，其他版本收进「查看其他版本」。
    struct Card {
        key: String,
        primary: DeskItem,
        latest: i64,
        orig: usize,
    }
    let mut cards: Vec<Card> = Vec::new();
    for (idx, (key, _title, members)) in families.iter().enumerate() {
        let candidates: Vec<DeskItem> = members
            .iter()
            .filter(|a| {
                (!prefs.hide_uninstalled || a.kind == 0)
                    && (desk_filter.is_empty() || matches_query(a, &desk_filter))
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let mut primary = candidates[pick_primary(&candidates)].clone();
        primary.other_versions = members.len().saturating_sub(1) as i32;
        let latest = members.iter().map(|a| a.updated).max().unwrap_or(0);
        cards.push(Card {
            key: key.clone(),
            primary,
            latest,
            orig: idx,
        });
    }
    match prefs.sort {
        DeskSort::Custom => {
            cards.sort_by_key(|c| {
                (
                    fam_order
                        .iter()
                        .position(|k| k == &c.key)
                        .unwrap_or(usize::MAX),
                    c.orig,
                )
            });
        }
        DeskSort::Name => {
            cards.sort_by(|a, b| {
                a.primary
                    .name
                    .to_lowercase()
                    .cmp(&b.primary.name.to_lowercase())
                    .then(a.orig.cmp(&b.orig))
            });
        }
        DeskSort::Recent => {
            cards.sort_by(|a, b| {
                b.latest.cmp(&a.latest).then(
                    a.primary
                        .name
                        .to_lowercase()
                        .cmp(&b.primary.name.to_lowercase()),
                )
            });
        }
    }
    let apps: Vec<DeskItem> = cards.into_iter().map(|c| c.primary).collect();

    // 排序管理页：始终按当前自定义顺序列出全部系列，方便上下调整。
    let sort_rows: Vec<SortEntry> = fam_order
        .iter()
        .enumerate()
        .filter_map(|(i, key)| {
            let (_, _, members) = families.iter().find(|(k, _, _)| k == key)?;
            let primary = &members[pick_primary(members)];
            let state = match primary.kind {
                0 if primary.running => "运行中",
                0 => "已部署",
                1 => "仅源码",
                _ => "未找到",
            };
            let hint = if members.len() > 1 {
                format!("{state} · {} 个版本", members.len())
            } else {
                state.to_string()
            };
            Some(SortEntry {
                key: key.clone(),
                name: primary.name.clone(),
                hint,
                can_up: i > 0,
                can_down: i + 1 < fam_order.len(),
            })
        })
        .collect();

    let running = service_up(port);

    let ips = crate::netinfo::probe();
    let lan_url = ips
        .first()
        .map(|ip| format!("http://{ip}:{port}"))
        .unwrap_or_default();
    let mdns_hint = format!(
        "自动发现 {} · {}",
        "_obtainapk._tcp.local",
        if running {
            "已广播"
        } else {
            "服务未运行"
        }
    );

    let desk_count = match desk_error {
        Some(error) => format!("目录读不出来：{error}"),
        None if desk_filter.is_empty() && !prefs.hide_uninstalled => total_groups.to_string(),
        None => format!("{} / {}", apps.len(), total_groups),
    };
    let pkg_count = if pkg_filter.is_empty() {
        packages_total.to_string()
    } else {
        format!("{} / {}", rows.len(), packages_total)
    };

    let mut detail_kind = 0;
    let mut detail_desk = empty_desk_item();
    let mut detail_pkg = empty_pkg_item();
    let mut family_title_out = String::new();
    let mut family_rows: Vec<DeskItem> = Vec::new();
    if let Some((kind, id)) = detail {
        match kind {
            1 => {
                if let Some(app) = all_apps.iter().find(|a| &a.id == id) {
                    detail_kind = 1;
                    detail_desk = app.clone();
                }
            }
            2 => {
                if let Some(pkg) = all_pkgs.iter().find(|p| &p.id == id) {
                    detail_kind = 2;
                    detail_pkg = pkg.clone();
                }
            }
            3 => detail_kind = 3,
            4 => detail_kind = 4,
            5 => {
                if let Some((_, title, members)) = families.iter().find(|(key, _, _)| key == id) {
                    detail_kind = 5;
                    family_title_out = title.clone();
                    family_rows = members.clone();
                    for app in &mut family_rows {
                        app.other_versions = 0;
                    }
                }
            }
            _ => {}
        }
    }

    Snapshot {
        service_running: running,
        repo_root: root.to_string_lossy().to_string(),
        lan_url,
        mdns_hint,
        pkg_count,
        desk_count,
        autostart_on,
        autostart_hint: if autostart_on {
            "已开启：登录 Windows 后自动拉起托盘和仓库服务".to_string()
        } else {
            "已关闭：下次登录不会自动启动".to_string()
        },
        notice,
        packages: rows,
        apps,
        sort_mode: prefs.sort.as_str().to_string(),
        hide_uninstalled: prefs.hide_uninstalled,
        sort_rows,
        family_title: family_title_out,
        family_rows,
        detail_kind,
        detail_desk,
        detail_pkg,
    }
}
fn service_up(port: u16) -> bool {
    TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(150),
    )
    .is_ok()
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

fn pkg_item(
    root: &Path,
    pkg: &crate::repo::Package,
    icons: &HashMap<String, Option<IconEntry>>,
) -> PkgItem {
    let latest = pkg.latest();
    let hash = hue_of(&pkg.id);
    let label = if pkg.name.trim().is_empty() {
        pkg.id.clone()
    } else {
        pkg.name.clone()
    };
    let apk_path = latest
        .map(|v| {
            root.join("repo")
                .join(v.file.trim_start_matches('/'))
                .to_string_lossy()
                .to_string()
        })
        .unwrap_or_default();
    let icon = icons.get(&apk_path).and_then(|o| o.clone());
    PkgItem {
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
        icon_path: apk_path.clone(),
        apk_path,
        icon,
    }
}

fn empty_pkg_item() -> PkgItem {
    PkgItem {
        name: String::new(),
        id: String::new(),
        version: String::new(),
        size: String::new(),
        arch: String::new(),
        versions: 0,
        versions_label: String::new(),
        initial: String::new(),
        hue_a: Color::from_rgb_u8(0, 0, 0),
        hue_b: Color::from_rgb_u8(0, 0, 0),
        apk_path: String::new(),
        icon_path: String::new(),
        icon: None,
    }
}

fn empty_desk_item() -> DeskItem {
    DeskItem {
        name: String::new(),
        id: String::new(),
        version: String::new(),
        status: String::new(),
        kind: 2,
        description: String::new(),
        running: false,
        pid: String::new(),
        autostart: String::new(),
        install_dir: String::new(),
        main_exe: String::new(),
        can_start: false,
        family: String::new(),
        other_versions: 0,
        updated: 0,
        updated_label: String::new(),
        icon_path: String::new(),
        icon: None,
    }
}

fn desk_rows(
    catalog: &serde_json::Value,
    icons: &HashMap<String, Option<IconEntry>>,
) -> (Vec<DeskItem>, Option<String>, i32, usize) {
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
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        registered_at: String,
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
            let install_dir = app.install_dir.clone().unwrap_or_default();
            let updated = parse_timestamp(&app.registered_at)
                .or_else(|| file_mtime(&main_exe))
                .or_else(|| file_mtime(&install_dir))
                .or_else(|| file_mtime(app.source.as_deref().unwrap_or("")))
                .unwrap_or(0);
            let icon = icons.get(&main_exe).and_then(|o| o.clone());
            DeskItem {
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
                install_dir,
                can_start: kind == 0 && !main_exe.is_empty(),
                family: family_key(&app.id),
                other_versions: 0,
                updated,
                updated_label: format_timestamp(updated),
                icon_path: main_exe.clone(),
                main_exe,
                icon,
            }
        })
        .collect();
    (apps, catalog.error, running_count, total)
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn parse_timestamp(text: &str) -> Option<i64> {
    if text.trim().is_empty() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|d| d.timestamp())
}

fn file_mtime(path: &str) -> Option<i64> {
    if path.is_empty() {
        return None;
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn format_timestamp(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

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
