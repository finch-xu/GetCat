//! Built-in request templates and interactive feature examples.
//!
//! All entries are compile-time read-only definitions; clicking one opens a fresh unsaved tab
//! pre-filled with the sample configuration (and optional initial sub-section focus).

mod ai;
mod features;
mod protocols;

use std::sync::OnceLock;

use getcat_core::model::{RequestBadge, RequestDraft};
use gpui_kit::SharedString;

use crate::i18n::tr;
use crate::state::request_tab::RequestSection;

/// Sidebar and Command Palette category for built-in templates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemplateCategory {
    Features,
    Ai,
    ApiRpc,
    Mcp,
    Realtime,
    Diagnostics,
}

impl TemplateCategory {
    pub const ALL: [TemplateCategory; 6] = [
        TemplateCategory::Features,
        TemplateCategory::Ai,
        TemplateCategory::ApiRpc,
        TemplateCategory::Mcp,
        TemplateCategory::Realtime,
        TemplateCategory::Diagnostics,
    ];

    pub fn label(self) -> SharedString {
        match self {
            TemplateCategory::Features => tr!("sidebar.templates.cat_features"),
            TemplateCategory::Ai => tr!("sidebar.templates.cat_ai"),
            TemplateCategory::ApiRpc => tr!("sidebar.templates.cat_api_rpc"),
            TemplateCategory::Mcp => tr!("sidebar.templates.cat_mcp"),
            TemplateCategory::Realtime => tr!("sidebar.templates.cat_realtime"),
            TemplateCategory::Diagnostics => tr!("sidebar.templates.cat_diagnostics"),
        }
    }
}

/// Compact tag pills displayed on template cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemplateTag {
    Jsonc,
    JsScript,
    PrePostOps,
    Assertions,
    Variables,
    Rest,
    FormData,
    Auth,
    Text,
    Vision,
    Stream,
    GraphQl,
    Grpc,
    Sse,
    McpNative,
    Stdio,
    RawJsonRpc,
    WebSocket,
    SocketIo,
    Mqtt,
    WebRtc,
    Diagnostics,
    StunTurn,
    ApiKey,
    LocalTestserver,
}

impl TemplateTag {
    #[cfg(test)]
    pub const ALL: [TemplateTag; 25] = [
        TemplateTag::Jsonc,
        TemplateTag::JsScript,
        TemplateTag::PrePostOps,
        TemplateTag::Assertions,
        TemplateTag::Variables,
        TemplateTag::Rest,
        TemplateTag::FormData,
        TemplateTag::Auth,
        TemplateTag::Text,
        TemplateTag::Vision,
        TemplateTag::Stream,
        TemplateTag::GraphQl,
        TemplateTag::Grpc,
        TemplateTag::Sse,
        TemplateTag::McpNative,
        TemplateTag::Stdio,
        TemplateTag::RawJsonRpc,
        TemplateTag::WebSocket,
        TemplateTag::SocketIo,
        TemplateTag::Mqtt,
        TemplateTag::WebRtc,
        TemplateTag::Diagnostics,
        TemplateTag::StunTurn,
        TemplateTag::ApiKey,
        TemplateTag::LocalTestserver,
    ];

    pub fn label(self) -> SharedString {
        match self {
            TemplateTag::Jsonc => tr!("sidebar.templates.tag_jsonc"),
            TemplateTag::JsScript => tr!("sidebar.templates.tag_js_script"),
            TemplateTag::PrePostOps => tr!("sidebar.templates.tag_pre_post_ops"),
            TemplateTag::Assertions => tr!("sidebar.templates.tag_assertions"),
            TemplateTag::Variables => tr!("sidebar.templates.tag_variables"),
            TemplateTag::Rest => tr!("sidebar.templates.tag_rest"),
            TemplateTag::FormData => tr!("sidebar.templates.tag_form_data"),
            TemplateTag::Auth => tr!("sidebar.templates.tag_auth"),
            TemplateTag::Text => tr!("sidebar.templates.tag_text"),
            TemplateTag::Vision => tr!("sidebar.templates.tag_vision"),
            TemplateTag::Stream => tr!("sidebar.templates.tag_stream"),
            TemplateTag::GraphQl => tr!("sidebar.templates.tag_graphql"),
            TemplateTag::Grpc => tr!("sidebar.templates.tag_grpc"),
            TemplateTag::Sse => tr!("sidebar.templates.tag_sse"),
            TemplateTag::McpNative => tr!("sidebar.templates.tag_mcp_native"),
            TemplateTag::Stdio => tr!("sidebar.templates.tag_stdio"),
            TemplateTag::RawJsonRpc => tr!("sidebar.templates.tag_raw_jsonrpc"),
            TemplateTag::WebSocket => tr!("sidebar.templates.tag_websocket"),
            TemplateTag::SocketIo => tr!("sidebar.templates.tag_socketio"),
            TemplateTag::Mqtt => tr!("sidebar.templates.tag_mqtt"),
            TemplateTag::WebRtc => tr!("sidebar.templates.tag_webrtc"),
            TemplateTag::Diagnostics => tr!("sidebar.templates.tag_diagnostics"),
            TemplateTag::StunTurn => tr!("sidebar.templates.tag_stun_turn"),
            TemplateTag::ApiKey => tr!("sidebar.templates.tag_api_key"),
            TemplateTag::LocalTestserver => tr!("sidebar.templates.tag_local_testserver"),
        }
    }

    /// Prerequisite/environment tags render with distinct emphasis so users notice setup needs.
    pub fn is_requirement(self) -> bool {
        matches!(self, TemplateTag::ApiKey | TemplateTag::LocalTestserver)
    }
}

/// Read-only template entry rendered in the sidebar Templates drawer and Command Palette.
#[derive(Clone, Copy)]
pub struct RequestTemplate {
    /// Stable identifier (used as lookup key and element id).
    pub id: &'static str,
    pub category: TemplateCategory,
    /// Optional fixed technical title (e.g. "OpenAI · Chat Completions");
    /// if `None`, localized via `title_key`.
    pub title_override: Option<&'static str>,
    /// Locale key for localized title (used when `title_override` is `None`).
    pub title_key: &'static str,
    /// Locale key for 1-2 line description explaining what the template demonstrates.
    pub desc_key: &'static str,
    /// Badge used for color and Command Palette.
    pub badge: RequestBadge,
    /// Optional short badge label override (e.g. `Some("GQL")`, `Some("SSE")`).
    pub badge_label_override: Option<&'static str>,
    /// Feature and prerequisite tags (1-3 items).
    pub tags: &'static [TemplateTag],
    /// Extra ASCII/English keywords for search matching regardless of active UI locale.
    pub keywords: &'static [&'static str],
    /// Optional HTTP request sub-section to focus immediately after opening.
    pub initial_section: Option<RequestSection>,
    /// Constructs the full `RequestDraft` for `RequestTab::load_draft`.
    pub build_draft: fn() -> RequestDraft,
}

impl RequestTemplate {
    /// Expands this template into a fresh `RequestDraft` ready for `RequestTab::load_draft`.
    pub fn draft(&self) -> RequestDraft {
        (self.build_draft)()
    }

    /// Display title for the card header and Command Palette.
    pub fn display_name(&self) -> SharedString {
        match self.title_override {
            Some(title) => SharedString::from(title),
            None => crate::i18n::into_shared(rust_i18n::t!(self.title_key)),
        }
    }

    /// Localized 1-2 line description explaining what the sample demonstrates.
    pub fn description(&self) -> SharedString {
        crate::i18n::into_shared(rust_i18n::t!(self.desc_key))
    }

    /// Short protocol/method label shown on the card badge pill.
    pub fn badge_label(&self) -> &'static str {
        self.badge_label_override
            .unwrap_or_else(|| self.badge.label())
    }

    /// Case-insensitive whitespace-tokenized AND match across localized labels and keywords.
    pub fn matches_query(&self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        let name = self.display_name().to_lowercase();
        let desc = self.description().to_lowercase();
        let cat = self.category.label().to_lowercase();
        let badge = self.badge_label().to_lowercase();
        let tags: Vec<String> = self.tags.iter().map(|t| t.label().to_lowercase()).collect();
        let id = self.id.to_lowercase();

        trimmed.split_whitespace().all(|raw_token| {
            let token = raw_token.to_lowercase();
            name.contains(&token)
                || desc.contains(&token)
                || cat.contains(&token)
                || badge.contains(&token)
                || id.contains(&token)
                || tags.iter().any(|t| t.contains(&token))
                || self
                    .keywords
                    .iter()
                    .any(|kw| kw.to_lowercase().contains(&token))
        })
    }
}

pub fn all() -> &'static [RequestTemplate] {
    static ALL_TEMPLATES: OnceLock<Vec<RequestTemplate>> = OnceLock::new();
    ALL_TEMPLATES.get_or_init(|| {
        let mut out = Vec::with_capacity(
            features::TEMPLATES.len() + ai::TEMPLATES.len() + protocols::TEMPLATES.len(),
        );
        out.extend_from_slice(features::TEMPLATES);
        out.extend_from_slice(ai::TEMPLATES);
        out.extend_from_slice(protocols::TEMPLATES);
        out
    })
}

pub fn find(id: &str) -> Option<&'static RequestTemplate> {
    all().iter().find(|t| t.id == id)
}

/// Returns `(global_index, template)` pairs matching `category` and `query`.
/// Keeping the global index guarantees stable, unique GPUI element IDs across filter changes.
pub fn filter(
    category: Option<TemplateCategory>,
    query: &str,
) -> Vec<(usize, &'static RequestTemplate)> {
    all()
        .iter()
        .enumerate()
        .filter(|(_, t)| category.is_none_or(|c| t.category == c) && t.matches_query(query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::body::jsonc::strip_json_comments;
    use getcat_core::folders::effective::ScriptUnit;
    use getcat_core::model::{
        BodyKind, Environment, RawFormat, ResponseMeta, Variable, VariableSets,
    };
    use getcat_core::script::{run_post_scripts, run_pre_scripts};
    use std::collections::HashSet;
    use std::time::Duration;

    const LEGACY_IDS: &[&str] = &[
        "openai-chat-text",
        "openai-chat-vision",
        "openai-chat-stream",
        "openai-responses-text",
        "openai-responses-vision",
        "openai-responses-stream",
        "anthropic-messages-text",
        "anthropic-messages-vision",
        "anthropic-messages-stream",
        "mcp-tools-list",
        "mcp-tools-call",
        "mcp-initialize",
        "mcp-initialized",
        "mcp-session-tools-call",
    ];

    const RAW_MCP_IDS: &[&str] = &[
        "mcp-tools-list",
        "mcp-tools-call",
        "mcp-initialize",
        "mcp-initialized",
        "mcp-session-tools-call",
    ];

    #[test]
    fn ids_are_unique_and_legacy_ids_preserved() {
        let mut seen = HashSet::new();
        for template in all() {
            assert!(
                seen.insert(template.id),
                "duplicate template id: {}",
                template.id
            );
            assert!(find(template.id).is_some());
        }
        for id in LEGACY_IDS {
            assert!(find(id).is_some(), "missing legacy template id: {id}");
        }
        assert!(find("nope").is_none());
    }

    #[test]
    fn every_category_has_templates() {
        for cat in TemplateCategory::ALL {
            assert!(
                all().iter().any(|t| t.category == cat),
                "category {cat:?} has no templates"
            );
        }
    }

    #[test]
    fn every_json_or_jsonc_body_is_valid_after_stripping() {
        for template in all() {
            let draft = template.draft();
            match &draft.body {
                BodyKind::Raw {
                    format: RawFormat::Json,
                    text,
                } => {
                    let stripped = strip_json_comments(text);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} JSON/JSONC body failed to parse: {e}",
                            template.id
                        )
                    });
                }
                BodyKind::GraphQl { variables, .. } if !variables.trim().is_empty() => {
                    let stripped = strip_json_comments(variables);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} GraphQL variables failed to parse: {e}",
                            template.id
                        )
                    });
                }
                _ => {}
            }
            if !draft.grpc.message.trim().is_empty() {
                let stripped = strip_json_comments(&draft.grpc.message);
                serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                    panic!("template {} gRPC message failed to parse: {e}", template.id)
                });
            }
            if !draft.socketio.auth_json.trim().is_empty() {
                let stripped = strip_json_comments(&draft.socketio.auth_json);
                serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                    panic!(
                        "template {} Socket.IO auth_json failed to parse: {e}",
                        template.id
                    )
                });
            }
            for tpl in &draft.socketio.templates {
                if !tpl.payload.trim().is_empty() {
                    let stripped = strip_json_comments(&tpl.payload);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} Socket.IO template '{}' failed to parse: {e}",
                            template.id, tpl.name
                        )
                    });
                }
            }
            for tpl in &draft.ws_messages {
                if tpl.text.trim().starts_with('{') {
                    let stripped = strip_json_comments(&tpl.text);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} WS message '{}' failed to parse: {e}",
                            template.id, tpl.name
                        )
                    });
                }
            }
            for tpl in &draft.mqtt.templates {
                if tpl.payload.trim().starts_with('{') {
                    let stripped = strip_json_comments(&tpl.payload);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} MQTT payload '{}' failed to parse: {e}",
                            template.id, tpl.name
                        )
                    });
                }
            }
            for tpl in &draft.webrtc.templates {
                if tpl.text.trim().starts_with('{') {
                    let stripped = strip_json_comments(&tpl.text);
                    serde_json::from_str::<serde_json::Value>(&stripped).unwrap_or_else(|e| {
                        panic!(
                            "template {} WebRTC message '{}' failed to parse: {e}",
                            template.id, tpl.name
                        )
                    });
                }
            }
        }

        // Verify the JSONC showcase template actually contains comments and preserves URL `#`.
        let jsonc_draft = find("feature-jsonc-body").unwrap().draft();
        let BodyKind::Raw { text, .. } = jsonc_draft.body else {
            panic!("feature-jsonc-body must use Raw JSON body");
        };
        assert!(text.contains("//"));
        assert!(text.contains('#'));
        assert!(text.contains("/*"));
        let stripped = strip_json_comments(&text);
        let parsed: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["docs"], "https://getcat.io/docs#jsonc");
    }

    #[test]
    fn js_script_templates_run_cleanly_in_sandbox() {
        let mut draft = find("feature-js-scripts").unwrap().draft();
        assert!(draft.pre_script.is_active());
        assert!(draft.post_script.is_active());

        let mut env = Environment::new("demo");
        env.variables
            .push(Variable::new("api_secret", "demo-secret"));
        let env_id = env.id;
        let mut sets = VariableSets {
            environments: vec![env],
            ..Default::default()
        };

        let pre_report = run_pre_scripts(
            &[ScriptUnit {
                folder: None,
                code: draft.pre_script.code.clone(),
            }],
            &mut draft,
            &mut sets,
            &[],
            Some(env_id),
            &[],
            None,
        );
        assert!(
            pre_report.failed.is_none(),
            "pre script failed: {:?}",
            pre_report.failed
        );
        for outcome in &pre_report.outcomes {
            assert!(
                outcome.error.is_none(),
                "pre script error: {:?}",
                outcome.error
            );
        }

        let x_sig = draft
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("X-Signature"))
            .map(|h| h.value.clone())
            .expect("pre script should inject X-Signature");
        let x_req_id = draft
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case("X-Request-Id"))
            .map(|h| h.value.clone())
            .expect("pre script should inject X-Request-Id");

        let meta = ResponseMeta {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            duration: Duration::from_millis(42),
            body_len: 128,
            ..Default::default()
        };
        let mock_httpbin_body = serde_json::json!({
            "headers": {
                "X-Signature": x_sig,
                "X-Request-Id": x_req_id,
            },
            "json": { "order_id": "ord_1001" }
        })
        .to_string();

        let post_report = run_post_scripts(
            &[ScriptUnit {
                folder: None,
                code: draft.post_script.code.clone(),
            }],
            &meta,
            Some(mock_httpbin_body.as_bytes()),
            &sets,
            &[],
            Some(env_id),
            &[],
            None,
        );
        for outcome in &post_report.outcomes {
            assert!(
                outcome.error.is_none(),
                "post script error: {:?}",
                outcome.error
            );
            assert!(
                !outcome.tests.is_empty(),
                "post script should declare at least one test()"
            );
            for test_res in &outcome.tests {
                assert!(
                    test_res.passed,
                    "post script test '{}' failed: {:?}",
                    test_res.name, test_res.error
                );
            }
        }
    }

    fn draft_header(draft: &RequestDraft, name: &str) -> Option<String> {
        draft
            .headers
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.clone())
    }

    /// MCP 2026-07-28 requires `Mcp-Method` / `Mcp-Name` / `MCP-Protocol-Version`
    /// headers to mirror the JSON-RPC body.
    #[test]
    fn mcp_raw_headers_mirror_body() {
        for id in RAW_MCP_IDS {
            let draft = find(id).unwrap().draft();
            let BodyKind::Raw { text, .. } = &draft.body else {
                panic!("raw MCP template {id} must have Raw JSON body");
            };
            let body: serde_json::Value = serde_json::from_str(text).unwrap();

            if let Some(method) = draft_header(&draft, "Mcp-Method") {
                assert_eq!(Some(method.as_str()), body["method"].as_str(), "{id}");
            }
            if let Some(name) = draft_header(&draft, "Mcp-Name") {
                assert_eq!(Some(name.as_str()), body["params"]["name"].as_str(), "{id}");
            }
            let meta_version =
                body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"].as_str();
            if let Some(version) = meta_version {
                assert_eq!(
                    draft_header(&draft, "MCP-Protocol-Version").as_deref(),
                    Some(version),
                    "{id}"
                );
            }
        }
    }

    #[test]
    fn mcp_raw_templates_accept_both_response_types() {
        for id in RAW_MCP_IDS {
            let draft = find(id).unwrap().draft();
            let accept = draft_header(&draft, "Accept")
                .unwrap_or_else(|| panic!("template {id} missing Accept header"));
            assert!(
                accept.contains("application/json") && accept.contains("text/event-stream"),
                "template {id} Accept must include both JSON and SSE: {accept}"
            );
        }
    }

    #[test]
    fn stream_templates_actually_stream() {
        for template in all()
            .iter()
            .filter(|t| t.tags.contains(&TemplateTag::Stream))
        {
            let draft = template.draft();
            assert!(
                draft_header(&draft, "Accept")
                    .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream")),
                "stream template {} must declare Accept: text/event-stream",
                template.id
            );
            if template.id.starts_with("openai-")
                || template.id.starts_with("anthropic-")
                || template.id.starts_with("gemini-interactions-")
            {
                let BodyKind::Raw { text, .. } = &draft.body else {
                    panic!("expected raw JSON body for {}", template.id);
                };
                let body: serde_json::Value = serde_json::from_str(text).unwrap();
                assert_eq!(
                    body["stream"].as_bool(),
                    Some(true),
                    "stream template {} missing stream: true",
                    template.id
                );
                if template.id == "openai-chat-stream" {
                    assert_eq!(
                        body["stream_options"]["include_usage"].as_bool(),
                        Some(true)
                    );
                }
            }
        }
    }

    #[test]
    fn no_template_ships_a_real_looking_key() {
        for template in all() {
            let draft = template.draft();
            for h in &draft.headers {
                if h.key.eq_ignore_ascii_case("authorization")
                    || h.key.eq_ignore_ascii_case("x-api-key")
                    || h.key.eq_ignore_ascii_case("x-goog-api-key")
                {
                    assert!(
                        h.value.contains("YOUR_API_KEY") || h.value.contains("{{"),
                        "template {} header {} is not a placeholder: {}",
                        template.id,
                        h.key,
                        h.value
                    );
                }
            }
        }
    }

    #[test]
    fn all_i18n_keys_resolve() {
        let _lock = crate::i18n::locale_test_lock();
        rust_i18n::set_locale("en");
        for cat in TemplateCategory::ALL {
            let label = cat.label();
            assert!(
                !label.starts_with("sidebar.templates."),
                "unresolved category label: {label}"
            );
        }
        for tag in TemplateTag::ALL {
            let label = tag.label();
            assert!(
                !label.starts_with("sidebar.templates."),
                "unresolved tag label: {label}"
            );
        }
        for template in all() {
            let name = template.display_name();
            let desc = template.description();
            assert!(
                !name.starts_with("sidebar.templates."),
                "unresolved title for {}: {name}",
                template.id
            );
            assert!(
                !desc.starts_with("sidebar.templates."),
                "unresolved desc for {}: {desc}",
                template.id
            );
        }
    }

    #[test]
    fn filter_matches_category_and_keywords() {
        let _lock = crate::i18n::locale_test_lock();
        rust_i18n::set_locale("en");
        assert_eq!(filter(None, "").len(), all().len());
        assert!(filter(Some(TemplateCategory::Features), "").len() >= 6);
        assert!(
            filter(None, "jsonc")
                .iter()
                .any(|(_, t)| t.id == "feature-jsonc-body")
        );
        assert!(
            filter(None, "graphql")
                .iter()
                .any(|(_, t)| t.id == "api-graphql-query")
        );
        assert!(
            filter(None, "mcp")
                .iter()
                .any(|(_, t)| t.id == "mcp-native-streamable")
        );
        assert!(
            filter(None, "hmac")
                .iter()
                .any(|(_, t)| t.id == "feature-js-scripts")
        );
        assert!(
            filter(None, "mqtt")
                .iter()
                .any(|(_, t)| t.id == "rt-mqtt-pubsub")
        );
        for id in [
            "gemini-interactions-text",
            "gemini-interactions-vision",
            "gemini-interactions-stream",
        ] {
            assert!(
                find(id).is_some(),
                "missing Gemini Interactions template: {id}"
            );
            assert!(
                filter(None, "interactions").iter().any(|(_, t)| t.id == id),
                "interactions query should match {id}"
            );
        }
        assert!(filter(None, "zzzz-no-such-template").is_empty());
    }
}
