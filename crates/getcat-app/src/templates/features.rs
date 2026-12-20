//! Core feature showcase templates demonstrating JSONC, JS sandbox scripts, declarative
//! pre/post operations, REST params, multipart form-data, and structured auth.

use std::path::PathBuf;

use getcat_core::model::{
    AssertOp, AuthConfig, BodyKind, FormField, FormValue, KeyValue, Method, PostOp, PostOpKind,
    PreOp, PreOpKind, RawFormat, RequestBadge, RequestDraft, ResponseSource, ScriptSlot, VarScope,
};

use super::{RequestTemplate, TemplateCategory, TemplateTag};
use crate::state::request_tab::RequestSection;

const JSONC_BODY: &str = r#"{
  // Line comments with // are stripped automatically before sending
  "service": "getcat-demo",
  # Hash comments (#) are also supported
  "docs": "https://getcat.io/docs#jsonc", // Strings containing // or # stay untouched
  /* Block comments
     can span multiple lines */
  "trace_id": "{{$guid}}",
  // "debug_var": "{{unused_in_comment}}",
  "tags": ["jsonc", "formatting",],
}"#;

const JS_PRE_SCRIPT: &str = r#"const ts = Math.floor(Date.now() / 1000).toString();
const reqId = crypto.uuid();
const secret = env.get("api_secret") || "demo-secret";
const payload = `${request.method}\n${request.url}\n${ts}\n${request.body}`;
const sig = crypto.hmacSha256(secret, payload, "hex");

request.setHeader("X-Timestamp", ts);
request.setHeader("X-Request-Id", reqId);
request.setHeader("X-Signature", sig);
console.log("Signed request", reqId);"#;

const JS_POST_SCRIPT: &str = r#"const body = response.json();

test("status is 200", () => {
  expect(response.status).toBe(200);
});

test("signature header was echoed", () => {
  expect(body && body.headers && body.headers["X-Signature"]).toBeTruthy();
});

if (body && body.headers && body.headers["X-Request-Id"]) {
  env.set("last_request_id", String(body.headers["X-Request-Id"]));
}
console.log("Response status", response.status);"#;

const JS_ORDER_BODY: &str = r#"{
  "order_id": "ord_1001",
  "amount": 4900,
  "currency": "USD"
}"#;

const OPS_BODY: &str = r#"{
  "nonce": "{{demo_nonce}}",
  "source": "getcat-ops-demo"
}"#;

fn build_jsonc_body() -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: "https://httpbin.org/post".into(),
        headers: vec![KeyValue::new("Content-Type", "application/json")],
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: JSONC_BODY.into(),
        },
        ..Default::default()
    }
}

fn build_js_scripts() -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: "https://httpbin.org/post".into(),
        headers: vec![KeyValue::new("Content-Type", "application/json")],
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: JS_ORDER_BODY.into(),
        },
        pre_script: ScriptSlot {
            enabled: true,
            code: JS_PRE_SCRIPT.into(),
        },
        post_script: ScriptSlot {
            enabled: true,
            code: JS_POST_SCRIPT.into(),
        },
        ..Default::default()
    }
}

fn build_pre_post_ops() -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: "https://httpbin.org/post".into(),
        headers: vec![KeyValue::new("Content-Type", "application/json")],
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: OPS_BODY.into(),
        },
        pre_ops: vec![PreOp {
            enabled: true,
            kind: PreOpKind::SetVariable {
                scope: VarScope::Environment,
                key: "demo_nonce".into(),
                value: "{{$guid}}".into(),
            },
        }],
        post_ops: vec![
            PostOp {
                enabled: true,
                kind: PostOpKind::Extract {
                    scope: VarScope::Environment,
                    key: "echoed_nonce".into(),
                    source: ResponseSource::JsonPath {
                        path: "$.json.nonce".into(),
                    },
                },
            },
            PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Equals,
                    expected: "200".into(),
                },
            },
            PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::JsonPath {
                        path: "$.json.nonce".into(),
                    },
                    op: AssertOp::Exists,
                    expected: String::new(),
                },
            },
        ],
        ..Default::default()
    }
}

fn build_rest_params() -> RequestDraft {
    RequestDraft {
        method: Method::Get,
        url: "https://httpbin.org/anything/users/{user_id}/orders".into(),
        path_params: vec![KeyValue {
            key: "user_id".into(),
            value: "42".into(),
            enabled: true,
            description: "Target user ID".into(),
        }],
        params: vec![
            KeyValue {
                key: "page".into(),
                value: "1".into(),
                enabled: true,
                description: "Page number (1-based)".into(),
            },
            KeyValue {
                key: "limit".into(),
                value: "20".into(),
                enabled: true,
                description: "Items per page".into(),
            },
            KeyValue {
                key: "include_archived".into(),
                value: "true".into(),
                enabled: false,
                description: "Enable to include archived orders".into(),
            },
        ],
        headers: vec![KeyValue::new("Accept", "application/json")],
        ..Default::default()
    }
}

fn build_form_data() -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: "https://httpbin.org/post".into(),
        body: BodyKind::FormData {
            fields: vec![
                FormField::text("title", "Quarterly Report"),
                FormField::text("category", "finance"),
                FormField {
                    key: "attachment".into(),
                    enabled: false,
                    description: "Pick a local file to upload".into(),
                    value: FormValue::File {
                        path: PathBuf::new(),
                        content_type: None,
                    },
                },
            ],
        },
        ..Default::default()
    }
}

fn build_auth_bearer() -> RequestDraft {
    RequestDraft {
        method: Method::Get,
        url: "https://httpbin.org/bearer".into(),
        auth: AuthConfig::Bearer {
            token: "{{api_token}}".into(),
        },
        headers: vec![KeyValue::new("Accept", "application/json")],
        ..Default::default()
    }
}

pub(super) static TEMPLATES: &[RequestTemplate] = &[
    RequestTemplate {
        id: "feature-jsonc-body",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_jsonc_body.title",
        desc_key: "sidebar.templates.items.feature_jsonc_body.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Jsonc, TemplateTag::Variables],
        keywords: &[
            "jsonc", "comment", "comments", "strip", "trailing", "comma", "format", "var",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_jsonc_body,
    },
    RequestTemplate {
        id: "feature-js-scripts",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_js_scripts.title",
        desc_key: "sidebar.templates.items.feature_js_scripts.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::JsScript, TemplateTag::Assertions],
        keywords: &[
            "script",
            "javascript",
            "js",
            "quickjs",
            "hmac",
            "sha256",
            "crypto",
            "test",
            "expect",
            "pre",
            "post",
        ],
        initial_section: Some(RequestSection::Scripts),
        build_draft: build_js_scripts,
    },
    RequestTemplate {
        id: "feature-pre-post-ops",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_pre_post_ops.title",
        desc_key: "sidebar.templates.items.feature_pre_post_ops.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::PrePostOps, TemplateTag::Assertions],
        keywords: &[
            "ops", "pre", "post", "extract", "jsonpath", "assert", "variable", "nonce",
        ],
        initial_section: Some(RequestSection::Ops),
        build_draft: build_pre_post_ops,
    },
    RequestTemplate {
        id: "feature-rest-params",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_rest_params.title",
        desc_key: "sidebar.templates.items.feature_rest_params.desc",
        badge: RequestBadge::Method(Method::Get),
        badge_label_override: None,
        tags: &[TemplateTag::Rest],
        keywords: &[
            "rest",
            "path",
            "query",
            "params",
            "placeholder",
            "pagination",
        ],
        initial_section: Some(RequestSection::Params),
        build_draft: build_rest_params,
    },
    RequestTemplate {
        id: "feature-form-data",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_form_data.title",
        desc_key: "sidebar.templates.items.feature_form_data.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::FormData],
        keywords: &["multipart", "form", "form-data", "upload", "file"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_form_data,
    },
    RequestTemplate {
        id: "feature-auth-bearer",
        category: TemplateCategory::Features,
        title_override: None,
        title_key: "sidebar.templates.items.feature_auth_bearer.title",
        desc_key: "sidebar.templates.items.feature_auth_bearer.desc",
        badge: RequestBadge::Method(Method::Get),
        badge_label_override: None,
        tags: &[TemplateTag::Auth, TemplateTag::Variables],
        keywords: &["auth", "bearer", "token", "oauth", "apikey", "basic", "jwt"],
        initial_section: Some(RequestSection::Auth),
        build_draft: build_auth_bearer,
    },
];
