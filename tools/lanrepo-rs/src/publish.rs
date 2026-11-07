//! 把 APK 投进仓库。
//!
//! 优先复用已经装好的 lanpub（它带 aapt 预检：递增/新包/重复/撞车），
//! lanpub 不在 PATH 上时退回 scripts/lan-repo.ps1 的 add 动作（没有预检，只有入仓）。

use std::path::{Path, PathBuf};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

pub const VERDICTS: [&str; 5] = ["递增", "新包", "重复", "撞车", "落后"];

pub struct PublishResult {
    pub ok: bool,
    pub exit_code: i32,
    pub verdict: String,
    pub lines: Vec<String>,
    pub command: String,
}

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
        let local = Path::new(&profile).join(".local").join("bin").join(format!("{name}.exe"));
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

/// aapt 预检要 ANDROID_HOME。托盘启动的进程没有继承终端的环境变量，这里补上。
pub fn ensure_android_home() -> Option<String> {
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(value) = std::env::var(key) {
            if Path::new(&value).is_dir() {
                return Some(value);
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let sdk = Path::new(&local).join("Android").join("Sdk");
        if sdk.is_dir() {
            let path = sdk.to_string_lossy().to_string();
            unsafe {
                std::env::set_var("ANDROID_HOME", &path);
                std::env::set_var("ANDROID_SDK_ROOT", &path);
            }
            return Some(path);
        }
    }
    None
}

/// 从预检输出里挑出结论（最后一行的 -> XXX）。
pub fn parse_verdict(lines: &[String]) -> String {
    for line in lines.iter().rev() {
        if let Some((_, tail)) = line.rsplit_once("->") {
            let tail = tail.trim();
            for verdict in VERDICTS {
                if tail.contains(verdict) {
                    return verdict.to_string();
                }
            }
            if !tail.is_empty() {
                return tail.to_string();
            }
        }
    }
    String::new()
}

/// 起一个子进程跑仓库命令，边跑边把输出喂给 on_line。
/// 上架（publish_apk）和下架（remove_package）共用这条执行通道。
fn run_command<F>(program: &Path, args: &[String], mut on_line: F) -> Result<PublishResult, String>
where
    F: FnMut(String),
{
    // CREATE_NO_WINDOW (0x08000000)：别给后台弹一个控制台窗口出来。
    // CREATE_NEW_PROCESS_GROUP (0x00000200)：让子进程自成组。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("起不来发布命令：{e}"))?;

    // stderr 单独抽一个线程读：Python 版是把 stderr 合并进 stdout 的。
    // 不读的话子进程写满 stderr 管道缓冲区就会阻塞（退出码和输出一起丢）。
    // 这里保持两条流分开读，但用线程同时排空，避免任一条写满管道导致死锁。
    let stderr_handle = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            use std::io::BufRead;
            let reader = std::io::BufReader::new(stderr);
            let mut collected = Vec::new();
            for line in reader.lines() {
                let Ok(line) = line else { break };
                collected.push(line);
            }
            collected
        })
    });

    let mut lines = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        use std::io::BufRead;
        let reader = std::io::BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            lines.push(line.clone());
            on_line(line);
        }
    }
    let status = child.wait().map_err(|e| format!("等发布命令失败：{e}"))?;
    let exit_code = status.code().unwrap_or(-1);

    // stderr 的内容并到 lines 尾部（顺序无所谓，但不能丢）。
    if let Some(handle) = stderr_handle {
        if let Ok(err_lines) = handle.join() {
            for line in err_lines {
                lines.push(line.clone());
                on_line(line);
            }
        }
    }

    Ok(PublishResult {
        ok: exit_code == 0,
        exit_code,
        verdict: parse_verdict(&lines),
        lines,
        command: format!(
            "{} {}",
            program.to_string_lossy(),
            args.join(" ")
        ),
    })
}

/// 把一个 APK 投进仓库，边跑边把输出喂给 on_line。
pub fn publish_apk<F>(root: &Path, apk: &Path, on_line: F) -> Result<PublishResult, String>
where
    F: FnMut(String),
{
    ensure_android_home();

    let (program, args): (PathBuf, Vec<String>) = match find_lanpub() {
        Some(lanpub) => (
            lanpub,
            vec!["add".to_string(), apk.to_string_lossy().to_string()],
        ),
        None => {
            let script = root.join("scripts").join("lan-repo.ps1");
            if !script.is_file() {
                return Err(format!(
                    "找不到 {}，也没有 lanpub 可用",
                    script.to_string_lossy()
                ));
            }
            (
                PathBuf::from("powershell.exe"),
                vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    script.to_string_lossy().to_string(),
                    "-Action".into(),
                    "add".into(),
                    apk.to_string_lossy().to_string(),
                ],
            )
        }
    };

    run_command(&program, &args, on_line)
}

/// 把一个包（所有版本）从仓库下架，边跑边把输出喂给 on_line。
pub fn remove_package<F>(root: &Path, package_id: &str, on_line: F) -> Result<PublishResult, String>
where
    F: FnMut(String),
{
    ensure_android_home();

    let (program, args): (PathBuf, Vec<String>) = match find_lanpub() {
        Some(lanpub) => (
            lanpub,
            vec!["remove".to_string(), package_id.to_string()],
        ),
        None => {
            let script = root.join("scripts").join("lan-repo.ps1");
            if !script.is_file() {
                return Err(format!(
                    "找不到 {}，也没有 lanpub 可用",
                    script.to_string_lossy()
                ));
            }
            (
                PathBuf::from("powershell.exe"),
                vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    script.to_string_lossy().to_string(),
                    "-Action".into(),
                    "remove".into(),
                    package_id.to_string(),
                ],
            )
        }
    };

    run_command(&program, &args, on_line)
}
