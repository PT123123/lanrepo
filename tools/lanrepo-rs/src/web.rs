//! Web 管理界面的静态资源。
//!
//! 两级查找：
//!
//! 1. **磁盘** —— exe 旁边的 `web/` 目录，或者源码树里的 `tools/lanrepo-rs/web/`。
//!    找到了就用磁盘上的，这样改前端不用重新编译。
//! 2. **内置** —— 编译期用 `include_str!` 打进 exe 的那三份文件。
//!    `cargo install` 只装 exe、不带 `web/` 目录，装到 PATH 上的那份
//!    必须靠内置兜底，否则管理界面整个是 404。
//!
//! 内置的那份是编译那一刻的快照，改了前端记得重新 `cargo install`。

use std::path::PathBuf;

/// 内置的前端文件。键是相对路径，值是文件内容。
const EMBEDDED: &[(&str, &[u8])] = &[
    ("index.html", include_bytes!("../web/index.html")),
    ("app.js", include_bytes!("../web/app.js")),
    ("style.css", include_bytes!("../web/style.css")),
    ("logo.png", include_bytes!("../web/logo.png")),
];

/// 磁盘上找到的前端目录。找不到返回 None。
pub fn web_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();

    if let Some(exe) = &exe {
        // exe 同级 / web/
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("web");
            if candidate.join("index.html").is_file() {
                return Some(candidate);
            }
        }
        // 源码树布局：tools/lanrepo-rs/target/release/lanrepo.exe → 上溯找 web/
        let mut dir = exe.parent().map(|p| p.to_path_buf());
        for _ in 0..6 {
            let Some(current) = dir else { break };
            let candidate = current.join("web");
            if candidate.join("index.html").is_file() {
                return Some(candidate);
            }
            dir = current.parent().map(|p| p.to_path_buf());
        }
    }

    // 从仓库根找：tools/lanrepo-rs/web/
    let repo_root = crate::config::resolve_repo_root(None);
    let candidate = repo_root.join("tools").join("lanrepo-rs").join("web");
    if candidate.join("index.html").is_file() {
        return Some(candidate);
    }

    None
}

/// 取一份前端文件的内容：磁盘优先，内置兜底。
pub fn read_asset(relative: &str) -> Option<Vec<u8>> {
    if let Some(dir) = web_dir() {
        let path = dir.join(relative);
        if path.is_file() {
            if let Ok(bytes) = std::fs::read(&path) {
                return Some(bytes);
            }
        }
    }
    EMBEDDED
        .iter()
        .find(|(name, _)| *name == relative)
        .map(|(_, body)| body.to_vec())
}
