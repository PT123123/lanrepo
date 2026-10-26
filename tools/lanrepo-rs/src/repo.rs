//! 读仓库索引（index-v2.json），转成界面好用的结构。
//!
//! 索引是 fdroidserver 生成的，字段名照抄 F-Droid v2 schema；这里只做归一化，
//! 不改语义 —— 手机端读的是同一份文件，两边看到的必须一致。

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

/// F-Droid 的多语言字段：可能是字符串，也可能是 {locale: str}。
fn localized(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            for key in ["zh-CN", "zh", "en-US"] {
                if let Some(Value::String(s)) = map.get(key) {
                    return s.clone();
                }
            }
            for v in map.values() {
                if let Value::String(s) = v {
                    return s.clone();
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn icon_name(metadata: &Value) -> Option<String> {
    let icon = metadata.get("icon")?;
    match icon {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            let hit = map
                .get("en-US")
                .filter(|v| v.is_object())
                .or_else(|| map.values().find(|v| v.is_object()))?;
            hit.get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Version {
    #[serde(rename = "versionCode")]
    pub version_code: i64,
    #[serde(rename = "versionName")]
    pub version_name: String,
    pub size: u64,
    pub file: String,
    pub sha256: String,
    pub added: i64,
    pub nativecode: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub categories: Vec<String>,
    pub versions: Vec<Version>,
    pub added: i64,
    #[serde(rename = "lastUpdated")]
    pub last_updated: i64,
}

impl Package {
    pub fn latest(&self) -> Option<&Version> {
        self.versions.first()
    }
}

/// 读 index-v2.json。索引不存在就返回空列表（不是错误，仓库可能还没建）。
pub fn load_packages(root: &Path) -> Vec<Package> {
    let index_file = root.join("repo").join("index-v2.json");
    let Ok(text) = std::fs::read_to_string(&index_file) else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };

    let mut packages = Vec::new();
    let Some(pkg_map) = data.get("packages").and_then(|v| v.as_object()) else {
        return Vec::new();
    };

    for (package_id, package) in pkg_map {
        let metadata = package.get("metadata").cloned().unwrap_or(Value::Null);
        let mut versions = Vec::new();

        if let Some(vmap) = package.get("versions").and_then(|v| v.as_object()) {
            for raw in vmap.values() {
                let manifest = raw.get("manifest").cloned().unwrap_or(Value::Null);
                let file_info = raw.get("file").cloned().unwrap_or(Value::Null);
                versions.push(Version {
                    version_code: manifest
                        .get("versionCode")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0),
                    version_name: manifest
                        .get("versionName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    size: file_info.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                    file: file_info
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    sha256: file_info
                        .get("sha256")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    added: raw
                        .get("added")
                        .and_then(|v| v.as_i64())
                        .or_else(|| metadata.get("added").and_then(|v| v.as_i64()))
                        .unwrap_or(0),
                    nativecode: manifest
                        .get("nativecode")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .map(|c| c.as_str().unwrap_or("").to_string())
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            }
        }
        versions.sort_by(|a, b| b.version_code.cmp(&a.version_code));

        let categories = match metadata.get("categories") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|c| c.as_str().unwrap_or("").to_string())
                .collect(),
            _ => Vec::new(),
        };

        packages.push(Package {
            id: package_id.clone(),
            name: {
                let n = localized(metadata.get("name").unwrap_or(&Value::Null));
                if n.is_empty() {
                    package_id.clone()
                } else {
                    n
                }
            },
            icon: icon_name(&metadata),
            categories,
            versions,
            added: metadata.get("added").and_then(|v| v.as_i64()).unwrap_or(0),
            last_updated: metadata
                .get("lastUpdated")
                .and_then(|v| v.as_i64())
                .unwrap_or(0),
        });
    }

    packages.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    packages
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoStats {
    #[serde(rename = "repoDir")]
    pub repo_dir: String,
    #[serde(rename = "apkCount")]
    pub apk_count: u64,
    #[serde(rename = "totalBytes")]
    pub total_bytes: u64,
    #[serde(rename = "indexUpdated")]
    pub index_updated: Option<String>,
}

/// 仓库目录的粗略统计：APK 数量、体积、索引更新时间。
pub fn repo_stats(root: &Path) -> RepoStats {
    let repo_dir = root.join("repo");
    let mut apk_count = 0u64;
    let mut total_bytes = 0u64;

    if let Ok(entries) = std::fs::read_dir(&repo_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("apk"))
                    .unwrap_or(false)
            {
                apk_count += 1;
                total_bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }

    let index_file = repo_dir.join("index-v2.json");
    let index_updated = std::fs::metadata(&index_file)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| {
            let dt: chrono::DateTime<chrono::Local> = t.into();
            dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });

    RepoStats {
        repo_dir: repo_dir.to_string_lossy().to_string(),
        apk_count,
        total_bytes,
        index_updated,
    }
}
