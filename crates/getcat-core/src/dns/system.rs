//! Cross-platform OS configured DNS nameserver discovery (Unix `/etc/resolv.conf` and Windows
//! IP Helper `GetAdaptersAddresses`). Used both for reference telemetry when requests use the
//! native OS resolver and for network diagnostics.

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Short cache window so repeated requests do not re-read `/etc/resolv.conf` or call Win32 APIs
/// on every lookup while still picking up network / VPN switches quickly.
const SYSTEM_NS_CACHE_TTL: Duration = Duration::from_secs(5);

static SYSTEM_NS_CACHE: Mutex<Option<(Instant, Vec<IpAddr>)>> = Mutex::new(None);

/// Returns the operating system's currently configured DNS nameserver IP addresses (best-effort).
pub fn system_nameservers() -> Vec<IpAddr> {
    let now = Instant::now();
    {
        let guard = SYSTEM_NS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ref list)) = *guard
            && now.saturating_duration_since(at) < SYSTEM_NS_CACHE_TTL
        {
            return list.clone();
        }
    }
    let servers = read_system_nameservers_uncached();
    {
        let mut guard = SYSTEM_NS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((now, servers.clone()));
    }
    servers
}

fn read_system_nameservers_uncached() -> Vec<IpAddr> {
    #[cfg(unix)]
    {
        if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
            let servers = parse_resolv_conf(&content);
            if !servers.is_empty() {
                return servers;
            }
        }
        Vec::new()
    }
    #[cfg(windows)]
    {
        read_windows_nameservers()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// Parses `nameserver <ip>` lines from a Unix `resolv.conf` file, preserving order and
/// deduplicating entries. Strips IPv6 zone suffixes (`%en0`).
pub fn parse_resolv_conf(content: &str) -> Vec<IpAddr> {
    let mut servers = Vec::new();
    for line in content.lines() {
        let clean = line.split(['#', ';']).next().unwrap_or("").trim();
        let mut parts = clean.split_whitespace();
        if parts.next() == Some("nameserver")
            && let Some(raw_ip) = parts.next()
            && let Ok(ip) = raw_ip.split('%').next().unwrap_or(raw_ip).parse::<IpAddr>()
            && !servers.contains(&ip)
        {
            servers.push(ip);
        }
    }
    servers
}

#[cfg(windows)]
fn read_windows_nameservers() -> Vec<IpAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
        GAA_FLAG_SKIP_UNICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    let flags = GAA_FLAG_SKIP_UNICAST
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_FRIENDLY_NAME;

    let mut buf_len: u32 = 16 * 1024;
    // Allocate as `Vec<u64>` so the buffer is 8-byte aligned for `IP_ADAPTER_ADDRESSES_LH`.
    let mut buf = vec![0u64; (buf_len as usize).div_ceil(std::mem::size_of::<u64>())];
    let mut ret = ERROR_BUFFER_OVERFLOW;

    for _ in 0..3 {
        // SAFETY: `buf` is a valid, 8-byte-aligned writable buffer of at least `buf_len` bytes;
        // `GetAdaptersAddresses` writes adapter structures into it or updates `buf_len` on
        // `ERROR_BUFFER_OVERFLOW`.
        ret = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW {
            buf.resize((buf_len as usize).div_ceil(std::mem::size_of::<u64>()), 0);
            continue;
        }
        break;
    }
    if ret != NO_ERROR {
        return Vec::new();
    }

    let mut servers = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        // SAFETY: `cur` points within `buf` populated by `GetAdaptersAddresses`.
        let adapter = unsafe { &*cur };
        if adapter.OperStatus == IfOperStatusUp {
            let mut dns = adapter.FirstDnsServerAddress;
            while !dns.is_null() {
                // SAFETY: `dns` is a valid linked-list node allocated inside `buf`.
                let entry = unsafe { &*dns };
                let sa = entry.Address.lpSockaddr;
                if !sa.is_null() {
                    // SAFETY: `sa` points to a valid `SOCKADDR` whose family determines the layout.
                    let family = unsafe { (*sa).sa_family };
                    let ip = if family == AF_INET {
                        // SAFETY: `sa_family == AF_INET` guarantees a `SOCKADDR_IN` layout;
                        // `read_unaligned` avoids assuming stricter alignment than `SOCKADDR`.
                        let v4 = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN>()) };
                        // SAFETY: `S_addr` is always valid in the union.
                        let octets = unsafe { v4.sin_addr.S_un.S_addr }.to_ne_bytes();
                        Some(IpAddr::V4(Ipv4Addr::from(octets)))
                    } else if family == AF_INET6 {
                        // SAFETY: `sa_family == AF_INET6` guarantees a `SOCKADDR_IN6` layout;
                        // `read_unaligned` avoids assuming stricter alignment than `SOCKADDR`.
                        let v6 = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN6>()) };
                        // SAFETY: `Byte` is always valid in the union.
                        let octets = unsafe { v6.sin6_addr.u.Byte };
                        let addr = Ipv6Addr::from(octets);
                        // Skip Windows' legacy site-local placeholder DNS addresses
                        // (`fec0:0:0:ffff::1` .. `::3`).
                        let is_placeholder = addr.segments()[0] == 0xfec0
                            && addr.segments()[1] == 0
                            && addr.segments()[2] == 0
                            && addr.segments()[3] == 0xffff;
                        (!is_placeholder).then_some(IpAddr::V6(addr))
                    } else {
                        None
                    };
                    if let Some(ip) = ip
                        && !servers.contains(&ip)
                    {
                        servers.push(ip);
                    }
                }
                dns = entry.Next;
            }
        }
        cur = adapter.Next;
    }
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resolv_conf_and_deduplicates() {
        let conf = "# comment\nnameserver 1.1.1.1\nnameserver fe80::1%en0\nnameserver 1.1.1.1\n";
        let list = parse_resolv_conf(conf);
        assert_eq!(
            list,
            vec![
                "1.1.1.1".parse::<IpAddr>().unwrap(),
                "fe80::1".parse::<IpAddr>().unwrap(),
            ]
        );
    }
}
