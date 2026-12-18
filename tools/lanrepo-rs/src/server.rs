//! HTTP 服务：仓库静态文件 + 本机管理接口。
//!
//! 管理界面已经换成原生 Slint 窗口（`lanrepo win`），这里只留手机端要用的
//! 仓库文件和几支脚本用的本机接口：
//!
//! ```text
//! /api/status             状态 JSON
//! /api/packages           应用列表 JSON
//! /api/desktop            电脑端软件目录（安装目录 / exe / 运行状态 / 开机启动项）
//! /api/desktop/register   登记一次 deploy 的部署信息（只有本机能调）
//! /api/desktop/start      启动目录里已登记的主程序（只有本机能调）
//! /api/desktop/open       资源管理器打开软件目录里的路径（只有本机能调）
//! /api/open-folder        资源管理器打开记录的仓库目录（只有本机能调）
//! /api/settings           开机自启状态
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::json;

use crate::config::{Settings, APP_NAME};
use crate::netinfo::LanAddresses;
use crate::repo::{load_packages, repo_stats};

/// 发文件时一次读多少。
const CHUNK: usize = 1 << 16;

fn extra_type(suffix: &str) -> Option<&'static str> {
    match suffix.to_ascii_lowercase().as_str() {
        ".apk" | ".apkm" | ".apks" => Some("application/vnd.android.package-archive"),
        ".xml" => Some("application/xml; charset=utf-8"),
        ".json" => Some("application/json; charset=utf-8"),
        ".png" => Some("image/png"),
        ".svg" => Some("image/svg+xml"),
        ".webmanifest" => Some("application/manifest+json"),
        _ => None,
    }
}

/// 服务状态。HTTP 处理器通过它拿共享状态。
pub struct RepoService {
    pub root: PathBuf,
    pub repo_dir: PathBuf,
    pub port: u16,
    pub host: String,
    pub started_at: Mutex<Option<SystemTime>>,
    pub lan: LanAddresses,
    pub mdns: Arc<Mutex<crate::mdns::MdnsAdvertiser>>,
    /// 索引解析缓存。脚本轮询 /api/status 时，文件没变（mtime + 大小）
    /// 就不重读 index-v2.json，省掉每轮的全量读盘 + 解析。
    packages_cache: Mutex<Option<PackageCache>>,
    /// 开机自启状态的缓存秒数。每次都去问 Windows 计划任务太频繁了。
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
            "deskSort": values.desk_sort,
            "hideUninstalled": values.hide_uninstalled,
            "deskOrder": values.desk_order,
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
                if now
                    .duration_since(at)
                    .map(|d| d.as_secs_f32())
                    .unwrap_or(999.0)
                    < 30.0
                {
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
        let mut autostart_changed = false;
        if let Some(v) = patch.get("autostart").and_then(|v| v.as_bool()) {
            settings.autostart = v;
            autostart_changed = true;
            changed = true;
        }
        if let Some(v) = patch.get("deskSort").and_then(|v| v.as_str()) {
            settings.desk_sort = match v {
                "name" => "name",
                "recent" => "recent",
                _ => "custom",
            }
            .to_string();
            changed = true;
        }
        if let Some(v) = patch.get("hideUninstalled").and_then(|v| v.as_bool()) {
            settings.hide_uninstalled = v;
            changed = true;
        }
        if let Some(list) = patch.get("deskOrder").and_then(|v| v.as_array()) {
            settings.desk_order = list
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            changed = true;
        }
        if changed {
            let _ = crate::config::write_settings(&settings);
            if autostart_changed {
                let _ = crate::autostart::set_autostart(settings.autostart);
                if let Ok(mut c) = self.autostart_cache.lock() {
                    *c = None;
                }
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

        let packages_json: Vec<serde_json::Value> = packages.iter().map(package_json).collect();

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
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(60)))
        .ok();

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

    // 查询串一律忽略：现在没有任何接口靠它传参。
    let path = match target.split_once('?') {
        Some((p, _)) => p.to_string(),
        None => target.clone(),
    };
    let path = percent_decode(&path);

    let request = Request {
        method,
        path,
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
            write_status(
                &mut stream,
                405,
                "text/plain; charset=utf-8",
                b"405 Method Not Allowed",
                true,
            )?;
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
    _peer: &str,
    with_body: bool,
) -> std::io::Result<()> {
    let path = request.path.as_str();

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
    if path == "/api/desktop" {
        return write_json(stream, 200, &crate::desktop::catalog_json(&service.root));
    }

    // 管理界面是原生窗口，根路径不再有网页；给个明白话，省得以为连错服务。
    if path == "/" || path == "/index.html" {
        return write_status(
            stream,
            404,
            "text/plain; charset=utf-8",
            "这是 ObtainAPK 局域网仓库。手机端请把 http://<本机地址>:<端口>/ 填进 ObtainAPK 的「F-Droid 仓库」源；管理界面请在本机托盘图标里点「打开管理界面」。".as_bytes(),
            with_body,
        );
    }

    serve_repo_path(stream, service, path, request, with_body)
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
            return write_json(
                stream,
                403,
                &json!({ "error": "改设置只接受来自本机的请求" }),
            );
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

    if path == "/api/open-folder" {
        if !is_loopback(peer) {
            return write_json(
                stream,
                403,
                &json!({ "error": "打开目录只接受来自本机的请求（局域网只读）" }),
            );
        }
        open_in_explorer(&service.root);
        return write_json(
            stream,
            200,
            &json!({ "ok": true, "path": service.root.to_string_lossy() }),
        );
    }

    if path == "/api/desktop/register" {
        if !is_loopback(peer) {
            return write_json(
                stream,
                403,
                &json!({ "error": "登记只接受来自本机的请求（局域网只读）" }),
            );
        }
        let length: usize = request
            .headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if length > 64 * 1024 {
            return write_json(stream, 413, &json!({ "error": "登记信息不能超过 64 KB" }));
        }
        let mut body = vec![0u8; length];
        if !body.is_empty() {
            reader.read_exact(&mut body)?;
        }
        let payload: crate::desktop::RegisterPayload = match serde_json::from_slice(&body) {
            Ok(payload) => payload,
            Err(error) => {
                return write_json(
                    stream,
                    400,
                    &json!({ "ok": false, "error": format!("JSON 解析失败：{error}") }),
                );
            }
        };
        return match crate::desktop::register(&service.root, payload) {
            Ok(value) => write_json(stream, 200, &value),
            Err(error) => write_json(stream, 400, &json!({ "ok": false, "error": error })),
        };
    }

    if path == "/api/desktop/open" {
        if !is_loopback(peer) {
            return write_json(
                stream,
                403,
                &json!({ "error": "打开目录只接受来自本机的请求（局域网只读）" }),
            );
        }
        let length: usize = request
            .headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length.min(64 * 1024)];
        if !body.is_empty() {
            reader.read_exact(&mut body)?;
        }
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let Some(requested) = payload.get("path").and_then(|v| v.as_str()) else {
            return write_json(stream, 400, &json!({ "error": "缺少 path" }));
        };
        return match crate::desktop::allowed_path(&service.root, requested) {
            Some(path) => {
                reveal_path(&path);
                write_json(
                    stream,
                    200,
                    &json!({ "ok": true, "path": path.to_string_lossy() }),
                )
            }
            None => write_json(stream, 403, &json!({ "error": "这个路径不在软件目录里" })),
        };
    }

    if path == "/api/desktop/start" {
        if !is_loopback(peer) {
            return write_json(
                stream,
                403,
                &json!({ "error": "启动程序只接受来自本机的请求" }),
            );
        }
        let length: usize = request
            .headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length.min(64 * 1024)];
        if !body.is_empty() {
            reader.read_exact(&mut body)?;
        }
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let Some(requested) = payload.get("path").and_then(|v| v.as_str()) else {
            return write_json(stream, 400, &json!({ "error": "缺少 path" }));
        };
        return match crate::desktop::allowed_path(&service.root, requested) {
            Some(target) if target.is_file() => {
                use std::os::windows::process::CommandExt;
                let launched = std::process::Command::new(&target)
                    .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                    .spawn()
                    .is_ok();
                if launched {
                    // 进程表刚变过，丢掉 5 秒快照缓存，界面刷新就能看到「运行中」
                    crate::workshop::invalidate();
                    write_json(
                        stream,
                        200,
                        &json!({ "ok": true, "path": target.to_string_lossy() }),
                    )
                } else {
                    write_json(stream, 500, &json!({ "ok": false, "error": "启动失败" }))
                }
            }
            _ => write_json(stream, 403, &json!({ "error": "这个 exe 不在软件目录里" })),
        };
    }

    write_status(
        stream,
        404,
        "text/plain; charset=utf-8",
        b"404 Not Found",
        true,
    )
}

/// 在资源管理器里打开仓库根目录（管理界面「仓库目录 · 打开」用）。
/// 路径固定是服务记录的 root，不接受客户端传路径，不给局域网当成打开任意文件夹的入口。
fn open_in_explorer(path: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("explorer")
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// 软件目录的「定位」：目录直接打开；exe 用 /select 只选中不启动。
pub(crate) fn reveal_path(path: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new("explorer");
    if path.is_file() {
        command.arg(format!("/select,{}", path.display()));
    } else {
        command.arg(path);
    }
    let _ = command.creation_flags(CREATE_NO_WINDOW).spawn();
}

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
        return write_status(
            stream,
            404,
            "text/plain; charset=utf-8",
            b"404 Not Found",
            with_body,
        );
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
        return write_status(
            stream,
            404,
            "text/plain; charset=utf-8",
            b"404 Not Found",
            with_body,
        );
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
        if status == 206 {
            "Partial Content"
        } else {
            "OK"
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// 端到端验证 /api/desktop/register：走完整 HTTP 解析 + 本机校验 + catalog 回写。
    /// 用临时端口，不碰用户正在跑的 8080 服务，也不会触发防火墙提权。
    #[test]
    fn register_via_http_updates_catalog() {
        let root = std::env::temp_dir().join(format!("lanrepo-register-test-{}", rand_id()));
        let desktop = root.join("desktop");
        let _ = std::fs::create_dir_all(&desktop);
        std::fs::write(desktop.join("catalog.json"), r#"{"apps":[]}"#).unwrap();

        let service = Arc::new(RepoService::new(root.clone(), 0, "127.0.0.1"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let svc = Arc::clone(&service);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = handle_client(stream, svc);
        });

        let body = r#"{"id":"api-test","name":"API Test","install":{"dir":"C:\\workshop\\api-test-1.2.3","mainExe":"api-test.exe"},"version":"1.2.3"}"#;
        let mut client = TcpStream::connect(addr).unwrap();
        let request = format!(
            "POST /api/desktop/register HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        client.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        server.join().unwrap();

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let catalog = crate::desktop::catalog_json(&root);
        assert_eq!(catalog["count"], 1);
        assert_eq!(catalog["apps"][0]["id"], "api-test");
        assert_eq!(catalog["apps"][0]["version"], "1.2.3");
    }
}
