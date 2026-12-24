//! gRPC Server Reflection client (`grpc.reflection.v1` with automatic fallback to
//! `grpc.reflection.v1alpha`). Uses minimal wire encoding so no external `.proto` is required.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use prost::Message as _;
use prost::encoding::{WireType, decode_key, decode_varint, encode_key, encode_varint};
use prost_reflect::prost_types::FileDescriptorProto;

use super::GrpcError;
use super::codec::GrpcSchema;
use super::transport::{
    GrpcCallRequest, GrpcStatus, GrpcStreamCmd, GrpcStreamEvent, start_stream_raw,
};

const V1_SERVICE: &str = "grpc.reflection.v1.ServerReflection";
const V1ALPHA_SERVICE: &str = "grpc.reflection.v1alpha.ServerReflection";
const METHOD: &str = "ServerReflectionInfo";

enum ReflectionQuery<'a> {
    ListServices,
    FileContainingSymbol(&'a str),
    FileByFilename(&'a str),
}

/// Encodes `grpc.reflection.v1*.ServerReflectionRequest` (`host` = "", `message_request` oneof).
/// Field numbers are identical between `v1` and `v1alpha`:
/// - 3: `file_by_filename` (string)
/// - 4: `file_containing_symbol` (string)
/// - 7: `list_services` (string)
fn encode_reflection_request(query: ReflectionQuery<'_>) -> Vec<u8> {
    let (field, val) = match query {
        ReflectionQuery::FileByFilename(name) => (3u32, name),
        ReflectionQuery::FileContainingSymbol(sym) => (4u32, sym),
        ReflectionQuery::ListServices => (7u32, ""),
    };
    let mut buf = Vec::with_capacity(val.len() + 8);
    encode_key(field, WireType::LengthDelimited, &mut buf);
    encode_varint(val.len() as u64, &mut buf);
    buf.extend_from_slice(val.as_bytes());
    buf
}

#[derive(Debug)]
enum ReflectionReply {
    FileDescriptors(Vec<Vec<u8>>),
    ServiceNames(Vec<String>),
    Error { code: i32, message: String },
}

/// Decodes `ServerReflectionResponse` (identical wire layout in `v1` and `v1alpha`):
/// - 4: `file_descriptor_response` -> repeated bytes (field 1)
/// - 6: `list_services_response` -> repeated ServiceResponse (field 1 { string name = 1; })
/// - 7: `error_response` -> { int32 error_code = 1; string error_message = 2; }
fn decode_reflection_response(mut bytes: &[u8]) -> Result<ReflectionReply, GrpcError> {
    let mut fds = Vec::new();
    let mut services = Vec::new();
    let mut err: Option<(i32, String)> = None;

    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)
            .map_err(|e| GrpcError::ProtoDecode(format!("reflection tag: {e}")))?;
        match (tag, wire) {
            (4, WireType::LengthDelimited) => {
                let mut inner = read_len_delimited(&mut bytes)?;
                while !inner.is_empty() {
                    let (ftag, fwire) = decode_key(&mut inner)
                        .map_err(|e| GrpcError::ProtoDecode(format!("fd resp tag: {e}")))?;
                    if ftag == 1 && fwire == WireType::LengthDelimited {
                        fds.push(read_len_delimited(&mut inner)?.to_vec());
                    } else {
                        skip_field(fwire, &mut inner)?;
                    }
                }
            }
            (6, WireType::LengthDelimited) => {
                let mut inner = read_len_delimited(&mut bytes)?;
                while !inner.is_empty() {
                    let (stag, swire) = decode_key(&mut inner)
                        .map_err(|e| GrpcError::ProtoDecode(format!("list resp tag: {e}")))?;
                    if stag == 1 && swire == WireType::LengthDelimited {
                        let mut svc = read_len_delimited(&mut inner)?;
                        while !svc.is_empty() {
                            let (ntag, nwire) = decode_key(&mut svc).map_err(|e| {
                                GrpcError::ProtoDecode(format!("svc resp tag: {e}"))
                            })?;
                            if ntag == 1 && nwire == WireType::LengthDelimited {
                                let name = std::str::from_utf8(read_len_delimited(&mut svc)?)
                                    .map_err(|e| GrpcError::ProtoDecode(e.to_string()))?;
                                services.push(name.to_string());
                            } else {
                                skip_field(nwire, &mut svc)?;
                            }
                        }
                    } else {
                        skip_field(swire, &mut inner)?;
                    }
                }
            }
            (7, WireType::LengthDelimited) => {
                let mut inner = read_len_delimited(&mut bytes)?;
                let mut code = 0i32;
                let mut msg = String::new();
                while !inner.is_empty() {
                    let (etag, ewire) = decode_key(&mut inner)
                        .map_err(|e| GrpcError::ProtoDecode(format!("err resp tag: {e}")))?;
                    match (etag, ewire) {
                        (1, WireType::Varint) => {
                            code = decode_varint(&mut inner)
                                .map_err(|e| GrpcError::ProtoDecode(format!("err code: {e}")))?
                                as i32;
                        }
                        (2, WireType::LengthDelimited) => {
                            msg = std::str::from_utf8(read_len_delimited(&mut inner)?)
                                .map_err(|e| GrpcError::ProtoDecode(e.to_string()))?
                                .to_string();
                        }
                        _ => skip_field(ewire, &mut inner)?,
                    }
                }
                err = Some((code, msg));
            }
            _ => skip_field(wire, &mut bytes)?,
        }
    }

    if let Some((code, message)) = err {
        Ok(ReflectionReply::Error { code, message })
    } else if !fds.is_empty() {
        Ok(ReflectionReply::FileDescriptors(fds))
    } else {
        Ok(ReflectionReply::ServiceNames(services))
    }
}

fn read_len_delimited<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8], GrpcError> {
    let len = decode_varint(buf).map_err(|e| GrpcError::ProtoDecode(e.to_string()))? as usize;
    if buf.len() < len {
        return Err(GrpcError::ProtoDecode(
            "unexpected EOF in reflection protobuf".to_string(),
        ));
    }
    let (head, tail) = buf.split_at(len);
    *buf = tail;
    Ok(head)
}

fn skip_field(wire: WireType, buf: &mut &[u8]) -> Result<(), GrpcError> {
    match wire {
        WireType::Varint => {
            decode_varint(buf).map_err(|e| GrpcError::ProtoDecode(e.to_string()))?;
        }
        WireType::SixtyFourBit => {
            if buf.len() < 8 {
                return Err(GrpcError::ProtoDecode("unexpected EOF".to_string()));
            }
            *buf = &buf[8..];
        }
        WireType::LengthDelimited => {
            let _ = read_len_delimited(buf)?;
        }
        WireType::ThirtyTwoBit => {
            if buf.len() < 4 {
                return Err(GrpcError::ProtoDecode("unexpected EOF".to_string()));
            }
            *buf = &buf[4..];
        }
        WireType::StartGroup | WireType::EndGroup => {
            return Err(GrpcError::ProtoDecode(
                "unsupported protobuf group wire type".to_string(),
            ));
        }
    }
    Ok(())
}

/// Discovers services and transitive `FileDescriptorProto`s from a gRPC Server Reflection
/// endpoint, trying `grpc.reflection.v1` first and falling back to `v1alpha`.
pub async fn fetch_reflection_schema(
    url: &str,
    metadata: &[(String, String)],
    use_tls: bool,
    verify_tls: bool,
    timeout: Duration,
) -> Result<GrpcSchema, GrpcError> {
    match fetch_with_service(V1_SERVICE, url, metadata, use_tls, verify_tls, timeout).await {
        Ok(schema) => Ok(schema),
        Err(GrpcError::Rpc { code, .. }) if code == GrpcStatus::UNIMPLEMENTED.0 => {
            fetch_with_service(V1ALPHA_SERVICE, url, metadata, use_tls, verify_tls, timeout).await
        }
        Err(e) => Err(e),
    }
}

async fn fetch_with_service(
    reflection_service: &str,
    url: &str,
    metadata: &[(String, String)],
    use_tls: bool,
    verify_tls: bool,
    timeout: Duration,
) -> Result<GrpcSchema, GrpcError> {
    let req = GrpcCallRequest {
        url: url.to_string(),
        service: reflection_service.to_string(),
        method: METHOD.to_string(),
        message_json: String::new(),
        metadata: metadata.to_vec(),
        use_tls,
        verify_tls,
        gzip: false,
        timeout,
        proxy: crate::model::ProxySettings::default(),
        custom_ca_certs: Vec::new(),
        client_certs: Vec::new(),
    };

    let mut session = start_stream_raw(req, None, false).await?;

    send_reflection_query(&session.outgoing, ReflectionQuery::ListServices).await?;
    let service_names = match recv_reflection_reply(&mut session.events, timeout).await? {
        ReflectionReply::ServiceNames(names) => names,
        ReflectionReply::Error { code, message } => {
            return Err(GrpcError::Rpc {
                code: code as u32,
                message,
            });
        }
        ReflectionReply::FileDescriptors(_) => {
            return Err(GrpcError::ProtoDecode(
                "unexpected file descriptor reply for list_services".to_string(),
            ));
        }
    };

    let mut files_by_name: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut pending_deps: Vec<String> = Vec::new();
    let mut seen_deps: BTreeSet<String> = BTreeSet::new();

    for svc in service_names
        .into_iter()
        .filter(|s| s != V1_SERVICE && s != V1ALPHA_SERVICE)
    {
        send_reflection_query(
            &session.outgoing,
            ReflectionQuery::FileContainingSymbol(&svc),
        )
        .await?;
        match recv_reflection_reply(&mut session.events, timeout).await? {
            ReflectionReply::FileDescriptors(raw_files) => {
                ingest_raw_files(
                    &raw_files,
                    &mut files_by_name,
                    &mut pending_deps,
                    &seen_deps,
                )?;
            }
            ReflectionReply::Error { code, message } => {
                return Err(GrpcError::Rpc {
                    code: code as u32,
                    message,
                });
            }
            ReflectionReply::ServiceNames(_) => {}
        }
    }

    while let Some(dep) = pending_deps.pop() {
        if files_by_name.contains_key(&dep) || !seen_deps.insert(dep.clone()) {
            continue;
        }
        send_reflection_query(&session.outgoing, ReflectionQuery::FileByFilename(&dep)).await?;
        match recv_reflection_reply(&mut session.events, timeout).await? {
            ReflectionReply::FileDescriptors(raw_files) => {
                ingest_raw_files(
                    &raw_files,
                    &mut files_by_name,
                    &mut pending_deps,
                    &seen_deps,
                )?;
            }
            ReflectionReply::Error { .. } => {
                // Keep going if a well-known dependency isn't served separately.
            }
            ReflectionReply::ServiceNames(_) => {}
        }
    }

    let _ = session.outgoing.send(GrpcStreamCmd::HalfClose).await;
    GrpcSchema::from_file_descriptor_protos(files_by_name.into_values().collect())
}

async fn send_reflection_query(
    outgoing: &tokio::sync::mpsc::Sender<GrpcStreamCmd>,
    q: ReflectionQuery<'_>,
) -> Result<(), GrpcError> {
    let raw = encode_reflection_request(q);
    outgoing
        .send(GrpcStreamCmd::SendRaw(raw))
        .await
        .map_err(|_| GrpcError::Transport("reflection stream closed".to_string()))
}

async fn recv_reflection_reply(
    events: &mut tokio::sync::mpsc::Receiver<GrpcStreamEvent>,
    timeout: Duration,
) -> Result<ReflectionReply, GrpcError> {
    loop {
        match tokio::time::timeout(timeout, events.recv()).await {
            Err(_) => return Err(GrpcError::Timeout),
            Ok(None) => {
                return Err(GrpcError::Transport(
                    "reflection stream ended unexpectedly".to_string(),
                ));
            }
            Ok(Some(
                GrpcStreamEvent::Opened
                | GrpcStreamEvent::Headers(_)
                | GrpcStreamEvent::Sent { .. },
            )) => continue,
            Ok(Some(GrpcStreamEvent::Message { raw_bytes, .. })) => {
                return decode_reflection_response(&raw_bytes);
            }
            Ok(Some(GrpcStreamEvent::Trailers {
                status, message, ..
            })) => {
                return Err(GrpcError::Rpc {
                    code: status.0,
                    message: if message.is_empty() {
                        status.name().to_string()
                    } else {
                        message
                    },
                });
            }
            Ok(Some(GrpcStreamEvent::Error(e))) => return Err(GrpcError::Transport(e)),
        }
    }
}

fn ingest_raw_files(
    raw_files: &[Vec<u8>],
    files_by_name: &mut BTreeMap<String, FileDescriptorProto>,
    pending_deps: &mut Vec<String>,
    seen_deps: &BTreeSet<String>,
) -> Result<(), GrpcError> {
    for raw in raw_files {
        let fdp = FileDescriptorProto::decode(&raw[..])
            .map_err(|e| GrpcError::Descriptor(e.to_string()))?;
        let name = fdp.name.clone().unwrap_or_default();
        for dep in &fdp.dependency {
            if !files_by_name.contains_key(dep) && !seen_deps.contains(dep) {
                pending_deps.push(dep.clone());
            }
        }
        if !name.is_empty() {
            files_by_name.entry(name).or_insert(fdp);
        }
    }
    Ok(())
}
