//! GetCat 核心逻辑：不依赖任何 UI 框架，可独立测试。

pub mod auth;
pub mod body;
pub mod capture_proxy;
pub mod client_cert;
pub mod codegen;
pub mod cookies;
pub mod crypto;
pub mod detect;
pub mod diag;
pub mod diff;
pub mod dns;
pub mod dock_layout;
pub mod export;
pub mod folders;
pub mod fuzzy;
pub mod graphql;
pub mod grpc;
pub mod history;
pub mod http;
pub mod import;
pub mod json_schema;
pub mod jsonpath;
pub mod llm;
pub mod mcp;
pub mod mcp_server;
pub mod mock_server;
pub mod model;
pub mod mqtt;
pub mod ops;
pub mod pipeline;
pub mod postman_env;
pub mod release_notes;
pub mod runner;
pub mod save_name;
pub mod schedule;
pub mod script;
pub mod socketio;
pub mod sse;
pub mod storage;
pub mod store;
pub mod stun;
pub mod sync;
pub mod tls;
pub mod url;
pub mod vars;
pub mod webrtc;
pub mod workspace;
pub mod ws;

/// Encodes `bytes` as lowercase hexadecimal in a single allocation.
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
