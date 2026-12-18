//! Workshop 运行时探测：哪些 exe 正在跑、注册了哪些开机启动项。
//!
//! 只读。不启动、不停止任何进程，也不改任何启动项 —— 这里只回答「现在是什么状态」。
//! 探测结果缓存 5 秒：管理界面会轮询 /api/desktop，不能每次都枚举进程树、
//! 读注册表和跑 schtasks。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// 一个正在运行的进程。
#[derive(Debug, Clone, Serialize)]
pub struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub path: String,
}

/// 一条开机启动项。kind 取 scheduled-task / run-key / startup-folder。
#[derive(Debug, Clone, Serialize)]
pub struct AutoEntry {
    pub kind: String,
    /// 计划任务名、注册表值名或启动文件夹里的快捷方式名。
    pub name: String,
    /// 执行的命令（尽量还原到 exe 路径）。
    pub command: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub processes: Vec<ProcInfo>,
    pub autostart: Vec<AutoEntry>,
}

const CACHE_TTL: Duration = Duration::from_secs(5);

static CACHE: Mutex<Option<(Instant, Snapshot)>> = Mutex::new(None);

/// 取当前快照（带 5 秒缓存）。探测失败时返回空表，不让界面因为一次枚举失败就崩掉。
pub fn snapshot() -> Snapshot {
    let guard = match CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some((at, snap)) = guard.as_ref() {
        if at.elapsed() < CACHE_TTL {
            return snap.clone();
        }
    }
    drop(guard);

    let fresh = Snapshot {
        processes: processes(),
        autostart: autostart_entries(),
    };
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

/// 刚启动/关掉程序后调用：丢掉缓存，让界面下一次查询就拿到真实状态。
pub fn invalidate() {
    if let Ok(mut guard) = CACHE.lock() {
        *guard = None;
    }
}

fn wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 || len as usize > buf.len() {
            return None;
        }
        Some(wide(&buf[..len as usize]))
    }
}

fn processes() -> Vec<ProcInfo> {
    let mut out = Vec::new();
    unsafe {
        let snapshot = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(_) => return out,
        };
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let name = wide(&entry.szExeFile);
            let pid = entry.th32ProcessID;
            out.push(ProcInfo {
                pid,
                name: name.clone(),
                path: process_path(pid).unwrap_or_default(),
            });
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    out
}

/// 把路径规范成可比较的形式：小写 + 统一反斜杠。
pub fn norm(path: &str) -> String {
    path.trim().to_lowercase().replace('/', "\\")
}

fn file_name(path: &str) -> String {
    let normalized = norm(path);
    normalized
        .rsplit('\\')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 某个 exe 正在跑的进程。直接比较完整路径；查询路径失败的进程退回比文件名。
pub fn running_for(exe_path: &str, snap: &Snapshot) -> Vec<ProcInfo> {
    let wanted = norm(exe_path);
    let wanted_name = file_name(exe_path);
    if wanted.is_empty() {
        return Vec::new();
    }
    snap.processes
        .iter()
        .filter(|p| {
            let path = norm(&p.path);
            if !path.is_empty() {
                path == wanted
            } else {
                !wanted_name.is_empty() && norm(&p.name) == wanted_name
            }
        })
        .cloned()
        .collect()
}

/// 一条启动项是否指向这个 exe。命令里带完整路径或光是同名文件都算。
pub fn auto_matches(entry: &AutoEntry, exe_path: &str) -> bool {
    let wanted = norm(exe_path);
    let name = file_name(exe_path);
    if wanted.is_empty() {
        return false;
    }
    let command = norm(&entry.command);
    (command.contains(&wanted) && wanted.len() > 4) || (!name.is_empty() && command.contains(&name))
}

fn autostart_entries() -> Vec<AutoEntry> {
    let mut out = Vec::new();
    out.extend(run_keys());
    out.extend(startup_folder());
    out.extend(scheduled_tasks());
    out
}

fn run_keys() -> Vec<AutoEntry> {
    const KEYS: [(&str, HKEY, &str); 4] = [
        (
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            HKEY_CURRENT_USER,
            "HKCU Run",
        ),
        (
            "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
            HKEY_CURRENT_USER,
            "HKCU RunOnce",
        ),
        (
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            HKEY_LOCAL_MACHINE,
            "HKLM Run",
        ),
        (
            "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
            HKEY_LOCAL_MACHINE,
            "HKLM RunOnce",
        ),
    ];
    let mut out = Vec::new();
    for (subkey, root, label) in KEYS {
        let sub = subkey.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        unsafe {
            let mut handle = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(sub.as_ptr()), None, KEY_READ, &mut handle).is_err() {
                continue;
            }
            let mut index = 0u32;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let mut data_buf = [0u16; 8192];
                let mut data_len = (data_buf.len() * 2) as u32;
                let code = RegEnumValueW(
                    handle,
                    index,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    Some(data_buf.as_mut_ptr() as *mut u8),
                    Some(&mut data_len),
                );
                if code != windows::Win32::Foundation::ERROR_SUCCESS {
                    break;
                }
                index += 1;
                let name = wide(&name_buf[..name_len as usize]);
                let chars = (data_len as usize / 2).min(data_buf.len());
                let command = wide(&data_buf[..chars]);
                if !name.is_empty() && !command.is_empty() {
                    out.push(AutoEntry {
                        kind: "run-key".into(),
                        name: format!("{label}\\{name}"),
                        command,
                        enabled: true,
                    });
                }
            }
            let _ = RegCloseKey(handle);
        }
    }
    out
}

fn startup_folder() -> Vec<AutoEntry> {
    let mut dirs = Vec::new();
    for key in ["APPDATA", "ProgramData"] {
        if let Ok(base) = std::env::var(key) {
            let path = if key == "APPDATA" {
                std::path::Path::new(&base)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            } else {
                std::path::Path::new(&base)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            };
            dirs.push(path);
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let lower = name.to_lowercase();
            if !lower.ends_with(".lnk") && !lower.ends_with(".bat") && !lower.ends_with(".exe") {
                continue;
            }
            out.push(AutoEntry {
                kind: "startup-folder".into(),
                name: name.to_string(),
                command: path.to_string_lossy().to_string(),
                enabled: true,
            });
        }
    }
    out
}

/// 计划任务：借 schtasks 读一次完整清单。COM 接口也能做，但那要在这里复制一整套
/// ITaskService 样板；只读场景下命令行更省事，而且 CREATE_NO_WINDOW 不弹黑框。
fn scheduled_tasks() -> Vec<AutoEntry> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Ok(output) = std::process::Command::new("schtasks")
        .args(["/query", "/fo", "CSV", "/v"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let fields = csv_fields(line);
        if fields.len() < 8 {
            continue;
        }
        let name = fields[0].trim_matches('"').trim();
        if !name.starts_with('\\') {
            continue;
        }
        let status = fields[2].trim_matches('"').trim();
        let command = fields[7].trim_matches('"').trim();
        if command.is_empty() {
            continue;
        }
        let disabled = status.eq_ignore_ascii_case("disabled") || status.contains("已禁用");
        out.push(AutoEntry {
            kind: "scheduled-task".into(),
            name: name.to_string(),
            command: command.to_string(),
            enabled: !disabled,
        });
    }
    out
}

/// 极简 CSV：支持双引号包裹和 `""` 转义，够解析 schtasks 的输出。
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if quoted && chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    quoted = !quoted;
                }
            }
            ',' if !quoted => fields.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    fields.push(current);
    fields
}
