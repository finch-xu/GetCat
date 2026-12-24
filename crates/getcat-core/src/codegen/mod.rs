//! 把一份 [`RequestDraft`] 转成可直接运行的示例代码（curl / Python）。
//!
//! 生成的代码必须**等于 GetCat 真正发出去的请求**，所以这里不重写任何拼装逻辑：
//! URL 合成、路径参数替换、query 拼接、header 校验、Body 编码全部走
//! [`crate::http::prepare`]，本模块只负责两件事——
//!
//! 1. 按 reqwest 的真实合并语义补齐 header（见 [`merge_headers`]）；
//! 2. 把结果渲染成目标语言的字符串。
//!
//! 刻意**不**生成 TLS 校验、重定向、超时相关的参数：那些是 GetCat 的运行时设置，
//! 不属于「这条请求是什么」，带进代码只会让命令行变长而不变准。

pub(crate) mod curl;
mod go;
mod httpie;
mod java;
mod js_fetch;
mod node_axios;
mod powershell;
mod python;
mod rust_reqwest;
mod swift;

use crate::http::{RequestError, merge_effective_headers, prepare};
use crate::model::{RequestDraft, RequestKind};

/// URL 还没填时代入的占位。用 RFC 2606 保留给文档示例的域名，
/// 一眼能看出是占位、又不会指向任何真实主机。
pub const PLACEHOLDER_URL: &str = "https://api.example.com/path";

/// 生成目标。判别值即界面上分段控件的位置，`ALL` 的顺序必须与变体声明顺序一致（有测试钉住）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodeTarget {
    #[default]
    Curl,
    CurlWindows,
    Httpie,
    JavaScriptFetch,
    NodeAxios,
    PythonRequests,
    GoNetHttp,
    RustReqwest,
    JavaHttpClient,
    SwiftUrlSession,
    PowerShell,
    McpConfigJson,
    ClaudeCli,
}

impl CodeTarget {
    pub const ALL: [CodeTarget; 11] = [
        CodeTarget::Curl,
        CodeTarget::CurlWindows,
        CodeTarget::Httpie,
        CodeTarget::JavaScriptFetch,
        CodeTarget::NodeAxios,
        CodeTarget::PythonRequests,
        CodeTarget::GoNetHttp,
        CodeTarget::RustReqwest,
        CodeTarget::JavaHttpClient,
        CodeTarget::SwiftUrlSession,
        CodeTarget::PowerShell,
    ];

    pub const MCP_TARGETS: [CodeTarget; 4] = [
        CodeTarget::McpConfigJson,
        CodeTarget::ClaudeCli,
        CodeTarget::Curl,
        CodeTarget::CurlWindows,
    ];

    pub fn targets_for(kind: RequestKind) -> &'static [CodeTarget] {
        if kind == RequestKind::Mcp {
            &Self::MCP_TARGETS
        } else {
            &Self::ALL
        }
    }

    /// `ALL` 里的下标，就是分段控件上的位置（与 [`crate::model::RawFormat::index`] 对称）。
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(CodeTarget::Curl)
    }

    /// 技术专名，照 `templates::TemplateGroup::label` 的先例不进 i18n。
    pub fn label(self) -> &'static str {
        match self {
            CodeTarget::Curl => "cURL",
            CodeTarget::CurlWindows => "cURL (Windows)",
            CodeTarget::Httpie => "HTTPie",
            CodeTarget::JavaScriptFetch => "JavaScript (fetch)",
            CodeTarget::NodeAxios => "Node.js (axios)",
            CodeTarget::PythonRequests => "Python (requests)",
            CodeTarget::GoNetHttp => "Go (net/http)",
            CodeTarget::RustReqwest => "Rust (reqwest)",
            CodeTarget::JavaHttpClient => "Java (HttpClient)",
            CodeTarget::SwiftUrlSession => "Swift (URLSession)",
            CodeTarget::PowerShell => "PowerShell",
            CodeTarget::McpConfigJson => "MCP JSON",
            CodeTarget::ClaudeCli => "Claude Code CLI",
        }
    }

    /// 只读编辑器使用的语法高亮 id（与 [`crate::model::RawFormat::editor_language`] 对称）。
    pub fn editor_language(self) -> &'static str {
        match self {
            CodeTarget::Curl
            | CodeTarget::CurlWindows
            | CodeTarget::Httpie
            | CodeTarget::ClaudeCli => "bash",
            CodeTarget::JavaScriptFetch | CodeTarget::NodeAxios => "javascript",
            CodeTarget::PythonRequests => "python",
            CodeTarget::GoNetHttp => "go",
            CodeTarget::RustReqwest => "rust",
            CodeTarget::JavaHttpClient => "java",
            CodeTarget::SwiftUrlSession => "swift",
            CodeTarget::PowerShell => "powershell",
            CodeTarget::McpConfigJson => "json",
        }
    }
}

/// 把一份草稿转成目标语言的代码。
///
/// `disabled_default_headers` 直接透传 [`crate::model::RequestSettings::disabled_default_headers`]；
/// 刻意只收这一个字段而不是整份设置，免得后来者顺手把 TLS / 超时也读进来。
///
/// URL 为空或非法、header 非法、form-data 未选文件都由 `prepare` 以 [`RequestError`] 形式返回。
pub fn generate(
    draft: &RequestDraft,
    disabled_default_headers: &[String],
    target: CodeTarget,
) -> Result<String, RequestError> {
    generate_named(draft, None, disabled_default_headers, target)
}

/// Like [`generate`], accepting an optional saved request name used as the server key when
/// exporting MCP configurations (`MCP JSON` / `Claude Code CLI`).
pub fn generate_named(
    draft: &RequestDraft,
    request_name: Option<&str>,
    disabled_default_headers: &[String],
    target: CodeTarget,
) -> Result<String, RequestError> {
    let kind = draft.resolved_kind();
    if kind == RequestKind::Diagnostics {
        let windows = matches!(target, CodeTarget::CurlWindows);
        return Ok(crate::diag::format_cli_commands(
            &draft.url,
            &draft.diag,
            windows,
        ));
    }
    if kind == RequestKind::Grpc {
        return Ok(crate::grpc::format_grpcurl(draft));
    }
    if kind == RequestKind::StunTurn {
        return Ok(crate::stun::format_cli_command(draft));
    }
    if kind == RequestKind::S3 {
        let s = &draft.s3;
        let query = s.operation.default_query(&s.prefix);
        let bucket = if s.operation.needs_bucket() {
            s.bucket.as_str()
        } else {
            ""
        };
        let key = s.operation.needs_key().then_some(s.object_key.as_str());
        let url = crate::storage::s3::build_s3_url(
            &s.endpoint,
            bucket,
            key,
            s.path_style,
            query.as_deref(),
        )
        .map(|u| u.to_string())
        .unwrap_or_else(|_| draft.url.clone());
        return Ok(crate::storage::format_curl(
            s.operation.method(),
            &url,
            &[],
            None,
        ));
    }
    if kind == RequestKind::WebDav {
        let d = &draft.webdav;
        let base = draft.url.trim().trim_end_matches('/');
        let rel = d.target_path.trim().trim_start_matches('/');
        let url = if rel.is_empty() {
            format!("{base}/")
        } else {
            format!("{base}/{rel}")
        };
        let mut headers = Vec::new();
        if d.method.uses_depth() {
            headers.push(("Depth".into(), d.depth.as_str().into()));
        }
        let body = (!d.xml_body.trim().is_empty()).then_some(d.xml_body.as_str());
        return Ok(crate::storage::format_curl(
            d.method.as_str(),
            &url,
            &headers,
            body,
        ));
    }
    if kind == RequestKind::WebRtc {
        return Ok(crate::webrtc::format_cli_command(draft));
    }
    if kind == RequestKind::Mcp {
        return Ok(match target {
            CodeTarget::McpConfigJson => crate::mcp::config::format_mcp_json(draft, request_name),
            CodeTarget::ClaudeCli => crate::mcp::config::format_claude_cli(draft, request_name),
            CodeTarget::CurlWindows => crate::mcp::config::format_mcp_curl(draft, true),
            _ => crate::mcp::config::format_mcp_curl(draft, false),
        });
    }

    // URL 还没填是新建 Tab 的正常状态，不该当错误报——代入占位先给出骨架，
    // 用户至少能看到目标语言长什么样。填错了的（非法 scheme、非法 header、
    // form-data 没选文件）仍旧照常报错，那是真的需要他去改。
    let placeholder;
    let draft = if draft.url.trim().is_empty() {
        placeholder = RequestDraft {
            url: PLACEHOLDER_URL.to_string(),
            ..draft.clone()
        };
        &placeholder
    } else {
        draft
    };

    let req = prepare(draft)?;
    // 这次请求实际会发出去的完整 header 列表，顺序与 reqwest 的行为一致
    // （见 `http::execute_with_threshold` 里的同名处理）：
    //
    // 1. 用户自己填的头，但丢掉 `Content-Length` / `Transfer-Encoding` / `Host`
    //    （由 hyper 按实际 body 与连接计算）；body 是 multipart 时连 `Content-Type` 也丢掉
    //    （boundary 只能由库生成）。
    // 2. 用户没填 `Content-Type` 时，补上 Body 自带的那个（`OutboundBody::File` 只在
    //    content_type 是 Some 时才发这个头，binary 且用户没选类型时不发 Content-Type）。
    // 3. 最后补默认头：跳过被用户关掉的，也跳过用户已经写过的同名头
    //    （reqwest 以 vacant-entry 语义合并 client 级默认头）。
    let headers = merge_effective_headers(&req, disabled_default_headers, false);
    Ok(match target {
        CodeTarget::Curl | CodeTarget::McpConfigJson | CodeTarget::ClaudeCli => {
            curl::render(&req, &headers, &draft.options, curl::Shell::Posix)
        }
        CodeTarget::CurlWindows => {
            curl::render(&req, &headers, &draft.options, curl::Shell::WindowsCmd)
        }
        CodeTarget::Httpie => httpie::render(&req, &headers),
        CodeTarget::JavaScriptFetch => js_fetch::render(&req, &headers),
        CodeTarget::NodeAxios => node_axios::render(&req, &headers),
        CodeTarget::PythonRequests => python::render_requests(&req, &headers),
        CodeTarget::GoNetHttp => go::render(&req, &headers),
        CodeTarget::RustReqwest => rust_reqwest::render(&req, &headers),
        CodeTarget::JavaHttpClient => java::render(&req, &headers),
        CodeTarget::SwiftUrlSession => swift::render(&req, &headers),
        CodeTarget::PowerShell => powershell::render(&req, &headers),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::USER_AGENT_VALUE;
    use crate::model::{BodyKind, FormField, KeyValue, Method, RawFormat};
    use std::path::PathBuf;

    /// 一份「什么都有」的草稿：path 参数、query、自定义 header、JSON body。
    fn full_draft() -> RequestDraft {
        RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/users/{id}".into(),
            path_params: vec![KeyValue::new("id", "42")],
            params: vec![KeyValue::new("page", "2")],
            headers: vec![KeyValue::new("Authorization", "Bearer sk-test")],
            disabled_global_headers: Vec::new(),
            auth: Default::default(),
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\n  \"name\": \"cat\"\n}".into(),
            },
            pre_ops: Vec::new(),
            post_ops: Vec::new(),
            pre_script: Default::default(),
            post_script: Default::default(),
            kind: crate::model::RequestKind::Http,
            mcp: crate::model::McpSettings::default(),
            diag: crate::model::DiagSettings::default(),
            grpc: crate::model::GrpcSettings::default(),
            socketio: crate::model::SocketIoSettings::default(),
            mqtt: crate::model::MqttSettings::default(),
            stun_turn: crate::model::StunTurnSettings::default(),
            webrtc: crate::model::WebRtcSettings::default(),
            s3: crate::model::S3Settings::default(),
            webdav: crate::model::WebDavSettings::default(),
            ws_messages: Vec::new(),
            options: Default::default(),
            description: String::new(),
        }
    }

    #[test]
    fn curl_renders_method_url_headers_and_body() {
        let code = generate(&full_draft(), &[], CodeTarget::Curl).unwrap();
        assert_eq!(
            code,
            format!(
                "curl -X POST 'https://api.example.com/v1/users/42?page=2' \\\n  \
                 -H 'Authorization: Bearer sk-test' \\\n  \
                 -H 'Content-Type: application/json' \\\n  \
                 -H 'Accept: */*' \\\n  \
                 -H 'Accept-Encoding: gzip, br, zstd' \\\n  \
                 -H 'User-Agent: {USER_AGENT_VALUE}' \\\n  \
                 -H 'Connection: keep-alive' \\\n  \
                 -d '{{\n  \"name\": \"cat\"\n}}'"
            )
        );
    }

    #[test]
    fn curl_carries_protocol_and_tls_options() {
        use crate::model::{HttpVersionPref, RequestOptions, TlsVersionPref};
        let draft = RequestDraft {
            method: Method::Get,
            body: BodyKind::None,
            headers: Vec::new(),
            options: RequestOptions {
                http_version: HttpVersionPref::Http2,
                tls_version: TlsVersionPref::Tls12,
                ..Default::default()
            },
            ..full_draft()
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(
            code.starts_with(
                "curl -X GET 'https://api.example.com/v1/users/42?page=2' \\\n  --http2 \\\n  --tls-max 1.2"
            ),
            "{code}"
        );
        let h3 = RequestDraft {
            options: RequestOptions {
                http_version: HttpVersionPref::Http3,
                ..Default::default()
            },
            ..draft.clone()
        };
        assert!(
            generate(&h3, &[], CodeTarget::Curl)
                .unwrap()
                .contains("--http3-only")
        );
        // 生成的命令再导入回来，选项不丢
        let back = crate::import::curl::parse(&code).unwrap().draft;
        assert_eq!(back.options.http_version, HttpVersionPref::Http2);
        assert_eq!(back.options.tls_version, TlsVersionPref::Tls12);
    }

    #[test]
    fn python_requests_keeps_the_query_in_the_url() {
        let code = generate(&full_draft(), &[], CodeTarget::PythonRequests).unwrap();
        assert_eq!(
            code,
            format!(
                "import requests\n\n\
                 url = \"https://api.example.com/v1/users/42?page=2\"\n\n\
                 payload = \"{{\\n  \\\"name\\\": \\\"cat\\\"\\n}}\"\n\
                 headers = {{\n\
                 \x20   \"Authorization\": \"Bearer sk-test\",\n\
                 \x20   \"Content-Type\": \"application/json\",\n\
                 \x20   \"Accept\": \"*/*\",\n\
                 \x20   \"Accept-Encoding\": \"gzip, br, zstd\",\n\
                 \x20   \"User-Agent\": \"{USER_AGENT_VALUE}\",\n\
                 \x20   \"Connection\": \"keep-alive\"\n\
                 }}\n\n\
                 response = requests.request(\"POST\", url, data=payload, headers=headers)\n\n\
                 print(response.text)\n"
            )
        );
    }

    #[test]
    fn disabled_default_headers_are_left_out() {
        let disabled = vec!["user-agent".to_string(), "connection".to_string()];
        let code = generate(&full_draft(), &disabled, CodeTarget::Curl).unwrap();
        assert!(!code.contains("User-Agent"), "{code}");
        assert!(!code.contains("Connection"), "{code}");
        assert!(code.contains("-H 'Accept: */*'"), "{code}");
    }

    /// reqwest 以 vacant-entry 语义合并 client 级默认头，请求自己填的同名头天然优先。
    #[test]
    fn user_headers_win_over_the_defaults() {
        let mut draft = full_draft();
        draft
            .headers
            .push(KeyValue::new("User-Agent", "my-agent/1.0"));
        draft
            .headers
            .push(KeyValue::new("Content-Type", "application/vnd.api+json"));
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(code.contains("-H 'User-Agent: my-agent/1.0'"), "{code}");
        assert_eq!(code.matches("User-Agent").count(), 1, "{code}");
        assert!(
            code.contains("-H 'Content-Type: application/vnd.api+json'"),
            "{code}"
        );
        assert_eq!(code.matches("Content-Type").count(), 1, "{code}");
    }

    /// Content-Length / Transfer-Encoding / Host 由 hyper 按实际 body 与连接计算，
    /// GetCat 发送时就把用户填的丢掉了，生成的代码同样不能带。
    #[test]
    fn hop_by_hop_headers_are_dropped() {
        let mut draft = full_draft();
        draft.headers.push(KeyValue::new("Content-Length", "999"));
        draft
            .headers
            .push(KeyValue::new("Host", "spoofed.example.com"));
        draft
            .headers
            .push(KeyValue::new("Transfer-Encoding", "chunked"));
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(!code.contains("Content-Length"), "{code}");
        assert!(!code.contains("Host"), "{code}");
        assert!(!code.contains("Transfer-Encoding"), "{code}");
    }

    #[test]
    fn multipart_drops_the_user_content_type_because_only_the_client_knows_the_boundary() {
        let mut draft = full_draft();
        draft
            .headers
            .push(KeyValue::new("Content-Type", "multipart/form-data"));
        draft.body = BodyKind::FormData {
            fields: vec![FormField::text("note", "hi")],
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(!code.contains("Content-Type"), "{code}");
        assert!(code.contains("-F 'note=hi'"), "{code}");
    }

    #[test]
    fn graphql_body_generates_the_json_payload() {
        let mut draft = full_draft();
        draft.headers.clear();
        draft.body = BodyKind::GraphQl {
            query: "{ me { id } }".into(),
            variables: "{\"a\": 1}".into(),
            operation_name: String::new(),
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(code.contains("Content-Type: application/json"), "{code}");
        assert!(
            code.contains(r#"{"query":"{ me { id } }","variables":{"a":1}}"#),
            "{code}"
        );
        let py = generate(&draft, &[], CodeTarget::PythonRequests).unwrap();
        assert!(py.contains("query"), "{py}");
    }

    #[test]
    fn posix_curl_escapes_single_quotes() {
        let mut draft = full_draft();
        draft.headers = vec![KeyValue::new("X-Note", "it's fine")];
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(code.contains(r"-H 'X-Note: it'\''s fine'"), "{code}");
    }

    #[test]
    fn windows_curl_uses_caret_continuations_and_a_single_line_body() {
        let code = generate(&full_draft(), &[], CodeTarget::CurlWindows).unwrap();
        assert!(code.contains(" ^\n"), "应当用 ^ 续行：{code}");
        assert!(!code.contains(" \\\n"), "不该出现 POSIX 的续行：{code}");
        assert!(
            code.contains("-d \"{   \\\"name\\\": \\\"cat\\\" }\""),
            "{code}"
        );
    }

    /// cmd 会展开 `%VAR%`，写进命令行的百分号必须加倍；孤立的反斜杠是字面量，不动。
    #[test]
    fn windows_curl_doubles_percent_signs() {
        let mut draft = full_draft();
        draft.headers = vec![KeyValue::new("X-Path", "%TEMP%\\out")];
        let code = generate(&draft, &[], CodeTarget::CurlWindows).unwrap();
        assert!(code.contains("-H \"X-Path: %%TEMP%%\\out\""), "{code}");
    }

    #[test]
    fn binary_body_becomes_a_file_reference() {
        let mut draft = full_draft();
        draft.body = BodyKind::Binary {
            path: PathBuf::from("/tmp/photo.png"),
            content_type: Some("image/png".into()),
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(code.contains("--data-binary '@/tmp/photo.png'"), "{code}");
        assert!(code.contains("-H 'Content-Type: image/png'"), "{code}");
    }

    /// `OutboundBody::File` 只在 content_type 是 Some 时才补这个头——没选类型时
    /// GetCat 自己也不发 Content-Type，代码里同样不该凭空冒出来。
    #[test]
    fn binary_body_without_a_type_sends_no_content_type() {
        let mut draft = full_draft();
        draft.body = BodyKind::Binary {
            path: PathBuf::from("/tmp/blob.bin"),
            content_type: None,
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(!code.contains("Content-Type"), "{code}");
    }

    #[test]
    fn form_data_files_carry_the_guessed_type_in_curl() {
        let mut draft = full_draft();
        draft.body = BodyKind::FormData {
            fields: vec![
                FormField::text("note", "hi"),
                FormField::file("avatar", PathBuf::from("/tmp/a.png")),
            ],
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(code.contains("-F 'note=hi'"), "{code}");
        assert!(
            code.contains("-F 'avatar=@/tmp/a.png;type=image/png'"),
            "{code}"
        );
    }

    #[test]
    fn requests_uses_files_for_form_data() {
        let mut draft = full_draft();
        draft.body = BodyKind::FormData {
            fields: vec![
                FormField::text("note", "hi"),
                FormField::file("avatar", PathBuf::from("/tmp/a.png")),
            ],
        };
        let code = generate(&draft, &[], CodeTarget::PythonRequests).unwrap();
        assert!(code.contains("payload = {\"note\": \"hi\"}"), "{code}");
        assert!(
            code.contains(
                "files = [(\"avatar\", (\"a.png\", open(\"/tmp/a.png\", \"rb\"), \"image/png\"))]"
            ),
            "{code}"
        );
        assert!(
            code.contains("data=payload, files=files, headers=headers"),
            "{code}"
        );
    }

    /// requests 接受 file-like 对象并流式上传，不必先 read() 进内存。
    #[test]
    fn requests_streams_a_binary_body() {
        let mut draft = full_draft();
        draft.body = BodyKind::Binary {
            path: PathBuf::from("/tmp/blob.bin"),
            content_type: None,
        };
        let code = generate(&draft, &[], CodeTarget::PythonRequests).unwrap();
        assert!(
            code.contains("payload = open(\"/tmp/blob.bin\", \"rb\")\n"),
            "{code}"
        );
        assert!(!code.contains(".read()"), "requests 不必先读进内存：{code}");
    }

    #[test]
    fn targets_round_trip_through_their_index() {
        for (ix, target) in CodeTarget::ALL.iter().enumerate() {
            assert_eq!(target.index(), ix);
            assert_eq!(CodeTarget::from_index(ix), *target);
        }
        assert_eq!(CodeTarget::from_index(99), CodeTarget::Curl);
        assert_eq!(CodeTarget::default(), CodeTarget::Curl);
    }

    #[test]
    fn each_target_names_a_highlighter_language() {
        assert_eq!(CodeTarget::Curl.editor_language(), "bash");
        assert_eq!(CodeTarget::CurlWindows.editor_language(), "bash");
        assert_eq!(CodeTarget::Httpie.editor_language(), "bash");
        assert_eq!(CodeTarget::JavaScriptFetch.editor_language(), "javascript");
        assert_eq!(CodeTarget::NodeAxios.editor_language(), "javascript");
        assert_eq!(CodeTarget::PythonRequests.editor_language(), "python");
        assert_eq!(CodeTarget::GoNetHttp.editor_language(), "go");
        assert_eq!(CodeTarget::RustReqwest.editor_language(), "rust");
        assert_eq!(CodeTarget::JavaHttpClient.editor_language(), "java");
        assert_eq!(CodeTarget::SwiftUrlSession.editor_language(), "swift");
        assert_eq!(CodeTarget::PowerShell.editor_language(), "powershell");
        assert_eq!(CodeTarget::McpConfigJson.editor_language(), "json");
        assert_eq!(CodeTarget::ClaudeCli.editor_language(), "bash");
    }

    #[test]
    fn mcp_targets_and_generate_named_produce_claude_json_and_cli() {
        use crate::mcp::{McpTransport, McpVersion};
        use crate::model::{AuthConfig, McpSettings, McpStdioConfig};

        assert_eq!(
            CodeTarget::targets_for(RequestKind::Mcp),
            &CodeTarget::MCP_TARGETS
        );
        assert_eq!(CodeTarget::targets_for(RequestKind::Http), &CodeTarget::ALL);

        let draft = RequestDraft {
            kind: RequestKind::Mcp,
            url: "https://mcp.example.com/mcp".into(),
            auth: AuthConfig::Bearer {
                token: "tok".into(),
            },
            mcp: McpSettings {
                transport: McpTransport::StreamableHttp,
                version: McpVersion::Auto,
                ..Default::default()
            },
            ..Default::default()
        };
        let json_out =
            generate_named(&draft, Some("My MCP"), &[], CodeTarget::McpConfigJson).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(val["mcpServers"]["my-mcp"]["type"], "http");
        assert_eq!(
            val["mcpServers"]["my-mcp"]["url"],
            "https://mcp.example.com/mcp"
        );

        let cli_out = generate_named(&draft, Some("My MCP"), &[], CodeTarget::ClaudeCli).unwrap();
        assert!(cli_out.contains("claude mcp add --transport http my-mcp"));

        let stdio_draft = RequestDraft {
            kind: RequestKind::Mcp,
            mcp: McpSettings {
                transport: McpTransport::Stdio,
                stdio: McpStdioConfig {
                    command: "uvx".into(),
                    args: vec!["mcp-server-git".into()],
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let stdio_json =
            generate_named(&stdio_draft, Some("Git"), &[], CodeTarget::McpConfigJson).unwrap();
        assert!(stdio_json.contains("\"command\": \"uvx\""));
    }

    /// URL 还没填是新建 Tab 的正常状态，不是错误：给一段能看懂结构的骨架，
    /// 让用户先知道目标语言长什么样。
    #[test]
    fn an_empty_url_falls_back_to_a_placeholder_skeleton() {
        let code = generate(&RequestDraft::default(), &[], CodeTarget::Curl).unwrap();
        assert!(
            code.starts_with(&format!("curl -X GET '{PLACEHOLDER_URL}'")),
            "{code}"
        );
        assert!(code.contains("-H 'Accept: */*'"), "默认头照常带上：{code}");

        let python = generate(&RequestDraft::default(), &[], CodeTarget::PythonRequests).unwrap();
        assert!(
            python.contains(&format!("url = \"{PLACEHOLDER_URL}\"")),
            "{python}"
        );
    }

    /// 只有「空 URL」享受骨架待遇；真填错了的还是要报出来。
    #[test]
    fn a_malformed_url_still_reports_an_error() {
        let draft = RequestDraft {
            url: "ftp://files.example.com".into(),
            ..Default::default()
        };
        let err = generate(&draft, &[], CodeTarget::Curl).unwrap_err();
        assert!(matches!(err, RequestError::InvalidUrl(_)), "{err:?}");
    }

    /// header 填错了不是「还没填」，照常报错。
    #[test]
    fn an_invalid_header_still_reports_an_error() {
        let draft = RequestDraft {
            url: "https://x.com/p".into(),
            headers: vec![KeyValue::new("Bad Header", "v")],
            ..Default::default()
        };
        let err = generate(&draft, &[], CodeTarget::Curl).unwrap_err();
        assert!(matches!(err, RequestError::InvalidHeader(_)), "{err:?}");
    }

    #[test]
    fn a_get_without_a_body_has_no_data_flag() {
        let draft = RequestDraft {
            url: "https://x.com/ping".into(),
            ..Default::default()
        };
        let code = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(
            code.starts_with("curl -X GET 'https://x.com/ping'"),
            "{code}"
        );
        assert!(!code.contains("-d "), "{code}");
    }

    /// 把 Windows 变体的命令行按真实规则还原成参数列表：cmd 先把 `%%` 展开回 `%`，
    /// 再由 CRT 按「`2n` 个反斜杠 + `"` = n 个反斜杠并切换引号态；`2n+1` 个 = n 个反斜杠加一个
    /// 字面引号」拆分 argv。用它在非 Windows 机器上验证引用是否真的能被解回原值。
    fn parse_windows_command_line(line: &str) -> Vec<String> {
        let expanded = line.replace("%%", "%");
        let mut args = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut started = false;
        let mut backslashes = 0usize;
        let flush_backslashes = |current: &mut String, n: &mut usize| {
            for _ in 0..*n {
                current.push('\\');
            }
            *n = 0;
        };

        for c in expanded.chars() {
            match c {
                '\\' => {
                    backslashes += 1;
                    started = true;
                }
                '"' => {
                    let literal = backslashes % 2 == 1;
                    backslashes /= 2;
                    flush_backslashes(&mut current, &mut backslashes);
                    if literal {
                        current.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                    started = true;
                }
                c if c.is_whitespace() && !in_quotes => {
                    flush_backslashes(&mut current, &mut backslashes);
                    if started {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                c => {
                    flush_backslashes(&mut current, &mut backslashes);
                    current.push(c);
                    started = true;
                }
            }
        }
        flush_backslashes(&mut current, &mut backslashes);
        if started {
            args.push(current);
        }
        args
    }

    /// 引号、反斜杠、百分号、空格全挤在一个 header 里——cmd 展开 + CRT 拆分之后
    /// 必须一字不差地还原。这条在 macOS / Linux 上跑，替代跑不了的真 cmd。
    #[test]
    fn windows_quoting_survives_the_cmd_and_crt_rules() {
        let messy = r#"it's "quoted" 100% C:\tmp\a b"#;
        let draft = RequestDraft {
            url: "https://x.com/p".into(),
            headers: vec![KeyValue::new("X-Note", messy)],
            ..Default::default()
        };
        let line = generate(&draft, &[], CodeTarget::CurlWindows)
            .unwrap()
            .replace(" ^\n  ", " ");

        let args = parse_windows_command_line(&line);
        assert_eq!(args[0], "curl");
        assert_eq!(args[1], "-X");
        assert_eq!(args[2], "GET");
        assert_eq!(args[3], "https://x.com/p");
        assert!(
            args.contains(&format!("X-Note: {messy}")),
            "还原出来的参数对不上：{args:#?}"
        );
    }

    /// 结尾的反斜杠若不加倍，会把收尾的双引号转义掉、把后面的参数一起吞进来。
    #[test]
    fn windows_quoting_handles_a_trailing_backslash() {
        let draft = RequestDraft {
            url: "https://x.com/p".into(),
            headers: vec![KeyValue::new("X-Dir", r"C:\logs\")],
            ..Default::default()
        };
        let line = generate(&draft, &[], CodeTarget::CurlWindows)
            .unwrap()
            .replace(" ^\n  ", " ");
        let args = parse_windows_command_line(&line);
        assert!(args.contains(&r"X-Dir: C:\logs\".to_string()), "{args:#?}");
        // 反斜杠没吞掉引号：后面的默认头仍是独立参数
        assert!(args.contains(&"Accept: */*".to_string()), "{args:#?}");
    }

    #[test]
    fn codegen_includes_auth_header_and_query_key() {
        let draft = RequestDraft {
            url: "https://api.example.com/v1/me".into(),
            auth: crate::model::AuthConfig::Bearer {
                token: "tok-xyz".into(),
            },
            ..Default::default()
        };
        let curl = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(curl.contains("Authorization: Bearer tok-xyz"), "{curl}");

        let query_draft = RequestDraft {
            url: "https://api.example.com/v1/me".into(),
            auth: crate::model::AuthConfig::ApiKey {
                key: "api_key".into(),
                value: "secret-k".into(),
                location: crate::model::ApiKeyLocation::Query,
            },
            ..Default::default()
        };
        let py = generate(&query_draft, &[], CodeTarget::PythonRequests).unwrap();
        assert!(py.contains("api_key=secret-k"), "{py}");
    }

    #[test]
    fn codegen_strips_jsonc_comments_from_json_body() {
        let draft = RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/items".into(),
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: "{\n  // note\n  \"id\": 1,\n}".into(),
            },
            ..Default::default()
        };
        let curl = generate(&draft, &[], CodeTarget::Curl).unwrap();
        assert!(!curl.contains("// note"), "{curl}");
        assert!(curl.contains("\"id\": 1"), "{curl}");
        let py = generate(&draft, &[], CodeTarget::PythonRequests).unwrap();
        assert!(!py.contains("// note"), "{py}");
    }

    const NEW_HTTP_TARGETS: [CodeTarget; 8] = [
        CodeTarget::Httpie,
        CodeTarget::JavaScriptFetch,
        CodeTarget::NodeAxios,
        CodeTarget::GoNetHttp,
        CodeTarget::RustReqwest,
        CodeTarget::JavaHttpClient,
        CodeTarget::SwiftUrlSession,
        CodeTarget::PowerShell,
    ];

    fn urlencoded_draft() -> RequestDraft {
        RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/login".into(),
            headers: vec![KeyValue::new("X-Client", "getcat")],
            body: BodyKind::FormUrlEncoded {
                fields: vec![
                    KeyValue::new("user", "alice"),
                    KeyValue::new("grant_type", "password"),
                ],
            },
            ..Default::default()
        }
    }

    fn multipart_draft() -> RequestDraft {
        RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/upload".into(),
            headers: vec![
                KeyValue::new("Authorization", "Bearer sk-test"),
                KeyValue::new("Content-Type", "multipart/form-data"),
            ],
            body: BodyKind::FormData {
                fields: vec![
                    FormField::text("note", "hello"),
                    FormField::file("avatar", PathBuf::from("/tmp/a.png")),
                ],
            },
            ..Default::default()
        }
    }

    fn binary_draft(content_type: Option<&str>) -> RequestDraft {
        RequestDraft {
            method: Method::Put,
            url: "https://api.example.com/v1/blob".into(),
            body: BodyKind::Binary {
                path: PathBuf::from("/tmp/photo.png"),
                content_type: content_type.map(str::to_string),
            },
            ..Default::default()
        }
    }

    #[test]
    fn all_eleven_targets_have_expected_labels_and_round_trip_indices() {
        assert_eq!(CodeTarget::ALL.len(), 11);
        let labels: Vec<&str> = CodeTarget::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(
            labels,
            vec![
                "cURL",
                "cURL (Windows)",
                "HTTPie",
                "JavaScript (fetch)",
                "Node.js (axios)",
                "Python (requests)",
                "Go (net/http)",
                "Rust (reqwest)",
                "Java (HttpClient)",
                "Swift (URLSession)",
                "PowerShell",
            ]
        );
        for (ix, target) in CodeTarget::ALL.iter().enumerate() {
            assert_eq!(target.index(), ix);
            assert_eq!(CodeTarget::from_index(ix), *target);
        }
    }

    #[test]
    fn httpie_renders_json_urlencoded_multipart_binary_and_escaping() {
        let json = generate(&full_draft(), &[], CodeTarget::Httpie).unwrap();
        assert!(json.starts_with("http --raw '{\n  \"name\": \"cat\"\n}' POST 'https://api.example.com/v1/users/42?page=2'"), "{json}");
        assert!(json.contains("'Authorization: Bearer sk-test'"), "{json}");
        assert!(json.contains("'Content-Type: application/json'"), "{json}");

        let form = generate(&urlencoded_draft(), &[], CodeTarget::Httpie).unwrap();
        assert!(
            form.contains("--raw 'user=alice&grant_type=password'"),
            "{form}"
        );
        assert!(
            form.contains("'Content-Type: application/x-www-form-urlencoded'"),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::Httpie).unwrap();
        assert!(
            mp.starts_with("http --multipart POST 'https://api.example.com/v1/upload'"),
            "{mp}"
        );
        assert!(!mp.contains("Content-Type"), "{mp}");
        assert!(mp.contains("'note=hello'"), "{mp}");
        assert!(mp.contains("'avatar@/tmp/a.png;type=image/png'"), "{mp}");

        let bin = generate(&binary_draft(Some("image/png")), &[], CodeTarget::Httpie).unwrap();
        assert!(bin.contains("< '/tmp/photo.png'"), "{bin}");
        assert!(bin.contains("'Content-Type: image/png'"), "{bin}");

        let bin_no_ct = generate(&binary_draft(None), &[], CodeTarget::Httpie).unwrap();
        assert!(!bin_no_ct.contains("Content-Type"), "{bin_no_ct}");

        let mut esc = full_draft();
        esc.headers = vec![
            KeyValue::new("X-Quote", "it's ok"),
            KeyValue::new("X-Empty", ""),
        ];
        let esc_out = generate(&esc, &[], CodeTarget::Httpie).unwrap();
        assert!(esc_out.contains(r"'X-Quote: it'\''s ok'"), "{esc_out}");
        assert!(esc_out.contains("'X-Empty:;'"), "{esc_out}");
    }

    #[test]
    fn js_fetch_renders_json_urlencoded_multipart_binary_and_escaping() {
        let json = generate(&full_draft(), &[], CodeTarget::JavaScriptFetch).unwrap();
        assert!(!json.contains("openAsBlob"), "{json}");
        assert!(
            json.contains("await fetch(\"https://api.example.com/v1/users/42?page=2\""),
            "{json}"
        );
        assert!(json.contains("method: \"POST\""), "{json}");
        assert!(
            json.contains("\"Authorization\": \"Bearer sk-test\""),
            "{json}"
        );
        assert!(
            json.contains("body: \"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\""),
            "{json}"
        );

        let form = generate(&urlencoded_draft(), &[], CodeTarget::JavaScriptFetch).unwrap();
        assert!(
            form.contains("body: \"user=alice&grant_type=password\""),
            "{form}"
        );
        assert!(
            form.contains("\"Content-Type\": \"application/x-www-form-urlencoded\""),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::JavaScriptFetch).unwrap();
        assert!(
            mp.contains("import { openAsBlob } from \"node:fs\";"),
            "{mp}"
        );
        assert!(mp.contains("formData.append(\"note\", \"hello\");"), "{mp}");
        assert!(mp.contains("formData.append(\"avatar\", await openAsBlob(\"/tmp/a.png\", { type: \"image/png\" }), \"a.png\");"), "{mp}");
        assert!(!mp.contains("Content-Type"), "{mp}");
        assert!(mp.contains("body: formData"), "{mp}");

        let bin = generate(
            &binary_draft(Some("image/png")),
            &[],
            CodeTarget::JavaScriptFetch,
        )
        .unwrap();
        assert!(
            bin.contains(
                "const body = await openAsBlob(\"/tmp/photo.png\", { type: \"image/png\" });"
            ),
            "{bin}"
        );
        assert!(bin.contains("\"Content-Type\": \"image/png\""), "{bin}");

        let bin_no_ct = generate(&binary_draft(None), &[], CodeTarget::JavaScriptFetch).unwrap();
        assert!(
            bin_no_ct.contains("const body = await openAsBlob(\"/tmp/photo.png\");"),
            "{bin_no_ct}"
        );
        assert!(!bin_no_ct.contains("Content-Type"), "{bin_no_ct}");
    }

    #[test]
    fn node_axios_renders_json_urlencoded_multipart_binary_and_escaping() {
        let json = generate(&full_draft(), &[], CodeTarget::NodeAxios).unwrap();
        assert!(json.starts_with("import axios from \"axios\";"), "{json}");
        assert!(json.contains("method: \"POST\""), "{json}");
        assert!(
            json.contains("url: \"https://api.example.com/v1/users/42?page=2\""),
            "{json}"
        );
        assert!(
            json.contains("\"Authorization\": \"Bearer sk-test\""),
            "{json}"
        );
        assert!(
            json.contains("data: \"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\""),
            "{json}"
        );

        let form = generate(&urlencoded_draft(), &[], CodeTarget::NodeAxios).unwrap();
        assert!(
            form.contains("data: \"user=alice&grant_type=password\""),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::NodeAxios).unwrap();
        assert!(mp.contains("import fs from \"node:fs\";"), "{mp}");
        assert!(mp.contains("import FormData from \"form-data\";"), "{mp}");
        assert!(mp.contains("data.append(\"note\", \"hello\");"), "{mp}");
        assert!(mp.contains("fs.createReadStream(\"/tmp/a.png\")"), "{mp}");
        assert!(mp.contains("contentType: \"image/png\""), "{mp}");
        assert!(mp.contains("...data.getHeaders()"), "{mp}");

        let bin = generate(&binary_draft(Some("image/png")), &[], CodeTarget::NodeAxios).unwrap();
        assert!(bin.contains("import fs from \"node:fs\";"), "{bin}");
        assert!(
            bin.contains("data: fs.createReadStream(\"/tmp/photo.png\")"),
            "{bin}"
        );
    }

    #[test]
    fn go_net_http_renders_json_urlencoded_multipart_binary_and_exact_imports() {
        let json = generate(&full_draft(), &[], CodeTarget::GoNetHttp).unwrap();
        assert!(json.contains("\t\"strings\"\n"), "{json}");
        assert!(!json.contains("\t\"os\"\n"), "{json}");
        assert!(
            json.contains("payload := strings.NewReader(\"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\")"),
            "{json}"
        );
        assert!(
            json.contains(
                "http.NewRequest(\"POST\", \"https://api.example.com/v1/users/42?page=2\", payload)"
            ),
            "{json}"
        );
        assert!(
            json.contains("req.Header.Add(\"Authorization\", \"Bearer sk-test\")"),
            "{json}"
        );

        let form = generate(&urlencoded_draft(), &[], CodeTarget::GoNetHttp).unwrap();
        assert!(
            form.contains("strings.NewReader(\"user=alice&grant_type=password\")"),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::GoNetHttp).unwrap();
        assert!(mp.contains("\t\"bytes\"\n"), "{mp}");
        assert!(mp.contains("\t\"mime/multipart\"\n"), "{mp}");
        assert!(mp.contains("\t\"net/textproto\"\n"), "{mp}");
        assert!(mp.contains("\t\"os\"\n"), "{mp}");
        assert!(
            mp.contains("writer.WriteField(\"note\", \"hello\")"),
            "{mp}"
        );
        assert!(mp.contains("os.Open(\"/tmp/a.png\")"), "{mp}");
        assert!(
            mp.contains("h.Set(\"Content-Type\", \"image/png\")"),
            "{mp}"
        );
        assert!(
            mp.contains("req.Header.Set(\"Content-Type\", writer.FormDataContentType())"),
            "{mp}"
        );

        // Text-only multipart must not emit unused `os` or `net/textproto` imports.
        let text_only_mp = RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/form".into(),
            body: BodyKind::FormData {
                fields: vec![FormField::text("k", "v")],
            },
            ..Default::default()
        };
        let text_mp_code = generate(&text_only_mp, &[], CodeTarget::GoNetHttp).unwrap();
        assert!(!text_mp_code.contains("\t\"os\"\n"), "{text_mp_code}");
        assert!(
            !text_mp_code.contains("\t\"net/textproto\"\n"),
            "{text_mp_code}"
        );

        let bin = generate(&binary_draft(Some("image/png")), &[], CodeTarget::GoNetHttp).unwrap();
        assert!(bin.contains("\t\"os\"\n"), "{bin}");
        assert!(!bin.contains("\t\"strings\"\n"), "{bin}");
        assert!(
            bin.contains("file, err := os.Open(\"/tmp/photo.png\")"),
            "{bin}"
        );
        assert!(
            bin.contains("http.NewRequest(\"PUT\", \"https://api.example.com/v1/blob\", file)"),
            "{bin}"
        );

        let get_empty = generate(
            &RequestDraft {
                url: "https://api.example.com/ping".into(),
                ..Default::default()
            },
            &[],
            CodeTarget::GoNetHttp,
        )
        .unwrap();
        assert!(
            get_empty.contains("http.NewRequest(\"GET\", \"https://api.example.com/ping\", nil)"),
            "{get_empty}"
        );
        assert!(!get_empty.contains("\t\"strings\"\n"), "{get_empty}");
    }

    #[test]
    fn rust_reqwest_renders_json_urlencoded_multipart_binary() {
        let json = generate(&full_draft(), &[], CodeTarget::RustReqwest).unwrap();
        assert!(
            json.contains(".request(Method::POST, \"https://api.example.com/v1/users/42?page=2\")"),
            "{json}"
        );
        assert!(
            json.contains(".header(\"Authorization\", \"Bearer sk-test\")"),
            "{json}"
        );
        assert!(
            json.contains(".body(\"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\")"),
            "{json}"
        );

        let form = generate(&urlencoded_draft(), &[], CodeTarget::RustReqwest).unwrap();
        assert!(
            form.contains(".body(\"user=alice&grant_type=password\")"),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::RustReqwest).unwrap();
        assert!(mp.contains("reqwest::multipart::Form::new()"), "{mp}");
        assert!(mp.contains(".text(\"note\", \"hello\")"), "{mp}");
        assert!(
            mp.contains("tokio::fs::read(\"/tmp/a.png\").await?"),
            "{mp}"
        );
        assert!(mp.contains(".file_name(\"a.png\")"), "{mp}");
        assert!(mp.contains(".mime_str(\"image/png\")?"), "{mp}");
        assert!(mp.contains(".multipart(form)"), "{mp}");

        let bin = generate(
            &binary_draft(Some("image/png")),
            &[],
            CodeTarget::RustReqwest,
        )
        .unwrap();
        assert!(
            bin.contains("let body = tokio::fs::read(\"/tmp/photo.png\").await?;"),
            "{bin}"
        );
        assert!(bin.contains(".body(body)"), "{bin}");
    }

    #[test]
    fn java_httpclient_renders_json_urlencoded_multipart_binary() {
        let json = generate(&full_draft(), &[], CodeTarget::JavaHttpClient).unwrap();
        assert!(
            json.contains(".uri(URI.create(\"https://api.example.com/v1/users/42?page=2\"))"),
            "{json}"
        );
        assert!(
            json.contains(".header(\"Authorization\", \"Bearer sk-test\")"),
            "{json}"
        );
        assert!(json.contains(".method(\"POST\", HttpRequest.BodyPublishers.ofString(\"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\"))"), "{json}");
        assert!(!json.contains("java.nio.file.Path"), "{json}");

        let form = generate(&urlencoded_draft(), &[], CodeTarget::JavaHttpClient).unwrap();
        assert!(
            form.contains(
                "HttpRequest.BodyPublishers.ofString(\"user=alice&grant_type=password\")"
            ),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::JavaHttpClient).unwrap();
        assert!(mp.contains("import java.io.ByteArrayOutputStream;"), "{mp}");
        assert!(mp.contains("import java.nio.file.Files;"), "{mp}");
        assert!(
            mp.contains("Files.readAllBytes(Path.of(\"/tmp/a.png\"))"),
            "{mp}"
        );
        assert!(mp.contains("Content-Type: image/png"), "{mp}");
        assert!(
            mp.contains("HttpRequest.BodyPublishers.ofByteArray(body.toByteArray())"),
            "{mp}"
        );

        let bin = generate(
            &binary_draft(Some("image/png")),
            &[],
            CodeTarget::JavaHttpClient,
        )
        .unwrap();
        assert!(bin.contains("import java.nio.file.Path;"), "{bin}");
        assert!(
            bin.contains("HttpRequest.BodyPublishers.ofFile(Path.of(\"/tmp/photo.png\"))"),
            "{bin}"
        );
    }

    #[test]
    fn swift_urlsession_renders_json_urlencoded_multipart_binary_and_escapes_interpolation() {
        let json = generate(&full_draft(), &[], CodeTarget::SwiftUrlSession).unwrap();
        assert!(
            json.contains("let url = URL(string: \"https://api.example.com/v1/users/42?page=2\")!"),
            "{json}"
        );
        assert!(json.contains("request.httpMethod = \"POST\""), "{json}");
        assert!(
            json.contains(
                "request.addValue(\"Bearer sk-test\", forHTTPHeaderField: \"Authorization\")"
            ),
            "{json}"
        );
        assert!(
            json.contains(
                "request.httpBody = \"{\\n  \\\"name\\\": \\\"cat\\\"\\n}\".data(using: .utf8)"
            ),
            "{json}"
        );

        let form = generate(&urlencoded_draft(), &[], CodeTarget::SwiftUrlSession).unwrap();
        assert!(
            form.contains("\"user=alice&grant_type=password\".data(using: .utf8)"),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::SwiftUrlSession).unwrap();
        assert!(mp.contains("let boundary = \"----GetCatBoundary\""), "{mp}");
        assert!(mp.contains("URL(fileURLWithPath: \"/tmp/a.png\")"), "{mp}");
        assert!(mp.contains("Content-Type: image/png"), "{mp}");

        let bin = generate(
            &binary_draft(Some("image/png")),
            &[],
            CodeTarget::SwiftUrlSession,
        )
        .unwrap();
        assert!(
            bin.contains(
                "request.httpBody = try Data(contentsOf: URL(fileURLWithPath: \"/tmp/photo.png\"))"
            ),
            "{bin}"
        );

        let mut interp = full_draft();
        interp.headers = vec![KeyValue::new("X-Expr", r"\(secret)")];
        let swift = generate(&interp, &[], CodeTarget::SwiftUrlSession).unwrap();
        assert!(
            swift.contains(r#"request.addValue("\\(secret)", forHTTPHeaderField: "X-Expr")"#),
            "{swift}"
        );
    }

    #[test]
    fn powershell_renders_json_urlencoded_multipart_binary_and_escaping() {
        let json = generate(&full_draft(), &[], CodeTarget::PowerShell).unwrap();
        assert!(
            json.contains("'Authorization' = 'Bearer sk-test'"),
            "{json}"
        );
        assert!(
            json.contains("$body = \"{`n  `\"name`\": `\"cat`\"`n}\""),
            "{json}"
        );
        assert!(json.contains("Invoke-RestMethod -Uri 'https://api.example.com/v1/users/42?page=2' -Method 'POST' -Headers $headers -Body $body"), "{json}");

        let form = generate(&urlencoded_draft(), &[], CodeTarget::PowerShell).unwrap();
        assert!(
            form.contains("$body = 'user=alice&grant_type=password'"),
            "{form}"
        );

        let mp = generate(&multipart_draft(), &[], CodeTarget::PowerShell).unwrap();
        assert!(mp.contains("$form = @{"), "{mp}");
        assert!(mp.contains("'note' = 'hello'"), "{mp}");
        assert!(
            mp.contains("'avatar' = Get-Item -Path '/tmp/a.png'"),
            "{mp}"
        );
        assert!(mp.contains("-Form $form"), "{mp}");

        let bin = generate(
            &binary_draft(Some("image/png")),
            &[],
            CodeTarget::PowerShell,
        )
        .unwrap();
        assert!(bin.contains("-InFile '/tmp/photo.png'"), "{bin}");

        // Single-quoted strings preserve `$` literally and double `'`; multiline double-quoted strings escape `$` and `` ` ``.
        let mut esc = full_draft();
        esc.headers = vec![KeyValue::new("X-Val", "it's $HOME")];
        esc.body = BodyKind::Raw {
            format: RawFormat::Text,
            text: "line1 $var `tick\"\nline2".into(),
        };
        let ps = generate(&esc, &[], CodeTarget::PowerShell).unwrap();
        assert!(ps.contains("'X-Val' = 'it''s $HOME'"), "{ps}");
        assert!(
            ps.contains("$body = \"line1 `$var ``tick`\"`nline2\""),
            "{ps}"
        );
    }

    #[test]
    fn all_new_targets_support_empty_url_skeleton_graphql_disabled_headers_and_escaping() {
        let disabled = vec!["user-agent".to_string(), "connection".to_string()];
        let mut gql = full_draft();
        gql.headers.clear();
        gql.body = BodyKind::GraphQl {
            query: "{ me { id } }".into(),
            variables: "{\"n\": 1}".into(),
            operation_name: String::new(),
        };

        let mut tricky = full_draft();
        tricky.headers = vec![KeyValue::new("X-Tricky", r#"a'b "c" \d $e"#)];
        tricky.body = BodyKind::Raw {
            format: RawFormat::Text,
            text: "line1\nline2\t\"quoted\" 'single' \\slash $var".into(),
        };

        for target in NEW_HTTP_TARGETS {
            let skeleton = generate(&RequestDraft::default(), &[], target).unwrap();
            assert!(
                skeleton.contains(PLACEHOLDER_URL),
                "{target:?} missing placeholder URL: {skeleton}"
            );

            let filtered = generate(&full_draft(), &disabled, target).unwrap();
            assert!(
                !filtered.contains("User-Agent"),
                "{target:?} should omit disabled User-Agent: {filtered}"
            );
            assert!(
                !filtered.contains("Connection"),
                "{target:?} should omit disabled Connection: {filtered}"
            );

            let gql_out = generate(&gql, &[], target).unwrap();
            assert!(
                gql_out.contains("me { id }"),
                "{target:?} missing GraphQL query: {gql_out}"
            );
            assert!(
                gql_out.contains("application/json"),
                "{target:?} missing GraphQL Content-Type: {gql_out}"
            );

            let tricky_out = generate(&tricky, &[], target).unwrap();
            assert!(
                tricky_out.contains("X-Tricky"),
                "{target:?} missing tricky header: {tricky_out}"
            );
            assert!(
                tricky_out.contains("line1") && tricky_out.contains("line2"),
                "{target:?} missing multiline body: {tricky_out}"
            );
        }
    }

    #[test]
    fn api_key_cookie_merges_into_cookie_header_in_codegen() {
        let mut d = RequestDraft {
            method: Method::Get,
            url: "https://api.example.com/items".into(),
            headers: vec![KeyValue::new("Cookie", "theme=dark")],
            auth: crate::model::AuthConfig::ApiKey {
                key: "api_session".into(),
                value: "secret-123".into(),
                location: crate::model::ApiKeyLocation::Cookie,
            },
            ..Default::default()
        };
        let curl = generate(&d, &[], CodeTarget::Curl).unwrap();
        assert!(
            curl.contains("Cookie: theme=dark; api_session=secret-123"),
            "{curl}"
        );

        // When no Cookie header exists, creates one cleanly.
        d.headers.clear();
        let curl2 = generate(&d, &[], CodeTarget::Curl).unwrap();
        assert!(curl2.contains("Cookie: api_session=secret-123"), "{curl2}");
    }
}
