//! Built-in JavaScript snippet templates for the Pre-request and Post-response script editors.
//!
//! All snippets target the sandboxed QuickJS runtime globals (`request`, `response`, `env`,
//! `crypto`, `test`, `expect`, `console`) and are verified by unit tests against the real engine.

use gpui_kit::component::input::EditorState;
use gpui_kit::{App, Entity, SharedString, Window};

use crate::state::request_tab::ScriptPhase;

/// A reusable JavaScript snippet that can be inserted into a script editor.
#[derive(Debug, Clone, Copy)]
pub struct ScriptSnippet {
    /// Stable identifier (used in test diagnostics).
    #[cfg_attr(not(test), allow(dead_code))]
    pub id: &'static str,
    /// Target script phase.
    pub phase: ScriptPhase,
    /// Localization key under `scripts.snippet.*`.
    label_key: &'static str,
    /// JavaScript template body.
    pub code: &'static str,
}

impl ScriptSnippet {
    /// Localized display label for the dropdown menu.
    pub fn label(&self) -> SharedString {
        crate::i18n::into_shared(rust_i18n::t!(self.label_key))
    }
}

pub const ALL: &[ScriptSnippet] = &[
    // Pre-request snippets
    ScriptSnippet {
        id: "pre-hmac-sha256",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_hmac_sha256",
        code: r#"const ts = Math.floor(Date.now() / 1000).toString();
const secret = env.get("api_secret") || "";
const payload = `${request.method}\n${request.url}\n${ts}\n${request.body}`;
const sig = crypto.hmacSha256(secret, payload, "hex");
request.setHeader("X-Timestamp", ts);
request.setHeader("X-Signature", sig);"#,
    },
    ScriptSnippet {
        id: "pre-timestamp-nonce",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_timestamp_nonce",
        code: r#"request.setHeader("X-Timestamp", Date.now().toString());
request.setHeader("X-Request-Id", crypto.uuid());"#,
    },
    ScriptSnippet {
        id: "pre-basic-auth",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_basic_auth",
        code: r#"const user = env.get("username") || "";
const pass = env.get("password") || "";
request.setHeader("Authorization", "Basic " + crypto.base64Encode(`${user}:${pass}`));"#,
    },
    ScriptSnippet {
        id: "pre-set-query",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_set_query",
        code: r#"request.setQuery("ts", Date.now().toString());"#,
    },
    ScriptSnippet {
        id: "pre-json-body",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_json_body",
        code: r#"const data = request.body ? JSON.parse(request.body) : {};
data.requestId = crypto.uuid();
request.setBody(data);"#,
    },
    ScriptSnippet {
        id: "pre-env-var",
        phase: ScriptPhase::Pre,
        label_key: "scripts.snippet.pre_env_var",
        code: r#"const count = Number(env.get("counter") || "0") + 1;
env.set("counter", String(count));
console.log("counter =", count);"#,
    },
    // Post-response snippets
    ScriptSnippet {
        id: "post-status-200",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_status_200",
        code: r#"test("Status is 200", () => {
  expect(response.status).toBe(200);
});"#,
    },
    ScriptSnippet {
        id: "post-json-field",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_json_field",
        code: r#"test("Response JSON has expected field", () => {
  const data = response.json();
  expect(data).toHaveProperty("id");
});"#,
    },
    ScriptSnippet {
        id: "post-extract-token",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_extract_token",
        code: r#"const data = response.json();
if (data && data.token) {
  env.set("token", data.token);
  console.log("Saved token to environment");
}"#,
    },
    ScriptSnippet {
        id: "post-response-time",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_response_time",
        code: r#"test("Response time < 500ms", () => {
  expect(response.durationMs).toBeLessThan(500);
});"#,
    },
    ScriptSnippet {
        id: "post-header-check",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_header_check",
        code: r#"test("Content-Type is JSON", () => {
  expect(response.header("content-type")).toContain("application/json");
});"#,
    },
    ScriptSnippet {
        id: "post-log-response",
        phase: ScriptPhase::Post,
        label_key: "scripts.snippet.post_log_response",
        code: r#"console.log(response.status, response.statusText, `${response.durationMs}ms`);
console.log(response.text());"#,
    },
];

/// Iterates over snippets belonging to `phase` in menu display order.
pub fn snippets_for(phase: ScriptPhase) -> impl Iterator<Item = &'static ScriptSnippet> {
    ALL.iter().filter(move |s| s.phase == phase)
}

/// Inserts `snippet` into an existing editor buffer, separating from prior code by a blank line.
pub fn append_snippet(existing: &str, snippet: &str) -> String {
    if existing.trim().is_empty() {
        snippet.to_string()
    } else {
        format!("{}\n\n{snippet}", existing.trim_end_matches(['\r', '\n']))
    }
}

/// Appends `snippet` into `editor` and enables `enabled` automatically if the editor was blank.
pub fn insert_into_editor(
    editor: &Entity<EditorState>,
    enabled: &mut bool,
    snippet: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let existing = editor.read(cx).text().to_string();
    if existing.trim().is_empty() {
        *enabled = true;
    }
    let next = append_snippet(&existing, snippet);
    editor.update(cx, |e, cx| e.set_value(next, window, cx));
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Duration;

    use getcat_core::folders::effective::ScriptUnit;
    use getcat_core::model::{
        BodyKind, Environment, RawFormat, RequestDraft, ResponseMeta, Variable, VariableSets,
    };
    use getcat_core::script::{run_post_scripts, run_pre_scripts};

    use super::*;

    #[test]
    fn snippet_ids_are_unique_and_both_phases_are_populated() {
        let mut seen = HashSet::new();
        for snippet in ALL {
            assert!(
                seen.insert(snippet.id),
                "duplicate snippet id: {}",
                snippet.id
            );
            assert!(!snippet.code.trim().is_empty());
        }
        assert!(snippets_for(ScriptPhase::Pre).count() >= 5);
        assert!(snippets_for(ScriptPhase::Post).count() >= 5);
    }

    #[test]
    fn append_snippet_handles_empty_and_non_empty_editors() {
        assert_eq!(append_snippet("", "const a = 1;"), "const a = 1;");
        assert_eq!(append_snippet("   \n\t ", "const a = 1;"), "const a = 1;");
        assert_eq!(
            append_snippet("const a = 1;\n\n", "const b = 2;"),
            "const a = 1;\n\nconst b = 2;"
        );
    }

    #[test]
    fn all_snippet_labels_resolve_in_every_supported_locale() {
        let _locale = crate::i18n::locale_test_lock();
        for locale in ["en", "zh-CN", "zh-TW", "ja", "fr"] {
            rust_i18n::set_locale(locale);
            for key in ["scripts.snippets", "scripts.snippets_aria"] {
                let text = crate::i18n::into_shared(rust_i18n::t!(key));
                assert!(
                    !text.starts_with("scripts."),
                    "locale {locale} missing {key}: {text}"
                );
            }
            for snippet in ALL {
                let label = snippet.label();
                assert!(
                    !label.starts_with("scripts."),
                    "locale {locale} missing snippet {} translation: {label}",
                    snippet.id
                );
            }
        }
        rust_i18n::set_locale("en");
    }

    #[test]
    fn all_snippets_execute_cleanly_in_quickjs_sandbox() {
        let mut env = Environment::new("dev");
        env.variables.push(Variable::new("api_secret", "s3cr3t"));
        env.variables.push(Variable::new("username", "alice"));
        env.variables.push(Variable::new("password", "hunter2"));
        let env_id = env.id;

        for snippet in snippets_for(ScriptPhase::Pre) {
            let mut draft = RequestDraft {
                url: "https://api.example.com/items".into(),
                body: BodyKind::Raw {
                    format: RawFormat::Json,
                    text: r#"{"name":"cat"}"#.into(),
                },
                ..Default::default()
            };
            let mut sets = VariableSets {
                environments: vec![env.clone()],
                ..Default::default()
            };
            let report = run_pre_scripts(
                &[ScriptUnit {
                    folder: None,
                    code: snippet.code.into(),
                }],
                &mut draft,
                &mut sets,
                &[],
                Some(env_id),
                &[],
                None,
            );
            assert!(
                report.failed.is_none(),
                "pre snippet {} failed: {:?}",
                snippet.id,
                report.failed
            );
            for outcome in &report.outcomes {
                assert!(
                    outcome.error.is_none(),
                    "pre snippet {} outcome failed: {:?}",
                    snippet.id,
                    outcome.error
                );
            }
        }

        let meta = ResponseMeta {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "application/json".into())],
            duration: Duration::from_millis(42),
            body_len: 26,
            ..Default::default()
        };
        let body = br#"{"id":1,"token":"tok_123"}"#;
        let sets_snapshot = VariableSets {
            environments: vec![env],
            ..Default::default()
        };

        for snippet in snippets_for(ScriptPhase::Post) {
            let report = run_post_scripts(
                &[ScriptUnit {
                    folder: None,
                    code: snippet.code.into(),
                }],
                &meta,
                Some(body),
                &sets_snapshot,
                &[],
                Some(env_id),
                &[],
                None,
            );
            for outcome in &report.outcomes {
                assert!(
                    outcome.error.is_none(),
                    "post snippet {} outcome failed: {:?}",
                    snippet.id,
                    outcome.error
                );
                for test_res in &outcome.tests {
                    assert!(
                        test_res.passed,
                        "post snippet {} test '{}' failed: {:?}",
                        snippet.id, test_res.name, test_res.error
                    );
                }
            }
        }
    }
}
