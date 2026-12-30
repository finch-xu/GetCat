//! Cross-cutting architectural, persistence, redaction, and performance guardrail tests for
//! `getcat-core`. These contracts catch entire classes of past bugs and regressions automatically
//! as new protocols, persisted models, and auth modes are added.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use getcat_core::auth::oauth2::{OAuth2Config, StoredToken, TokenFile};
use getcat_core::body::line_index::LineIndex;
use getcat_core::body::pretty::pretty_json_cancellable;
use getcat_core::body::text::clip_line;
use getcat_core::body::xml_pretty::pretty_xml_cancellable;
use getcat_core::cookies::CookieFile;
use getcat_core::crypto::leak_guard;
use getcat_core::folders::{Collections, Folder};
use getcat_core::model::{
    ApiKeyLocation, AppSettings, AssertOp, AuthConfig, BodyKind, ClientCertKind, Environment,
    FormField, HistoryLog, IceServerEntry, JwtAlgorithm, KeyValue, LanguagePref, Method,
    MqttSettings, OAuth2Grant, PostOp, PostOpKind, PreOp, PreOpKind, RawFormat, RequestDraft,
    RequestKind, ResponseSource, S3Settings, SavedRequest, StunTurnSettings, TabDraft,
    TabEnvironment, Ulid, VarScope, Variable, VariableSets, WebDavSettings, WorkspaceState,
};
use getcat_core::schedule::{
    MisfirePolicy, ScheduleFile, ScheduleTarget, ScheduleTrigger, ScheduledTask,
};
use getcat_core::store::codec::{decode, encode};
use getcat_core::store::disk::{FolderFile, GlobalsFile};
use getcat_core::store::location::DataLocation;
use getcat_core::sync::{S3SyncConfig, SyncConfig, SyncCredentials, WebDavSyncConfig};
use getcat_core::vars::{Resolver, VarContext};
use getcat_core::workspace::{
    CreateWorkspaceOptions, LocalVariableOverrides, MigrationMode, MigrationOptions,
    MigrationTarget, SecretMigrationPolicy, WorkspaceEncryptionMode, WorkspaceEntry, WorkspaceMeta,
    WorkspaceOverrides, WorkspaceRegistry, WorkspaceStorage, WorkspaceSyncConfig,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

const CANARY_SECRET: &str = "CANARY_SECRET_9f8e7d6c_DO_NOT_LEAK";

fn assert_json_keys_sorted(value: &serde_json::Value, path: &str) {
    match value {
        serde_json::Value::Object(map) => {
            let keys: Vec<&String> = map.keys().collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(
                keys, sorted,
                "persisted JSON object keys at `{path}` are not deterministically sorted"
            );
            for (k, v) in map {
                assert_json_keys_sorted(v, &format!("{path}.{k}"));
            }
        }
        serde_json::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                assert_json_keys_sorted(item, &format!("{path}[{i}]"));
            }
        }
        _ => {}
    }
}

fn assert_codec_roundtrip_and_future_tolerance<T>(label: &str, value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let bytes = encode(value).unwrap_or_else(|e| panic!("encode failed for {label}: {e}"));
    let json_text = std::str::from_utf8(&bytes).expect("encoded JSON is UTF-8");
    assert!(
        json_text.ends_with('\n'),
        "encoded JSON for {label} must end with trailing newline"
    );
    let raw_value: serde_json::Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("parse JSON for {label}: {e}"));
    assert_eq!(
        raw_value.get("version").and_then(|v| v.as_u64()),
        Some(1),
        "{label} must stamp version = 1"
    );
    assert_json_keys_sorted(&raw_value, label);

    let decoded: T = decode(&bytes).unwrap_or_else(|e| panic!("decode failed for {label}: {e}"));
    assert_eq!(decoded, *value, "roundtrip mismatch for {label}");

    // Inject unknown future fields to guarantee forward/downgrade tolerance.
    let mut with_future = raw_value;
    with_future.as_object_mut().unwrap().insert(
        "__future_unknown_field__".into(),
        serde_json::json!({"nested": [1, true, "future"]}),
    );
    let future_bytes = serde_json::to_vec(&with_future).unwrap();
    let decoded_future: T = decode(&future_bytes)
        .unwrap_or_else(|e| panic!("decode with unknown future field failed for {label}: {e}"));
    assert_eq!(
        decoded_future, *value,
        "unknown future field altered decoded value for {label}"
    );
}

#[test]
fn request_kind_all_and_capabilities_are_exhaustive() {
    for (idx, &kind) in RequestKind::ALL.iter().enumerate() {
        assert_eq!(
            kind.variant_index(),
            idx,
            "RequestKind::ALL order diverged from variant_index for {kind:?}"
        );
        // Every interactive session kind must be excluded from the batch collection runner.
        if kind.is_interactive_session() {
            assert!(
                !kind.supports_collection_runner(),
                "interactive session kind {kind:?} must not be marked runnable in collections"
            );
        }
    }
    assert!(RequestKind::Http.supports_collection_runner());
    assert!(RequestKind::Grpc.supports_collection_runner());
    assert!(!RequestKind::WebSocket.supports_collection_runner());
    assert!(!RequestKind::Mcp.supports_collection_runner());
}

#[test]
fn canary_secrets_never_appear_in_debug_or_redacted_outputs() {
    let auth_variants = [
        AuthConfig::Bearer {
            token: CANARY_SECRET.into(),
        },
        AuthConfig::Basic {
            username: "alice".into(),
            password: CANARY_SECRET.into(),
        },
        AuthConfig::ApiKey {
            key: "X-API-Key".into(),
            value: CANARY_SECRET.into(),
            location: ApiKeyLocation::Header,
        },
        AuthConfig::Digest {
            username: "alice".into(),
            password: CANARY_SECRET.into(),
        },
        AuthConfig::AwsSigV4 {
            access_key: "AKIAEXAMPLE".into(),
            secret_key: CANARY_SECRET.into(),
            session_token: CANARY_SECRET.into(),
            region: "us-east-1".into(),
            service: "s3".into(),
        },
        AuthConfig::OAuth2 {
            grant: OAuth2Grant::Password,
            token_url: "https://auth.example.com/token".into(),
            auth_url: "https://auth.example.com/auth".into(),
            client_id: "client".into(),
            client_secret: CANARY_SECRET.into(),
            scope: "read".into(),
            redirect_port: 0,
            username: "alice".into(),
            password: CANARY_SECRET.into(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        },
        AuthConfig::JwtBearer {
            algorithm: JwtAlgorithm::Hs256,
            secret: CANARY_SECRET.into(),
            secret_base64: false,
            payload: "{}".into(),
            header_prefix: "Bearer".into(),
        },
    ];
    for auth in &auth_variants {
        let dbg = format!("{auth:?}");
        assert!(
            !dbg.contains(CANARY_SECRET),
            "AuthConfig Debug leaked secret: {dbg}"
        );
        assert!(
            dbg.contains("<redacted>"),
            "AuthConfig Debug should mark secret redacted: {dbg}"
        );
    }

    let cert = ClientCertKind::Pkcs12 {
        path: PathBuf::from("/tmp/cert.p12"),
        password: CANARY_SECRET.into(),
    };
    assert!(!format!("{cert:?}").contains(CANARY_SECRET));

    let mqtt = MqttSettings {
        username: "broker-user".into(),
        password: CANARY_SECRET.into(),
        ..Default::default()
    };
    assert!(!format!("{mqtt:?}").contains(CANARY_SECRET));

    let ice = IceServerEntry {
        urls: "turn:turn.example.com:3478".into(),
        username: "user".into(),
        credential: CANARY_SECRET.into(),
        enabled: true,
    };
    assert!(!format!("{ice:?}").contains(CANARY_SECRET));

    let stun = StunTurnSettings {
        username: "user".into(),
        credential: CANARY_SECRET.into(),
        extra_servers: vec![ice],
        ..Default::default()
    };
    assert!(!format!("{stun:?}").contains(CANARY_SECRET));

    let s3 = S3Settings {
        access_key: "AKIAEXAMPLE".into(),
        secret_key: CANARY_SECRET.into(),
        session_token: CANARY_SECRET.into(),
        ..Default::default()
    };
    assert!(!format!("{s3:?}").contains(CANARY_SECRET));

    let dav = WebDavSettings {
        username: "user".into(),
        password: CANARY_SECRET.into(),
        ..Default::default()
    };
    assert!(!format!("{dav:?}").contains(CANARY_SECRET));

    let mut secret_var = Variable::new("API_TOKEN", CANARY_SECRET);
    secret_var.secret = true;
    assert!(!format!("{secret_var:?}").contains(CANARY_SECRET));
    assert!(format!("{secret_var:?}").contains("<redacted>"));

    // Non-secret variables retain normal debug visibility.
    let plain_var = Variable::new("BASE_URL", "https://api.example.com");
    assert!(format!("{plain_var:?}").contains("https://api.example.com"));

    let token = StoredToken {
        access_token: CANARY_SECRET.into(),
        refresh_token: Some(CANARY_SECRET.into()),
        id_token: Some(CANARY_SECRET.into()),
        expires_at_ms: Some(1_800_000_000_000),
        token_type: "Bearer".into(),
        scope: "read".into(),
    };
    assert!(!format!("{token:?}").contains(CANARY_SECRET));

    let ice_cfg = getcat_core::stun::IceServerConfig {
        urls: "turn:turn.example.com:3478".into(),
        username: "u".into(),
        credential: CANARY_SECRET.into(),
    };
    assert!(!format!("{ice_cfg:?}").contains(CANARY_SECRET));

    let oauth_cfg = OAuth2Config {
        grant: OAuth2Grant::ClientCredentials,
        token_url: "https://auth.example.com/token".into(),
        auth_url: String::new(),
        client_id: "cid".into(),
        client_secret: CANARY_SECRET.into(),
        scope: String::new(),
        redirect_port: 0,
        username: String::new(),
        password: CANARY_SECRET.into(),
        device_auth_url: String::new(),
        audience: String::new(),
        client_auth_in_body: false,
        use_id_token: false,
    };
    assert!(!format!("{oauth_cfg:?}").contains(CANARY_SECRET));

    for creds in [
        SyncCredentials::S3 {
            access_key: "AKIA".into(),
            secret_key: CANARY_SECRET.into(),
            session_token: CANARY_SECRET.into(),
        },
        SyncCredentials::WebDav {
            username: "u".into(),
            password: CANARY_SECRET.into(),
        },
    ] {
        assert!(!format!("{creds:?}").contains(CANARY_SECRET));
    }

    let create_opts = CreateWorkspaceOptions {
        name: "team".into(),
        passphrase: Some(CANARY_SECRET.into()),
        ..Default::default()
    };
    assert!(!format!("{create_opts:?}").contains(CANARY_SECRET));

    let migrate_opts = MigrationOptions {
        target: MigrationTarget::Managed,
        mode: MigrationMode::CloneAsNew,
        target_encryption_mode: WorkspaceEncryptionMode::Passphrase,
        creator_label: "admin".into(),
        passphrase: Some(CANARY_SECRET.into()),
        initial_recipients: Vec::new(),
        secret_policy: SecretMigrationPolicy::KeepLocalOnly,
        enable_git_watch: false,
        write_gitignore: false,
        cleanup_source_managed: false,
        new_name: None,
    };
    assert!(!format!("{migrate_opts:?}").contains(CANARY_SECRET));

    // Leak guard must catch hardcoded credentials across headers, Cookie, URL query, and all BodyKind shapes.
    let gh_token = "ghp_1234567890abcdef1234567890abcdef1234";
    let leak_drafts = [
        RequestDraft {
            url: format!("https://api.example.com/items?access_token={gh_token}"),
            ..Default::default()
        },
        RequestDraft {
            url: "https://api.example.com/items".into(),
            headers: vec![KeyValue::new("Cookie", format!("session={gh_token}"))],
            ..Default::default()
        },
        RequestDraft {
            url: "https://api.example.com/items".into(),
            body: BodyKind::Raw {
                format: RawFormat::Json,
                text: format!("{{\"token\":\"{gh_token}\"}}"),
            },
            ..Default::default()
        },
        RequestDraft {
            url: "https://api.example.com/items".into(),
            body: BodyKind::FormUrlEncoded {
                fields: vec![KeyValue::new("token", gh_token)],
            },
            ..Default::default()
        },
        RequestDraft {
            url: "https://api.example.com/items".into(),
            body: BodyKind::FormData {
                fields: vec![FormField::text("token", gh_token)],
            },
            ..Default::default()
        },
        RequestDraft {
            url: "https://api.example.com/graphql".into(),
            body: BodyKind::GraphQl {
                query: "query { viewer { login } }".into(),
                variables: format!("{{\"token\":\"{gh_token}\"}}"),
                operation_name: String::new(),
            },
            ..Default::default()
        },
    ];
    for (idx, draft) in leak_drafts.iter().enumerate() {
        let findings = leak_guard::scan_request_draft(draft);
        assert!(
            !findings.is_empty(),
            "leak_guard missed hardcoded token in leak_drafts[{idx}]"
        );
    }
}

#[test]
fn all_persisted_models_and_enum_variants_roundtrip_and_tolerate_minimal_v1() {
    // Exercise every RequestKind, Method, BodyKind, AuthConfig, PreOp, and PostOp variant.
    for &kind in &RequestKind::ALL {
        let req = SavedRequest::new(
            format!("req-{kind:?}"),
            RequestDraft {
                kind,
                ..Default::default()
            },
        );
        assert_codec_roundtrip_and_future_tolerance(&format!("SavedRequest::{kind:?}"), &req);
    }

    for &method in &Method::ALL {
        let req = SavedRequest::new(
            format!("method-{method:?}"),
            RequestDraft {
                method,
                ..Default::default()
            },
        );
        assert_codec_roundtrip_and_future_tolerance(&format!("Method::{method:?}"), &req);
    }

    let bodies = [
        BodyKind::None,
        BodyKind::Raw {
            format: RawFormat::Json,
            text: "{\"ok\":true}".into(),
        },
        BodyKind::Raw {
            format: RawFormat::Text,
            text: "plain".into(),
        },
        BodyKind::Raw {
            format: RawFormat::Xml,
            text: "<root/>".into(),
        },
        BodyKind::FormData {
            fields: vec![
                FormField::text("k", "v"),
                FormField::file("f", PathBuf::from("sample.bin")),
            ],
        },
        BodyKind::FormUrlEncoded {
            fields: vec![KeyValue::new("a", "1")],
        },
        BodyKind::Binary {
            path: PathBuf::from("payload.bin"),
            content_type: Some("application/octet-stream".into()),
        },
        BodyKind::GraphQl {
            query: "query Ping { ping }".into(),
            variables: "{}".into(),
            operation_name: "Ping".into(),
        },
    ];
    for (i, body) in bodies.into_iter().enumerate() {
        let req = SavedRequest::new(
            format!("body-{i}"),
            RequestDraft {
                body,
                ..Default::default()
            },
        );
        assert_codec_roundtrip_and_future_tolerance(&format!("BodyKind[{i}]"), &req);
    }

    let auths = [
        AuthConfig::Inherit,
        AuthConfig::None,
        AuthConfig::Bearer { token: "t".into() },
        AuthConfig::Basic {
            username: "u".into(),
            password: "p".into(),
        },
        AuthConfig::ApiKey {
            key: "k".into(),
            value: "v".into(),
            location: ApiKeyLocation::Cookie,
        },
        AuthConfig::Digest {
            username: "u".into(),
            password: "p".into(),
        },
        AuthConfig::AwsSigV4 {
            access_key: "ak".into(),
            secret_key: "sk".into(),
            session_token: "st".into(),
            region: "us-east-1".into(),
            service: "s3".into(),
        },
        AuthConfig::OAuth2 {
            grant: OAuth2Grant::DeviceCode,
            token_url: "https://auth.example.com/token".into(),
            auth_url: String::new(),
            client_id: "cid".into(),
            client_secret: String::new(),
            scope: "openid".into(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: "https://auth.example.com/device".into(),
            audience: "https://api.example.com".into(),
            client_auth_in_body: true,
            use_id_token: true,
        },
        AuthConfig::JwtBearer {
            algorithm: JwtAlgorithm::EdDsa,
            secret: "key".into(),
            secret_base64: false,
            payload: "{\"sub\":\"1\"}".into(),
            header_prefix: "Bearer".into(),
        },
    ];
    for (i, auth) in auths.into_iter().enumerate() {
        let req = SavedRequest::new(
            format!("auth-{i}"),
            RequestDraft {
                auth,
                ..Default::default()
            },
        );
        assert_codec_roundtrip_and_future_tolerance(&format!("AuthConfig[{i}]"), &req);
    }

    let sources = [
        ResponseSource::Status,
        ResponseSource::Header {
            name: "X-Id".into(),
        },
        ResponseSource::JsonPath {
            path: "$.id".into(),
        },
        ResponseSource::DurationMs,
        ResponseSource::BodyText,
        ResponseSource::Cookie { name: "sid".into() },
        ResponseSource::Regex {
            pattern: "id=(\\d+)".into(),
            group: 1,
        },
        ResponseSource::XPath {
            path: "//item/text()".into(),
        },
    ];
    let mut post_ops = Vec::new();
    for (i, src) in sources.into_iter().enumerate() {
        post_ops.push(PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope: VarScope::Environment,
                key: format!("v{i}"),
                source: src.clone(),
            },
        });
        for &op in &AssertOp::ALL {
            post_ops.push(PostOp {
                enabled: true,
                kind: PostOpKind::Assert {
                    subject: src.clone(),
                    op,
                    expected: "1".into(),
                },
            });
        }
    }
    let ops_req = SavedRequest::new(
        "ops",
        RequestDraft {
            pre_ops: vec![PreOp {
                enabled: true,
                kind: PreOpKind::SetVariable {
                    scope: VarScope::Global,
                    key: "k".into(),
                    value: "v".into(),
                },
            }],
            post_ops,
            ..Default::default()
        },
    );
    assert_codec_roundtrip_and_future_tolerance("SavedRequest::all_ops", &ops_req);

    // Exercise root persisted document types.
    let tab_draft = TabDraft {
        id: Ulid::generate(),
        draft: RequestDraft::default(),
        saved_id: None,
        dirty: false,
        folder: None,
        environment: TabEnvironment::Inherit,
    };
    assert_codec_roundtrip_and_future_tolerance("TabDraft", &tab_draft);
    assert_codec_roundtrip_and_future_tolerance("WorkspaceState", &WorkspaceState::default());
    assert_codec_roundtrip_and_future_tolerance(
        "WorkspaceMeta",
        &WorkspaceMeta::new_unsigned(Ulid::generate(), "demo"),
    );
    assert_codec_roundtrip_and_future_tolerance(
        "WorkspaceOverrides",
        &WorkspaceOverrides::default(),
    );
    assert_codec_roundtrip_and_future_tolerance(
        "LocalVariableOverrides",
        &LocalVariableOverrides::default(),
    );
    for &lang in &LanguagePref::ALL {
        let settings = AppSettings {
            language: lang,
            ..Default::default()
        };
        assert_codec_roundtrip_and_future_tolerance(&format!("AppSettings::{lang:?}"), &settings);
    }
    assert_codec_roundtrip_and_future_tolerance("VariableSets", &VariableSets::default());
    assert_codec_roundtrip_and_future_tolerance("GlobalsFile", &GlobalsFile::default());
    assert_codec_roundtrip_and_future_tolerance("Environment", &Environment::new("dev"));
    assert_codec_roundtrip_and_future_tolerance(
        "FolderFile",
        &FolderFile {
            folder: Folder::new("API", None),
            variables: vec![Variable::new("host", "example.com")],
        },
    );
    assert_codec_roundtrip_and_future_tolerance("Collections", &Collections::default());
    assert_codec_roundtrip_and_future_tolerance("CookieFile", &CookieFile::default());
    assert_codec_roundtrip_and_future_tolerance("TokenFile", &TokenFile::default());
    assert_codec_roundtrip_and_future_tolerance("HistoryLog", &HistoryLog { entries: vec![] });

    let schedule_file = ScheduleFile {
        tasks: [
            ScheduleTrigger::Once {
                at_ms: 1_800_000_000_000,
            },
            ScheduleTrigger::Interval { every_secs: 300 },
            ScheduleTrigger::Daily {
                hour: 9,
                minute: 30,
                weekdays: 0b0111_1111,
            },
            ScheduleTrigger::Cron {
                expr: "*/15 * * * *".into(),
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(i, trigger)| ScheduledTask {
            id: Ulid::generate(),
            name: format!("task-{i}"),
            enabled: true,
            target: ScheduleTarget::Request {
                saved_id: Ulid::generate(),
            },
            environment_id: None,
            trigger,
            misfire: MisfirePolicy::Skip,
            max_runs: None,
            run_count: 0,
            persist_var_changes: false,
            notify_on_failure: true,
            created_at_ms: 1_700_000_000_000,
            last_run_at_ms: None,
            recent_runs: Vec::new(),
        })
        .collect(),
    };
    assert_codec_roundtrip_and_future_tolerance("ScheduleFile", &schedule_file);

    let registry = WorkspaceRegistry {
        active_workspace_id: None,
        workspaces: vec![
            WorkspaceEntry {
                local_state_id: Ulid::generate(),
                workspace_id: Ulid::generate(),
                name: "legacy".into(),
                color: None,
                storage: WorkspaceStorage::LegacyRoot,
                sync: WorkspaceSyncConfig::None,
                read_only: false,
                is_default: true,
                last_opened_at: 0,
            },
            WorkspaceEntry {
                local_state_id: Ulid::generate(),
                workspace_id: Ulid::generate(),
                name: "git".into(),
                color: Some("#3B82F6".into()),
                storage: WorkspaceStorage::External {
                    path: PathBuf::from("/tmp/ws"),
                },
                sync: WorkspaceSyncConfig::GitWatch,
                read_only: false,
                is_default: false,
                last_opened_at: 0,
            },
            WorkspaceEntry {
                local_state_id: Ulid::generate(),
                workspace_id: Ulid::generate(),
                name: "remote-s3".into(),
                color: None,
                storage: WorkspaceStorage::Managed,
                sync: WorkspaceSyncConfig::Remote(SyncConfig::S3(S3SyncConfig {
                    provider_preset: Default::default(),
                    endpoint: "https://s3.us-east-1.amazonaws.com".into(),
                    bucket: "b".into(),
                    prefix: String::new(),
                    region: "us-east-1".into(),
                    path_style: false,
                    e2ee: true,
                    read_only: false,
                    trigger: Default::default(),
                })),
                read_only: false,
                is_default: false,
                last_opened_at: 0,
            },
            WorkspaceEntry {
                local_state_id: Ulid::generate(),
                workspace_id: Ulid::generate(),
                name: "remote-dav".into(),
                color: None,
                storage: WorkspaceStorage::Managed,
                sync: WorkspaceSyncConfig::Remote(SyncConfig::WebDav(WebDavSyncConfig {
                    base_url: "https://dav.example.com/getcat".into(),
                    e2ee: false,
                    read_only: true,
                    trigger: Default::default(),
                })),
                read_only: true,
                is_default: false,
                last_opened_at: 0,
            },
        ],
    };
    assert_codec_roundtrip_and_future_tolerance("WorkspaceRegistry", &registry);

    // Minimal v1 backward-compatibility checks (safe defaults, no quarantine on missing fields).
    let minimal = br#"{"version": 1}"#;
    let settings: AppSettings = decode(minimal).expect("minimal v1 settings.json must decode");
    assert!(
        settings.request.verify_tls,
        "AppSettings must default verify_tls to true for minimal v1 files"
    );
    let _: WorkspaceState = decode(minimal).expect("minimal v1 workspace.json must decode");
    let _: VariableSets = decode(minimal).expect("minimal v1 variables.json must decode");
    let _: Collections = decode(minimal).expect("minimal v1 collections.json must decode");
    let _: CookieFile = decode(minimal).expect("minimal v1 cookies.json must decode");
    let _: TokenFile = decode(minimal).expect("minimal v1 oauth_tokens.json must decode");
    let _: ScheduleFile = decode(minimal).expect("minimal v1 schedules.json must decode");
    let _: HistoryLog = decode(minimal).expect("minimal v1 history.json must decode");
    let _: WorkspaceRegistry = decode(minimal).expect("minimal v1 workspaces.json must decode");
    // Missing fields inside Environment/Variable must still decode instead of quarantining variables.json.
    let partial_vars: VariableSets =
        decode(br#"{"version": 1, "environments": [{}], "globals": [{}]}"#)
            .expect("partial Environment/Variable entries must decode cleanly");
    assert_eq!(partial_vars.environments.len(), 1);
    assert_eq!(partial_vars.globals.len(), 1);
}

fn extract_pub_const_str_values(source: &str, suffix: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("pub const ") else {
            continue;
        };
        let Some((name_part, rhs)) = rest.split_once(':') else {
            continue;
        };
        let name = name_part.trim();
        if !name.ends_with(suffix) {
            continue;
        }
        if let Some((_, after_eq)) = rhs.split_once('=') {
            let val = after_eq.trim().trim_end_matches(';').trim();
            if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                found.push((name.to_string(), val[1..val.len() - 1].to_string()));
            }
        }
    }
    found
}

#[test]
fn data_location_migrates_every_declared_data_file_and_directory() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources = [
        manifest_dir.join("src/store/disk.rs"),
        manifest_dir.join("src/workspace/mod.rs"),
        manifest_dir.join("src/crypto/keystore.rs"),
    ];

    let mut file_consts = BTreeSet::new();
    let mut dir_consts = BTreeSet::new();
    for src in &sources {
        let text = fs::read_to_string(src).unwrap();
        for (name, val) in extract_pub_const_str_values(&text, "_FILE") {
            if name == "CATALOG_FILE" {
                continue;
            }
            file_consts.insert(val);
        }
        for (_, val) in extract_pub_const_str_values(&text, "_FILE_NAME") {
            file_consts.insert(val);
        }
        for (_, val) in extract_pub_const_str_values(&text, "KEYFILE_NAME") {
            file_consts.insert(val);
        }
        for (_, val) in extract_pub_const_str_values(&text, "_DIR") {
            dir_consts.insert(val);
        }
    }
    assert!(!file_consts.is_empty() && !dir_consts.is_empty());

    let tmp = tempfile::tempdir().unwrap();
    let system_root = tmp.path().join("system");
    fs::create_dir_all(&system_root).unwrap();

    let mut expected_rel_files = Vec::new();
    for file in &file_consts {
        let rel = PathBuf::from(file);
        fs::write(system_root.join(&rel), format!("payload:{file}")).unwrap();
        expected_rel_files.push(rel);
    }
    for dir in &dir_consts {
        let rel = match dir.as_str() {
            "history" => PathBuf::from(dir).join("01ARZ3NDEKTSV4RRFFQ69G5FAV.body"),
            "workspaces" => PathBuf::from(dir).join("ws-1/requests/01REQ.json"),
            "local-state" => PathBuf::from(dir).join("ls-1/cookies.json"),
            _ => PathBuf::from(dir).join("01ARZ3NDEKTSV4RRFFQ69G5FAV.json"),
        };
        let full = system_root.join(&rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, format!("dir-payload:{dir}")).unwrap();
        expected_rel_files.push(rel);
    }

    let loc = DataLocation::new(system_root.clone(), None);
    let target = loc.select(&tmp.path().join("migrated")).unwrap();
    let copied = loc.migrate_from_system(&target).unwrap();
    assert_eq!(
        copied,
        expected_rel_files.len(),
        "DataLocation::migrate_from_system missed one or more declared data files/dirs"
    );
    for rel in &expected_rel_files {
        assert_eq!(
            fs::read(target.join(rel)).unwrap_or_else(|e| panic!("missing migrated {rel:?}: {e}")),
            fs::read(system_root.join(rel)).unwrap(),
            "migrated content mismatch for {rel:?}"
        );
    }
}

#[test]
fn cancellable_and_linear_time_parsers_respect_budgets() {
    let cancelled = AtomicBool::new(true);
    let big_json = format!("[{}]", vec!["{\"a\":1,\"b\":\"text\"}"; 20_000].join(","));
    let big_xml = format!("<root>{}</root>", "<item>value</item>".repeat(20_000));

    let started = Instant::now();
    assert!(
        LineIndex::build_cancellable(big_json.as_bytes(), || cancelled.load(Ordering::Relaxed))
            .is_none()
    );
    assert!(
        pretty_json_cancellable(big_json.as_bytes(), || cancelled.load(Ordering::Relaxed))
            .is_none()
    );
    assert!(
        pretty_xml_cancellable(big_xml.as_bytes(), || cancelled.load(Ordering::Relaxed)).is_none()
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "pre-cancelled parsers took {:?} instead of aborting promptly",
        started.elapsed()
    );

    // Adversarial unclosed `{{` chain must remain O(N), not O(N^2).
    let adversarial = format!("{}}}}}", "{{ x ".repeat(20_000));
    let ctx = VarContext::new(&[], &[], &[]);
    let mut resolver = Resolver::new(&ctx);
    let t_var = Instant::now();
    let expanded = resolver.resolve(&adversarial);
    assert_eq!(expanded.len(), adversarial.len());
    assert!(
        t_var.elapsed() < Duration::from_millis(500),
        "variable expansion exceeded linear-time budget: {:?}",
        t_var.elapsed()
    );

    // Single-line 4 MiB body clipping must be O(1) in tail length.
    let huge_line = "a".repeat(4 * 1024 * 1024);
    let t_clip = Instant::now();
    for _ in 0..50 {
        let clipped = clip_line(&huge_line);
        assert!(clipped.hidden_bytes > 4_000_000);
    }
    assert!(
        t_clip.elapsed() < Duration::from_millis(500),
        "clip_line exceeded O(1)-tail budget: {:?}",
        t_clip.elapsed()
    );
}

#[test]
fn repo_wide_static_guardrails_pass() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = repo_root.join("scripts/ci/check_guardrails.py");
    assert!(
        script.is_file(),
        "missing static guardrail script at {}",
        script.display()
    );

    // Probe python3/python with `--version` so Windows Store alias stubs (which exit non-zero)
    // are skipped cleanly when Python is not installed.
    let python = ["python3", "python"].into_iter().find(|cand| {
        std::process::Command::new(cand)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    let Some(python) = python else {
        return;
    };

    let output = std::process::Command::new(python)
        .arg(&script)
        .arg("--root")
        .arg(&repo_root)
        .output()
        .expect("failed to execute scripts/ci/check_guardrails.py");
    assert!(
        output.status.success(),
        "scripts/ci/check_guardrails.py failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
