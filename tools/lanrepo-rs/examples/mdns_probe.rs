//! 自检：用 mdns-sd 的 browse 接口看 `_obtainapk._tcp.local.` 有没有服务在应答。
//!
//! Windows 自带的 `Resolve-DnsName` 不会走 mDNS 的 PTR 查询，
//! 所以只能靠 mDNS 协议自己问一圈。
//!
//! 用法：先起一个 `lanrepo serve`，再跑 `cargo run --example mdns_probe`。

use std::collections::HashMap;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};

fn main() {
    let daemon = ServiceDaemon::new().expect("创建 ServiceDaemon 失败");
    let rx = daemon
        .browse("_obtainapk._tcp.local.")
        .expect("browse 失败");

    let mut found: HashMap<String, String> = HashMap::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);

    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                println!(
                    "发现服务：{}  ->  {}:{}",
                    info.get_fullname(),
                    info.get_addresses()
                        .iter()
                        .next()
                        .map(|a| a.to_string())
                        .unwrap_or_default(),
                    info.get_port()
                );
                found.insert(
                    info.get_fullname().to_string(),
                    format!(
                        "{}:{}",
                        info.get_addresses()
                            .iter()
                            .next()
                            .map(|a| a.to_string())
                            .unwrap_or_default(),
                        info.get_port()
                    ),
                );
            }
            Ok(ServiceEvent::SearchStarted(_)) => {
                println!("搜索已启动");
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    if found.is_empty() {
        println!("结果：没有发现任何 _obtainapk._tcp.local 服务");
        std::process::exit(1);
    }
    println!("结果：发现 {} 个服务", found.len());
}
