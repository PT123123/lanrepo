//! 本机局域网 IPv4 地址。
//!
//! 跟 Python 版同一套判断：只认 192.168 / 10 / 172 三段私有地址，
//! 多个网卡时优先 Wi-Fi（手机通常连的是 Wi-Fi 那张网）。
//!
//! 这里直接调 Win32 的 `GetAdaptersAddresses`，不拉 PowerShell 子进程 ——
//! Python 版每次探测都要起一个 powershell.exe，既慢又占内存。

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IF_OPER_STATUS;
use windows::Win32::Networking::WinSock::{AF_UNSPEC, SOCKADDR_IN};

/// 探测结果缓存时间。界面每 8 秒轮询一次状态，没必要每次都重查。
const TTL: Duration = Duration::from_secs(30);

pub struct LanAddresses {
    inner: Mutex<Cache>,
}

struct Cache {
    ips: Vec<Ipv4Addr>,
    fetched_at: Option<Instant>,
}

impl LanAddresses {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Cache {
                ips: Vec::new(),
                fetched_at: None,
            }),
        }
    }

    pub fn current(&self) -> Vec<Ipv4Addr> {
        let mut cache = match self.inner.lock() {
            Ok(c) => c,
            Err(e) => e.into_inner(),
        };
        if let Some(at) = cache.fetched_at {
            if at.elapsed() < TTL && !cache.ips.is_empty() {
                return cache.ips.clone();
            }
        }
        let ips = probe();
        cache.ips = ips.clone();
        cache.fetched_at = Some(Instant::now());
        ips
    }
}

impl Default for LanAddresses {
    fn default() -> Self {
        Self::new()
    }
}

fn is_private(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 192 && o[1] == 168 || o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1]))
}

/// 探测所有启用中的私有 IPv4，Wi-Fi 优先。
pub fn probe() -> Vec<Ipv4Addr> {
    let Some(adapters) = list_adapters() else {
        return Vec::new();
    };

    // 按「是不是 Wi-Fi」分组：Wi-Fi 的排前面，其余按原顺序。
    let mut wifi: Vec<Ipv4Addr> = Vec::new();
    let mut others: Vec<Ipv4Addr> = Vec::new();

    for adapter in adapters {
        let alias_lower = adapter.friendly_name.to_lowercase();
        let is_wifi = alias_lower.contains("wlan")
            || alias_lower.contains("wi-fi")
            || alias_lower.contains("wifi")
            || alias_lower.contains("wireless");
        for ip in adapter.ips {
            if !is_private(&ip) {
                continue;
            }
            if is_wifi {
                wifi.push(ip);
            } else {
                others.push(ip);
            }
        }
    }

    let mut seen = HashMap::new();
    let mut ordered = Vec::new();
    for ip in wifi.into_iter().chain(others) {
        if seen.insert(ip, ()).is_none() {
            ordered.push(ip);
        }
    }
    ordered
}

struct AdapterInfo {
    friendly_name: String,
    ips: Vec<Ipv4Addr>,
}

/// 把 Win32 的 PWSTR 转成 Rust String（读到 NUL 为止）。
unsafe fn pwstr_to_string(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.as_ptr().add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p.as_ptr(), len))
}

fn list_adapters() -> Option<Vec<AdapterInfo>> {
    unsafe {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        let mut buffer: Vec<u8> = vec![0u8; size as usize];

        // 第一次调用只为拿需要的缓冲区大小（返回 ERROR_BUFFER_OVERFLOW）。
        let _ = GetAdaptersAddresses(
            AF_UNSPEC.0 as u32,
            flags,
            None,
            None,
            &mut size,
        );
        if size == 0 {
            return None;
        }
        buffer.resize(size as usize, 0);

        let ret = GetAdaptersAddresses(
            AF_UNSPEC.0 as u32,
            flags,
            None,
            Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut size,
        );
        if ret != 0 {
            return None;
        }

        let mut adapters = Vec::new();
        let mut current = buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        while !current.is_null() {
            let adapter = &*current;

            // 只要真正 up 的网卡。
            if adapter.OperStatus == IF_OPER_STATUS(1) {
                let name = pwstr_to_string(adapter.FriendlyName);
                let ips = collect_ipv4(adapter);
                if !ips.is_empty() {
                    adapters.push(AdapterInfo {
                        friendly_name: name,
                        ips,
                    });
                }
            }

            current = adapter.Next;
        }
        Some(adapters)
    }
}

unsafe fn collect_ipv4(adapter: &IP_ADAPTER_ADDRESSES_LH) -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let mut unicast = adapter.FirstUnicastAddress;

    while !unicast.is_null() {
        let ua = &*unicast;
        let sockaddr = ua.Address.lpSockaddr;
        if !sockaddr.is_null() {
            // AF_INET = 2
            if (*sockaddr).sa_family.0 == 2 {
                let sin = sockaddr as *const SOCKADDR_IN;
                let addr = (*sin).sin_addr.S_un.S_addr.to_be();
                let ip = Ipv4Addr::from(addr);
                if !ip.is_loopback() && !ip.is_unspecified() {
                    ips.push(ip);
                }
            }
        }
        unicast = ua.Next;
    }
    ips
}
