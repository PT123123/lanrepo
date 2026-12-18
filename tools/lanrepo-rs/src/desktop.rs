//! 电脑端软件目录。
//!
//! 数据来自仓库根下的 `desktop/catalog.json`，跟着仓库走、不编进 exe。
//! 每次请求现读现扫：
//! - 安装目录按 `prefix` 在 `root` 下找版本号最大的文件夹（C:\workshop 的版本化约定）；
//! - 主程序名支持 `{version}` 占位，安装目录里其余 .exe 也一并列出；
//! - 源码目录和构建产物只显示真实存在的部分，找不到就明确标出来。
//!
//! 这里只读文件系统，不执行任何东西。打开目录由 server.rs 校验路径后再走 Explorer。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Default, Deserialize, Serialize)]
struct Catalog {
    #[serde(default)]
    apps: Vec<AppDef>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AppDef {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install: Option<InstallDef>,
    #[serde(default)]
    source: String,
    #[serde(default)]
    outputs: Vec<String>,
    /// 最近一次 deploy 登记的版本。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    version: String,
    /// 最近一次 deploy 登记的主 exe 绝对路径。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    deployed_exe: String,
    /// 最近一次登记时间（UTC，RFC3339）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    registered_at: String,
    /// 保留目录里我们不认识的字段，回写时不丢。
    #[serde(default, flatten)]
    extra: HashMap<String, Value>,
}

#[derive(Debug, Default, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallDef {
    /// 版本化目录的父目录，例如 C:\workshop。
    #[serde(default)]
    root: String,
    /// 目录名前缀，例如 tmop → tmop-0.23.14。
    #[serde(default)]
    prefix: String,
    /// 固定安装目录（没有版本化目录的应用，例如 %LOCALAPPDATA%\Programs\anki-qt）。
    #[serde(default)]
    dir: String,
    /// 主程序文件名，支持 {version} 占位。
    #[serde(default)]
    main_exe: String,
    #[serde(default, flatten)]
    extra: HashMap<String, Value>,
}

/// POST /api/desktop/register 的请求体。所有字段都可选，除了 id —— 没给的保留原值。
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPayload {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub install: Option<InstallDef>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub deployed_exe: String,
}

struct Exe {
    name: String,
    path: PathBuf,
    size: u64,
}

struct ResolvedApp {
    install_dir: Option<PathBuf>,
    version: String,
    exes: Vec<Exe>,
    main: Option<usize>,
    source: Option<PathBuf>,
    outputs: Vec<Exe>,
}

fn catalog_file(root: &Path) -> PathBuf {
    root.join("desktop").join("catalog.json")
}

fn load_catalog(root: &Path) -> Result<Catalog, String> {
    let path = catalog_file(root);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("读不到 {}：{e}", path.to_string_lossy()))?;
    serde_json::from_str::<Catalog>(&text)
        .map_err(|e| format!("{} 解析失败：{e}", path.to_string_lossy()))
}

/// 展开 %USERPROFILE% / %LOCALAPPDATA% 这类环境变量；不认识的变量原样保留。
fn expand(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        match tail.find('%') {
            Some(end) => {
                let key = &tail[..end];
                match std::env::var(key) {
                    Ok(value) if !value.is_empty() => out.push_str(&value),
                    _ => {
                        out.push('%');
                        out.push_str(key);
                        out.push('%');
                    }
                }
                rest = &tail[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn existing_dir(raw: &str) -> Option<PathBuf> {
    if raw.trim().is_empty() {
        return None;
    }
    let path = PathBuf::from(expand(raw));
    path.is_dir().then_some(path)
}

/// 从 `Flowtary-1.3.50` 里取出 `(1, 3, 50)` 和 `"1.3.50"`。
fn parse_trailing_version(name: &str, prefix: &str) -> Option<(Vec<u64>, String)> {
    let head = name.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = name[prefix.len()..].trim_start_matches(['-', '_', ' ', '.']);
    let raw: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let raw = raw.trim_end_matches('.');
    if raw.is_empty() {
        return None;
    }
    let parts: Option<Vec<u64>> = raw
        .split('.')
        .map(|part| {
            if part.is_empty() {
                Some(0)
            } else {
                part.parse::<u64>().ok()
            }
        })
        .collect();
    Some((parts?, raw.to_string()))
}

fn compare_versions(a: &[u64], b: &[u64]) -> Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let left = a.get(i).copied().unwrap_or(0);
        let right = b.get(i).copied().unwrap_or(0);
        match left.cmp(&right) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

/// 在 root 下找 `<prefix>-<版本>`，取版本号最大的一份；没有版本号时退回同名目录。
fn latest_install(root: &Path, prefix: &str) -> Option<(PathBuf, String)> {
    if prefix.trim().is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(root).ok()?;
    let mut best: Option<(Vec<u64>, String, PathBuf)> = None;
    let mut bare: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(prefix) {
            bare = Some(path);
            continue;
        }
        let Some((nums, version)) = parse_trailing_version(name, prefix) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some((current, _, _)) => compare_versions(&nums, current) == Ordering::Greater,
        };
        if better {
            best = Some((nums, version, path));
        }
    }
    best.map(|(_, version, path)| (path, version))
        .or_else(|| bare.map(|path| (path, String::new())))
}

fn list_exes(dir: &Path) -> Vec<Exe> {
    let mut exes = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return exes;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        if !is_exe {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        exes.push(Exe {
            name: name.to_string(),
            path,
            size,
        });
    }
    exes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    exes
}

/// 主程序优先精确匹配 `mainExe`（`{version}` 已替换），匹配不到就不猜。
fn main_index(exes: &[Exe], main_exe: &str, version: &str) -> Option<usize> {
    if exes.is_empty() {
        return None;
    }
    if main_exe.trim().is_empty() {
        return Some(0);
    }
    let wanted = main_exe.replace("{version}", version);
    let wanted_stem = wanted
        .strip_suffix(".exe")
        .or_else(|| wanted.strip_suffix(".EXE"))
        .unwrap_or(&wanted);
    exes.iter()
        .position(|e| e.name.eq_ignore_ascii_case(&wanted))
        .or_else(|| {
            exes.iter().position(|e| {
                let stem = e
                    .name
                    .strip_suffix(".exe")
                    .or_else(|| e.name.strip_suffix(".EXE"))
                    .unwrap_or(&e.name);
                stem.eq_ignore_ascii_case(wanted_stem)
            })
        })
}

fn collect_outputs(source: &Path, outputs: &[String]) -> Vec<Exe> {
    let mut found = Vec::new();
    for raw in outputs {
        let rel = expand(raw);
        if rel.trim().is_empty() {
            continue;
        }
        let candidate = Path::new(&rel);
        let path = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            source.join(candidate)
        };
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        found.push(Exe {
            name: name.to_string(),
            path,
            size,
        });
    }
    found
}

fn resolve(app: &AppDef) -> ResolvedApp {
    let (install_dir, version) = match app.install.as_ref() {
        Some(install) if !install.dir.trim().is_empty() => {
            (existing_dir(&install.dir), String::new())
        }
        Some(install) => match existing_dir(&install.root) {
            Some(root) => match latest_install(&root, &install.prefix) {
                Some((dir, version)) => (Some(dir), version),
                None => (None, String::new()),
            },
            None => (None, String::new()),
        },
        None => (None, String::new()),
    };

    let exes = install_dir
        .as_ref()
        .map(|dir| list_exes(dir))
        .unwrap_or_default();
    let main = app
        .install
        .as_ref()
        .and_then(|install| main_index(&exes, &install.main_exe, &version));
    let source = existing_dir(&app.source);
    let outputs = source
        .as_ref()
        .map(|dir| collect_outputs(dir, &app.outputs))
        .unwrap_or_default();

    ResolvedApp {
        install_dir,
        version,
        exes,
        main,
        source,
        outputs,
    }
}

fn exe_json(exe: &Exe, main: bool, snap: &crate::workshop::Snapshot) -> Value {
    let path = exe.path.to_string_lossy().to_string();
    let processes = crate::workshop::running_for(&path, snap);
    let running = !processes.is_empty();
    let proc_json: Vec<Value> = processes
        .iter()
        .map(|p| json!({ "pid": p.pid, "name": p.name, "path": p.path }))
        .collect();
    json!({
        "name": exe.name,
        "path": path,
        "size": exe.size,
        "main": main,
        "running": running,
        "processes": proc_json,
    })
}

fn app_json(app: &AppDef, resolved: &ResolvedApp, snap: &crate::workshop::Snapshot) -> Value {
    let status = if !resolved.exes.is_empty() {
        "installed"
    } else if resolved.source.is_some() {
        "source"
    } else {
        "missing"
    };
    let exes: Vec<Value> = resolved
        .exes
        .iter()
        .enumerate()
        .map(|(i, exe)| exe_json(exe, Some(i) == resolved.main, snap))
        .collect();
    let main_exe = resolved
        .main
        .and_then(|i| resolved.exes.get(i))
        .map(|exe| exe.path.to_string_lossy().to_string());
    let outputs: Vec<Value> = resolved
        .outputs
        .iter()
        .map(|e| exe_json(e, false, snap))
        .collect();

    let exe_paths: Vec<String> = resolved
        .exes
        .iter()
        .map(|exe| exe.path.to_string_lossy().to_string())
        .chain(std::iter::once(app.deployed_exe.clone()))
        .filter(|p| !p.is_empty())
        .collect();
    let running = exe_paths
        .iter()
        .any(|p| !crate::workshop::running_for(p, snap).is_empty());
    let app_key = app.name.to_lowercase();
    let autostart: Vec<Value> = snap
        .autostart
        .iter()
        .filter(|entry| {
            exe_paths
                .iter()
                .any(|p| crate::workshop::auto_matches(entry, p))
                || (!app_key.is_empty()
                    && (crate::workshop::norm(&entry.name).contains(&app_key)
                        || crate::workshop::norm(&entry.command).contains(&app_key)))
        })
        .map(|entry| {
            json!({
                "kind": entry.kind,
                "name": entry.name,
                "command": entry.command,
                "enabled": entry.enabled,
            })
        })
        .collect();
    let version = if resolved.version.is_empty() {
        app.version.clone()
    } else {
        resolved.version.clone()
    };
    let main_exe_path = main_exe.clone().unwrap_or_else(|| app.deployed_exe.clone());

    json!({
        "id": app.id,
        "name": app.name,
        "description": app.description,
        "tags": app.tags,
        "repo": app.repo,
        "status": status,
        "version": version,
        "installDir": resolved.install_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
        "mainExe": main_exe.clone(),
        "deployedExe": app.deployed_exe,
        "registeredAt": app.registered_at,
        "exes": exes,
        "source": resolved.source.as_ref().map(|p| p.to_string_lossy().to_string()),
        "outputs": outputs,
        "running": running,
        "pid": if running {
            exe_paths.iter()
                .flat_map(|p| crate::workshop::running_for(p, snap))
                .map(|p| p.pid)
                .collect::<Vec<_>>()
        } else { Vec::new() },
        "autostart": autostart,
        "mainExePath": main_exe_path,
    })
}

/// `Flowtary-1.3.50` → (`Flowtary`, `1.3.50`)；没有版本尾缀时原样返回。
fn split_versioned_name(name: &str) -> (String, String) {
    if let Some(pos) = name.rfind(['-', '_']) {
        let tail = &name[pos + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return (name[..pos].to_string(), tail.to_string());
        }
    }
    (name.to_string(), String::new())
}

/// 把一次 deploy 的信息登记进 catalog（有则更新，无则新增）。
///
/// 只写 `desktop/catalog.json`，不碰源码、不碰 GitHub、不动任何正在运行的程序。
/// 先写临时文件再 rename，避免服务正好读到写了一半的 JSON。
pub fn register(root: &Path, payload: RegisterPayload) -> Result<Value, String> {
    let id = payload.id.trim();
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err("id 只能包含字母、数字、-、_、.".to_string());
    }

    let mut catalog = load_catalog(root).unwrap_or_default();
    let found = catalog
        .apps
        .iter()
        .position(|app| app.id.eq_ignore_ascii_case(id));
    let mut app = found
        .and_then(|i| catalog.apps.get(i).cloned())
        .unwrap_or_else(|| AppDef {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            tags: Vec::new(),
            repo: String::new(),
            install: None,
            source: String::new(),
            outputs: Vec::new(),
            version: String::new(),
            deployed_exe: String::new(),
            registered_at: String::new(),
            extra: HashMap::new(),
        });

    if !payload.name.trim().is_empty() {
        app.name = payload.name.trim().to_string();
    }
    if !payload.description.trim().is_empty() {
        app.description = payload.description.trim().to_string();
    }
    if !payload.tags.is_empty() {
        app.tags = payload.tags;
    }
    if !payload.repo.trim().is_empty() {
        app.repo = payload.repo.trim().to_string();
    }
    if !payload.source.trim().is_empty() {
        app.source = payload.source.trim().to_string();
    }
    if !payload.outputs.is_empty() {
        app.outputs = payload.outputs;
    }
    if !payload.version.trim().is_empty() {
        app.version = payload.version.trim().to_string();
    }
    if !payload.deployed_exe.trim().is_empty() {
        app.deployed_exe = payload.deployed_exe.trim().to_string();
    }

    let mut detected_version = String::new();
    if let Some(incoming) = payload.install {
        let mut install = app.install.clone().unwrap_or_default();
        if !incoming.root.trim().is_empty() {
            install.root = incoming.root;
        }
        if !incoming.prefix.trim().is_empty() {
            install.prefix = incoming.prefix;
        }
        if !incoming.main_exe.trim().is_empty() {
            install.main_exe = incoming.main_exe;
        }
        if !incoming.dir.trim().is_empty() {
            let dir = PathBuf::from(incoming.dir);
            if let Some(parent) = dir.parent() {
                install.root = parent.to_string_lossy().to_string();
            }
            if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                let (prefix, version) = split_versioned_name(name);
                install.prefix = prefix;
                detected_version = version;
            }
            install.dir = dir.to_string_lossy().to_string();
            if install.main_exe.trim().is_empty() {
                if let Some(exe_name) = Path::new(&app.deployed_exe)
                    .file_name()
                    .and_then(|n| n.to_str())
                {
                    install.main_exe = exe_name.to_string();
                } else {
                    let exes = list_exes(&dir);
                    if let Some(exe) = exes.first() {
                        install.main_exe = exe.name.clone();
                    }
                }
            }
        }
        // 没显式给 dir 的旧条目，不要在这里把它清掉。
        app.install = Some(install);
    }
    if app.version.trim().is_empty() && !detected_version.is_empty() {
        app.version = detected_version;
    }

    app.registered_at = chrono::Utc::now().to_rfc3339();

    match found {
        Some(i) => catalog.apps[i] = app.clone(),
        None => catalog.apps.push(app.clone()),
    }

    let file = catalog_file(root);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = file.with_extension(format!("json.tmp-{}", std::process::id()));
    let text =
        serde_json::to_string_pretty(&catalog).map_err(|e| format!("序列化 catalog 失败：{e}"))?;
    std::fs::write(&tmp, text).map_err(|e| format!("写临时文件失败：{e}"))?;
    if let Err(e) = std::fs::rename(&tmp, &file) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写回 catalog 失败：{e}"));
    }

    Ok(json!({
        "ok": true,
        "action": if found.is_some() { "updated" } else { "created" },
        "id": app.id,
        "name": app.name,
        "version": app.version,
        "installDir": app.install.as_ref().map(|i| i.dir.clone()).unwrap_or_default(),
        "mainExe": app.deployed_exe,
        "catalog": file.to_string_lossy(),
    }))
}

/// GET /api/desktop：软件目录 + 每项的安装目录、可执行文件、源码目录和构建产物。
pub fn catalog_json(root: &Path) -> Value {
    let path = catalog_file(root);
    let catalog = match load_catalog(root) {
        Ok(catalog) => catalog,
        Err(error) => {
            return json!({
                "catalog": path.to_string_lossy(),
                "found": path.is_file(),
                "count": 0,
                "installed": 0,
                "apps": [],
                "error": error,
            });
        }
    };

    let snap = crate::workshop::snapshot();
    let apps: Vec<Value> = catalog
        .apps
        .iter()
        .map(|app| app_json(app, &resolve(app), &snap))
        .collect();
    let installed = apps
        .iter()
        .filter(|app| app.get("status").and_then(|v| v.as_str()) == Some("installed"))
        .count();
    let running = apps
        .iter()
        .filter(|app| app.get("running").and_then(|v| v.as_bool()) == Some(true))
        .count();

    json!({
        "catalog": path.to_string_lossy(),
        "found": true,
        "count": apps.len(),
        "installed": installed,
        "running": running,
        "apps": apps,
    })
}

/// 客户端请求打开的路径必须正好是目录里列出的某一项（安装目录、exe、源码或构建产物）。
/// 返回磁盘上的原始路径，供 Explorer 使用。
pub fn allowed_path(root: &Path, requested: &str) -> Option<PathBuf> {
    let requested_path = PathBuf::from(expand(requested));
    let requested_canon = std::fs::canonicalize(&requested_path).ok()?;
    let catalog = load_catalog(root).ok()?;
    for app in &catalog.apps {
        let resolved = resolve(app);
        let candidates = resolved
            .install_dir
            .into_iter()
            .chain(resolved.exes.into_iter().map(|e| e.path))
            .chain(resolved.source)
            .chain(resolved.outputs.into_iter().map(|e| e.path));
        for candidate in candidates {
            if let Ok(canon) = std::fs::canonicalize(&candidate) {
                if canon == requested_canon {
                    return Some(candidate);
                }
            }
        }
    }
    None
}
