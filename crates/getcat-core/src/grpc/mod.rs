//! Dynamic gRPC client: `.proto` compilation (`protox`), Server Reflection, dynamic
//! Protobuf <-> JSON coding (`prost-reflect`), and HTTP/2 transport (`h2`).

pub mod codec;
pub mod reflection;
pub mod transport;

#[cfg(test)]
mod tests;

pub use codec::{
    GrpcFrameDecoder, GrpcMethodInfo, GrpcMethodKind, GrpcSchema, GrpcServiceInfo,
    encode_grpc_frame,
};
pub use reflection::fetch_reflection_schema;
pub use transport::{
    GrpcCallRequest, GrpcEndpoint, GrpcStatus, GrpcStreamCmd, GrpcStreamEvent, GrpcStreamSession,
    GrpcUnaryResponse, invoke_unary, invoke_unary_raw, parse_grpc_endpoint, start_stream,
    start_stream_raw,
};

use crate::model::RequestDraft;

#[derive(Debug, thiserror::Error)]
pub enum GrpcError {
    #[error("invalid gRPC URL: {0}")]
    InvalidUrl(String),
    #[error("invalid metadata header '{0}'")]
    InvalidHeader(String),
    #[error("failed to compile .proto files: {0}")]
    ProtoCompile(String),
    #[error("invalid descriptor: {0}")]
    Descriptor(String),
    #[error("service '{0}' not found")]
    ServiceNotFound(String),
    #[error("method '{0}/{1}' not found")]
    MethodNotFound(String, String),
    #[error("JSON encode error: {0}")]
    JsonEncode(String),
    #[error("Protobuf decode error: {0}")]
    ProtoDecode(String),
    #[error("connection timed out")]
    Timeout,
    #[error("transport error: {0}")]
    Transport(String),
    #[error("gRPC error ({code}): {message}")]
    Rpc { code: u32, message: String },
}

/// Returns `true` if the URL uses an explicit `grpc://` or `grpcs://` scheme.
pub fn is_grpc_url(url: &str) -> bool {
    let bytes = url.trim_start().as_bytes();
    (bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"grpc://"))
        || (bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"grpcs://"))
}

/// Formats a ready-to-run `grpcurl` CLI command from a gRPC `RequestDraft`.
pub fn format_grpcurl(draft: &RequestDraft) -> String {
    let mut parts = vec!["grpcurl".to_string()];
    let trimmed_url = draft.url.trim();
    let endpoint = parse_grpc_endpoint(
        if trimmed_url.is_empty() {
            "localhost:50051"
        } else {
            trimmed_url
        },
        draft.grpc.use_tls,
    );

    let (use_tls, authority) = match endpoint {
        Ok(ep) => (ep.use_tls, ep.authority),
        Err(_) => (
            draft.grpc.use_tls,
            if trimmed_url.is_empty() {
                "localhost:50051".to_string()
            } else {
                trimmed_url.to_string()
            },
        ),
    };

    if !use_tls {
        parts.push("-plaintext".to_string());
    }
    for dir in &draft.grpc.import_paths {
        parts.push(format!(
            "-import-path {}",
            shell_quote(&dir.to_string_lossy())
        ));
    }
    for file in &draft.grpc.proto_files {
        parts.push(format!("-proto {}", shell_quote(&file.to_string_lossy())));
    }
    for h in draft
        .headers
        .iter()
        .filter(|h| h.enabled && !h.key.trim().is_empty())
    {
        parts.push(format!(
            "-H {}",
            shell_quote(&format!("{}: {}", h.key.trim(), h.value))
        ));
    }
    let msg = draft.grpc.message.trim();
    if !msg.is_empty() {
        parts.push(format!("-d {}", shell_quote(msg)));
    }
    parts.push(shell_quote(&authority));

    let svc = draft.grpc.service.trim();
    let method = draft.grpc.method.trim();
    if !svc.is_empty() && !method.is_empty() {
        parts.push(format!("{svc}/{method}"));
    } else if !svc.is_empty() {
        parts.push(format!("describe {svc}"));
    } else {
        parts.push("list".to_string());
    }
    parts.join(" \\\n  ")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
