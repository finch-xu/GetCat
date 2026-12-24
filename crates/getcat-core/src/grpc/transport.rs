//! gRPC HTTP/2 transport over `h2` + `tokio-rustls` (`aws-lc-rs`), supporting Unary and all
//! streaming patterns (Server, Client, Bidirectional) plus trailers-only error responses.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use h2::client::SendRequest;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use percent_encoding::percent_decode_str;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;

use super::GrpcError;
use super::codec::{GrpcFrameDecoder, GrpcMethodKind, GrpcSchema, encode_grpc_frame};
use crate::http::connect::connect_stream_via_proxy;
use crate::http::tls_config;
use crate::model::{ClientCert, ProxySettings};

const CHANNEL_CAP: usize = 256;

/// Canonical gRPC status codes (0..=16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GrpcStatus(pub u32);

impl GrpcStatus {
    pub const OK: Self = Self(0);
    pub const CANCELLED: Self = Self(1);
    pub const UNKNOWN: Self = Self(2);
    pub const INVALID_ARGUMENT: Self = Self(3);
    pub const DEADLINE_EXCEEDED: Self = Self(4);
    pub const NOT_FOUND: Self = Self(5);
    pub const ALREADY_EXISTS: Self = Self(6);
    pub const PERMISSION_DENIED: Self = Self(7);
    pub const RESOURCE_EXHAUSTED: Self = Self(8);
    pub const FAILED_PRECONDITION: Self = Self(9);
    pub const ABORTED: Self = Self(10);
    pub const OUT_OF_RANGE: Self = Self(11);
    pub const UNIMPLEMENTED: Self = Self(12);
    pub const INTERNAL: Self = Self(13);
    pub const UNAVAILABLE: Self = Self(14);
    pub const DATA_LOSS: Self = Self(15);
    pub const UNAUTHENTICATED: Self = Self(16);

    pub fn is_ok(self) -> bool {
        self.0 == 0
    }

    pub fn name(self) -> &'static str {
        match self.0 {
            0 => "OK",
            1 => "CANCELLED",
            2 => "UNKNOWN",
            3 => "INVALID_ARGUMENT",
            4 => "DEADLINE_EXCEEDED",
            5 => "NOT_FOUND",
            6 => "ALREADY_EXISTS",
            7 => "PERMISSION_DENIED",
            8 => "RESOURCE_EXHAUSTED",
            9 => "FAILED_PRECONDITION",
            10 => "ABORTED",
            11 => "OUT_OF_RANGE",
            12 => "UNIMPLEMENTED",
            13 => "INTERNAL",
            14 => "UNAVAILABLE",
            15 => "DATA_LOSS",
            16 => "UNAUTHENTICATED",
            _ => "UNKNOWN",
        }
    }
}

/// Parsed TCP/TLS destination for a gRPC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcEndpoint {
    pub host: String,
    pub port: u16,
    pub use_tls: bool,
    pub authority: String,
    pub base_path: String,
}

/// Parses `grpc://`, `grpcs://`, `http://`, `https://`, or `host[:port]` into a [`GrpcEndpoint`].
pub fn parse_grpc_endpoint(raw_url: &str, default_tls: bool) -> Result<GrpcEndpoint, GrpcError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(GrpcError::InvalidUrl("URL is empty".to_string()));
    }

    let (use_tls, rest, explicit_scheme) = if let Some(r) = strip_prefix_ci(trimmed, "grpcs://") {
        (true, r, true)
    } else if let Some(r) = strip_prefix_ci(trimmed, "grpc://") {
        (false, r, true)
    } else if let Some(r) = strip_prefix_ci(trimmed, "https://") {
        (true, r, true)
    } else if let Some(r) = strip_prefix_ci(trimmed, "http://") {
        (false, r, true)
    } else if trimmed.contains("://") {
        return Err(GrpcError::InvalidUrl(format!(
            "unsupported scheme in '{trimmed}'"
        )));
    } else {
        (default_tls, trimmed, false)
    };

    let (authority_raw, path_raw) = match rest.find('/') {
        Some(ix) => (&rest[..ix], &rest[ix..]),
        None => (rest, ""),
    };
    if authority_raw.is_empty() {
        return Err(GrpcError::InvalidUrl(trimmed.to_string()));
    }

    let default_port = if explicit_scheme {
        if use_tls { 443 } else { 50051 }
    } else if use_tls {
        443
    } else {
        50051
    };

    let uri_str = format!(
        "{}://{authority_raw}",
        if use_tls { "https" } else { "http" }
    );
    let uri: Uri = uri_str
        .parse()
        .map_err(|_| GrpcError::InvalidUrl(trimmed.to_string()))?;
    let host = uri
        .host()
        .map(str::to_string)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| GrpcError::InvalidUrl(trimmed.to_string()))?;
    let port = uri.port_u16().unwrap_or(default_port);
    let host_unbracketed = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let authority = if host.starts_with('[') || !host.contains(':') {
        format!("{host}:{port}")
    } else {
        format!("[{host}]:{port}")
    };
    let base_path = path_raw.trim_end_matches('/').to_string();

    Ok(GrpcEndpoint {
        host: host_unbracketed,
        port,
        use_tls,
        authority,
        base_path,
    })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = s.as_bytes();
    let pbytes = prefix.as_bytes();
    if bytes.len() >= pbytes.len() && bytes[..pbytes.len()].eq_ignore_ascii_case(pbytes) {
        Some(&s[pbytes.len()..])
    } else {
        None
    }
}

/// Parameters for one gRPC RPC invocation or stream session.
#[derive(Debug, Clone)]
pub struct GrpcCallRequest {
    pub url: String,
    pub service: String,
    pub method: String,
    pub message_json: String,
    pub metadata: Vec<(String, String)>,
    pub use_tls: bool,
    pub verify_tls: bool,
    pub gzip: bool,
    pub timeout: Duration,
    pub proxy: ProxySettings,
    pub custom_ca_certs: Vec<PathBuf>,
    pub client_certs: Vec<ClientCert>,
}

/// Result of a unary gRPC call (raw or decoded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcUnaryResponse {
    pub status: GrpcStatus,
    pub grpc_message: String,
    pub json: String,
    pub raw_bytes: Vec<u8>,
    pub headers: Vec<(String, String)>,
    pub trailers: Vec<(String, String)>,
    pub duration_ms: u64,
}

/// Commands sent from the UI to an active gRPC streaming session.
#[derive(Debug, Clone)]
pub enum GrpcStreamCmd {
    SendJson(String),
    SendRaw(Vec<u8>),
    HalfClose,
    Cancel,
}

/// Events emitted by an active gRPC streaming session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrpcStreamEvent {
    Opened,
    Headers(Vec<(String, String)>),
    Sent {
        payload_preview: String,
        at_ms: u64,
    },
    Message {
        json: String,
        raw_bytes: Vec<u8>,
        at_ms: u64,
    },
    Trailers {
        status: GrpcStatus,
        message: String,
        headers: Vec<(String, String)>,
        at_ms: u64,
    },
    Error(String),
}

/// Bidirectional handle to an active gRPC stream.
#[derive(Debug)]
pub struct GrpcStreamSession {
    pub outgoing: mpsc::Sender<GrpcStreamCmd>,
    pub events: mpsc::Receiver<GrpcStreamEvent>,
}

async fn connect_h2(
    endpoint: &GrpcEndpoint,
    req: &GrpcCallRequest,
) -> Result<SendRequest<Bytes>, GrpcError> {
    let connect_fut = connect_stream_via_proxy(
        &endpoint.host,
        endpoint.port,
        endpoint.use_tls,
        &req.proxy,
        req.verify_tls,
        &req.custom_ca_certs,
    );
    let stream = match tokio::time::timeout(req.timeout, connect_fut).await {
        Err(_) => return Err(GrpcError::Timeout),
        Ok(Err(e)) => return Err(GrpcError::Transport(e)),
        Ok(Ok(stream)) => stream,
    };

    if endpoint.use_tls {
        let identity = tls_config::select_client_identity(&endpoint.host, &req.client_certs)
            .map_err(GrpcError::Transport)?;
        let cfg = tls_config::plain_rustls_config_with(
            req.verify_tls,
            &[b"h2"],
            &req.custom_ca_certs,
            identity.as_deref(),
        )
        .map_err(GrpcError::Transport)?;
        let connector = TlsConnector::from(cfg);
        let server_name = rustls::pki_types::ServerName::try_from(endpoint.host.clone())
            .map_err(|e| GrpcError::InvalidUrl(e.to_string()))?;
        let tls_fut = connector.connect(server_name, stream);
        let tls = match tokio::time::timeout(req.timeout, tls_fut).await {
            Err(_) => return Err(GrpcError::Timeout),
            Ok(Err(e)) => return Err(GrpcError::Transport(format!("TLS handshake failed: {e}"))),
            Ok(Ok(s)) => s,
        };
        let (send_request, conn) = h2::client::handshake(tls)
            .await
            .map_err(|e| GrpcError::Transport(format!("HTTP/2 handshake failed: {e}")))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(send_request)
    } else {
        let (send_request, conn) = h2::client::handshake(stream)
            .await
            .map_err(|e| GrpcError::Transport(format!("HTTP/2 handshake failed: {e}")))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(send_request)
    }
}

fn build_h2_request(
    endpoint: &GrpcEndpoint,
    service: &str,
    method: &str,
    metadata: &[(String, String)],
    gzip: bool,
    timeout: Duration,
) -> Result<Request<()>, GrpcError> {
    let svc = service.trim().trim_start_matches('/');
    let meth = method.trim().trim_start_matches('/');
    if svc.is_empty() || meth.is_empty() {
        return Err(GrpcError::InvalidUrl(
            "gRPC service and method must not be empty".to_string(),
        ));
    }
    let path = format!("{}/{svc}/{meth}", endpoint.base_path);
    let scheme = if endpoint.use_tls { "https" } else { "http" };
    let uri = Uri::builder()
        .scheme(scheme)
        .authority(endpoint.authority.as_str())
        .path_and_query(path.as_str())
        .build()
        .map_err(|e| GrpcError::InvalidUrl(e.to_string()))?;

    let mut builder = Request::builder().method(Method::POST).uri(uri);
    builder = builder
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("grpc-accept-encoding", "gzip");
    if gzip {
        builder = builder.header("grpc-encoding", "gzip");
    }
    if !timeout.is_zero() {
        let ms = timeout.as_millis().max(1);
        builder = builder.header("grpc-timeout", format!("{ms}m"));
    }

    for (k, v) in metadata {
        let name_str = k.trim();
        if name_str.is_empty() {
            continue;
        }
        let lower = name_str.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "content-length" | "content-type" | "te" | "connection" | "transfer-encoding"
        ) {
            continue;
        }
        let name = HeaderName::from_bytes(lower.as_bytes())
            .map_err(|_| GrpcError::InvalidHeader(k.clone()))?;
        let val = HeaderValue::from_str(v).map_err(|_| GrpcError::InvalidHeader(k.clone()))?;
        builder = builder.header(name, val);
    }

    builder
        .body(())
        .map_err(|e| GrpcError::InvalidUrl(e.to_string()))
}

fn collect_headers(map: &HeaderMap) -> Vec<(String, String)> {
    map.iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                v.to_str().unwrap_or("<binary>").to_string(),
            )
        })
        .collect()
}

fn extract_grpc_status(headers: &HeaderMap, trailers: Option<&HeaderMap>) -> (GrpcStatus, String) {
    let lookup = |name: &str| -> Option<&str> {
        trailers
            .and_then(|t| t.get(name))
            .or_else(|| headers.get(name))
            .and_then(|v| v.to_str().ok())
    };
    let status = lookup("grpc-status")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(GrpcStatus)
        .unwrap_or(GrpcStatus::UNKNOWN);
    let message = lookup("grpc-message")
        .map(|raw| percent_decode_str(raw).decode_utf8_lossy().into_owned())
        .unwrap_or_default();
    (status, message)
}

/// Invokes a unary gRPC call using raw Protobuf bytes (no schema required).
pub async fn invoke_unary_raw(
    req: &GrpcCallRequest,
    raw_payload: &[u8],
) -> Result<GrpcUnaryResponse, GrpcError> {
    let endpoint = parse_grpc_endpoint(&req.url, req.use_tls)?;
    let http_req = build_h2_request(
        &endpoint,
        &req.service,
        &req.method,
        &req.metadata,
        req.gzip,
        req.timeout,
    )?;
    let frame = encode_grpc_frame(raw_payload, req.gzip)?;
    let started = Instant::now();

    let fut = async {
        let client = connect_h2(&endpoint, req).await?;
        let mut ready = client
            .ready()
            .await
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        let (resp_fut, mut send_stream) = ready
            .send_request(http_req, false)
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        send_stream
            .send_data(frame, true)
            .map_err(|e| GrpcError::Transport(e.to_string()))?;

        let response = resp_fut
            .await
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        let http_status = response.status();
        let (parts, mut body) = response.into_parts();
        let headers = collect_headers(&parts.headers);
        let server_gzip = parts
            .headers
            .get("grpc-encoding")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
        let mut decoder = GrpcFrameDecoder::new(server_gzip);
        let mut first_payload: Option<Vec<u8>> = None;

        while let Some(chunk_res) = body.data().await {
            let chunk = chunk_res.map_err(|e| GrpcError::Transport(e.to_string()))?;
            let _ = body.flow_control().release_capacity(chunk.len());
            decoder.push(&chunk);
            while let Some(msg) = decoder.next_frame()? {
                if first_payload.is_none() {
                    first_payload = Some(msg);
                }
            }
        }
        let trailers_map = body
            .trailers()
            .await
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        let trailers = trailers_map
            .as_ref()
            .map(collect_headers)
            .unwrap_or_default();

        let (mut status, mut grpc_message) =
            extract_grpc_status(&parts.headers, trailers_map.as_ref());
        if !http_status.is_success() && status == GrpcStatus::UNKNOWN {
            status = match http_status.as_u16() {
                401 => GrpcStatus::UNAUTHENTICATED,
                403 => GrpcStatus::PERMISSION_DENIED,
                404 => GrpcStatus::UNIMPLEMENTED,
                429 | 502 | 503 | 504 => GrpcStatus::UNAVAILABLE,
                _ => GrpcStatus::INTERNAL,
            };
            if grpc_message.is_empty() {
                grpc_message = format!("HTTP {http_status}");
            }
        }

        Ok(GrpcUnaryResponse {
            status,
            grpc_message,
            json: String::new(),
            raw_bytes: first_payload.unwrap_or_default(),
            headers,
            trailers,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    };

    if req.timeout.is_zero() {
        fut.await
    } else {
        match tokio::time::timeout(req.timeout, fut).await {
            Err(_) => Err(GrpcError::Timeout),
            Ok(res) => res,
        }
    }
}

/// Invokes a unary gRPC call, encoding `req.message_json` and decoding the output via `schema`.
pub async fn invoke_unary(
    schema: &GrpcSchema,
    req: &GrpcCallRequest,
) -> Result<GrpcUnaryResponse, GrpcError> {
    let encoded = schema.encode_json(&req.service, &req.method, &req.message_json)?;
    let mut resp = invoke_unary_raw(req, &encoded).await?;
    if !resp.raw_bytes.is_empty() {
        resp.json = schema.decode_to_json(&req.service, &req.method, &resp.raw_bytes)?;
    } else if resp.status.is_ok() {
        // An empty Protobuf message decodes to `{}`.
        resp.json = schema.decode_to_json(&req.service, &req.method, &[])?;
    }
    Ok(resp)
}

/// Starts a raw streaming gRPC session (supports server, client, and bidi streaming).
pub async fn start_stream_raw(
    req: GrpcCallRequest,
    initial_payload: Option<Vec<u8>>,
    half_close_immediately: bool,
) -> Result<GrpcStreamSession, GrpcError> {
    start_stream_inner(None, req, initial_payload, half_close_immediately).await
}

/// Starts a schema-backed streaming gRPC session where outgoing and incoming messages use JSON.
pub async fn start_stream(
    schema: Arc<GrpcSchema>,
    req: GrpcCallRequest,
) -> Result<GrpcStreamSession, GrpcError> {
    let method_desc = schema.method(&req.service, &req.method)?;
    let kind = match (
        method_desc.is_client_streaming(),
        method_desc.is_server_streaming(),
    ) {
        (false, false) => GrpcMethodKind::Unary,
        (false, true) => GrpcMethodKind::ServerStreaming,
        (true, false) => GrpcMethodKind::ClientStreaming,
        (true, true) => GrpcMethodKind::BidiStreaming,
    };
    let initial_payload = if !kind.is_client_streaming() || !req.message_json.trim().is_empty() {
        Some(schema.encode_json(&req.service, &req.method, &req.message_json)?)
    } else {
        None
    };
    start_stream_inner(
        Some(schema),
        req,
        initial_payload,
        !kind.is_client_streaming(),
    )
    .await
}

async fn start_stream_inner(
    schema: Option<Arc<GrpcSchema>>,
    req: GrpcCallRequest,
    initial_payload: Option<Vec<u8>>,
    half_close_immediately: bool,
) -> Result<GrpcStreamSession, GrpcError> {
    let endpoint = parse_grpc_endpoint(&req.url, req.use_tls)?;
    let http_req = build_h2_request(
        &endpoint,
        &req.service,
        &req.method,
        &req.metadata,
        req.gzip,
        req.timeout,
    )?;
    let started = Instant::now();
    let client = connect_h2(&endpoint, &req).await?;
    let keep_client = client.clone();
    let mut ready = client
        .ready()
        .await
        .map_err(|e| GrpcError::Transport(e.to_string()))?;

    let send_empty_immediately = initial_payload.is_none() && half_close_immediately;
    let (resp_fut, mut send_stream) = ready
        .send_request(http_req, send_empty_immediately)
        .map_err(|e| GrpcError::Transport(e.to_string()))?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<GrpcStreamCmd>(CHANNEL_CAP);
    let (events_tx, events_rx) = mpsc::channel::<GrpcStreamEvent>(CHANNEL_CAP);
    let _ = events_tx.send(GrpcStreamEvent::Opened).await;

    if let Some(payload) = initial_payload {
        let frame = encode_grpc_frame(&payload, req.gzip)?;
        send_stream
            .send_data(frame, half_close_immediately)
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        let preview = if schema.is_some() && !req.message_json.trim().is_empty() {
            req.message_json.clone()
        } else {
            format!("{} bytes", payload.len())
        };
        let _ = events_tx
            .send(GrpcStreamEvent::Sent {
                payload_preview: preview,
                at_ms: started.elapsed().as_millis() as u64,
            })
            .await;
    }

    tokio::spawn(async move {
        let _keep_client = keep_client;
        let at = || started.elapsed().as_millis() as u64;
        let mut send_closed = half_close_immediately;

        // Wait for response headers (or handle outgoing client stream commands concurrently).
        tokio::pin!(resp_fut);
        let response = loop {
            tokio::select! {
                res = &mut resp_fut => {
                    match res {
                        Ok(r) => break r,
                        Err(e) => {
                            let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                            return;
                        }
                    }
                }
                cmd = cmd_rx.recv(), if !send_closed => {
                    if !handle_stream_cmd(
                        cmd,
                        &schema,
                        &req,
                        &mut send_stream,
                        &mut send_closed,
                        &events_tx,
                        at(),
                    ).await {
                        return;
                    }
                }
            }
        };

        let (parts, mut body) = response.into_parts();
        let headers = collect_headers(&parts.headers);
        let _ = events_tx.send(GrpcStreamEvent::Headers(headers)).await;
        let server_gzip = parts
            .headers
            .get("grpc-encoding")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
        let mut decoder = GrpcFrameDecoder::new(server_gzip);

        loop {
            tokio::select! {
                chunk_opt = body.data() => {
                    match chunk_opt {
                        Some(Ok(chunk)) => {
                            let _ = body.flow_control().release_capacity(chunk.len());
                            decoder.push(&chunk);
                            loop {
                                match decoder.next_frame() {
                                    Ok(Some(raw)) => {
                                        let json = match &schema {
                                            Some(s) => match s.decode_to_json(&req.service, &req.method, &raw) {
                                                Ok(j) => j,
                                                Err(e) => {
                                                    let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                                                    return;
                                                }
                                            },
                                            None => String::new(),
                                        };
                                        if events_tx.send(GrpcStreamEvent::Message {
                                            json,
                                            raw_bytes: raw,
                                            at_ms: at(),
                                        }).await.is_err() {
                                            return;
                                        }
                                    }
                                    Ok(None) => break,
                                    Err(e) => {
                                        let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                                        return;
                                    }
                                }
                            }
                        }
                        Some(Err(e)) => {
                            let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                            return;
                        }
                        None => {
                            let trailers_map = match body.trailers().await {
                                Ok(t) => t,
                                Err(e) => {
                                    let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                                    return;
                                }
                            };
                            let (status, message) = extract_grpc_status(&parts.headers, trailers_map.as_ref());
                            let trailers = trailers_map.as_ref().map(collect_headers).unwrap_or_default();
                            let _ = events_tx.send(GrpcStreamEvent::Trailers {
                                status,
                                message,
                                headers: trailers,
                                at_ms: at(),
                            }).await;
                            return;
                        }
                    }
                }
                cmd = cmd_rx.recv(), if !send_closed => {
                    if !handle_stream_cmd(
                        cmd,
                        &schema,
                        &req,
                        &mut send_stream,
                        &mut send_closed,
                        &events_tx,
                        at(),
                    ).await {
                        return;
                    }
                }
            }
        }
    });

    Ok(GrpcStreamSession {
        outgoing: cmd_tx,
        events: events_rx,
    })
}

async fn handle_stream_cmd(
    cmd: Option<GrpcStreamCmd>,
    schema: &Option<Arc<GrpcSchema>>,
    req: &GrpcCallRequest,
    send_stream: &mut h2::SendStream<Bytes>,
    send_closed: &mut bool,
    events_tx: &mpsc::Sender<GrpcStreamEvent>,
    at_ms: u64,
) -> bool {
    match cmd {
        Some(GrpcStreamCmd::SendJson(json)) => {
            let Some(s) = schema else {
                let _ = events_tx
                    .send(GrpcStreamEvent::Error(
                        "cannot send JSON without a loaded gRPC schema".to_string(),
                    ))
                    .await;
                return false;
            };
            match s.encode_json(&req.service, &req.method, &json) {
                Ok(raw) => match encode_grpc_frame(&raw, req.gzip) {
                    Ok(frame) => {
                        if let Err(e) = send_stream.send_data(frame, false) {
                            let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                            return false;
                        }
                        let _ = events_tx
                            .send(GrpcStreamEvent::Sent {
                                payload_preview: json,
                                at_ms,
                            })
                            .await;
                    }
                    Err(e) => {
                        let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                    }
                },
                Err(e) => {
                    let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                }
            }
            true
        }
        Some(GrpcStreamCmd::SendRaw(raw)) => {
            let len = raw.len();
            match encode_grpc_frame(&raw, req.gzip) {
                Ok(frame) => {
                    if let Err(e) = send_stream.send_data(frame, false) {
                        let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                        return false;
                    }
                    let _ = events_tx
                        .send(GrpcStreamEvent::Sent {
                            payload_preview: format!("{len} bytes"),
                            at_ms,
                        })
                        .await;
                }
                Err(e) => {
                    let _ = events_tx.send(GrpcStreamEvent::Error(e.to_string())).await;
                }
            }
            true
        }
        Some(GrpcStreamCmd::HalfClose) => {
            *send_closed = true;
            let _ = send_stream.send_data(Bytes::new(), true);
            true
        }
        Some(GrpcStreamCmd::Cancel) | None => {
            send_stream.send_reset(h2::Reason::CANCEL);
            false
        }
    }
}
