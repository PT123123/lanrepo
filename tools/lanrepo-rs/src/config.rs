//! 配置与路径。
//!
//! 配置放在 `%LOCALAPPDATA%\lanrepo\config.json`，跟 Python 版保持同一个位置，
//! 这样升级后不用重新配。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "lanrepo";
pub const TASK_NAME: &str = "ObtainAPK-LanRepo";
pub const WATCHDOG_TASK_NAME: &str = "ObtainAPK-LanRepo-Watchdog";
pub const WATCHDOG_INTERVAL_MINUTES: u32 = 5;

pub fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 配置根目录（放 config.json 和计划任务的工作目录）。
pub fn config_dir() -> PathBuf {
    local_appdata().join("lanrepo")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// 开机自启的意图。默认开。
    #[serde(default = "default_true")]
    pub autostart: bool,
    /// 电脑端列表排序方式：custom / name / recent。
    #[serde(default = "default_desk_sort")]
    pub desk_sort: String,
    /// 隐藏未部署（仅源码/未找到）的电脑端应用。
    #[serde(default)]
    pub hide_uninstalled: bool,
    /// 自定义排序下各系列（family）的先后顺序。
    #[serde(default)]
    pub desk_order: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_desk_sort() -> String {
    "custom".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autostart: true,
            desk_sort: default_desk_sort(),
            hide_uninstalled: false,
            desk_order: Vec::new(),
        }
    }
}

/// 只改开机自启，保留界面排序等其他设置。
pub fn write_autostart(on: bool) {
    let mut settings = read_settings();
    settings.autostart = on;
    let _ = write_settings(&settings);
}

/// 配置文件里的完整内容。`repo_root` 是历史字段，保留兼容。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ConfigFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_root: Option<PathBuf>,
    #[serde(default)]
    settings: Settings,
}

pub fn read_settings() -> Settings {
    let Ok(text) = std::fs::read_to_string(config_file()) else {
        return Settings::default();
    };
    serde_json::from_str::<ConfigFile>(&text)
        .map(|c| c.settings)
        .unwrap_or_default()
}

pub fn write_settings(settings: &Settings) -> std::io::Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;
    let mut config = std::fs::read_to_string(config_file())
        .ok()
        .and_then(|t| serde_json::from_str::<ConfigFile>(&t).ok())
        .unwrap_or_default();
    config.settings = settings.clone();
    let text = serde_json::to_string_pretty(&config).unwrap_or_default();
    std::fs::write(config_file(), text)
}

/// 仓库根目录。
///
/// 优先级：命令行 `--repo` > 配置文件里的 `repo_root` > 可执行文件往上找的仓库根。
///
/// 最后一条是为了「exe 放在仓库里直接跑」这种用法也能工作 ——
/// exe 在 `<repo>/tools/lanrepo-rs/target/release/lanrepo.exe`，
/// 往上找 4 层能看到 `<repo>` 的特征文件（`scripts/lan-repo.ps1`）。
pub fn resolve_repo_root(explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if let Ok(text) = std::fs::read_to_string(config_file()) {
        if let Ok(config) = serde_json::from_str::<ConfigFile>(&text) {
            if let Some(root) = config.repo_root {
                if root.is_dir() {
                    return root;
                }
            }
        }
    }
    if let Some(found) = find_repo_root_from_exe() {
        return found;
    }
    // 兜底：当前工作目录。
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn find_repo_root_from_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..8 {
        if dir.join("scripts").join("lan-repo.ps1").is_file() {
            return Some(dir);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

pub fn write_repo_root(root: &Path) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut config = std::fs::read_to_string(config_file())
        .ok()
        .and_then(|t| serde_json::from_str::<ConfigFile>(&t).ok())
        .unwrap_or_default();
    config.repo_root = Some(root.to_path_buf());
    if let Ok(text) = serde_json::to_string_pretty(&config) {
        let _ = std::fs::write(config_file(), text);
    }
}
