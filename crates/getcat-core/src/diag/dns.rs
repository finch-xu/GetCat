//! Pure-Rust RFC 1035 DNS wire client and OS system resolver inspection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

const DNS_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_COMPRESSION_JUMPS: usize = 16;

static NEXT_TX_ID: AtomicU16 = AtomicU16::new(0x1a2b);

/// Supported DNS record types for deep inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DnsRecordType {
    A,
    Aaaa,
    Cname,
    Https,
    Txt,
    Mx,
    Ns,
    Soa,
    Caa,
    Ptr,
    Other(u16),
}

impl DnsRecordType {
    pub fn qtype(self) -> u16 {
        match self {
            DnsRecordType::A => 1,
            DnsRecordType::Ns => 2,
            DnsRecordType::Cname => 5,
            DnsRecordType::Soa => 6,
            DnsRecordType::Ptr => 12,
            DnsRecordType::Mx => 15,
            DnsRecordType::Txt => 16,
            DnsRecordType::Aaaa => 28,
            DnsRecordType::Https => 65,
            DnsRecordType::Caa => 257,
            DnsRecordType::Other(v) => v,
        }
    }

    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => DnsRecordType::A,
            2 => DnsRecordType::Ns,
            5 => DnsRecordType::Cname,
            6 => DnsRecordType::Soa,
            12 => DnsRecordType::Ptr,
            15 => DnsRecordType::Mx,
            16 => DnsRecordType::Txt,
            28 => DnsRecordType::Aaaa,
            65 => DnsRecordType::Https,
            257 => DnsRecordType::Caa,
            other => DnsRecordType::Other(other),
        }
    }

    pub fn label(self) -> String {
        match self {
            DnsRecordType::A => "A".into(),
            DnsRecordType::Aaaa => "AAAA".into(),
            DnsRecordType::Cname => "CNAME".into(),
            DnsRecordType::Https => "HTTPS".into(),
            DnsRecordType::Txt => "TXT".into(),
            DnsRecordType::Mx => "MX".into(),
            DnsRecordType::Ns => "NS".into(),
            DnsRecordType::Soa => "SOA".into(),
            DnsRecordType::Caa => "CAA".into(),
            DnsRecordType::Ptr => "PTR".into(),
            DnsRecordType::Other(v) => format!("TYPE{v}"),
        }
    }
}

/// One parsed DNS resource record from an answer section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub record_type: DnsRecordType,
    pub name: String,
    pub value: String,
    pub ttl: u32,
}

/// Complete DNS diagnostic snapshot (OS lookup + wire records + public DNS comparison).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DnsReport {
    /// Addresses returned by the OS native resolver (`getaddrinfo`).
    pub system_ips: Vec<IpAddr>,
    pub system_elapsed: Duration,
    pub system_error: Option<String>,
    /// System DNS server IPs detected from OS configuration (e.g. `/etc/resolv.conf`).
    pub system_servers: Vec<IpAddr>,
    /// Detailed resource records fetched via wire DNS query.
    pub records: Vec<DnsRecord>,
    /// Server address that answered the detailed wire queries.
    pub records_source: Option<String>,
    /// Public DNS server queried for split-DNS / hijacking comparison.
    pub public_dns_server: String,
    pub public_ips: Vec<IpAddr>,
    pub public_elapsed: Option<Duration>,
    pub public_error: Option<String>,
}

/// Resolve using the OS native resolver (honors `/etc/hosts`, VPN split-DNS, and system caches).
pub async fn lookup_system(host: &str, port: u16) -> (Vec<IpAddr>, Duration, Option<String>) {
    let started = Instant::now();
    match tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(addrs)) => {
            let mut ips = Vec::new();
            for addr in addrs {
                let ip = addr.ip();
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            (ips, started.elapsed(), None)
        }
        Ok(Err(e)) => (Vec::new(), started.elapsed(), Some(e.to_string())),
        Err(_) => (
            Vec::new(),
            started.elapsed(),
            Some("DNS lookup timed out".to_string()),
        ),
    }
}

/// Read configured nameservers from `/etc/resolv.conf` on Unix hosts.
pub fn system_nameservers() -> Vec<IpAddr> {
    #[cfg(unix)]
    {
        if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
            let servers = parse_resolv_conf(&content);
            if !servers.is_empty() {
                return servers;
            }
        }
    }
    Vec::new()
}

pub fn parse_resolv_conf(content: &str) -> Vec<IpAddr> {
    let mut servers = Vec::new();
    for line in content.lines() {
        let clean = line.split(['#', ';']).next().unwrap_or("").trim();
        let mut parts = clean.split_whitespace();
        if parts.next() == Some("nameserver")
            && let Some(raw_ip) = parts.next()
            // Strip IPv6 zone suffixes like `%en0` that `IpAddr::parse` rejects.
            && let Ok(ip) = raw_ip.split('%').next().unwrap_or(raw_ip).parse::<IpAddr>()
            && !servers.contains(&ip)
        {
            servers.push(ip);
        }
    }
    servers
}

/// Build the reverse-DNS domain (`in-addr.arpa` / `ip6.arpa`) for an IP address.
pub fn reverse_ptr_name(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa")
        }
        IpAddr::V6(v6) => {
            let mut out = String::with_capacity(72);
            for byte in v6.octets().iter().rev() {
                let lo = byte & 0x0f;
                let hi = (byte >> 4) & 0x0f;
                out.push_str(&format!("{lo:x}.{hi:x}."));
            }
            out.push_str("ip6.arpa");
            out
        }
    }
}

/// Perform an async reverse DNS (PTR) lookup for a single IP address.
pub async fn lookup_ptr(ip: IpAddr, server: Option<SocketAddr>) -> Option<String> {
    if ip.is_loopback() {
        return Some("localhost".to_string());
    }
    let server = server.or_else(|| {
        system_nameservers()
            .into_iter()
            .next()
            .map(|s| SocketAddr::new(s, 53))
    })?;
    let name = reverse_ptr_name(ip);
    let records = query_udp_or_tcp(server, &name, DnsRecordType::Ptr, DNS_TIMEOUT)
        .await
        .ok()?;
    records
        .into_iter()
        .find(|r| r.record_type == DnsRecordType::Ptr)
        .map(|r| r.value)
}

/// Fetch deep DNS records (A/AAAA/CNAME/HTTPS/TXT/MX/NS/SOA/CAA) and compare against public DNS.
pub async fn enrich_dns_report(
    mut report: DnsReport,
    host: &str,
    ip_literal: Option<IpAddr>,
    resolve_ptr: bool,
) -> DnsReport {
    let sys_servers = system_nameservers();
    report.system_servers = sys_servers.clone();

    let public_addr: Option<SocketAddr> = report
        .public_dns_server
        .trim()
        .parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, 53));

    if let Some(ip) = ip_literal {
        if ip.is_loopback() {
            report.records.push(DnsRecord {
                record_type: DnsRecordType::Ptr,
                name: reverse_ptr_name(ip),
                value: "localhost".to_string(),
                ttl: 0,
            });
            report.records_source = Some("local".to_string());
            return report;
        }
        if resolve_ptr
            && let Some(server) = sys_servers
                .first()
                .map(|s| SocketAddr::new(*s, 53))
                .or(public_addr)
        {
            report.records_source = Some(server.ip().to_string());
            if let Ok(recs) = query_udp_or_tcp(
                server,
                &reverse_ptr_name(ip),
                DnsRecordType::Ptr,
                DNS_TIMEOUT,
            )
            .await
            {
                report.records.extend(recs);
            }
        }
        return report;
    }

    let primary_server = sys_servers
        .first()
        .map(|s| SocketAddr::new(*s, 53))
        .or(public_addr);

    if let Some(server) = primary_server {
        report.records_source = Some(server.ip().to_string());
        let types = [
            DnsRecordType::A,
            DnsRecordType::Aaaa,
            DnsRecordType::Cname,
            DnsRecordType::Https,
            DnsRecordType::Ns,
            DnsRecordType::Mx,
            DnsRecordType::Txt,
            DnsRecordType::Caa,
            DnsRecordType::Soa,
        ];
        let futures = types
            .into_iter()
            .map(|ty| query_udp_or_tcp(server, host, ty, DNS_TIMEOUT));
        let results = futures::future::join_all(futures).await;
        for res in results.into_iter().flatten() {
            for rec in res {
                if !report.records.contains(&rec) {
                    report.records.push(rec);
                }
            }
        }
    }

    if let Some(pub_srv) = public_addr {
        let started = Instant::now();
        let (a_res, aaaa_res) = tokio::join!(
            query_udp_or_tcp(pub_srv, host, DnsRecordType::A, DNS_TIMEOUT),
            query_udp_or_tcp(pub_srv, host, DnsRecordType::Aaaa, DNS_TIMEOUT),
        );
        report.public_elapsed = Some(started.elapsed());
        let mut pub_ips = Vec::new();
        let mut first_err = None;
        for res in [a_res, aaaa_res] {
            match res {
                Ok(recs) => {
                    for rec in recs {
                        if matches!(rec.record_type, DnsRecordType::A | DnsRecordType::Aaaa)
                            && let Ok(ip) = rec.value.parse::<IpAddr>()
                            && !pub_ips.contains(&ip)
                        {
                            pub_ips.push(ip);
                        }
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        report.public_ips = pub_ips;
        if report.public_ips.is_empty() {
            report.public_error = first_err;
        }
    }

    report
}

/// Encode a standard recursive RFC 1035 DNS query packet.
pub fn encode_query(tx_id: u16, qname: &str, qtype: DnsRecordType) -> Result<Vec<u8>, String> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    // Standard query with RD (Recursion Desired) = 1.
    pkt.extend_from_slice(&0x0100u16.to_be_bytes());
    // QDCOUNT = 1, ANCOUNT = 0, NSCOUNT = 0, ARCOUNT = 0.
    pkt.extend_from_slice(&1u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    let trimmed = qname.trim_end_matches('.');
    if trimmed.is_empty() {
        return Err("empty DNS query name".to_string());
    }
    for label in trimmed.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err(format!("invalid DNS label: {label}"));
        }
        pkt.push(bytes.len() as u8);
        pkt.extend_from_slice(bytes);
    }
    pkt.push(0); // Root label terminator.
    pkt.extend_from_slice(&qtype.qtype().to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN.
    Ok(pkt)
}

/// Parsed DNS wire response with truncation flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedDns {
    pub truncated: bool,
    pub rcode: u8,
    pub answers: Vec<DnsRecord>,
}

/// Safely decode an RFC 1035 DNS response packet with strict bounds and pointer-loop checks.
pub fn decode_response(buf: &[u8], expected_tx_id: u16) -> Result<DecodedDns, String> {
    if buf.len() < 12 {
        return Err("DNS packet shorter than 12-byte header".to_string());
    }
    let tx_id = u16::from_be_bytes([buf[0], buf[1]]);
    if tx_id != expected_tx_id {
        return Err("DNS transaction ID mismatch".to_string());
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    let truncated = (flags & 0x0200) != 0;
    let rcode = (flags & 0x000f) as u8;
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;

    let mut pos = 12;
    for _ in 0..qdcount {
        let (_, next) = read_name(buf, pos)?;
        pos = next
            .checked_add(4)
            .filter(|&p| p <= buf.len())
            .ok_or_else(|| "truncated DNS question".to_string())?;
    }

    let mut answers = Vec::with_capacity(ancount.min(64));
    for _ in 0..ancount {
        let (name, next) = read_name(buf, pos)?;
        let header_end = next
            .checked_add(10)
            .filter(|&p| p <= buf.len())
            .ok_or_else(|| "truncated DNS answer header".to_string())?;
        let rtype_raw = u16::from_be_bytes([buf[next], buf[next + 1]]);
        let ttl = u32::from_be_bytes([buf[next + 4], buf[next + 5], buf[next + 6], buf[next + 7]]);
        let rdlength = u16::from_be_bytes([buf[next + 8], buf[next + 9]]) as usize;
        let rdata_start = header_end;
        let rdata_end = rdata_start
            .checked_add(rdlength)
            .filter(|&p| p <= buf.len())
            .ok_or_else(|| "truncated DNS rdata".to_string())?;

        let record_type = DnsRecordType::from_u16(rtype_raw);
        let value = decode_rdata(buf, rdata_start, rdata_end, record_type)?;
        answers.push(DnsRecord {
            record_type,
            name,
            value,
            ttl,
        });
        pos = rdata_end;
    }

    Ok(DecodedDns {
        truncated,
        rcode,
        answers,
    })
}

fn read_name(buf: &[u8], start: usize) -> Result<(String, usize), String> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut next_after_name = None;
    let mut jumps = 0usize;

    loop {
        let &len = buf
            .get(pos)
            .ok_or_else(|| "unexpected end of DNS name".to_string())?;
        if len == 0 {
            let end = next_after_name.unwrap_or(pos + 1);
            return Ok((labels.join("."), end));
        }
        if (len & 0xc0) == 0xc0 {
            let &lo = buf
                .get(pos + 1)
                .ok_or_else(|| "truncated DNS compression pointer".to_string())?;
            let ptr = (((len & 0x3f) as usize) << 8) | (lo as usize);
            if ptr >= buf.len() {
                return Err("out-of-bounds DNS compression pointer".to_string());
            }
            jumps += 1;
            if jumps > MAX_COMPRESSION_JUMPS {
                return Err("DNS compression pointer loop detected".to_string());
            }
            if next_after_name.is_none() {
                next_after_name = Some(pos + 2);
            }
            pos = ptr;
        } else if (len & 0xc0) != 0 {
            return Err("invalid DNS label length prefix".to_string());
        } else {
            let label_start = pos + 1;
            let label_end = label_start + (len as usize);
            let slice = buf
                .get(label_start..label_end)
                .ok_or_else(|| "truncated DNS label".to_string())?;
            labels.push(String::from_utf8_lossy(slice).into_owned());
            pos = label_end;
        }
    }
}

fn decode_rdata(buf: &[u8], start: usize, end: usize, ty: DnsRecordType) -> Result<String, String> {
    let rdata = buf
        .get(start..end)
        .ok_or_else(|| "invalid rdata slice".to_string())?;
    match ty {
        DnsRecordType::A if rdata.len() == 4 => {
            Ok(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]).to_string())
        }
        DnsRecordType::Aaaa if rdata.len() == 16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(rdata);
            Ok(Ipv6Addr::from(octets).to_string())
        }
        DnsRecordType::Cname | DnsRecordType::Ns | DnsRecordType::Ptr => {
            let (target, _) = read_name(buf, start)?;
            Ok(target)
        }
        DnsRecordType::Mx if rdata.len() >= 3 => {
            let pref = u16::from_be_bytes([rdata[0], rdata[1]]);
            let (exchange, _) = read_name(buf, start + 2)?;
            Ok(format!("{pref} {exchange}"))
        }
        DnsRecordType::Txt => {
            let mut parts = Vec::new();
            let mut p = 0;
            while p < rdata.len() {
                let len = rdata[p] as usize;
                p += 1;
                let chunk = rdata
                    .get(p..p + len)
                    .ok_or_else(|| "truncated TXT chunk".to_string())?;
                parts.push(String::from_utf8_lossy(chunk).into_owned());
                p += len;
            }
            Ok(parts.join(""))
        }
        DnsRecordType::Soa => {
            let (mname, next) = read_name(buf, start)?;
            let (rname, next) = read_name(buf, next)?;
            if next + 4 <= end {
                let serial =
                    u32::from_be_bytes([buf[next], buf[next + 1], buf[next + 2], buf[next + 3]]);
                Ok(format!("{mname} {rname} (serial {serial})"))
            } else {
                Ok(format!("{mname} {rname}"))
            }
        }
        DnsRecordType::Caa if rdata.len() >= 2 => {
            let flags = rdata[0];
            let tag_len = rdata[1] as usize;
            let tag_end = 2 + tag_len;
            if tag_end <= rdata.len() {
                let tag = String::from_utf8_lossy(&rdata[2..tag_end]);
                let val = String::from_utf8_lossy(&rdata[tag_end..]);
                Ok(format!("{flags} {tag} \"{val}\""))
            } else {
                Ok(hex_bytes(rdata))
            }
        }
        DnsRecordType::Https if rdata.len() >= 3 => decode_https_svcb(buf, start, end),
        _ => Ok(hex_bytes(rdata)),
    }
}

/// Decode RFC 9460 HTTPS / SVCB RDATA (`priority`, `target`, and key/value SvcParams).
fn decode_https_svcb(buf: &[u8], start: usize, end: usize) -> Result<String, String> {
    let priority = u16::from_be_bytes([buf[start], buf[start + 1]]);
    let (target, mut pos) = read_name(buf, start + 2)?;
    let mut parts = vec![format!(
        "{priority} {}",
        if target.is_empty() { "." } else { &target }
    )];

    while pos + 4 <= end {
        let key = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        pos += 4;
        if pos + len > end {
            break;
        }
        let val = &buf[pos..pos + len];
        pos += len;
        match key {
            // alpn (key 1): sequence of length-prefixed protocol IDs.
            1 => {
                let mut protos = Vec::new();
                let mut i = 0;
                while i < val.len() {
                    let l = val[i] as usize;
                    i += 1;
                    if let Some(s) = val.get(i..i + l) {
                        protos.push(String::from_utf8_lossy(s).into_owned());
                    }
                    i += l;
                }
                if !protos.is_empty() {
                    parts.push(format!("alpn={}", protos.join(",")));
                }
            }
            // port (key 3)
            3 if val.len() == 2 => {
                let port = u16::from_be_bytes([val[0], val[1]]);
                parts.push(format!("port={port}"));
            }
            // ipv4hint (key 4)
            4 if val.len().is_multiple_of(4) => {
                let ips: Vec<String> = val
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| Ipv4Addr::new(c[0], c[1], c[2], c[3]).to_string())
                    .collect();
                parts.push(format!("ipv4hint={}", ips.join(",")));
            }
            // ech (key 5)
            5 => parts.push("ech=present".to_string()),
            // ipv6hint (key 6)
            6 if val.len().is_multiple_of(16) => {
                let ips: Vec<String> = val
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|c| Ipv6Addr::from(*c).to_string())
                    .collect();
                parts.push(format!("ipv6hint={}", ips.join(",")));
            }
            _ => {}
        }
    }
    Ok(parts.join(" "))
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(32)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Send a DNS wire query over UDP, falling back to TCP if the server sets `TC=1`.
pub async fn query_udp_or_tcp(
    server: SocketAddr,
    qname: &str,
    qtype: DnsRecordType,
    timeout: Duration,
) -> Result<Vec<DnsRecord>, String> {
    let tx_id = NEXT_TX_ID.fetch_add(1, Ordering::Relaxed);
    let packet = encode_query(tx_id, qname, qtype)?;

    let bind_addr: SocketAddr = if server.is_ipv4() {
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
    } else {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
    };

    let udp_attempt = async {
        let sock = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| e.to_string())?;
        sock.connect(server).await.map_err(|e| e.to_string())?;
        sock.send(&packet).await.map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 4096];
        let n = sock.recv(&mut buf).await.map_err(|e| e.to_string())?;
        decode_response(&buf[..n], tx_id)
    };

    let decoded = tokio::time::timeout(timeout, udp_attempt)
        .await
        .map_err(|_| "DNS query timed out".to_string())??;

    if decoded.truncated {
        return query_tcp(server, &packet, tx_id, timeout).await;
    }
    Ok(decoded.answers)
}

async fn query_tcp(
    server: SocketAddr,
    packet: &[u8],
    tx_id: u16,
    timeout: Duration,
) -> Result<Vec<DnsRecord>, String> {
    let attempt = async {
        let mut stream = TcpStream::connect(server)
            .await
            .map_err(|e| e.to_string())?;
        let len = u16::try_from(packet.len()).map_err(|_| "DNS query too large".to_string())?;
        stream
            .write_all(&len.to_be_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.write_all(packet).await.map_err(|e| e.to_string())?;

        let mut len_buf = [0u8; 2];
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| e.to_string())?;
        let resp_len = u16::from_be_bytes(len_buf) as usize;
        let mut resp = vec![0u8; resp_len];
        stream
            .read_exact(&mut resp)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(decode_response(&resp, tx_id)?.answers)
    };
    tokio::time::timeout(timeout, attempt)
        .await
        .map_err(|_| "DNS TCP query timed out".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn parses_resolv_conf_and_reverse_ptr_names() {
        let conf =
            "# comment\nnameserver 192.168.1.1\nnameserver fe80::1%en0\nnameserver 192.168.1.1\n";
        let servers = parse_resolv_conf(conf);
        assert_eq!(
            servers,
            vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
                IpAddr::V6("fe80::1".parse().unwrap()),
            ]
        );
        assert_eq!(
            reverse_ptr_name(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))),
            "4.3.2.1.in-addr.arpa"
        );
        assert_eq!(
            reverse_ptr_name(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            "1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.ip6.arpa"
        );
    }

    #[test]
    fn rejects_compression_pointer_loops() {
        // Header (12 bytes) + 1 question whose name pointer points to itself (offset 12).
        let mut pkt = vec![0u8; 18];
        pkt[0..2].copy_from_slice(&0x1234u16.to_be_bytes());
        pkt[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
        pkt[4..6].copy_from_slice(&1u16.to_be_bytes());
        pkt[12] = 0xc0;
        pkt[13] = 12; // Self-loop pointer.
        let err = decode_response(&pkt, 0x1234).unwrap_err();
        assert!(err.contains("loop"), "{err}");
    }

    fn build_mock_response(
        query: &[u8],
        truncated: bool,
        answers: &[(&[u8], u16, u32, &[u8])],
    ) -> Vec<u8> {
        let mut resp = Vec::new();
        resp.extend_from_slice(&query[0..2]); // tx_id
        let flags: u16 = if truncated { 0x8380 } else { 0x8180 };
        resp.extend_from_slice(&flags.to_be_bytes());
        resp.extend_from_slice(&1u16.to_be_bytes()); // qdcount
        resp.extend_from_slice(&(answers.len() as u16).to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        resp.extend_from_slice(&0u16.to_be_bytes());
        // Echo question section verbatim.
        resp.extend_from_slice(&query[12..]);
        for &(name_bytes, rtype, ttl, rdata) in answers {
            resp.extend_from_slice(name_bytes);
            resp.extend_from_slice(&rtype.to_be_bytes());
            resp.extend_from_slice(&1u16.to_be_bytes()); // IN
            resp.extend_from_slice(&ttl.to_be_bytes());
            resp.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            resp.extend_from_slice(rdata);
        }
        resp
    }

    #[tokio::test]
    async fn queries_mock_udp_dns_with_compressed_cname_and_a() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();

        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            // Answer 1: CNAME pointing from offset 12 to `edge.cdn.test`
            let cname_rdata = b"\x04edge\x03cdn\x04test\x00";
            // Answer 2: A record 93.184.216.34
            let a_rdata = [93u8, 184, 216, 34];
            let resp = build_mock_response(
                &buf[..n],
                false,
                &[
                    (&[0xc0, 12], 5, 300, cname_rdata),
                    (&[0xc0, 12], 1, 120, &a_rdata),
                ],
            );
            let _ = server.send_to(&resp, peer).await;
        });

        let records = query_udp_or_tcp(
            addr,
            "api.example.test",
            DnsRecordType::A,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].record_type, DnsRecordType::Cname);
        assert_eq!(records[0].value, "edge.cdn.test");
        assert_eq!(records[0].ttl, 300);
        assert_eq!(records[1].record_type, DnsRecordType::A);
        assert_eq!(records[1].value, "93.184.216.34");
        assert_eq!(records[1].ttl, 120);
    }

    #[tokio::test]
    async fn falls_back_to_tcp_when_udp_sets_truncated_bit() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = tcp.local_addr().unwrap().port();
        let udp = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .unwrap();
        let server_addr = udp.local_addr().unwrap();

        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            if let Ok((n, peer)) = udp.recv_from(&mut buf).await {
                let resp = build_mock_response(&buf[..n], true, &[]);
                let _ = udp.send_to(&resp, peer).await;
            }
        });

        tokio::spawn(async move {
            if let Ok((mut stream, _)) = tcp.accept().await {
                let mut len_buf = [0u8; 2];
                stream.read_exact(&mut len_buf).await.unwrap();
                let mut query = vec![0u8; u16::from_be_bytes(len_buf) as usize];
                stream.read_exact(&mut query).await.unwrap();
                // TXT record: "v=spf1 -all"
                let txt = b"\x0bv=spf1 -all";
                let resp = build_mock_response(&query, false, &[(&[0xc0, 12], 16, 600, txt)]);
                let resp_len = (resp.len() as u16).to_be_bytes();
                stream.write_all(&resp_len).await.unwrap();
                stream.write_all(&resp).await.unwrap();
            }
        });

        let records = query_udp_or_tcp(
            server_addr,
            "example.test",
            DnsRecordType::Txt,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].record_type, DnsRecordType::Txt);
        assert_eq!(records[0].value, "v=spf1 -all");
    }
}
