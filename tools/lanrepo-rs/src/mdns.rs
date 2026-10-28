//! mDNS 广播：告诉手机「这个 IP 上有仓库」。
//!
//! Python 版是拉起 `scripts/mdns-responder.ps1`（一个常驻的 powershell.exe，
//! 每个约 15 MB）。这里用 `mdns-sd` crate 在进程内直接实现，
//! 省掉那几十 MB，也不用管子进程的生死。

use std::net::Ipv4Addr;

use mdns_sd::{ServiceDaemon, ServiceInfo};

pub struct MdnsAdvertiser {
    daemon: Option<ServiceDaemon>,
    full_name: Option<String>,
    address: Option<Ipv4Addr>,
}

impl MdnsAdvertiser {
    pub fn new() -> Self {
        Self {
            daemon: None,
            full_name: None,
            address: None,
        }
    }

    pub fn running(&self) -> bool {
        self.daemon.is_some()
    }

    pub fn address(&self) -> Option<Ipv4Addr> {
        self.address
    }

    /// 在指定地址上广播 `_obtainapk._tcp.local`。
    pub fn start(&mut self, address: Ipv4Addr, port: u16) -> bool {
        if self.daemon.is_some() && self.address == Some(address) {
            return true;
        }
        self.stop();

        let daemon = match ServiceDaemon::new() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("[mdns] ServiceDaemon 创建失败：{e}");
                return false;
            }
        };

        let properties: [(&str, &str); 1] = [("path", "/")];
        // instance 名必须以 ".local." 结尾，否则 mdns-sd 直接拒绝：
        // "Hostname must end with '.local.': lanrepo"
        let info = match ServiceInfo::new(
            "_obtainapk._tcp.local.",
            "ObtainAPK 局域网仓库",
            "lanrepo.local.",
            &address.to_string(),
            port,
            &properties[..],
        ) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("[mdns] ServiceInfo 创建失败：{e}");
                return false;
            }
        };

        let full_name = info.get_fullname().to_string();
        if let Err(e) = daemon.register(info) {
            eprintln!("[mdns] 注册服务失败：{e}");
            return false;
        }

        // ServiceDaemon 自己带后台线程，主线程不用管。
        // 这里只把它 hold 住，drop 时自动 shutdown。
        self.daemon = Some(daemon);
        self.full_name = Some(full_name);
        self.address = Some(address);
        true
    }

    pub fn stop(&mut self) {
        if let (Some(daemon), Some(name)) = (self.daemon.take(), self.full_name.take()) {
            let _ = daemon.unregister(&name);
            let _ = daemon.shutdown();
        }
        self.address = None;
    }
}

impl Default for MdnsAdvertiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        self.stop();
    }
}
