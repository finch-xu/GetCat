//! Protocol and diagnostic templates: GraphQL, gRPC, SSE, MCP (native + raw JSON-RPC),
//! WebSocket, Socket.IO, MQTT, WebRTC, Network Diagnostics, and STUN/TURN.

use getcat_core::mcp::{McpTransport, McpVersion};
use getcat_core::model::{
    BodyKind, DiagSettings, GrpcSettings, IceServerEntry, KeyValue, McpSettings, McpStdioConfig,
    Method, MqttQos, MqttSettings, MqttSubscription, MqttTemplate, MqttVersion, RawFormat,
    RequestBadge, RequestDraft, RequestKind, SocketIoSettings, SocketIoTemplate, SocketIoTransport,
    SocketIoVersion, StunTurnSettings, StunTurnTransport, WebRtcManualRole, WebRtcMode,
    WebRtcSettings, WsTemplate,
};

use super::{RequestTemplate, TemplateCategory, TemplateTag};
use crate::state::request_tab::RequestSection;

// ── API & RPC ──────────────────────────────────────────────────────────────

const GRAPHQL_QUERY: &str = r#"query GetCountry($code: ID!) {
  country(code: $code) {
    code
    name
    capital
    currency
    languages {
      code
      name
    }
  }
}"#;

const GRAPHQL_VARIABLES: &str = r#"{
  // GraphQL variables support JSONC comments and trailing commas
  "code": "US",
}"#;

fn build_graphql_query() -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: "https://countries.trevorblades.com/graphql".into(),
        headers: vec![KeyValue::new("Content-Type", "application/json")],
        body: BodyKind::GraphQl {
            query: GRAPHQL_QUERY.into(),
            variables: GRAPHQL_VARIABLES.into(),
            operation_name: "GetCountry".into(),
        },
        ..Default::default()
    }
}

fn build_grpc_unary() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Grpc,
        url: "http://127.0.0.1:50051".into(),
        grpc: GrpcSettings {
            service: "helloworld.Greeter".into(),
            method: "SayHello".into(),
            message: "{\n  \"name\": \"GetCat\"\n}".into(),
            use_reflection: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn build_sse_stream() -> RequestDraft {
    RequestDraft {
        method: Method::Get,
        url: "http://127.0.0.1:8765/llm?provider=openai&tokens=24".into(),
        headers: vec![KeyValue::new("Accept", "text/event-stream")],
        ..Default::default()
    }
}

// ── MCP (native client + legacy raw JSON-RPC) ──────────────────────────────

const MCP_URL: &str = "http://127.0.0.1:8765/mcp";

const MCP_TOOLS_LIST_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("MCP-Protocol-Version", "2026-07-28"),
    ("Mcp-Method", "tools/list"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const MCP_TOOLS_CALL_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("MCP-Protocol-Version", "2026-07-28"),
    ("Mcp-Method", "tools/call"),
    ("Mcp-Name", "echo"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const MCP_INITIALIZE_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const MCP_SESSION_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "application/json, text/event-stream"),
    ("MCP-Protocol-Version", "2025-06-18"),
    ("Mcp-Session-Id", "YOUR_SESSION_ID"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const MCP_TOOLS_LIST: &str = r#"{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/list",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientInfo": { "name": "GetCat", "version": "1.0" },
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}"#;

const MCP_TOOLS_CALL: &str = r#"{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "echo",
    "arguments": { "text": "Hello from GetCat" },
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientInfo": { "name": "GetCat", "version": "1.0" },
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}"#;

const MCP_INITIALIZE: &str = r#"{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "initialize",
  "params": {
    "protocolVersion": "2025-06-18",
    "capabilities": {},
    "clientInfo": { "name": "GetCat", "version": "1.0" }
  }
}"#;

const MCP_INITIALIZED: &str = r#"{
  "jsonrpc": "2.0",
  "method": "notifications/initialized"
}"#;

const MCP_SESSION_TOOLS_CALL: &str = r#"{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tools/call",
  "params": {
    "name": "echo",
    "arguments": { "text": "Hello from GetCat" }
  }
}"#;

fn build_mcp_native_streamable() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Mcp,
        url: MCP_URL.into(),
        mcp: McpSettings {
            transport: McpTransport::StreamableHttp,
            version: McpVersion::Auto,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn build_mcp_native_stdio() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Mcp,
        url: String::new(),
        mcp: McpSettings {
            transport: McpTransport::Stdio,
            version: McpVersion::Auto,
            stdio: McpStdioConfig {
                command: "python3".into(),
                args: vec!["tools/testserver/mcp_stdio.py".into()],
                inherit_env: true,
                ..Default::default()
            },
        },
        ..Default::default()
    }
}

fn build_mcp_native_legacy_sse() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Mcp,
        url: "http://127.0.0.1:8765/mcp/legacy-sse".into(),
        mcp: McpSettings {
            transport: McpTransport::LegacySse,
            version: McpVersion::Auto,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn raw_mcp_post(headers: &[(&str, &str)], body: &str) -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: MCP_URL.into(),
        headers: headers.iter().map(|(k, v)| KeyValue::new(*k, *v)).collect(),
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: body.into(),
        },
        ..Default::default()
    }
}

fn build_mcp_tools_list() -> RequestDraft {
    raw_mcp_post(MCP_TOOLS_LIST_HEADERS, MCP_TOOLS_LIST)
}

fn build_mcp_tools_call() -> RequestDraft {
    raw_mcp_post(MCP_TOOLS_CALL_HEADERS, MCP_TOOLS_CALL)
}

fn build_mcp_initialize() -> RequestDraft {
    raw_mcp_post(MCP_INITIALIZE_HEADERS, MCP_INITIALIZE)
}

fn build_mcp_initialized() -> RequestDraft {
    raw_mcp_post(MCP_SESSION_HEADERS, MCP_INITIALIZED)
}

fn build_mcp_session_tools_call() -> RequestDraft {
    raw_mcp_post(MCP_SESSION_HEADERS, MCP_SESSION_TOOLS_CALL)
}

// ── Realtime ───────────────────────────────────────────────────────────────

fn build_ws_echo() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::WebSocket,
        url: "ws://127.0.0.1:8765/ws".into(),
        ws_messages: vec![
            WsTemplate {
                name: "Ping".into(),
                text: r#"{"cmd": "ping"}"#.into(),
            },
            WsTemplate {
                name: "Echo JSON".into(),
                text: r#"{"cmd": "echo", "data": {"hello": "GetCat"}}"#.into(),
            },
            WsTemplate {
                name: "Burst (20 frames)".into(),
                text: r#"{"cmd": "burst", "count": 20, "interval": 0.05, "size": 64}"#.into(),
            },
            WsTemplate {
                name: "Binary frame".into(),
                text: r#"{"cmd": "binary", "size": 128}"#.into(),
            },
        ],
        ..Default::default()
    }
}

fn build_socketio_session() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::SocketIo,
        url: "http://127.0.0.1:3000".into(),
        socketio: SocketIoSettings {
            version: SocketIoVersion::V4,
            transport: SocketIoTransport::PollingThenUpgrade,
            path: "/socket.io".into(),
            namespace: "/".into(),
            auth_json: "{\n  // Sent during Socket.IO handshake (JSONC supported)\n  \"token\": \"{{api_token}}\",\n}".into(),
            listeners: vec!["message".into(), "status".into()],
            templates: vec![
                SocketIoTemplate {
                    name: "Send message".into(),
                    event: "message".into(),
                    payload: r#"{"text": "Hello from GetCat"}"#.into(),
                    ack: true,
                },
                SocketIoTemplate {
                    name: "Ping".into(),
                    event: "ping".into(),
                    payload: "{}".into(),
                    ack: false,
                },
            ],
        },
        ..Default::default()
    }
}

fn build_mqtt_pubsub() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Mqtt,
        url: "mqtt://test.mosquitto.org:1883".into(),
        mqtt: MqttSettings {
            version: MqttVersion::V5,
            client_id: "getcat-demo".into(),
            subscriptions: vec![MqttSubscription {
                topic: "getcat/demo/#".into(),
                qos: MqttQos::AtMostOnce,
                enabled: true,
            }],
            templates: vec![MqttTemplate {
                name: "Telemetry JSON".into(),
                topic: "getcat/demo/sensor".into(),
                qos: MqttQos::AtLeastOnce,
                retain: false,
                payload: r#"{"temp": 23.5, "unit": "C"}"#.into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

fn build_webrtc_datachannel() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::WebRtc,
        url: String::new(),
        webrtc: WebRtcSettings {
            mode: WebRtcMode::ManualSdp,
            manual_role: WebRtcManualRole::Offerer,
            ice_servers: vec![IceServerEntry {
                urls: "stun:stun.l.google.com:19302".into(),
                username: String::new(),
                credential: String::new(),
                enabled: true,
            }],
            enable_data_channel: true,
            data_channel_label: "getcat-demo".into(),
            templates: vec![WsTemplate {
                name: "Hello".into(),
                text: r#"{"type": "hello", "from": "GetCat"}"#.into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    }
}

// ── Network & Diagnostics ──────────────────────────────────────────────────

fn build_net_diagnostics() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::Diagnostics,
        url: "https://example.com".into(),
        diag: DiagSettings::default(),
        ..Default::default()
    }
}

fn build_net_stun_turn() -> RequestDraft {
    RequestDraft {
        kind: RequestKind::StunTurn,
        url: "stun:stun.l.google.com:19302".into(),
        stun_turn: StunTurnSettings {
            transport: StunTurnTransport::Udp,
            run_nat_mapping_check: true,
            run_relay_loopback: false,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(super) static TEMPLATES: &[RequestTemplate] = &[
    // API & RPC
    RequestTemplate {
        id: "api-graphql-query",
        category: TemplateCategory::ApiRpc,
        title_override: None,
        title_key: "sidebar.templates.items.api_graphql_query.title",
        desc_key: "sidebar.templates.items.api_graphql_query.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("GQL"),
        tags: &[TemplateTag::GraphQl, TemplateTag::Jsonc],
        keywords: &["graphql", "gql", "query", "variables", "jsonc", "country"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_graphql_query,
    },
    RequestTemplate {
        id: "api-grpc-unary",
        category: TemplateCategory::ApiRpc,
        title_override: None,
        title_key: "sidebar.templates.items.api_grpc_unary.title",
        desc_key: "sidebar.templates.items.api_grpc_unary.desc",
        badge: RequestBadge::Grpc,
        badge_label_override: None,
        tags: &[TemplateTag::Grpc],
        keywords: &["grpc", "protobuf", "proto", "rpc", "unary", "reflection"],
        initial_section: None,
        build_draft: build_grpc_unary,
    },
    RequestTemplate {
        id: "api-sse-stream",
        category: TemplateCategory::ApiRpc,
        title_override: None,
        title_key: "sidebar.templates.items.api_sse_stream.title",
        desc_key: "sidebar.templates.items.api_sse_stream.desc",
        badge: RequestBadge::Method(Method::Get),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Sse, TemplateTag::LocalTestserver],
        keywords: &["sse", "event-stream", "stream", "llm", "testserver"],
        initial_section: None,
        build_draft: build_sse_stream,
    },
    // MCP (Native client first, then raw JSON-RPC debugging requests)
    RequestTemplate {
        id: "mcp-native-streamable",
        category: TemplateCategory::Mcp,
        title_override: None,
        title_key: "sidebar.templates.items.mcp_native_streamable.title",
        desc_key: "sidebar.templates.items.mcp_native_streamable.desc",
        badge: RequestBadge::Mcp,
        badge_label_override: None,
        tags: &[TemplateTag::McpNative, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "streamable",
            "http",
            "tools",
            "resources",
            "prompts",
            "testserver",
        ],
        initial_section: None,
        build_draft: build_mcp_native_streamable,
    },
    RequestTemplate {
        id: "mcp-native-stdio",
        category: TemplateCategory::Mcp,
        title_override: None,
        title_key: "sidebar.templates.items.mcp_native_stdio.title",
        desc_key: "sidebar.templates.items.mcp_native_stdio.desc",
        badge: RequestBadge::Mcp,
        badge_label_override: None,
        tags: &[
            TemplateTag::McpNative,
            TemplateTag::Stdio,
            TemplateTag::LocalTestserver,
        ],
        keywords: &[
            "mcp",
            "stdio",
            "local",
            "subprocess",
            "python",
            "testserver",
        ],
        initial_section: None,
        build_draft: build_mcp_native_stdio,
    },
    RequestTemplate {
        id: "mcp-native-legacy-sse",
        category: TemplateCategory::Mcp,
        title_override: None,
        title_key: "sidebar.templates.items.mcp_native_legacy_sse.title",
        desc_key: "sidebar.templates.items.mcp_native_legacy_sse.desc",
        badge: RequestBadge::Mcp,
        badge_label_override: None,
        tags: &[
            TemplateTag::McpNative,
            TemplateTag::Sse,
            TemplateTag::LocalTestserver,
        ],
        keywords: &["mcp", "sse", "legacy", "2024-11-05", "testserver"],
        initial_section: None,
        build_draft: build_mcp_native_legacy_sse,
    },
    RequestTemplate {
        id: "mcp-tools-list",
        category: TemplateCategory::Mcp,
        title_override: Some("MCP · tools/list (2026-07-28)"),
        title_key: "",
        desc_key: "sidebar.templates.items.mcp_tools_list.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::RawJsonRpc, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "jsonrpc",
            "tools/list",
            "stateless",
            "2026-07-28",
            "raw",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_mcp_tools_list,
    },
    RequestTemplate {
        id: "mcp-tools-call",
        category: TemplateCategory::Mcp,
        title_override: Some("MCP · tools/call (2026-07-28)"),
        title_key: "",
        desc_key: "sidebar.templates.items.mcp_tools_call.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::RawJsonRpc, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "jsonrpc",
            "tools/call",
            "stateless",
            "2026-07-28",
            "raw",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_mcp_tools_call,
    },
    RequestTemplate {
        id: "mcp-initialize",
        category: TemplateCategory::Mcp,
        title_override: Some("MCP · initialize (2025-06-18)"),
        title_key: "",
        desc_key: "sidebar.templates.items.mcp_initialize.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::RawJsonRpc, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "jsonrpc",
            "initialize",
            "session",
            "2025-06-18",
            "raw",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_mcp_initialize,
    },
    RequestTemplate {
        id: "mcp-initialized",
        category: TemplateCategory::Mcp,
        title_override: Some("MCP · notifications/initialized"),
        title_key: "",
        desc_key: "sidebar.templates.items.mcp_initialized.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::RawJsonRpc, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "jsonrpc",
            "notification",
            "initialized",
            "session",
            "raw",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_mcp_initialized,
    },
    RequestTemplate {
        id: "mcp-session-tools-call",
        category: TemplateCategory::Mcp,
        title_override: Some("MCP · tools/call (2025-06-18)"),
        title_key: "",
        desc_key: "sidebar.templates.items.mcp_session_tools_call.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::RawJsonRpc, TemplateTag::LocalTestserver],
        keywords: &[
            "mcp",
            "jsonrpc",
            "tools/call",
            "session",
            "2025-06-18",
            "raw",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_mcp_session_tools_call,
    },
    // Realtime
    RequestTemplate {
        id: "rt-websocket-echo",
        category: TemplateCategory::Realtime,
        title_override: None,
        title_key: "sidebar.templates.items.rt_websocket_echo.title",
        desc_key: "sidebar.templates.items.rt_websocket_echo.desc",
        badge: RequestBadge::WebSocket,
        badge_label_override: None,
        tags: &[TemplateTag::WebSocket, TemplateTag::LocalTestserver],
        keywords: &[
            "websocket",
            "ws",
            "wss",
            "echo",
            "burst",
            "binary",
            "ping",
            "testserver",
        ],
        initial_section: None,
        build_draft: build_ws_echo,
    },
    RequestTemplate {
        id: "rt-socketio-session",
        category: TemplateCategory::Realtime,
        title_override: None,
        title_key: "sidebar.templates.items.rt_socketio_session.title",
        desc_key: "sidebar.templates.items.rt_socketio_session.desc",
        badge: RequestBadge::SocketIo,
        badge_label_override: None,
        tags: &[TemplateTag::SocketIo, TemplateTag::Jsonc],
        keywords: &[
            "socketio",
            "socket.io",
            "sio",
            "realtime",
            "events",
            "ack",
            "jsonc",
        ],
        initial_section: None,
        build_draft: build_socketio_session,
    },
    RequestTemplate {
        id: "rt-mqtt-pubsub",
        category: TemplateCategory::Realtime,
        title_override: None,
        title_key: "sidebar.templates.items.rt_mqtt_pubsub.title",
        desc_key: "sidebar.templates.items.rt_mqtt_pubsub.desc",
        badge: RequestBadge::Mqtt,
        badge_label_override: None,
        tags: &[TemplateTag::Mqtt],
        keywords: &[
            "mqtt",
            "iot",
            "broker",
            "pubsub",
            "topic",
            "qos",
            "mosquitto",
        ],
        initial_section: None,
        build_draft: build_mqtt_pubsub,
    },
    RequestTemplate {
        id: "rt-webrtc-datachannel",
        category: TemplateCategory::Realtime,
        title_override: None,
        title_key: "sidebar.templates.items.rt_webrtc_datachannel.title",
        desc_key: "sidebar.templates.items.rt_webrtc_datachannel.desc",
        badge: RequestBadge::WebRtc,
        badge_label_override: None,
        tags: &[TemplateTag::WebRtc],
        keywords: &["webrtc", "rtc", "datachannel", "sdp", "ice", "whip", "whep"],
        initial_section: None,
        build_draft: build_webrtc_datachannel,
    },
    // Network & Diagnostics
    RequestTemplate {
        id: "net-diagnostics",
        category: TemplateCategory::Diagnostics,
        title_override: None,
        title_key: "sidebar.templates.items.net_diagnostics.title",
        desc_key: "sidebar.templates.items.net_diagnostics.desc",
        badge: RequestBadge::Diagnostics,
        badge_label_override: None,
        tags: &[TemplateTag::Diagnostics],
        keywords: &[
            "diag",
            "diagnostics",
            "dns",
            "tcp",
            "tls",
            "trace",
            "mtr",
            "latency",
        ],
        initial_section: None,
        build_draft: build_net_diagnostics,
    },
    RequestTemplate {
        id: "net-stun-turn",
        category: TemplateCategory::Diagnostics,
        title_override: None,
        title_key: "sidebar.templates.items.net_stun_turn.title",
        desc_key: "sidebar.templates.items.net_stun_turn.desc",
        badge: RequestBadge::StunTurn,
        badge_label_override: None,
        tags: &[TemplateTag::StunTurn],
        keywords: &["stun", "turn", "nat", "ice", "udp", "relay"],
        initial_section: None,
        build_draft: build_net_stun_turn,
    },
];
