//! Dynamic Protobuf schema loading (`protox` + `prost-reflect`), JSON <-> Protobuf encoding,
//! sample request generation, and gRPC 5-byte length-prefixed framing.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::PathBuf;

use bytes::{BufMut, Bytes, BytesMut};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use prost::Message as _;
use prost_reflect::prost_types::{FileDescriptorProto, FileDescriptorSet};
use prost_reflect::{
    DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
};
use serde_json::{Map, Number, Value};

use super::GrpcError;

/// Maximum decompressed gRPC message size (64 MiB) to guard against malformed length prefixes.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const SAMPLE_MAX_DEPTH: usize = 4;

/// Streaming cardinality of a gRPC method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrpcMethodKind {
    Unary,
    ServerStreaming,
    ClientStreaming,
    BidiStreaming,
}

impl GrpcMethodKind {
    pub fn label(self) -> &'static str {
        match self {
            GrpcMethodKind::Unary => "Unary",
            GrpcMethodKind::ServerStreaming => "Server Stream",
            GrpcMethodKind::ClientStreaming => "Client Stream",
            GrpcMethodKind::BidiStreaming => "Bidi Stream",
        }
    }

    pub fn is_client_streaming(self) -> bool {
        matches!(
            self,
            GrpcMethodKind::ClientStreaming | GrpcMethodKind::BidiStreaming
        )
    }

    pub fn is_server_streaming(self) -> bool {
        matches!(
            self,
            GrpcMethodKind::ServerStreaming | GrpcMethodKind::BidiStreaming
        )
    }
}

/// Metadata describing one RPC method on a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcMethodInfo {
    pub name: String,
    pub kind: GrpcMethodKind,
    pub input_type: String,
    pub output_type: String,
}

/// Metadata describing one gRPC service in a schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcServiceInfo {
    pub full_name: String,
    pub methods: Vec<GrpcMethodInfo>,
}

/// Compiled Protobuf descriptor pool used for dynamic gRPC calls and JSON conversion.
#[derive(Debug, Clone)]
pub struct GrpcSchema {
    pool: DescriptorPool,
}

impl GrpcSchema {
    /// Compiles one or more `.proto` files using pure-Rust `protox` (no external `protoc` binary).
    pub fn from_proto_files(
        files: &[PathBuf],
        import_paths: &[PathBuf],
    ) -> Result<Self, GrpcError> {
        if files.is_empty() {
            return Err(GrpcError::ProtoCompile(
                "no .proto files specified".to_string(),
            ));
        }
        let mut includes: BTreeSet<PathBuf> = import_paths.iter().cloned().collect();
        for f in files {
            if let Some(parent) = f.parent()
                && !parent.as_os_str().is_empty()
            {
                includes.insert(parent.to_path_buf());
            }
        }
        if includes.is_empty() {
            includes.insert(PathBuf::from("."));
        }
        let fds =
            protox::compile(files, includes).map_err(|e| GrpcError::ProtoCompile(e.to_string()))?;
        Self::from_file_descriptor_set(fds)
    }

    /// Builds a schema from a serialized `FileDescriptorSet`.
    pub fn from_descriptor_bytes(bytes: &[u8]) -> Result<Self, GrpcError> {
        let fds =
            FileDescriptorSet::decode(bytes).map_err(|e| GrpcError::Descriptor(e.to_string()))?;
        Self::from_file_descriptor_set(fds)
    }

    /// Builds a schema from individual `FileDescriptorProto` entries (e.g. from Server Reflection).
    pub fn from_file_descriptor_protos(files: Vec<FileDescriptorProto>) -> Result<Self, GrpcError> {
        Self::from_file_descriptor_set(FileDescriptorSet { file: files })
    }

    pub fn from_file_descriptor_set(fds: FileDescriptorSet) -> Result<Self, GrpcError> {
        let pool = DescriptorPool::from_file_descriptor_set(fds)
            .map_err(|e| GrpcError::Descriptor(e.to_string()))?;
        Ok(Self { pool })
    }

    /// Lists all non-reflection services and their methods, sorted by service name.
    pub fn services(&self) -> Vec<GrpcServiceInfo> {
        let mut out: Vec<GrpcServiceInfo> = self
            .pool
            .services()
            .map(|svc| {
                let methods = svc
                    .methods()
                    .map(|m| {
                        let kind = match (m.is_client_streaming(), m.is_server_streaming()) {
                            (false, false) => GrpcMethodKind::Unary,
                            (false, true) => GrpcMethodKind::ServerStreaming,
                            (true, false) => GrpcMethodKind::ClientStreaming,
                            (true, true) => GrpcMethodKind::BidiStreaming,
                        };
                        GrpcMethodInfo {
                            name: m.name().to_string(),
                            kind,
                            input_type: m.input().full_name().to_string(),
                            output_type: m.output().full_name().to_string(),
                        }
                    })
                    .collect();
                GrpcServiceInfo {
                    full_name: svc.full_name().to_string(),
                    methods,
                }
            })
            .collect();
        out.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        out
    }

    pub fn method(&self, service: &str, method: &str) -> Result<MethodDescriptor, GrpcError> {
        let svc = self
            .pool
            .get_service_by_name(service.trim())
            .ok_or_else(|| GrpcError::ServiceNotFound(service.to_string()))?;
        svc.methods()
            .find(|m| m.name() == method.trim())
            .ok_or_else(|| GrpcError::MethodNotFound(service.to_string(), method.to_string()))
    }

    /// Encodes ProtoJSON text into binary Protobuf wire bytes for the given RPC input message.
    pub fn encode_json(
        &self,
        service: &str,
        method: &str,
        json: &str,
    ) -> Result<Vec<u8>, GrpcError> {
        let desc = self.method(service, method)?.input();
        let trimmed = json.trim();
        let effective = if trimmed.is_empty() { "{}" } else { trimmed };
        let mut de = serde_json::Deserializer::from_str(effective);
        let msg = DynamicMessage::deserialize(desc, &mut de)
            .map_err(|e| GrpcError::JsonEncode(e.to_string()))?;
        de.end()
            .map_err(|e| GrpcError::JsonEncode(format!("trailing characters: {e}")))?;
        Ok(msg.encode_to_vec())
    }

    /// Decodes binary Protobuf wire bytes for the given RPC output message into pretty ProtoJSON.
    pub fn decode_to_json(
        &self,
        service: &str,
        method: &str,
        bytes: &[u8],
    ) -> Result<String, GrpcError> {
        let desc = self.method(service, method)?.output();
        let msg = DynamicMessage::decode(desc, bytes)
            .map_err(|e| GrpcError::ProtoDecode(e.to_string()))?;
        serde_json::to_string_pretty(&msg).map_err(|e| GrpcError::ProtoDecode(e.to_string()))
    }

    /// Generates a skeleton JSON request body for the given RPC method's input message.
    pub fn sample_input_json(&self, service: &str, method: &str) -> Result<String, GrpcError> {
        let desc = self.method(service, method)?.input();
        let val = sample_message(&desc, 0);
        serde_json::to_string_pretty(&val).map_err(|e| GrpcError::JsonEncode(e.to_string()))
    }
}

fn sample_message(desc: &MessageDescriptor, depth: usize) -> Value {
    if depth >= SAMPLE_MAX_DEPTH {
        return Value::Object(Map::new());
    }
    let mut map = Map::new();
    let mut seen_oneofs = BTreeSet::new();
    for field in desc.fields() {
        // Populate only the first field of each oneof so the generated JSON is valid ProtoJSON.
        if let Some(oneof) = field.containing_oneof()
            && !seen_oneofs.insert(oneof.name().to_string())
        {
            continue;
        }
        let key = field.json_name().to_string();
        let val = sample_field(&field, depth);
        map.insert(key, val);
    }
    Value::Object(map)
}

fn sample_field(field: &FieldDescriptor, depth: usize) -> Value {
    if field.is_map() {
        let mut map = Map::new();
        if let Kind::Message(entry) = field.kind()
            && let Some(val_field) = entry.get_field_by_name("value")
        {
            map.insert("key".to_string(), sample_kind(val_field.kind(), depth + 1));
        }
        return Value::Object(map);
    }
    let scalar = sample_kind(field.kind(), depth + 1);
    if field.is_list() {
        Value::Array(vec![scalar])
    } else {
        scalar
    }
}

fn sample_kind(kind: Kind, depth: usize) -> Value {
    match kind {
        Kind::Double | Kind::Float => Value::Number(Number::from(0)),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 | Kind::Uint32 | Kind::Fixed32 => {
            Value::Number(Number::from(0))
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 | Kind::Uint64 | Kind::Fixed64 => {
            Value::String("0".to_string())
        }
        Kind::Bool => Value::Bool(false),
        Kind::String => Value::String(String::new()),
        Kind::Bytes => Value::String(String::new()),
        Kind::Enum(e) => e
            .values()
            .next()
            .map(|v| Value::String(v.name().to_string()))
            .unwrap_or_else(|| Value::Number(Number::from(0))),
        Kind::Message(m) => match m.full_name() {
            "google.protobuf.Timestamp" => Value::String("1970-01-01T00:00:00Z".to_string()),
            "google.protobuf.Duration" => Value::String("0s".to_string()),
            "google.protobuf.Empty" => Value::Object(Map::new()),
            "google.protobuf.Struct" => Value::Object(Map::new()),
            "google.protobuf.Value" => Value::Null,
            _ => sample_message(&m, depth),
        },
    }
}

/// Encodes one Protobuf payload into a 5-byte gRPC Length-Prefixed-Message frame.
pub fn encode_grpc_frame(payload: &[u8], gzip: bool) -> Result<Bytes, GrpcError> {
    let (flag, body): (u8, Vec<u8>) = if gzip {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload)
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        let compressed = enc
            .finish()
            .map_err(|e| GrpcError::Transport(e.to_string()))?;
        (1, compressed)
    } else {
        (0, payload.to_vec())
    };
    let len = u32::try_from(body.len())
        .map_err(|_| GrpcError::Transport("gRPC payload exceeds 4 GiB".to_string()))?;
    let mut out = BytesMut::with_capacity(5 + body.len());
    out.put_u8(flag);
    out.put_u32(len);
    out.extend_from_slice(&body);
    Ok(out.freeze())
}

/// Incremental parser for gRPC 5-byte Length-Prefixed-Message streams.
#[derive(Debug, Default)]
pub struct GrpcFrameDecoder {
    buf: BytesMut,
    gzip_enabled: bool,
}

impl GrpcFrameDecoder {
    pub fn new(gzip_enabled: bool) -> Self {
        Self {
            buf: BytesMut::new(),
            gzip_enabled,
        }
    }

    pub fn set_gzip(&mut self, gzip_enabled: bool) {
        self.gzip_enabled = gzip_enabled;
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, GrpcError> {
        if self.buf.len() < 5 {
            return Ok(None);
        }
        let compressed = self.buf[0];
        let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(GrpcError::ProtoDecode(format!(
                "gRPC frame length {len} exceeds {MAX_FRAME_BYTES} bytes"
            )));
        }
        if self.buf.len() < 5 + len {
            return Ok(None);
        }
        let _ = self.buf.split_to(5);
        let frame = self.buf.split_to(len);
        match compressed {
            0 => Ok(Some(frame.to_vec())),
            1 => {
                if !self.gzip_enabled {
                    // Still accept gzipped frames when server compresses even if request didn't,
                    // bounded by MAX_FRAME_BYTES.
                }
                let mut dec = GzDecoder::new(&frame[..]);
                let mut out = Vec::new();
                let mut limited = (&mut dec).take((MAX_FRAME_BYTES + 1) as u64);
                limited
                    .read_to_end(&mut out)
                    .map_err(|e| GrpcError::ProtoDecode(format!("gzip decode error: {e}")))?;
                if out.len() > MAX_FRAME_BYTES {
                    return Err(GrpcError::ProtoDecode(format!(
                        "decompressed gRPC frame exceeds {MAX_FRAME_BYTES} bytes"
                    )));
                }
                Ok(Some(out))
            }
            other => Err(GrpcError::ProtoDecode(format!(
                "unsupported gRPC compression flag: {other}"
            ))),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}
