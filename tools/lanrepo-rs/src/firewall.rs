//! Windows 防火墙规则自管：像 LocalSend 一样按端口建入站规则，而不是按程序路径。
//!
//! 系统那个「Windows 安全中心警报」弹窗是按 exe 的**路径 + 内容**识别的：
//! 每次重新构建，二进制内容变了，系统就当成一个新程序，又弹一次「允许访问」。
//! 按端口建规则则跟 exe 无关 —— 规则在，弹窗就永远不会再出现。
//!
//! 规则只开**专用网络** profile（对齐 LocalSend 的网络模型）：
//! 局域网工具不该在公共网络上开门。
//!
//! 策略：启动时检查，规则齐了就什么都不做；缺了才提权补一次（一次 UAC）。
//! 用户拒绝 UAC 时保持安静 —— 系统顶多退回原来的「允许访问」弹窗行为。

use std::os::windows::process::CommandExt;

use windows::core::HSTRING;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// HTTP 服务的入站规则名（TCP，跟随服务端口）。
const RULE_HTTP: &str = "lanrepo-http";
/// mDNS 发现的入站规则名（UDP 5353，固定标准端口）。
const RULE_MDNS: &str = "lanrepo-mdns";
/// mDNS 标准端口，mdns-sd 内部就用它。
const MDNS_PORT: u16 = 5353;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 启动时调一次：确保 HTTP 端口 + mDNS 的专用网络入站规则在位。
///
/// - 规则都在 → 立即返回，零开销；
/// - 缺哪条（或端口变了）→ 一次 UAC 提权把缺的补上，然后轮询确认；
/// - 补失败/用户拒绝 → 打一行日志了事，不重试、不烦人。
pub fn ensure_rules(http_port: u16) {
    let http_ok = rule_exists(RULE_HTTP, http_port);
    let mdns_ok = rule_exists(RULE_MDNS, MDNS_PORT);
    if http_ok && mdns_ok {
        return;
    }

    // 用 & 串接：删旧规则（可能不存在，报错无所谓）→ 建新规则，全部执行。
    // 删了再加而不是 set，这样端口变更也能顺带修正，规则不会越积越多。
    let command = [
        delete_rule(RULE_HTTP),
        delete_rule(RULE_MDNS),
        add_rule(RULE_HTTP, "TCP", http_port),
        add_rule(RULE_MDNS, "UDP", MDNS_PORT),
    ]
    .join(" & ");

    eprintln!("[firewall] 缺少入站规则，请求提权补建（仅此一次）");
    if elevate(&command) {
        // ShellExecuteW 是异步的，等规则真的落地（最多 15 秒）。
        for _ in 0..30 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if rule_exists(RULE_HTTP, http_port) && rule_exists(RULE_MDNS, MDNS_PORT) {
                eprintln!("[firewall] 规则已建好，之后不会再有防火墙弹窗");
                return;
            }
        }
    }
    eprintln!("[firewall] 规则没建起来，局域网访问可能被系统弹窗拦截");
}

/// 查规则：netsh show 对不存在的规则返回非零退出码（输出文案跟系统语言走，
/// 退出码不走），存在再看输出里的端口数字对不对得上 —— 输出编码是 OEM 页，
/// 中文会乱，但端口是 ASCII 数字，用 utf8_lossy 照样能匹配。
fn rule_exists(name: &str, port: u16) -> bool {
    let Ok(output) = std::process::Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={name}"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    output.status.success() && String::from_utf8_lossy(&output.stdout).contains(&port.to_string())
}

fn delete_rule(name: &str) -> String {
    format!(r#"netsh advfirewall firewall delete rule name="{name}""#)
}

/// 专用网络（profile=private）入站放行。
fn add_rule(name: &str, protocol: &str, port: u16) -> String {
    format!(
        r#"netsh advfirewall firewall add rule name="{name}" dir=in action=allow protocol={protocol} localport={port} profile=private"#
    )
}

/// UAC 提权跑一条 cmd（SW_HIDE 不闪黑框）。一次把缺的规则全补上。
fn elevate(command: &str) -> bool {
    unsafe {
        let verb = HSTRING::from("runas");
        let file = HSTRING::from("cmd");
        let params = HSTRING::from(format!("/c {command}"));
        let result = ShellExecuteW(None, &verb, &file, &params, None, SW_HIDE);
        // 返回值 > 32 表示成功拉起了提权进程；<= 32 是各种失败码（含用户取消）。
        (result.0 as isize) > 32
    }
}
