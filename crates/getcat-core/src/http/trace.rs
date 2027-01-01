//! 连接追踪：一次请求从 DNS 到最后一个字节的分阶段计时，以及真实连接上协商出的 TLS 参数。
//!
//! reqwest 不暴露这些信息，于是在它允许插手的几处埋点：
//! - DNS：自定义解析器（[`super::connect::TracingResolver`]）；
//! - 建连：`connector_layer` 包住 reqwest 自己的连接器（DNS + TCP + 代理 + TLS 整段）；
//! - TLS：我们自己构建 rustls 配置，包装 CryptoProvider（[`super::tls_config`]）——
//!   握手开始时 rustls 取随机数生成 ClientHello，完成密钥交换时调用 kx 组，装载密钥时调用 AEAD；
//! - 跳转：自定义 redirect policy，每一跳记一个边界。
//!
//! 这些回调都发生在「发送请求」这个 future 被 poll 的过程里（hyper 在调用方任务里建连），
//! 所以用 tokio 的 task-local 把记录器挂在发送 future 上：回调里 `try_with` 拿得到就记，
//! 拿不到（比如 h2 连接的后台驱动任务）就忽略。连接池命中时不会触发任何建连回调，
//! 这一跳自然就被判定为「复用连接」。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::StreamEvent;

/// 时间轴上的阶段。顺序即瀑布图里的行序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhaseKind {
    /// 发出请求前的准备：OAuth 取令牌、SigV4 计算签名等（变量与前置操作在 app 层，不在这里）
    Prepare,
    Dns,
    /// TCP 连接；走代理时包含连接代理与建立隧道
    Connect,
    Tls,
    /// 连接就绪 → 响应头到达：发送请求 + 服务器处理
    Wait,
    /// 响应头 → 最后一个字节
    Download,
}

impl PhaseKind {
    pub const ALL: [PhaseKind; 6] = [
        PhaseKind::Prepare,
        PhaseKind::Dns,
        PhaseKind::Connect,
        PhaseKind::Tls,
        PhaseKind::Wait,
        PhaseKind::Download,
    ];
}

/// 一个阶段：相对请求起点的偏移与时长。`hop` 是跳转序号（0 为首个请求）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phase {
    pub kind: PhaseKind,
    pub start: Duration,
    pub duration: Duration,
    pub hop: u8,
}

/// 一跳（首个请求、每次跳转、Digest 重发各算一跳）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub url: String,
    /// 这一跳的响应状态；跳转时是 3xx，最后一跳是最终状态
    pub status: Option<u16>,
    /// 走了连接池里的现成连接（没有 DNS / TCP / TLS）
    pub reused: bool,
}

/// 请求的时间轴。进行中会多次推给 UI（`StreamEvent::Timeline`），结束时挂在响应上。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Timeline {
    pub phases: Vec<Phase>,
    pub hops: Vec<Hop>,
    /// 起点到现在（进行中）/ 到结束的总时长
    pub total: Duration,
    /// 请求失败时停在哪个阶段
    pub failed_at: Option<PhaseKind>,
    pub finished: bool,
}

impl Timeline {
    /// 某类阶段的总时长（跳转时各跳相加）。
    pub fn sum(&self, kind: PhaseKind) -> Option<Duration> {
        let mut found = false;
        let total = self
            .phases
            .iter()
            .filter(|p| p.kind == kind)
            .inspect(|_| found = true)
            .map(|p| p.duration)
            .sum();
        found.then_some(total)
    }

    /// 最后一跳是否复用了连接。
    pub fn reused(&self) -> bool {
        self.hops.last().is_some_and(|h| h.reused)
    }
}

/// 真实连接上协商出的 TLS 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsDetails {
    /// "TLS 1.3" / "TLS 1.2"
    pub version: String,
    /// IANA 名，如 `TLS13_AES_128_GCM_SHA256`
    pub cipher_suite: String,
    /// 如 `X25519MLKEM768` / `X25519`
    pub key_exchange: String,
    /// 密钥交换是否含后量子算法（ML-KEM）
    pub post_quantum: bool,
    /// 这次请求复用了连接：参数来自建立该连接时的握手（同一 client、同一主机的最近一次握手）
    pub from_earlier_handshake: bool,
}

/// 密钥交换组名是否属于后量子（含混合）算法。
pub fn is_post_quantum_group(name: &str) -> bool {
    name.to_ascii_uppercase().contains("MLKEM")
}

#[derive(Debug, Default)]
struct HopTrace {
    url: String,
    start: Option<Instant>,
    status: Option<u16>,
    dns_start: Option<Instant>,
    dns_end: Option<Instant>,
    dns_details: Option<crate::dns::DnsDetails>,
    connect_start: Option<Instant>,
    connect_end: Option<Instant>,
    connect_ok: bool,
    tls_start: Option<Instant>,
    key_exchange: Option<String>,
    cipher_suite: Option<String>,
    tls13: Option<bool>,
    headers: Option<Instant>,
}

impl HopTrace {
    /// 建连在本任务里完成了：这一跳用的是新连接。
    /// 建连开始了却没在本任务里结束，说明连接池先给出了现成连接，hyper 把建连挪去了后台。
    fn new_connection(&self) -> bool {
        self.connect_end.is_some() && self.connect_ok
    }
}

#[derive(Debug)]
struct State {
    origin: Instant,
    hops: Vec<HopTrace>,
    end: Option<Instant>,
    failed: bool,
    events: Option<mpsc::Sender<StreamEvent>>,
}

/// 一次请求的记录器。克隆共享同一份状态。
#[derive(Debug, Clone)]
pub struct ConnTrace(Arc<Mutex<State>>);

tokio::task_local! {
    static TRACE: ConnTrace;
}

impl ConnTrace {
    pub fn new(origin: Instant, events: Option<mpsc::Sender<StreamEvent>>) -> ConnTrace {
        ConnTrace(Arc::new(Mutex::new(State {
            origin,
            hops: Vec::new(),
            end: None,
            failed: false,
            events,
        })))
    }

    /// 在挂着本记录器的上下文里跑 `fut`：期间的建连 / 握手回调都记到这里。
    pub async fn scope<F: std::future::Future>(&self, fut: F) -> F::Output {
        TRACE.scope(self.clone(), fut).await
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        // 记录器只在本模块内修改、不跨 await 持锁，中毒只可能来自回调里的 panic：照常继续
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut state)
    }

    /// 请求结束（正文收完，或失败）。
    pub fn finish(&self, failed: bool) -> Timeline {
        let (tx, timeline) = self.with(|s| {
            s.end.get_or_insert_with(Instant::now);
            s.failed = failed;
            (s.events.clone(), build_timeline(s, Instant::now()))
        });
        if let Some(tx) = tx {
            // 可丢：UI 只关心最新一份，结束时响应 / 失败状态里还会带上最终时间轴
            let _ = tx.try_send(StreamEvent::Timeline(Box::new(timeline.clone())));
        }
        timeline
    }

    /// 最后一跳新建连接时握手得到的 TLS 参数；复用连接时为 None（由调用方查缓存）。
    pub fn tls_details(&self) -> Option<TlsDetails> {
        self.with(|s| {
            let hop = s.hops.last()?;
            if !hop.new_connection() {
                return None;
            }
            let key_exchange = hop.key_exchange.clone()?;
            let cipher_suite = hop.cipher_suite.clone()?;
            let version = match hop.tls13 {
                Some(true) => "TLS 1.3",
                Some(false) => "TLS 1.2",
                None => return None,
            };
            Some(TlsDetails {
                version: version.to_string(),
                post_quantum: is_post_quantum_group(&key_exchange),
                cipher_suite,
                key_exchange,
                from_earlier_handshake: false,
            })
        })
    }

    /// DNS details recorded on the last hop when a DNS lookup occurred; `None` when the
    /// connection was reused, direct IP, Unix socket, or delegated to a proxy.
    pub fn dns_details(&self) -> Option<crate::dns::DnsDetails> {
        self.with(|s| s.hops.last().and_then(|hop| hop.dns_details.clone()))
    }

    /// 当前快照。
    pub fn timeline(&self) -> Timeline {
        self.with(|s| build_timeline(s, Instant::now()))
    }

    fn publish(&self) {
        let (tx, timeline) = self.with(|s| (s.events.clone(), build_timeline(s, Instant::now())));
        if let Some(tx) = tx {
            // 可丢：UI 只关心最新一份，结束时响应 / 失败状态里还会带上最终时间轴
            let _ = tx.try_send(StreamEvent::Timeline(Box::new(timeline)));
        }
    }
}

/// 在当前任务的记录器上做点什么；不在追踪上下文里（后台任务、没开追踪）就什么都不做。
/// 状态有变化才推快照：随机数源等回调在一次握手里会被调用很多次。
fn record(f: impl FnOnce(&mut State) -> bool) {
    let _ = TRACE.try_with(|t| {
        if t.with(f) {
            t.publish();
        }
    });
}

fn current_hop(s: &mut State) -> (&mut HopTrace, bool) {
    let created = s.hops.is_empty();
    if created {
        s.hops.push(HopTrace {
            start: Some(s.origin),
            ..Default::default()
        });
    }
    (s.hops.last_mut().expect("just ensured"), created)
}

// ---- 埋点入口：由发送流程 / 解析器 / 连接器层 / rustls 包装 / 跳转策略调用 ----

/// 开始新的一跳（首个请求 / Digest 重发）。
pub(crate) fn begin_hop(url: &str) {
    record(|s| {
        s.hops.push(HopTrace {
            url: url.to_string(),
            start: Some(Instant::now()),
            ..Default::default()
        });
        true
    });
}

/// 响应头到达（`send()` 返回）。
pub(crate) fn response_headers(status: u16) {
    record(|s| {
        let (hop, created) = current_hop(s);
        let was_none = hop.headers.is_none();
        hop.headers.get_or_insert_with(Instant::now);
        hop.status = Some(status);
        created || was_none
    });
}

pub(crate) fn dns_start() {
    record(|s| {
        let (hop, created) = current_hop(s);
        let was_none = hop.dns_start.is_none();
        // 一次建连可能解析多次（代理主机等），只记第一段的开始与最后一段的结束
        hop.dns_start.get_or_insert_with(Instant::now);
        created || was_none
    });
}

pub(crate) fn dns_end() {
    record(|s| {
        let (hop, created) = current_hop(s);
        hop.dns_end.replace(Instant::now()).is_none() || created
    });
}

pub(crate) fn dns_details(details: crate::dns::DnsDetails) {
    record(|s| {
        let (hop, created) = current_hop(s);
        hop.dns_details = Some(details);
        created
    });
}

pub(crate) fn connect_start() {
    record(|s| {
        let (hop, created) = current_hop(s);
        let was_none = hop.connect_start.is_none();
        hop.connect_start.get_or_insert_with(Instant::now);
        created || was_none
    });
}

pub(crate) fn connect_end(ok: bool) {
    record(|s| {
        let (hop, created) = current_hop(s);
        let was_none = hop.connect_end.replace(Instant::now()).is_none();
        let ok_changed = std::mem::replace(&mut hop.connect_ok, ok) != ok;
        created || was_none || ok_changed
    });
}

/// rustls 开始握手（生成 ClientHello 时取随机数，或开始密钥交换）。只认建连过程中的第一次。
pub(crate) fn tls_start() {
    record(|s| {
        let (hop, created) = current_hop(s);
        let mut changed = created;
        if hop.connect_start.is_some() && hop.connect_end.is_none() && hop.tls_start.is_none() {
            hop.tls_start = Some(Instant::now());
            changed = true;
        }
        changed
    });
}

pub(crate) fn key_exchange(group: String) {
    record(|s| {
        let (hop, created) = current_hop(s);
        if hop.connect_end.is_none() {
            hop.key_exchange = Some(group);
        }
        created
    });
}

pub(crate) fn cipher_suite(suite: String, tls13: bool) {
    record(|s| {
        let (hop, created) = current_hop(s);
        if hop.connect_end.is_none() {
            hop.cipher_suite = Some(suite);
            hop.tls13 = Some(tls13);
        }
        created
    });
}

/// 跳转：上一跳的响应头在此刻到达，下一跳从此刻开始。
pub(crate) fn redirect(status: u16, next: &str) {
    record(|s| {
        let now = Instant::now();
        let (hop, _) = current_hop(s);
        hop.headers.get_or_insert(now);
        hop.status = Some(status);
        s.hops.push(HopTrace {
            url: next.to_string(),
            start: Some(now),
            ..Default::default()
        });
        true
    });
}

fn build_timeline(s: &State, now: Instant) -> Timeline {
    let end = s.end.unwrap_or(now);
    let at = |t: Instant| t.saturating_duration_since(s.origin);
    let mut phases = Vec::new();
    let mut push = |kind, from: Instant, to: Instant, hop: usize| {
        if to >= from {
            phases.push(Phase {
                kind,
                start: at(from),
                duration: to - from,
                hop: hop.min(u8::MAX as usize) as u8,
            });
        }
    };

    if let Some(first) = s.hops.first().and_then(|h| h.start) {
        push(PhaseKind::Prepare, s.origin, first, 0);
    }
    let mut failed_at = None;
    let last_ix = s.hops.len().saturating_sub(1);
    for (ix, hop) in s.hops.iter().enumerate() {
        let start = hop.start.unwrap_or(s.origin);
        let hop_end = hop.headers.unwrap_or(end);
        let new_conn = hop.new_connection();
        // 进行中或失败：建连还没结束时也要画出已经走过的部分
        // 响应头都到了建连还没结束：连接池先给出了现成连接，建连被 hyper 挪去了后台
        let connecting =
            hop.connect_start.is_some() && hop.connect_end.is_none() && hop.headers.is_none();
        let ready = if new_conn || (hop.connect_end.is_some() && !hop.connect_ok) || connecting {
            let dns_end = hop.dns_start.map(|_| hop.dns_end.unwrap_or(end));
            if let Some(ds) = hop.dns_start {
                push(PhaseKind::Dns, ds, dns_end.unwrap_or(end), ix);
            }
            let connect_from = dns_end.or(hop.connect_start).unwrap_or(start);
            let connect_to = hop.tls_start.or(hop.connect_end).unwrap_or(end);
            if !(hop.dns_start.is_some() && hop.dns_end.is_none()) {
                push(PhaseKind::Connect, connect_from, connect_to, ix);
            }
            if let Some(ts) = hop.tls_start {
                push(PhaseKind::Tls, ts, hop.connect_end.unwrap_or(end), ix);
            }
            hop.connect_end
        } else {
            Some(start)
        };
        if let Some(ready) = ready
            && (hop.connect_end.is_none() || hop.connect_ok)
        {
            push(PhaseKind::Wait, ready, hop_end, ix);
        }
        if ix == last_ix {
            if let Some(h) = hop.headers {
                push(PhaseKind::Download, h, end, ix);
            }
            if s.failed {
                failed_at = Some(if hop.dns_start.is_some() && hop.dns_end.is_none() {
                    PhaseKind::Dns
                } else if connecting || (hop.connect_end.is_some() && !hop.connect_ok) {
                    if hop.tls_start.is_some() {
                        PhaseKind::Tls
                    } else {
                        PhaseKind::Connect
                    }
                } else if hop.headers.is_none() {
                    PhaseKind::Wait
                } else {
                    PhaseKind::Download
                });
            }
        }
    }

    Timeline {
        phases,
        hops: s
            .hops
            .iter()
            .map(|h| Hop {
                url: h.url.clone(),
                status: h.status,
                reused: h.connect_end.is_none()
                    && (h.connect_start.is_none() || h.headers.is_some()),
            })
            .collect(),
        total: at(end),
        failed_at,
        finished: s.end.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// 手工排出一次新建连接的 https 请求，检查各阶段的起止。
    #[test]
    fn new_connection_phases_are_contiguous() {
        let o = Instant::now();
        let state = State {
            origin: o,
            hops: vec![HopTrace {
                url: "https://example.com/".into(),
                start: Some(o + ms(2)),
                status: Some(200),
                dns_start: Some(o + ms(2)),
                dns_end: Some(o + ms(12)),
                dns_details: None,
                connect_start: Some(o + ms(2)),
                connect_end: Some(o + ms(60)),
                connect_ok: true,
                tls_start: Some(o + ms(30)),
                key_exchange: Some("X25519MLKEM768".into()),
                cipher_suite: Some("TLS13_AES_128_GCM_SHA256".into()),
                tls13: Some(true),
                headers: Some(o + ms(100)),
            }],
            end: Some(o + ms(110)),
            failed: false,
            events: None,
        };
        let t = build_timeline(&state, o + ms(500));
        let kinds: Vec<_> = t.phases.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            vec![
                PhaseKind::Prepare,
                PhaseKind::Dns,
                PhaseKind::Connect,
                PhaseKind::Tls,
                PhaseKind::Wait,
                PhaseKind::Download
            ]
        );
        assert_eq!(t.sum(PhaseKind::Prepare), Some(ms(2)));
        assert_eq!(t.sum(PhaseKind::Dns), Some(ms(10)));
        assert_eq!(t.sum(PhaseKind::Connect), Some(ms(18)));
        assert_eq!(t.sum(PhaseKind::Tls), Some(ms(30)));
        assert_eq!(t.sum(PhaseKind::Wait), Some(ms(40)));
        assert_eq!(t.sum(PhaseKind::Download), Some(ms(10)));
        assert_eq!(t.total, ms(110));
        assert!(!t.reused());
        assert!(t.finished);
        assert_eq!(t.failed_at, None);
    }

    #[test]
    fn reused_connection_has_only_wait_and_download() {
        let o = Instant::now();
        let state = State {
            origin: o,
            hops: vec![HopTrace {
                start: Some(o),
                headers: Some(o + ms(40)),
                ..Default::default()
            }],
            end: Some(o + ms(45)),
            failed: false,
            events: None,
        };
        let t = build_timeline(&state, o + ms(45));
        let kinds: Vec<_> = t.phases.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            vec![PhaseKind::Prepare, PhaseKind::Wait, PhaseKind::Download]
        );
        assert!(t.reused());
    }

    #[test]
    fn failure_points_at_the_phase_in_progress() {
        let o = Instant::now();
        let hop = |f: &dyn Fn(&mut HopTrace)| {
            let mut h = HopTrace {
                start: Some(o),
                connect_start: Some(o),
                dns_start: Some(o),
                ..Default::default()
            };
            f(&mut h);
            let state = State {
                origin: o,
                hops: vec![h],
                end: Some(o + ms(50)),
                failed: true,
                events: None,
            };
            build_timeline(&state, o + ms(50)).failed_at
        };
        assert_eq!(hop(&|_| {}), Some(PhaseKind::Dns));
        assert_eq!(
            hop(&|h| h.dns_end = Some(o + ms(5))),
            Some(PhaseKind::Connect)
        );
        assert_eq!(
            hop(&|h| {
                h.dns_end = Some(o + ms(5));
                h.tls_start = Some(o + ms(10));
                h.connect_end = Some(o + ms(20));
            }),
            Some(PhaseKind::Tls)
        );
        assert_eq!(
            hop(&|h| {
                h.dns_end = Some(o + ms(5));
                h.connect_end = Some(o + ms(20));
                h.connect_ok = true;
            }),
            Some(PhaseKind::Wait)
        );
    }

    #[test]
    fn post_quantum_groups() {
        assert!(is_post_quantum_group("X25519MLKEM768"));
        assert!(is_post_quantum_group("SECP256R1MLKEM768"));
        assert!(is_post_quantum_group("MLKEM1024"));
        assert!(!is_post_quantum_group("X25519"));
        assert!(!is_post_quantum_group("secp256r1"));
    }
}
