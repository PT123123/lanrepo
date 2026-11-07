//! HTTP 服务：仓库静态文件 + 管理界面 + 上传 API。
//!
//! 同一个端口上三件事并存，手机端和浏览器端互不干扰：
//!
//! ```text
//! /                       管理界面（HTML）
//! /api/status             状态 JSON（界面轮询它）
//! /api/upload             上传 APK（只有本机能调）
//! /index-v2.json          F-Droid 索引（手机读这个）
//! /<包名>_<versionCode>.apk  APK 本体（手机下载这个）
//! ```
//!
//! 静态文件那一层自己实现了 Range —— Android 的 DownloadManager 靠它显示下载进度，
//! 没有 Range 的话大包会退化成"一次性下载"甚至被系统判失败。
//!
//! 这里没用 async runtime：HTTP 服务器跑在自己的线程上，
//! 托盘消息循环在主线程，两者互不干扰，也省掉了 tokio 的那点内存。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;

use crate::config::{Settings, APP_NAME};
use crate::netinfo::LanAddresses;
use crate::publish::publish_apk;
use crate::repo::{load_packages, repo_stats};

/// 单个 APK 上限 6 GB。
const MAX_UPLOAD: u64 = 6 * 1024 * 1024 * 1024;
const CHUNK: usize = 1 << 16;

fn extra_type(suffix: &str) -> Option<&'static str> {
    match suffix.to_ascii_lowercase().as_str() {
        ".apk" | ".apkm" | ".apks" => Some("application/vnd.android.package-archive"),
        ".xml" => Some("application/xml; charset=utf-8"),
        ".json" => Some("application/json; charset=utf-8"),
        ".png" => Some("image/png"),
        ".svg" => Some("image/svg+xml"),
        ".webmanifest" => Some("application/manifest+json"),
        ".html" => Some("text/html; charset=utf-8"),
        ".js" => Some("text/javascript; charset=utf-8"),
        ".css" => Some("text/css; charset=utf-8"),
        ".ico" => Some("image/x-icon"),
        _ => None,
    }
}

/// 一次上传 + 入仓的任务。
#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    pub filename: String,
    /// pending / running / done / error
    pub state: String,
    pub lines: Vec<String>,
    pub verdict: String,
    pub error: String,
    #[serde(rename = "exitCode")]
    pub exit_code: i32,
    /// 结束时间（不进 JSON），给历史清理用。
    #[serde(skip_serializing)]
    pub finished_at: Option<SystemTime>,
}

impl Job {
    fn new(filename: String) -> Self {
        Self {
            id: format!("{:x}", rand_id()),
            filename,
            state: "pending".into(),
            lines: Vec::new(),
            verdict: String::new(),
            error: String::new(),
            exit_code: -1,
            finished_at: None,
        }
    }
}

/// 已结束任务在内存里留多少个。拖拽上传的历史可以翻，但不许只进不出。
const MAX_FINISHED_JOBS: usize = 20;

/// 已结束任务最多留 1 小时，之后就算没满 20 个也清。
const FINISHED_JOB_TTL: u64 = 3600;

/// 任务历史的清理规则：已结束的最多留 `MAX_FINISHED_JOBS` 个、
/// 最多留 `FINISHED_JOB_TTL` 秒，pending/running 的不动。
/// 上传接口每次插新任务时顺手清一遍，不然 jobs 这个 HashMap
/// 只进不出，常驻几个月就是个慢泄漏（每条历史还带着完整输出日志）。
fn prune_jobs(jobs: &mut HashMap<String, Job>) {
    let now = SystemTime::now();
    jobs.retain(|_, j| match j.finished_at {
        Some(t) => now
            .duration_since(t)
            .map(|d| d.as_secs() < FINISHED_JOB_TTL)
            .unwrap_or(false),
        None => true,
    });
    let mut finished: Vec<(SystemTime, String)> = jobs
        .iter()
        .filter_map(|(id, j)| j.finished_at.map(|t| (t, id.clone())))
        .collect();
    if finished.len() <= MAX_FINISHED_JOBS {
        return;
    }
    finished.sort();
    let excess = finished.len() - MAX_FINISHED_JOBS;
    for (_, id) in finished.into_iter().take(excess) {
        jobs.remove(&id);
    }
}

fn rand_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    now.wrapping_mul(0x9E3779B97F4A7C15) ^ n.wrapping_mul(0xBF58476D1CE4E5B9)
}

/// 服务状态 + 任务队列。HTTP 处理器通过它拿共享状态。
pub struct RepoService {
    pub root: PathBuf,
    pub repo_dir: PathBuf,
    pub port: u16,
    pub host: String,
    pub started_at: Mutex<Option<SystemTime>>,
    pub jobs: Arc<Mutex<HashMap<String, Job>>>,
    pub lan: LanAddresses,
    pub mdns: Arc<Mutex<crate::mdns::MdnsAdvertiser>>,
    /// 索引解析缓存。界面每 8 秒轮询 /api/status，文件没变（mtime + 大小）
    /// 就不重读 index-v2.json，省掉每轮的全量读盘 + 解析。
    packages_cache: Mutex<Option<PackageCache>>,
    /// 开机自启状态的缓存秒数。界面每 8 秒轮询一次，
    /// 每次都去问 Windows 计划任务太频繁了。
    pub autostart_cache: Arc<Mutex<Option<(SystemTime, bool)>>>,
    /// 停止标志：置 true 后 HTTP 线程退出、端口释放。
    stop_flag: Arc<AtomicBool>,
    /// mDNS 监视线程只启动一次；托盘停止/重启 HTTP 服务时继续复用。
    mdns_monitor_started: AtomicBool,
}

/// 一份索引解析结果的缓存条目。
struct PackageCache {
    modified: SystemTime,
    len: u64,
    packages: Arc<Vec<crate::repo::Package>>,
}

impl RepoService {
    pub fn new(root: PathBuf, port: u16, host: &str) -> Self {
        let repo_dir = root.join("repo");
        Self {
            root,
            repo_dir,
            port,
            host: host.to_string(),
            started_at: Mutex::new(None),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            lan: LanAddresses::new(),
            mdns: Arc::new(Mutex::new(crate::mdns::MdnsAdvertiser::new())),
            packages_cache: Mutex::new(None),
            autostart_cache: Arc::new(Mutex::new(None)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            mdns_monitor_started: AtomicBool::new(false),
        }
    }

    /// 仓库索引的解析结果，按 index-v2.json 的 mtime + 大小缓存。
    ///
    /// 索引本体永远在磁盘上，这里只留解析后的紧凑结构（几十 KB 量级）；
    /// 文件一变（fdroid update 重写过索引）就整份重读。
    pub fn packages(&self) -> Arc<Vec<crate::repo::Package>> {
        let index_file = self.root.join("repo").join("index-v2.json");
        let stamp = std::fs::metadata(&index_file)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        if let Ok(cache) = self.packages_cache.lock() {
            if let (Some(cached), Some((modified, len))) = (cache.as_ref(), stamp) {
                if cached.modified == modified && cached.len == len {
                    return Arc::clone(&cached.packages);
                }
            }
        }
        let packages = Arc::new(load_packages(&self.root));
        if let Some((modified, len)) = stamp {
            if let Ok(mut cache) = self.packages_cache.lock() {
                *cache = Some(PackageCache {
                    modified,
                    len,
                    packages: Arc::clone(&packages),
                });
            }
        }
        packages
    }

    /// 停掉 HTTP 服务，释放端口。
    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut mdns) = self.mdns.lock() {
            mdns.stop();
        }
        if let Ok(mut v) = self.started_at.lock() {
            *v = None;
        }
    }

    /// 重新起服务（托盘菜单的「启动服务」用）。
    pub fn restart(self: &Arc<Self>) -> std::io::Result<()> {
        self.stop_flag.store(false, Ordering::SeqCst);
        serve(Arc::clone(self))
    }

    pub fn running(&self) -> bool {
        self.started_at.lock().map(|v| v.is_some()).unwrap_or(false)
    }

    pub fn started_at(&self) -> Option<SystemTime> {
        self.started_at.lock().ok().and_then(|v| *v)
    }

    pub fn urls(&self) -> serde_json::Value {
        let ips = self.lan.current();
        let port = self.port;
        let lan: Vec<String> = ips.iter().map(|ip| format!("http://{ip}:{port}")).collect();
        let mdns_running = self.mdns.lock().map(|m| m.running()).unwrap_or(false);
        json!({
            "ips": ips.iter().map(|ip| ip.to_string()).collect::<Vec<_>>(),
            "lan": lan,
            "local": format!("http://127.0.0.1:{port}"),
            "mdns": format!("_obtainapk._tcp.local:{port}"),
            "mdnsRunning": mdns_running,
        })
    }

    /// 当前设置。
    pub fn settings(&self, fresh: bool) -> serde_json::Value {
        let values = crate::config::read_settings();
        let active = self.autostart_active(fresh);
        json!({
            "autostart": values.autostart,
            "autostartActive": active,
            "autostartCommand": crate::autostart::autostart_commandline(),
        })
    }

    fn autostart_active(&self, fresh: bool) -> bool {
        let mut cache = match self.autostart_cache.lock() {
            Ok(c) => c,
            Err(e) => e.into_inner(),
        };
        let now = SystemTime::now();
        if !fresh {
            if let Some((at, value)) = *cache {
                if now.duration_since(at).map(|d| d.as_secs_f32()).unwrap_or(999.0) < 30.0 {
                    return value;
                }
            }
        }
        let active = crate::autostart::autostart_enabled();
        *cache = Some((now, active));
        active
    }

    /// 改设置。目前只有开机自启一项，它要同时动配置和计划任务。
    pub fn update_settings(&self, patch: &serde_json::Value) -> serde_json::Value {
        let mut settings: Settings = crate::config::read_settings();
        let mut changed = false;
        if let Some(v) = patch.get("autostart").and_then(|v| v.as_bool()) {
            settings.autostart = v;
            changed = true;
        }
        if changed {
            let _ = crate::config::write_settings(&settings);
            let _ = crate::autostart::set_autostart(settings.autostart);
            if let Ok(mut c) = self.autostart_cache.lock() {
                *c = None;
            }
        }
        self.settings(true)
    }

    pub fn status(&self) -> serde_json::Value {
        let packages = self.packages();
        let stats = repo_stats(&self.root);
        let build_count: usize = packages.iter().map(|p| p.versions.len()).sum();
        let uptime = self.started_at().and_then(|t| {
            SystemTime::now()
                .duration_since(t)
                .ok()
                .map(|d| d.as_secs() as i64)
        });
        let started_at = self.started_at().map(|t| {
            let dt: chrono::DateTime<chrono::Local> = t.into();
            dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });

        let packages_json: Vec<serde_json::Value> =
            packages.iter().map(package_json).collect();

        json!({
            "version": crate::VERSION,
            "service": {
                "running": self.running(),
                "port": self.port,
                "uptimeSeconds": uptime,
                "startedAt": started_at,
            },
            "repo": {
                "root": self.root.to_string_lossy(),
                "packageCount": packages.len(),
                "buildCount": build_count,
                "repoDir": stats.repo_dir,
                "apkCount": stats.apk_count,
                "totalBytes": stats.total_bytes,
                "indexUpdated": stats.index_updated,
            },
            "tools": {
                "lanpub": crate::publish::find_lanpub().is_some(),
                "fdroid": crate::publish::find_fdroid().is_some(),
                "androidHome": std::env::var("ANDROID_HOME")
                    .or_else(|_| std::env::var("ANDROID_SDK_ROOT"))
                    .unwrap_or_default(),
            },
            "network": self.urls(),
            "settings": self.settings(false),
            "packages": packages_json,
        })
    }
}

fn package_json(p: &crate::repo::Package) -> serde_json::Value {
    let latest = p.latest();
    json!({
        "id": p.id,
        "name": p.name,
        "icon": p.icon,
        "categories": p.categories,
        "added": p.added,
        "lastUpdated": p.last_updated,
        "versionCount": p.versions.len(),
        "totalSize": p.versions.iter().map(|v| v.size).sum::<u64>(),
        "latest": latest,
        "versions": p.versions,
    })
}

// ---------------------------------------------------------------------------
// HTTP 处理
// ---------------------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
}

fn is_loopback(addr: &str) -> bool {
    addr.starts_with("127.") || addr == "::1" || addr == "::ffff:127.0.0.1"
}

pub fn serve(service: Arc<RepoService>) -> std::io::Result<()> {
    let addr = format!("{}:{}", service.host, service.port);
    let listener = TcpListener::bind(&addr)?;
    listener.set_nonblocking(true)?;

    if let Ok(mut v) = service.started_at.lock() {
        *v = Some(SystemTime::now());
    }
    service.start_mdns();
    service.start_mdns_monitor();

    let service_for_loop = Arc::clone(&service);
    let stop_flag = Arc::clone(&service.stop_flag);
    std::thread::Builder::new()
        .name("lanrepo-http".into())
        .spawn(move || {
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        // **必须把 accepted socket 切回阻塞模式**：
                        // Windows 上 accept 出来的 socket 会继承 listener 的非阻塞标记，
                        // 于是 write_all 在发送缓冲满时直接返回 WSAEWOULDBLOCK(10035)
                        // 而不是阻塞等待 —— 写循环被 break，客户端收到**截断的响应体**。
                        // 症状是文件传到几十 KB / 几百 KB 就断，小文件却完全正常。
                        let _ = stream.set_nonblocking(false);
                        let svc = Arc::clone(&service_for_loop);
                        std::thread::spawn(move || {
                            let _ = handle_client(stream, svc);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(_) => break,
                }
            }
            // 线程退出时 listener 被 drop，端口自然释放。
        })?;

    Ok(())
}

impl RepoService {
    fn start_mdns(&self) {
        self.refresh_mdns();
    }

    fn refresh_mdns(&self) {
        let ips = self.lan.current();
        let preferred = ips.first().copied();
        let mut mdns = match self.mdns.lock() {
            Ok(m) => m,
            Err(e) => e.into_inner(),
        };

        if mdns.running() && mdns.address() == preferred {
            return;
        }
        mdns.stop();

        for ip in ips {
            if mdns.start(ip, self.port) {
                return;
            }
            eprintln!("[mdns] 在 {ip} 上广播失败，稍后重试");
        }
    }

    fn start_mdns_monitor(self: &Arc<Self>) {
        if self
            .mdns_monitor_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let service = Arc::downgrade(self);
        let result = std::thread::Builder::new()
            .name("lanrepo-mdns-monitor".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(5));
                let Some(service) = service.upgrade() else {
                    break;
                };
                if !service.stop_flag.load(Ordering::SeqCst) {
                    service.refresh_mdns();
                }
            });
        if let Err(error) = result {
            self.mdns_monitor_started.store(false, Ordering::SeqCst);
            eprintln!("[mdns] 无法启动广播监视线程：{error}");
        }
    }
}

fn handle_client(mut stream: TcpStream, service: Arc<RepoService>) -> std::io::Result<()> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    stream.set_write_timeout(Some(std::time::Duration::from_secs(60))).ok();

    let peer = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_default();

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let path = percent_decode(&path);

    let request = Request {
        method,
        path,
        query,
        headers,
    };

    match request.method.as_str() {
        "GET" | "HEAD" => {
            handle_get(&mut stream, &request, &service, &peer, true)?;
        }
        "POST" => {
            handle_post(&mut stream, &request, &service, &peer, &mut reader)?;
        }
        _ => {
            write_status(&mut stream, 405, "text/plain; charset=utf-8", b"405 Method Not Allowed", true)?;
        }
    }
    let _ = stream.flush();

    // **必须显式 shutdown(Write)**：write_all 只是把数据塞进内核发送缓冲，
    // 不保证已经发出去。函数返回时 stream 被 drop → fd 关闭 →
    // 内核里还没发出去的部分直接丢掉，客户端就收到**截断的数据**。
    //
    // 表现是大文件下载到一半断掉（300KB 分片直接收到 0 字节），
    // 而小文件（<发送缓冲）看起来正常 —— 极具迷惑性。
    //
    // shutdown(Write) 会让内核把剩余数据发完再发 FIN。
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn write_status(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    with_body: bool,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if with_body && !body.is_empty() {
        stream.write_all(body)?;
    }
    Ok(())
}

fn write_json(
    stream: &mut TcpStream,
    status: u16,
    payload: &serde_json::Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status} OK\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)
}

fn handle_get(
    stream: &mut TcpStream,
    request: &Request,
    service: &Arc<RepoService>,
    peer: &str,
    with_body: bool,
) -> std::io::Result<()> {
    let path = request.path.as_str();

    if path == "/" || path == "/index.html" {
        return serve_web_file(stream, "index.html", with_body);
    }
    if let Some(rest) = path.strip_prefix("/static/") {
        return serve_web_file(stream, rest, with_body);
    }
    if path == "/api/status" {
        return write_json(stream, 200, &service.status());
    }
    if path == "/api/packages" {
        let packages: Vec<serde_json::Value> =
            service.packages().iter().map(package_json).collect();
        return write_json(stream, 200, &json!({ "packages": packages }));
    }
    if path == "/api/settings" {
        return write_json(stream, 200, &service.settings(true));
    }
    if let Some(job_id) = path.strip_prefix("/api/job/") {
        let jobs = service.jobs.lock().unwrap();
        return match jobs.get(job_id) {
            Some(job) => write_json(stream, 200, &serde_json::to_value(job).unwrap()),
            None => write_json(stream, 404, &json!({ "error": "没有这个任务" })),
        };
    }
    if path == "/favicon.ico" {
        let icon = service.repo_dir.join("icon.png");
        if icon.is_file() {
            return serve_file(stream, &icon, request, with_body);
        }
        return write_status(stream, 204, "image/x-icon", b"", with_body);
    }

    // 应用图标兜底：/icon/<包名>。索引里有 fdroid 提的图标就轮不到它，
    // 它兜的是 R8 混淆资源那种 fdroid 提不出来的包（详见 apkicon.rs）。
    if let Some(pkg) = path.strip_prefix("/icon/") {
        return serve_app_icon(stream, service, pkg, request, with_body);
    }

    serve_repo_path(stream, service, path, request, with_body)
}

/// /icon/<包名>：优先磁盘缓存（icons-cache/<包>_<vcode>.<ext>），
/// 没有就从最新版本的 APK 里懒提取一次再落盘。
fn serve_app_icon(
    stream: &mut TcpStream,
    service: &Arc<RepoService>,
    pkg_raw: &str,
    request: &Request,
    with_body: bool,
) -> std::io::Result<()> {
    let pkg = percent_decode(pkg_raw);
    let valid = !pkg.is_empty()
        && !pkg.contains("..")
        && pkg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'$');
    let packages = service.packages();
    let pkg_entry = valid.then(|| packages.iter().find(|p| p.id == pkg)).flatten();
    let Some(entry) = pkg_entry else {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    };
    let Some(latest) = entry.latest() else {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    };
    let vcode = latest.version_code;

    let cache_dir = service.root.join("icons-cache");
    let _ = std::fs::create_dir_all(&cache_dir);
    for ext in ["svg", "png", "webp"] {
        let cached = cache_dir.join(format!("{pkg}_{vcode}.{ext}"));
        if cached.is_file() {
            return serve_file(stream, &cached, request, with_body);
        }
    }

    // 提取加全局锁：并发首访同一个包时只提一次。
    static ICON_EXTRACT: Mutex<()> = Mutex::new(());
    let guard = match ICON_EXTRACT.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    for ext in ["svg", "png", "webp"] {
        let cached = cache_dir.join(format!("{pkg}_{vcode}.{ext}"));
        if cached.is_file() {
            drop(guard);
            return serve_file(stream, &cached, request, with_body);
        }
    }
    // 索引里的 file 名带前导斜杠（fdroid 的写法），join 前必须剥掉，
    // 否则 Path::join 会把整个前缀替换成盘根，指向不存在的 C:\xxx.apk。
    let apk_path = service.repo_dir.join(latest.file.trim_start_matches('/'));
    let asset = crate::apkicon::extract_from_apk(&apk_path).and_then(|a| {
        let target = cache_dir.join(format!("{pkg}_{vcode}.{}", a.ext));
        let tmp = cache_dir.join(format!(
            ".tmp-{pkg}-{vcode}-{}-{}",
            now_secs(),
            rand_id() & 0xffff_ffff
        ));
        std::fs::write(&tmp, &a.data).ok()?;
        if std::fs::rename(&tmp, &target).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Some(a)
    });
    drop(guard);

    match asset {
        Some(asset) => {
            let ct = extra_type(&format!(".{}", asset.ext)).unwrap_or("application/octet-stream");
            let head = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: {ct}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: public, max-age=3600\r\n\
                 Connection: close\r\n\r\n",
                asset.data.len()
            );
            stream.write_all(head.as_bytes())?;
            if with_body {
                stream.write_all(&asset.data)?;
            }
            Ok(())
        }
        None => write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body),
    }
}

fn handle_post(
    stream: &mut TcpStream,
    request: &Request,
    service: &Arc<RepoService>,
    peer: &str,
    reader: &mut BufReader<TcpStream>,
) -> std::io::Result<()> {
    let path = request.path.as_str();

    if path == "/api/settings" {
        if !is_loopback(peer) {
            return write_json(stream, 403, &json!({ "error": "改设置只接受来自本机的请求" }));
        }
        let length: usize = request
            .headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length.min(1024 * 1024)];
        if !body.is_empty() {
            reader.read_exact(&mut body)?;
        }
        let patch: serde_json::Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        return write_json(stream, 200, &service.update_settings(&patch));
    }

    if path == "/api/upload" {
        return handle_upload(stream, request, service, peer, reader);
    }

    if path == "/api/remove" {
        return handle_remove(stream, request, service, peer);
    }

    write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", true)
}

/// POST /api/remove?package=<包名> —— 整包下架（所有版本 + 图标 + metadata）并重建索引。
/// 和上传一样只接受本机请求；局域网端点对仓库永远是只读的。
fn handle_remove(
    stream: &mut TcpStream,
    request: &Request,
    service: &Arc<RepoService>,
    peer: &str,
) -> std::io::Result<()> {
    if !is_loopback(peer) {
        return write_json(stream, 403, &json!({ "error": "下架只接受来自本机的请求（局域网只读）" }));
    }

    let mut raw_pkg = String::new();
    for pair in request.query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "package" {
                raw_pkg = percent_decode(v);
                break;
            }
        }
    }

    // 包名要当文件名通配符传给下架脚本，不合法的一律拒绝，防路径穿越。
    let pkg = raw_pkg.trim().to_string();
    let valid = pkg.len() <= 200
        && pkg.contains('.')
        && pkg.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && pkg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '$');
    if !valid {
        return write_json(stream, 400, &json!({ "error": format!("包名不合法：{raw_pkg}") }));
    }

    let job = Job::new(format!("下架 {pkg}"));
    let job_id = job.id.clone();
    {
        let mut jobs = service.jobs.lock().unwrap();
        prune_jobs(&mut jobs);
        jobs.insert(job_id.clone(), job);
    }
    let service2 = Arc::clone(service);
    let job_id2 = job_id.clone();
    let pkg2 = pkg.clone();
    std::thread::spawn(move || {
        run_remove_job(&service2, &job_id2, &pkg2);
    });

    write_json(stream, 202, &json!({ "job": job_id, "package": pkg }))
}

fn handle_upload(
    stream: &mut TcpStream,
    request: &Request,
    service: &Arc<RepoService>,
    peer: &str,
    reader: &mut BufReader<TcpStream>,
) -> std::io::Result<()> {
    if !is_loopback(peer) {
        return write_json(stream, 403, &json!({ "error": "上传只接受来自本机的请求（局域网只读）" }));
    }
    let length: u64 = request
        .headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if length == 0 {
        return write_json(stream, 411, &json!({ "error": "请求体是空的" }));
    }
    if length > MAX_UPLOAD {
        return write_json(stream, 413, &json!({ "error": "文件太大了" }));
    }

    // 文件名从查询串里取。
    let mut raw_name = "app.apk".to_string();
    for pair in request.query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "filename" {
                raw_name = percent_decode(v);
                break;
            }
        }
    }
    let filename = raw_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("app.apk")
        .to_string();
    let lower = filename.to_ascii_lowercase();
    if !(lower.ends_with(".apk") || lower.ends_with(".apkm") || lower.ends_with(".apks")) {
        return write_json(stream, 400, &json!({ "error": "只接受 Android 包（.apk/.apkm/.apks）" }));
    }

    let upload_dir = service
        .root
        .join("tmp")
        .join(format!("upload-{}-{}", now_secs(), rand_id() & 0xffff_ffff));
    if std::fs::create_dir_all(&upload_dir).is_err() {
        return write_json(stream, 500, &json!({ "error": "建临时目录失败" }));
    }
    let target = upload_dir.join(&filename);

    // 落盘。
    {
        let mut file = match std::fs::File::create(&target) {
            Ok(f) => f,
            Err(e) => return write_json(stream, 500, &json!({ "error": format!("存文件失败：{e}") })),
        };
        let mut remaining = length;
        let mut buf = vec![0u8; CHUNK.min(remaining as usize).max(1)];
        while remaining > 0 {
            let want = buf.len().min(remaining as usize);
            let read = match reader.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            if file.write_all(&buf[..read]).is_err() {
                break;
            }
            remaining -= read as u64;
        }
    }

    // 起后台任务入仓。
    let job = Job::new(filename.clone());
    let job_id = job.id.clone();
    {
        let mut jobs = service.jobs.lock().unwrap();
        prune_jobs(&mut jobs);
        jobs.insert(job_id.clone(), job);
    }
    let service2 = Arc::clone(service);
    let target2 = target.clone();
    let job_id2 = job_id.clone();
    std::thread::spawn(move || {
        run_job(&service2, &job_id2, &target2);
    });

    write_json(
        stream,
        202,
        &json!({ "job": job_id, "filename": filename, "bytes": length }),
    )
}

fn run_job(service: &Arc<RepoService>, job_id: &str, apk_path: &Path) {
    let job = {
        let mut jobs = service.jobs.lock().unwrap();
        match jobs.get_mut(job_id) {
            Some(j) => {
                j.state = "running".into();
                j.clone()
            }
            None => return,
        }
    };

    let lines = Arc::new(Mutex::new(Vec::new()));
    let lines2 = Arc::clone(&lines);
    let result = publish_apk(&service.root, apk_path, move |line| {
        lines2.lock().unwrap().push(line);
    });

    {
        let mut jobs = service.jobs.lock().unwrap();
        if let Some(j) = jobs.get_mut(job_id) {
            j.lines = lines.lock().unwrap().clone();
            j.finished_at = Some(SystemTime::now());
            match &result {
                Ok(r) => {
                    j.verdict = r.verdict.clone();
                    j.exit_code = r.exit_code;
                    j.state = if r.ok { "done".into() } else { "error".into() };
                    if !r.ok {
                        j.error = "入仓命令返回非零退出码".into();
                    }
                }
                Err(e) => {
                    j.state = "error".into();
                    j.error = e.clone();
                }
            }
        }
    }

    // 清理临时文件。
    let _ = std::fs::remove_file(apk_path);
    if apk_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with("upload-"))
        .unwrap_or(false)
    {
        if let Some(parent) = apk_path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
    let _ = job;
}

fn run_remove_job(service: &Arc<RepoService>, job_id: &str, package_id: &str) {
    {
        let mut jobs = service.jobs.lock().unwrap();
        match jobs.get_mut(job_id) {
            Some(j) => {
                j.state = "running".into();
            }
            None => return,
        }
    }

    let lines = Arc::new(Mutex::new(Vec::new()));
    let lines2 = Arc::clone(&lines);
    let result = crate::publish::remove_package(&service.root, package_id, move |line| {
        lines2.lock().unwrap().push(line);
    });

    let mut jobs = service.jobs.lock().unwrap();
    if let Some(j) = jobs.get_mut(job_id) {
        j.lines = lines.lock().unwrap().clone();
        j.finished_at = Some(SystemTime::now());
        match &result {
            Ok(r) => {
                j.verdict = if r.ok { "已下架".into() } else { String::new() };
                j.exit_code = r.exit_code;
                j.state = if r.ok { "done".into() } else { "error".into() };
                if !r.ok {
                    j.error = "下架命令返回非零退出码".into();
                }
            }
            Err(e) => {
                j.state = "error".into();
                j.error = e.clone();
            }
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn serve_web_file(
    stream: &mut TcpStream,
    relative: &str,
    with_body: bool,
) -> std::io::Result<()> {
    let relative = relative.trim_start_matches('/');
    if relative.is_empty() || relative.contains("..") {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    }
    // 磁盘优先、内置兜底（cargo install 出来的 exe 旁边没有 web/ 目录）。
    let Some(body) = crate::web::read_asset(relative) else {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    };
    let suffix = Path::new(relative)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    let ct = extra_type(&suffix).unwrap_or("application/octet-stream");
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {ct}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-cache\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if with_body {
        stream.write_all(&body)?;
    }
    Ok(())
}

/// 把 URL 路径映射到 repo/ 里的文件，挡住 ../ 穿越。
fn resolve_repo_path(service: &Arc<RepoService>, path: &str) -> Option<PathBuf> {
    let relative = path.trim_start_matches('/');
    if relative.is_empty() {
        return None;
    }
    if relative.contains("..") {
        return None;
    }
    let target = service.repo_dir.join(relative);
    if target.is_file() {
        Some(target)
    } else {
        None
    }
}

fn serve_repo_path(
    stream: &mut TcpStream,
    service: &Arc<RepoService>,
    path: &str,
    request: &Request,
    with_body: bool,
) -> std::io::Result<()> {
    let Some(target) = resolve_repo_path(service, path) else {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    };
    serve_file(stream, &target, request, with_body)
}

fn serve_file(
    stream: &mut TcpStream,
    target: &Path,
    request: &Request,
    with_body: bool,
) -> std::io::Result<()> {
    let Ok(meta) = std::fs::metadata(target) else {
        return write_status(stream, 404, "text/plain; charset=utf-8", b"404 Not Found", with_body);
    };
    let size = meta.len();
    // 注意：Path::extension() 返回的是**不带点**的 "apk"，
    // 而 extra_type 期望的是 ".apk" 形式（跟 Python 的 suffix 一致）。
    let suffix = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    let content_type = extra_type(&suffix).unwrap_or("application/octet-stream");

    let cache_control = if suffix == ".apk" {
        "public, max-age=31536000, immutable"
    } else if target.file_name().and_then(|n| n.to_str()) == Some("index.xml")
        || target.file_name().and_then(|n| n.to_str()) == Some("index-v2.json")
    {
        "no-cache"
    } else {
        "public, max-age=300"
    };

    let last_modified = meta
        .modified()
        .ok()
        .map(|t| {
            let dt: chrono::DateTime<chrono::Utc> = t.into();
            dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
        })
        .unwrap_or_default();

    let mut start = 0u64;
    let mut end = size.saturating_sub(1);
    let mut status = 200u16;

    if let Some(range_header) = request.headers.get("range") {
        match parse_range(range_header, size) {
            Some((s, e)) => {
                start = s;
                end = e;
                status = 206;
            }
            None => {
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\n\
                     Content-Range: bytes */{size}\r\n\
                     Content-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                );
                return stream.write_all(head.as_bytes());
            }
        }
    }

    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {length}\r\n\
         Accept-Ranges: bytes\r\n\
         Last-Modified: {last_modified}\r\n\
         Cache-Control: {cache_control}\r\n",
        if status == 206 { "Partial Content" } else { "OK" }
    );
    if status == 206 {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;

    if !with_body || length == 0 {
        return Ok(());
    }

    let mut file = std::fs::File::open(target)?;
    if start > 0 {
        use std::io::Seek;
        file.seek(std::io::SeekFrom::Start(start))?;
    }
    let mut remaining = length;
    let mut buf = vec![0u8; CHUNK.min(remaining as usize).max(1)];
    while remaining > 0 {
        let want = buf.len().min(remaining as usize);
        let read = match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        if let Err(e) = stream.write_all(&buf[..read]) {
            eprintln!(
                "[lanrepo] 写 {} 失败（已发 {} 字节 / 共 {} 字节）：{e}",
                target.display(),
                length - remaining,
                length
            );
            break;
        }
        remaining -= read as u64;
    }
    Ok(())
}

/// 只支持单段 Range —— Android DownloadManager 用的就是这种。
fn parse_range(header: &str, size: u64) -> Option<(u64, u64)> {
    if !header.to_ascii_lowercase().starts_with("bytes=") {
        return None;
    }
    let spec = header[6..].trim();
    if spec.contains(',') {
        return None;
    }
    let (raw_start, raw_end) = spec.split_once('-')?;

    if raw_start.is_empty() {
        let length: u64 = raw_end.trim().parse().ok()?;
        if length == 0 {
            return None;
        }
        if size == 0 {
            return None;
        }
        let start = size.saturating_sub(length);
        return Some((start, size - 1));
    }

    let start: u64 = raw_start.trim().parse().ok()?;
    let end: u64 = if raw_end.trim().is_empty() {
        size.checked_sub(1)?
    } else {
        raw_end.trim().parse().ok()?
    };
    if size == 0 || start >= size || start > end {
        return None;
    }
    Some((start, end.min(size - 1)))
}

/// 供 CLI 用的端口探测。
pub fn check_port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

pub fn app_name() -> &'static str {
    APP_NAME
}
