//! 外部工具探测。
//!
//! 仓库里 APK 的收包/下架走命令行（`just lan add` / `lanpub add`），
//! 服务端只回答「这台机器上有没有装」。原来网页上传用的子进程执行通道
//! 已经删掉了 —— 管理界面是原生窗口，不做入仓。

use std::path::{Path, PathBuf};

fn candidate_bin(name: &str) -> Option<PathBuf> {
    // PATH 里找。
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(';') {
            if dir.is_empty() {
                continue;
            }
            let candidate = Path::new(dir).join(format!("{name}.exe"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // 用户目录下的本地 bin。
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let local = Path::new(&profile)
            .join(".local")
            .join("bin")
            .join(format!("{name}.exe"));
        if local.is_file() {
            return Some(local);
        }
    }
    None
}

pub fn find_lanpub() -> Option<PathBuf> {
    candidate_bin("lanpub")
}

pub fn find_fdroid() -> Option<PathBuf> {
    candidate_bin("fdroid")
}
