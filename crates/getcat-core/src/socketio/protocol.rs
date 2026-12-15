//! Engine.IO (v3/v4) and Socket.IO packet wire codecs.

use serde_json::Value;

use crate::model::SocketIoVersion;

/// Engine.IO handshake response payload (packet type `0`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineOpen {
    pub sid: String,
    #[serde(default)]
    pub upgrades: Vec<String>,
    #[serde(default = "default_ping_interval")]
    pub ping_interval: u64,
    #[serde(default = "default_ping_timeout")]
    pub ping_timeout: u64,
}

fn default_ping_interval() -> u64 {
    25_000
}
fn default_ping_timeout() -> u64 {
    20_000
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnginePacket {
    Open(EngineOpen),
    Close,
    Ping(String),
    Pong(String),
    Message(String),
    Upgrade,
    Noop,
}

impl EnginePacket {
    pub fn encode(&self) -> String {
        match self {
            EnginePacket::Open(open) => {
                format!("0{}", serde_json::to_string(open).unwrap_or_default())
            }
            EnginePacket::Close => "1".to_string(),
            EnginePacket::Ping(data) => format!("2{data}"),
            EnginePacket::Pong(data) => format!("3{data}"),
            EnginePacket::Message(data) => format!("4{data}"),
            EnginePacket::Upgrade => "5".to_string(),
            EnginePacket::Noop => "6".to_string(),
        }
    }

    pub fn decode(raw: &str) -> Result<Self, String> {
        let mut chars = raw.chars();
        let Some(kind) = chars.next() else {
            return Err("empty Engine.IO packet".to_string());
        };
        let rest = chars.as_str();
        match kind {
            '0' => {
                let open: EngineOpen = serde_json::from_str(rest)
                    .map_err(|e| format!("invalid Engine.IO open payload: {e}"))?;
                Ok(EnginePacket::Open(open))
            }
            '1' => Ok(EnginePacket::Close),
            '2' => Ok(EnginePacket::Ping(rest.to_string())),
            '3' => Ok(EnginePacket::Pong(rest.to_string())),
            '4' => Ok(EnginePacket::Message(rest.to_string())),
            '5' => Ok(EnginePacket::Upgrade),
            '6' => Ok(EnginePacket::Noop),
            other => Err(format!("unknown Engine.IO packet type '{other}'")),
        }
    }
}

/// Decodes an HTTP long-polling response body (EIO 4 `\x1e`-delimited or EIO 3 `<len>:<pkt>`).
pub fn decode_polling_payload(
    body: &str,
    version: SocketIoVersion,
) -> Result<Vec<EnginePacket>, String> {
    if body.is_empty() {
        return Ok(Vec::new());
    }
    match version {
        SocketIoVersion::V4 => body
            .split('\x1e')
            .filter(|s| !s.is_empty())
            .map(EnginePacket::decode)
            .collect(),
        SocketIoVersion::V3 => {
            let mut out = Vec::new();
            let mut rest = body;
            while !rest.is_empty() {
                let Some((len_str, after_colon)) = rest.split_once(':') else {
                    // Fallback to single packet if server didn't length-prefix.
                    out.push(EnginePacket::decode(rest)?);
                    break;
                };
                let char_len: usize = len_str
                    .parse()
                    .map_err(|_| format!("invalid EIO3 polling length '{len_str}'"))?;
                let mut byte_end = 0usize;
                for (count, (idx, ch)) in after_colon.char_indices().enumerate() {
                    if count == char_len {
                        byte_end = idx;
                        break;
                    }
                    byte_end = idx + ch.len_utf8();
                }
                let pkt_str = &after_colon[..byte_end];
                out.push(EnginePacket::decode(pkt_str)?);
                rest = &after_colon[byte_end..];
            }
            Ok(out)
        }
    }
}

/// Encodes one or more Engine.IO packets for an HTTP polling POST body.
pub fn encode_polling_payload(packets: &[EnginePacket], version: SocketIoVersion) -> String {
    match version {
        SocketIoVersion::V4 => packets
            .iter()
            .map(EnginePacket::encode)
            .collect::<Vec<_>>()
            .join("\x1e"),
        SocketIoVersion::V3 => packets
            .iter()
            .map(|p| {
                let s = p.encode();
                format!("{}:{s}", s.chars().count())
            })
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SocketIoPacket {
    Connect {
        namespace: String,
        auth: Option<Value>,
    },
    Disconnect {
        namespace: String,
    },
    Event {
        namespace: String,
        ack_id: Option<u64>,
        event: String,
        args: Vec<Value>,
    },
    Ack {
        namespace: String,
        ack_id: u64,
        args: Vec<Value>,
    },
    ConnectError {
        namespace: String,
        data: Value,
    },
    BinaryEvent {
        namespace: String,
        attachments: usize,
        ack_id: Option<u64>,
        event: String,
        args: Vec<Value>,
    },
    BinaryAck {
        namespace: String,
        attachments: usize,
        ack_id: u64,
        args: Vec<Value>,
    },
}

pub fn normalize_namespace(ns: &str) -> String {
    let trimmed = ns.trim();
    if trimmed.is_empty() || trimmed == "/" {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

impl SocketIoPacket {
    pub fn encode(&self) -> String {
        match self {
            SocketIoPacket::Connect { namespace, auth } => {
                let mut out = String::from("0");
                let ns = normalize_namespace(namespace);
                if ns != "/" {
                    out.push_str(&ns);
                    out.push(',');
                }
                if let Some(a) = auth
                    && !a.is_null()
                {
                    out.push_str(&a.to_string());
                }
                out
            }
            SocketIoPacket::Disconnect { namespace } => {
                let ns = normalize_namespace(namespace);
                if ns == "/" {
                    "1".to_string()
                } else {
                    format!("1{ns},")
                }
            }
            SocketIoPacket::Event {
                namespace,
                ack_id,
                event,
                args,
            } => {
                let mut out = String::from("2");
                let ns = normalize_namespace(namespace);
                if ns != "/" {
                    out.push_str(&ns);
                    out.push(',');
                }
                if let Some(id) = ack_id {
                    out.push_str(&id.to_string());
                }
                let mut arr = Vec::with_capacity(1 + args.len());
                arr.push(Value::String(event.clone()));
                arr.extend(args.iter().cloned());
                out.push_str(&Value::Array(arr).to_string());
                out
            }
            SocketIoPacket::Ack {
                namespace,
                ack_id,
                args,
            } => {
                let mut out = String::from("3");
                let ns = normalize_namespace(namespace);
                if ns != "/" {
                    out.push_str(&ns);
                    out.push(',');
                }
                out.push_str(&ack_id.to_string());
                out.push_str(&Value::Array(args.clone()).to_string());
                out
            }
            SocketIoPacket::ConnectError { namespace, data } => {
                let ns = normalize_namespace(namespace);
                if ns == "/" {
                    format!("4{data}")
                } else {
                    format!("4{ns},{data}")
                }
            }
            SocketIoPacket::BinaryEvent {
                namespace,
                attachments,
                ack_id,
                event,
                args,
            } => {
                let mut out = format!("5{attachments}-");
                let ns = normalize_namespace(namespace);
                if ns != "/" {
                    out.push_str(&ns);
                    out.push(',');
                }
                if let Some(id) = ack_id {
                    out.push_str(&id.to_string());
                }
                let mut arr = Vec::with_capacity(1 + args.len());
                arr.push(Value::String(event.clone()));
                arr.extend(args.iter().cloned());
                out.push_str(&Value::Array(arr).to_string());
                out
            }
            SocketIoPacket::BinaryAck {
                namespace,
                attachments,
                ack_id,
                args,
            } => {
                let mut out = format!("6{attachments}-");
                let ns = normalize_namespace(namespace);
                if ns != "/" {
                    out.push_str(&ns);
                    out.push(',');
                }
                out.push_str(&ack_id.to_string());
                out.push_str(&Value::Array(args.clone()).to_string());
                out
            }
        }
    }

    pub fn decode(raw: &str) -> Result<Self, String> {
        let mut chars = raw.chars();
        let Some(kind) = chars.next() else {
            return Err("empty Socket.IO packet".to_string());
        };
        let mut rest = chars.as_str();

        let attachments = if matches!(kind, '5' | '6') {
            let Some((num, after)) = rest.split_once('-') else {
                return Err(format!("missing attachment separator in '{raw}'"));
            };
            let n: usize = num
                .parse()
                .map_err(|_| format!("invalid attachment count '{num}'"))?;
            rest = after;
            n
        } else {
            0
        };

        let namespace = if rest.starts_with('/') {
            match rest.find(',') {
                Some(comma) => {
                    let ns = rest[..comma].to_string();
                    rest = &rest[comma + 1..];
                    ns
                }
                None => {
                    let ns = rest.to_string();
                    rest = "";
                    ns
                }
            }
        } else {
            "/".to_string()
        };

        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let ack_id = if digits_len > 0 && !matches!(kind, '0' | '1' | '4') {
            let id: u64 = rest[..digits_len]
                .parse()
                .map_err(|_| "invalid ack id".to_string())?;
            rest = &rest[digits_len..];
            Some(id)
        } else {
            None
        };

        match kind {
            '0' => {
                let auth = if rest.trim().is_empty() {
                    None
                } else {
                    Some(
                        serde_json::from_str(rest)
                            .map_err(|e| format!("invalid CONNECT payload: {e}"))?,
                    )
                };
                Ok(SocketIoPacket::Connect { namespace, auth })
            }
            '1' => Ok(SocketIoPacket::Disconnect { namespace }),
            '2' | '5' => {
                let arr: Vec<Value> = serde_json::from_str(rest)
                    .map_err(|e| format!("invalid EVENT payload: {e}"))?;
                let mut iter = arr.into_iter();
                let Some(Value::String(event)) = iter.next() else {
                    return Err("EVENT payload missing event name".to_string());
                };
                let args: Vec<Value> = iter.collect();
                if kind == '2' {
                    Ok(SocketIoPacket::Event {
                        namespace,
                        ack_id,
                        event,
                        args,
                    })
                } else {
                    Ok(SocketIoPacket::BinaryEvent {
                        namespace,
                        attachments,
                        ack_id,
                        event,
                        args,
                    })
                }
            }
            '3' | '6' => {
                let ack_id = ack_id.ok_or_else(|| "ACK packet missing id".to_string())?;
                let args: Vec<Value> =
                    serde_json::from_str(rest).map_err(|e| format!("invalid ACK payload: {e}"))?;
                if kind == '3' {
                    Ok(SocketIoPacket::Ack {
                        namespace,
                        ack_id,
                        args,
                    })
                } else {
                    Ok(SocketIoPacket::BinaryAck {
                        namespace,
                        attachments,
                        ack_id,
                        args,
                    })
                }
            }
            '4' => {
                let data = if rest.trim().is_empty() {
                    Value::Null
                } else {
                    serde_json::from_str(rest).unwrap_or_else(|_| Value::String(rest.to_string()))
                };
                Ok(SocketIoPacket::ConnectError { namespace, data })
            }
            other => Err(format!("unknown Socket.IO packet type '{other}'")),
        }
    }
}
