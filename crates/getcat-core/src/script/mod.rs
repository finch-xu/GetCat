//! Sandboxed QuickJS runtime for pre-request and post-response JavaScript scripts.
//!
//! Security & resource limits:
//! - Zero host I/O: no filesystem, no process spawning, no host env, no outbound fetch.
//! - Hard caps on memory ([`MAX_MEMORY_BYTES`]), stack ([`MAX_STACK_BYTES`]), wall-clock
//!   execution time ([`DEFAULT_TIMEOUT`]), and console output ([`MAX_CONSOLE_LOGS`] /
//!   [`MAX_CONSOLE_BYTES`]).
//! - Supports cooperative cancellation via `&AtomicBool`.

pub mod crypto;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::function::{Opt, Rest};
use rquickjs::object::Accessor;
use rquickjs::{
    Array, Coerced, Context, Ctx, Error, Exception, FromJs, Function, Object, Runtime, Value,
};

use crate::folders::effective::ScriptUnit;
use crate::model::{
    BodyKind, KeyValue, Method, RawFormat, RequestDraft, ResponseMeta, Ulid, VarScope, Variable,
    VariableSets,
};
use crate::ops::OPS_JSON_MAX_BYTES;
use crate::vars::{self, Resolver};

const HARNESS_JS: &str = include_str!("harness.js");

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_MEMORY_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_STACK_BYTES: usize = 512 * 1024;
pub const MAX_CONSOLE_LOGS: usize = 200;
pub const MAX_CONSOLE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Log,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptTestResult {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

/// Execution outcome of a single script unit (either an ancestor folder's or the request's own).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScriptRunOutcome {
    /// `Some(folder_id)` if inherited from a folder; `None` if attached to the request itself.
    pub folder: Option<Ulid>,
    pub error: Option<String>,
    pub tests: Vec<ScriptTestResult>,
    pub logs: Vec<ConsoleEntry>,
}

impl ScriptRunOutcome {
    pub fn passed_tests(&self) -> usize {
        self.tests.iter().filter(|t| t.passed).count()
    }

    pub fn failed_tests(&self) -> usize {
        self.tests.iter().filter(|t| !t.passed).count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptVarMutation {
    pub scope: VarScope,
    pub key: String,
    /// `Some(val)` to set/enable; `None` to unset/delete.
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreScriptReport {
    pub outcomes: Vec<ScriptRunOutcome>,
    pub vars_modified: bool,
    pub failed: Option<String>,
}

/// Flow-control directive set by `runner.setNextRequest(target)` in a post-response script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextRequestDirective {
    /// Stop the current runner iteration immediately (`null`, `undefined`, or empty string).
    Stop,
    /// Jump to the request in the current run plan matching this name (case-insensitive) or ULID.
    Target(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostScriptReport {
    pub outcomes: Vec<ScriptRunOutcome>,
    pub mutations: Vec<ScriptVarMutation>,
    pub next_request: Option<NextRequestDirective>,
}

type InterruptSlot = Arc<Mutex<Option<InterruptReason>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptReason {
    Timeout,
    Cancelled,
}

#[derive(Default)]
struct LogBuffer {
    entries: Vec<ConsoleEntry>,
    bytes: usize,
    truncated: bool,
}

impl LogBuffer {
    fn push(&mut self, level: ConsoleLevel, message: String) {
        if self.truncated {
            return;
        }
        let next_bytes = self.bytes.saturating_add(message.len());
        if self.entries.len() >= MAX_CONSOLE_LOGS || next_bytes > MAX_CONSOLE_BYTES {
            self.truncated = true;
            self.entries.push(ConsoleEntry {
                level: ConsoleLevel::Warn,
                message: "... (console output truncated)".to_string(),
            });
            return;
        }
        self.bytes = next_bytes;
        self.entries.push(ConsoleEntry { level, message });
    }

    fn take(&mut self) -> Vec<ConsoleEntry> {
        self.bytes = 0;
        self.truncated = false;
        std::mem::take(&mut self.entries)
    }
}

struct SharedState {
    sets: VariableSets,
    chain: Vec<Ulid>,
    env_id: Option<Ulid>,
    overlay: Vec<Variable>,
    mutations: Vec<ScriptVarMutation>,
    vars_modified: bool,
    logs: LogBuffer,
    tests: Vec<ScriptTestResult>,
    next_request: Option<NextRequestDirective>,
}

impl SharedState {
    fn folder(&self) -> Option<Ulid> {
        self.chain.last().copied()
    }

    fn get_scope_var(&self, scope: VarScope, key: &str) -> Option<String> {
        let vars: &[Variable] = match scope {
            VarScope::Global => &self.sets.globals,
            VarScope::Environment => self
                .sets
                .env(self.env_id)
                .map(|e| e.variables.as_slice())
                .unwrap_or(&[]),
            VarScope::Folder => self
                .folder()
                .map(|id| self.sets.folder_vars(id))
                .unwrap_or(&[]),
        };
        vars.iter()
            .find(|v| v.enabled && v.key == key)
            .map(|v| v.value.clone())
    }

    fn set_scope_var(&mut self, scope: VarScope, key: &str, value: &str) -> bool {
        let folder = self.folder();
        let ok = self
            .sets
            .set_var_for_env(scope, folder, self.env_id, key, value);
        if ok {
            self.vars_modified = true;
            self.mutations.push(ScriptVarMutation {
                scope,
                key: key.to_string(),
                value: Some(value.to_string()),
            });
        }
        ok
    }

    fn unset_scope_var(&mut self, scope: VarScope, key: &str) -> bool {
        let folder = self.folder();
        let ok = self.sets.unset_var_for_env(scope, folder, self.env_id, key);
        if ok {
            self.vars_modified = true;
            self.mutations.push(ScriptVarMutation {
                scope,
                key: key.to_string(),
                value: None,
            });
        }
        ok
    }

    fn lookup_effective(&self, key: &str) -> Option<String> {
        let ctx = self
            .sets
            .context_for_env(&self.chain, self.env_id)
            .with_overlay(&self.overlay);
        if vars::is_dynamic(key) {
            let token = format!("{{{{{key}}}}}");
            let mut r = Resolver::new(&ctx);
            let out = r.resolve(&token).into_owned();
            if r.finish().is_empty() {
                return Some(out);
            }
            return None;
        }
        ctx.lookup(key).map(str::to_string)
    }
}

fn validate_var_key<'js>(ctx: &Ctx<'js>, key: &str) -> rquickjs::Result<String> {
    let trimmed = key.trim();
    if !vars::valid_name(trimmed) || vars::is_dynamic(trimmed) {
        return Err(Exception::throw_type(
            ctx,
            &format!("Invalid variable name: {key:?}"),
        ));
    }
    Ok(trimmed.to_string())
}

fn format_js_value<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> String {
    if val.is_undefined() {
        return "undefined".to_string();
    }
    if val.is_null() {
        return "null".to_string();
    }
    if let Some(s) = val.as_string() {
        return s.to_string().unwrap_or_default();
    }
    if val.is_object() {
        if let Some(obj) = val.as_object()
            && let Some(exc) = Exception::from_object(obj.clone())
        {
            return format_exception_obj(&exc);
        }
        if let Ok(Some(json)) = ctx.json_stringify(val.clone())
            && let Ok(s) = json.to_string()
        {
            return s;
        }
    }
    Coerced::<String>::from_js(ctx, val)
        .map(|c| c.0)
        .unwrap_or_else(|_| "[object]".to_string())
}

fn format_exception_obj(exc: &Exception<'_>) -> String {
    let msg = exc
        .message()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Error".to_string());
    if let Some(stack) = exc.stack() {
        let first_frame = stack
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        if !first_frame.is_empty() && !msg.contains(first_frame) {
            return format!("{msg} ({first_frame})");
        }
    }
    msg
}

fn extract_eval_error(
    ctx: &Ctx<'_>,
    err: Error,
    interrupted: &InterruptSlot,
    timeout: Duration,
) -> String {
    if let Some(reason) = *interrupted.lock().unwrap_or_else(|e| e.into_inner()) {
        return match reason {
            InterruptReason::Cancelled => "Cancelled".to_string(),
            InterruptReason::Timeout => {
                format!("Script timed out after {} ms", timeout.as_millis())
            }
        };
    }
    match err {
        Error::Exception => {
            let val = ctx.catch();
            format_js_value(ctx, val)
        }
        other => other.to_string(),
    }
}

fn build_sandbox_runtime(
    timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<(Runtime, Context, InterruptSlot), String> {
    let rt = Runtime::new().map_err(|e| format!("Failed to initialize JS runtime: {e}"))?;
    rt.set_memory_limit(MAX_MEMORY_BYTES);
    rt.set_max_stack_size(MAX_STACK_BYTES);

    let interrupted = Arc::new(Mutex::new(None));
    let interrupted_hook = interrupted.clone();
    let started = Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || {
        let reason = if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            Some(InterruptReason::Cancelled)
        } else if started.elapsed() >= timeout {
            Some(InterruptReason::Timeout)
        } else {
            None
        };
        if let Some(r) = reason {
            let mut guard = interrupted_hook.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(r);
            }
            true
        } else {
            false
        }
    })));

    let ctx = Context::full(&rt).map_err(|e| format!("Failed to initialize JS context: {e}"))?;
    Ok((rt, ctx, interrupted))
}

fn install_common_globals<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<SharedState>>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();

    // `console`
    let console = Object::new(ctx.clone())?;
    for (name, level) in [
        ("log", ConsoleLevel::Log),
        ("info", ConsoleLevel::Log),
        ("warn", ConsoleLevel::Warn),
        ("error", ConsoleLevel::Error),
    ] {
        let st = state.clone();
        console.set(
            name,
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                let parts: Vec<String> = args
                    .0
                    .into_iter()
                    .map(|v| format_js_value(&ctx, v))
                    .collect();
                st.borrow_mut().logs.push(level, parts.join(" "));
            })?,
        )?;
    }
    globals.set("console", console)?;

    // Scope objects: `env`, `globals`, `folder`
    for (global_name, scope) in [
        ("env", VarScope::Environment),
        ("globals", VarScope::Global),
        ("folder", VarScope::Folder),
    ] {
        let obj = Object::new(ctx.clone())?;

        let st_get = state.clone();
        obj.set(
            "get",
            Function::new(ctx.clone(), move |key: String| -> Option<String> {
                st_get.borrow().get_scope_var(scope, key.trim())
            })?,
        )?;

        let st_set = state.clone();
        obj.set(
            "set",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      key: String,
                      value: Coerced<String>|
                      -> rquickjs::Result<bool> {
                    let key = validate_var_key(&ctx, &key)?;
                    Ok(st_set.borrow_mut().set_scope_var(scope, &key, &value.0))
                },
            )?,
        )?;

        let st_unset = state.clone();
        obj.set(
            "unset",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, key: String| -> rquickjs::Result<bool> {
                    let key = validate_var_key(&ctx, &key)?;
                    Ok(st_unset.borrow_mut().unset_scope_var(scope, &key))
                },
            )?,
        )?;

        globals.set(global_name, obj)?;
    }

    // Layered read-only `vars.get(key)`
    let vars_obj = Object::new(ctx.clone())?;
    let st_vars = state.clone();
    vars_obj.set(
        "get",
        Function::new(ctx.clone(), move |key: String| -> Option<String> {
            st_vars.borrow().lookup_effective(key.trim())
        })?,
    )?;
    globals.set("vars", vars_obj)?;

    // Native `crypto`
    install_crypto_global(ctx, &globals)?;

    Ok(())
}

fn install_crypto_global<'js>(ctx: &Ctx<'js>, globals: &Object<'js>) -> rquickjs::Result<()> {
    let crypto_obj = Object::new(ctx.clone())?;

    fn parse_enc<'js>(
        ctx: &Ctx<'js>,
        enc: Opt<String>,
    ) -> rquickjs::Result<crypto::DigestEncoding> {
        crypto::DigestEncoding::parse(enc.0.as_deref())
            .map_err(|msg| Exception::throw_type(ctx, msg))
    }

    crypto_obj.set(
        "md5",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, data: Coerced<String>, enc: Opt<String>| -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::md5_digest(data.0.as_bytes(), enc))
            },
        )?,
    )?;
    crypto_obj.set(
        "sha256",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, data: Coerced<String>, enc: Opt<String>| -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::sha256_digest(data.0.as_bytes(), enc))
            },
        )?,
    )?;
    crypto_obj.set(
        "sha512",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, data: Coerced<String>, enc: Opt<String>| -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::sha512_digest(data.0.as_bytes(), enc))
            },
        )?,
    )?;
    crypto_obj.set(
        "hmacMd5",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key: Coerced<String>,
             data: Coerced<String>,
             enc: Opt<String>|
             -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::hmac_md5(key.0.as_bytes(), data.0.as_bytes(), enc))
            },
        )?,
    )?;
    crypto_obj.set(
        "hmacSha256",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key: Coerced<String>,
             data: Coerced<String>,
             enc: Opt<String>|
             -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::hmac_sha256(
                    key.0.as_bytes(),
                    data.0.as_bytes(),
                    enc,
                ))
            },
        )?,
    )?;
    crypto_obj.set(
        "hmacSha512",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key: Coerced<String>,
             data: Coerced<String>,
             enc: Opt<String>|
             -> rquickjs::Result<String> {
                let enc = parse_enc(&ctx, enc)?;
                Ok(crypto::hmac_sha512(
                    key.0.as_bytes(),
                    data.0.as_bytes(),
                    enc,
                ))
            },
        )?,
    )?;
    crypto_obj.set(
        "base64Encode",
        Function::new(ctx.clone(), |data: Coerced<String>| -> String {
            crypto::base64_encode(data.0.as_bytes())
        })?,
    )?;
    crypto_obj.set(
        "base64Decode",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, encoded: Coerced<String>| -> rquickjs::Result<String> {
                crypto::base64_decode(&encoded.0).map_err(|e| Exception::throw_message(&ctx, &e))
            },
        )?,
    )?;
    crypto_obj.set("uuid", Function::new(ctx.clone(), crypto::uuid_v4)?)?;

    globals.set("crypto", crypto_obj)?;
    Ok(())
}

fn kv_array_to_js<'js, I>(ctx: &Ctx<'js>, pairs: I) -> rquickjs::Result<Value<'js>>
where
    I: IntoIterator<Item = (String, String)>,
{
    let arr = Array::new(ctx.clone())?;
    for (ix, (k, v)) in pairs.into_iter().enumerate() {
        let entry = Object::new(ctx.clone())?;
        entry.set("key", k)?;
        entry.set("value", v)?;
        arr.set(ix, entry)?;
    }
    Ok(arr.into_value())
}

/// Splits an inline `?query` (before optional `#fragment`) from `url` into `(base_without_query, pairs)`.
fn extract_inline_query(url: &str) -> (String, Vec<(String, String)>) {
    let Some((before_q, after_q)) = url.split_once('?') else {
        return (url.to_string(), Vec::new());
    };
    let (query_part, fragment) = match after_q.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (after_q, None),
    };
    let pairs = url::form_urlencoded::parse(query_part.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let base = match fragment {
        Some(f) => format!("{before_q}#{f}"),
        None => before_q.to_string(),
    };
    (base, pairs)
}

/// Moves any inline `?query` in `draft.url` into `draft.params` so query mutations are uniform.
fn normalize_draft_query(draft: &mut RequestDraft) {
    let (base, inline) = extract_inline_query(&draft.url);
    if inline.is_empty() && !draft.url.contains('?') {
        return;
    }
    draft.url = base;
    if !inline.is_empty() {
        let mut combined: Vec<KeyValue> = inline
            .into_iter()
            .map(|(k, v)| KeyValue::new(k, v))
            .collect();
        combined.append(&mut draft.params);
        draft.params = combined;
    }
}

fn effective_query_pairs(draft: &RequestDraft) -> Vec<(String, String)> {
    let (_, mut pairs) = extract_inline_query(&draft.url);
    pairs.extend(
        draft
            .params
            .iter()
            .filter(|p| p.enabled && !p.key.is_empty())
            .map(|p| (p.key.clone(), p.value.clone())),
    );
    pairs
}

fn draft_body_text(draft: &RequestDraft) -> String {
    match &draft.body {
        BodyKind::None => String::new(),
        BodyKind::Raw { text, .. } => text.clone(),
        BodyKind::FormUrlEncoded { fields } => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for f in fields.iter().filter(|f| f.enabled && !f.key.is_empty()) {
                ser.append_pair(&f.key, &f.value);
            }
            ser.finish()
        }
        BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } => crate::http::graphql_payload_with_op(query, variables, operation_name)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_else(|| query.clone()),
        BodyKind::FormData { .. } | BodyKind::Binary { .. } => String::new(),
    }
}

fn install_request_global<'js>(
    ctx: &Ctx<'js>,
    draft_rc: &Rc<RefCell<RequestDraft>>,
) -> rquickjs::Result<()> {
    let req = Object::new(ctx.clone())?;

    let d = draft_rc.clone();
    req.prop(
        "method",
        Accessor::from(move || d.borrow().method.as_str().to_string()).enumerable(),
    )?;

    let d = draft_rc.clone();
    req.prop(
        "url",
        Accessor::from(move || d.borrow().url.clone()).enumerable(),
    )?;

    let d = draft_rc.clone();
    req.prop(
        "headers",
        Accessor::from(move |ctx: Ctx<'js>| {
            let pairs: Vec<(String, String)> = d
                .borrow()
                .headers
                .iter()
                .filter(|h| h.enabled && !h.key.trim().is_empty())
                .map(|h| (h.key.clone(), h.value.clone()))
                .collect();
            kv_array_to_js(&ctx, pairs)
        })
        .enumerable(),
    )?;

    let d = draft_rc.clone();
    req.prop(
        "query",
        Accessor::from(move |ctx: Ctx<'js>| {
            let pairs = effective_query_pairs(&d.borrow());
            kv_array_to_js(&ctx, pairs)
        })
        .enumerable(),
    )?;

    let d = draft_rc.clone();
    req.prop(
        "body",
        Accessor::from(move || draft_body_text(&d.borrow())).enumerable(),
    )?;

    let d = draft_rc.clone();
    req.set(
        "getHeader",
        Function::new(ctx.clone(), move |name: String| -> Option<String> {
            let needle = name.trim();
            d.borrow()
                .headers
                .iter()
                .find(|h| h.enabled && h.key.trim().eq_ignore_ascii_case(needle))
                .map(|h| h.value.clone())
        })?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "setHeader",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String, value: Coerced<String>| -> rquickjs::Result<()> {
                let key = name.trim();
                if key.is_empty() {
                    return Err(Exception::throw_type(&ctx, "Header name cannot be empty"));
                }
                let mut draft = d.borrow_mut();
                if let Some(existing) = draft
                    .headers
                    .iter_mut()
                    .find(|h| h.enabled && h.key.trim().eq_ignore_ascii_case(key))
                {
                    existing.value = value.0;
                } else {
                    draft.headers.push(KeyValue::new(key, value.0));
                }
                Ok(())
            },
        )?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "removeHeader",
        Function::new(ctx.clone(), move |name: String| {
            let needle = name.trim();
            d.borrow_mut()
                .headers
                .retain(|h| !h.key.trim().eq_ignore_ascii_case(needle));
        })?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "getQuery",
        Function::new(ctx.clone(), move |key: String| -> Option<String> {
            effective_query_pairs(&d.borrow())
                .into_iter()
                .find(|(k, _)| k == &key)
                .map(|(_, v)| v)
        })?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "setQuery",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String, value: Coerced<String>| -> rquickjs::Result<()> {
                if key.is_empty() {
                    return Err(Exception::throw_type(&ctx, "Query key cannot be empty"));
                }
                let mut draft = d.borrow_mut();
                normalize_draft_query(&mut draft);
                let mut replaced = false;
                draft.params.retain_mut(|p| {
                    if p.enabled && p.key == key {
                        if !replaced {
                            p.value = value.0.clone();
                            replaced = true;
                            true
                        } else {
                            false
                        }
                    } else {
                        true
                    }
                });
                if !replaced {
                    draft.params.push(KeyValue::new(key, value.0));
                }
                Ok(())
            },
        )?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "addQuery",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String, value: Coerced<String>| -> rquickjs::Result<()> {
                if key.is_empty() {
                    return Err(Exception::throw_type(&ctx, "Query key cannot be empty"));
                }
                let mut draft = d.borrow_mut();
                normalize_draft_query(&mut draft);
                draft.params.push(KeyValue::new(key, value.0));
                Ok(())
            },
        )?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "removeQuery",
        Function::new(ctx.clone(), move |key: String| {
            let mut draft = d.borrow_mut();
            normalize_draft_query(&mut draft);
            draft.params.retain(|p| p.key != key);
        })?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "setUrl",
        Function::new(ctx.clone(), move |url: Coerced<String>| {
            d.borrow_mut().url = url.0;
        })?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "setMethod",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, method: String| -> rquickjs::Result<()> {
                let parsed = Method::parse(&method).ok_or_else(|| {
                    Exception::throw_type(&ctx, &format!("Unsupported HTTP method: {method:?}"))
                })?;
                d.borrow_mut().method = parsed;
                Ok(())
            },
        )?,
    )?;

    let d = draft_rc.clone();
    req.set(
        "setBody",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, val: Value<'js>| -> rquickjs::Result<()> {
                let mut draft = d.borrow_mut();
                if let Some(s) = val.as_string() {
                    let text = s.to_string()?;
                    let format = match draft.body {
                        BodyKind::Raw { format, .. } => format,
                        _ => RawFormat::Json,
                    };
                    draft.body = BodyKind::Raw { format, text };
                    return Ok(());
                }
                let text = match ctx.json_stringify(val)? {
                    Some(s) => s.to_string()?,
                    None => {
                        return Err(Exception::throw_type(
                            &ctx,
                            "request.setBody() value cannot be serialized to JSON",
                        ));
                    }
                };
                draft.body = BodyKind::Raw {
                    format: RawFormat::Json,
                    text,
                };
                Ok(())
            },
        )?,
    )?;

    ctx.globals().set("request", req)?;
    Ok(())
}

fn install_response_and_harness<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<SharedState>>,
    meta: &ResponseMeta,
    body: Option<&[u8]>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let resp = Object::new(ctx.clone())?;
    resp.prop("status", meta.status as i32)?;
    resp.prop("statusText", meta.status_text.clone())?;
    resp.prop("durationMs", meta.duration.as_millis() as f64)?;
    resp.prop("bodyLen", meta.body_len as f64)?;

    let headers_obj = Object::new(ctx.clone())?;
    for (k, v) in &meta.headers {
        headers_obj.set(k.as_str(), v.as_str())?;
    }
    resp.prop("headers", headers_obj)?;

    let headers_list = meta.headers.clone();
    resp.set(
        "header",
        Function::new(ctx.clone(), move |name: String| -> Option<String> {
            let needle = name.trim();
            headers_list
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(needle))
                .map(|(_, v)| v.clone())
        })?,
    )?;

    let body_text_res: Result<Rc<str>, String> = match body {
        None => Err("Response body is not available in memory (spilled to disk)".to_string()),
        Some(bytes) if bytes.len() > OPS_JSON_MAX_BYTES => Err(format!(
            "Response body exceeds {} bytes script limit",
            OPS_JSON_MAX_BYTES
        )),
        Some(bytes) => Ok(Rc::from(String::from_utf8_lossy(bytes).as_ref())),
    };

    let text_for_text = body_text_res.clone();
    resp.set(
        "text",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<String> {
                match &text_for_text {
                    Ok(s) => Ok(s.to_string()),
                    Err(msg) => Err(Exception::throw_message(&ctx, msg)),
                }
            },
        )?,
    )?;

    let text_for_json = body_text_res;
    resp.set(
        "json",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                match &text_for_json {
                    Ok(s) => ctx.json_parse(s.as_bytes()),
                    Err(msg) => Err(Exception::throw_message(&ctx, msg)),
                }
            },
        )?,
    )?;

    globals.set("response", resp)?;

    let runner_obj = Object::new(ctx.clone())?;
    let st_next = state.clone();
    runner_obj.set(
        "setNextRequest",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, target: Opt<Value<'js>>| -> rquickjs::Result<()> {
                let directive = match target.0 {
                    None => NextRequestDirective::Stop,
                    Some(v) if v.is_null() || v.is_undefined() => NextRequestDirective::Stop,
                    Some(v) => {
                        let s = if let Some(js_str) = v.as_string() {
                            js_str.to_string()?
                        } else {
                            return Err(Exception::throw_type(
                                &ctx,
                                "runner.setNextRequest(target) expects a string, null, or undefined",
                            ));
                        };
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            NextRequestDirective::Stop
                        } else {
                            NextRequestDirective::Target(trimmed.to_string())
                        }
                    }
                };
                st_next.borrow_mut().next_request = Some(directive);
                Ok(())
            },
        )?,
    )?;
    globals.set("runner", runner_obj)?;

    install_harness(ctx, state)?;
    Ok(())
}

fn install_harness<'js>(ctx: &Ctx<'js>, state: &Rc<RefCell<SharedState>>) -> rquickjs::Result<()> {
    // Install `test`, `expect`, and Postman `pm.*` shim without polluting `globalThis`.
    let st_test = state.clone();
    let record_fn = Function::new(
        ctx.clone(),
        move |name: String, passed: bool, error: Option<String>| {
            st_test.borrow_mut().tests.push(ScriptTestResult {
                name,
                passed,
                error,
            });
        },
    )?;
    let init_fn: Function<'js> = ctx.eval(HARNESS_JS)?;
    init_fn.call::<_, ()>((record_fn,))?;
    Ok(())
}

fn eval_script_unit(
    ctx: &Ctx<'_>,
    code: &str,
    interrupted: &InterruptSlot,
    timeout: Duration,
) -> Result<(), String> {
    // Wrap in an IIFE so folder and request scripts never collide on top-level `const`/`let`,
    // while keeping line 1 on line 1 for accurate error reporting.
    let wrapped = format!("(function(){{{code}\n}})();");
    let mut opts = EvalOptions::default();
    opts.global = true;
    opts.strict = false;
    ctx.eval_with_options::<(), _>(wrapped, opts)
        .map_err(|e| extract_eval_error(ctx, e, interrupted, timeout))
}

/// Executes pre-request scripts (`units` ordered root → leaf → request) against `draft` and `sets`.
///
/// Stops at the first failing script unit and records `report.failed`.
#[allow(clippy::too_many_arguments)]
pub fn run_pre_scripts(
    units: &[ScriptUnit],
    draft: &mut RequestDraft,
    sets: &mut VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
    cancel: Option<Arc<AtomicBool>>,
) -> PreScriptReport {
    run_pre_scripts_with_timeout(
        units,
        draft,
        sets,
        chain,
        env_id,
        overlay,
        cancel,
        DEFAULT_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_pre_scripts_with_timeout(
    units: &[ScriptUnit],
    draft: &mut RequestDraft,
    sets: &mut VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
    cancel: Option<Arc<AtomicBool>>,
    timeout: Duration,
) -> PreScriptReport {
    let mut report = PreScriptReport::default();
    if units.is_empty() {
        return report;
    }

    let (_rt, ctx, interrupted) = match build_sandbox_runtime(timeout, cancel) {
        Ok(ok) => ok,
        Err(e) => {
            report.failed = Some(e.clone());
            report.outcomes.push(ScriptRunOutcome {
                folder: units[0].folder,
                error: Some(e),
                tests: Vec::new(),
                logs: Vec::new(),
            });
            return report;
        }
    };

    let state = Rc::new(RefCell::new(SharedState {
        sets: sets.clone(),
        chain: chain.to_vec(),
        env_id,
        overlay: overlay.to_vec(),
        mutations: Vec::new(),
        vars_modified: false,
        logs: LogBuffer::default(),
        tests: Vec::new(),
        next_request: None,
    }));
    let draft_rc = Rc::new(RefCell::new(draft.clone()));

    let setup_err = ctx.with(|ctx| {
        if let Err(e) = install_common_globals(&ctx, &state) {
            return Some(extract_eval_error(&ctx, e, &interrupted, timeout));
        }
        if let Err(e) = install_request_global(&ctx, &draft_rc) {
            return Some(extract_eval_error(&ctx, e, &interrupted, timeout));
        }
        if let Err(e) = install_harness(&ctx, &state) {
            return Some(extract_eval_error(&ctx, e, &interrupted, timeout));
        }
        None
    });

    if let Some(err) = setup_err {
        report.failed = Some(err.clone());
        report.outcomes.push(ScriptRunOutcome {
            folder: units[0].folder,
            error: Some(err),
            tests: Vec::new(),
            logs: Vec::new(),
        });
        return report;
    }

    for unit in units {
        let error = ctx.with(|ctx| eval_script_unit(&ctx, &unit.code, &interrupted, timeout).err());
        let logs = state.borrow_mut().logs.take();
        let failed_here = error.is_some();
        if let Some(ref e) = error {
            report.failed = Some(e.clone());
        }
        report.outcomes.push(ScriptRunOutcome {
            folder: unit.folder,
            error,
            tests: Vec::new(),
            logs,
        });
        if failed_here {
            break;
        }
    }

    if report.failed.is_none() {
        *draft = draft_rc.borrow().clone();
        let st = state.borrow();
        if st.vars_modified {
            *sets = st.sets.clone();
            report.vars_modified = true;
        }
    }

    report
}

/// Executes post-response scripts (`units` ordered root → leaf → request) against the response
/// metadata, optional in-memory body, and a variable snapshot.
#[allow(clippy::too_many_arguments)]
pub fn run_post_scripts(
    units: &[ScriptUnit],
    meta: &ResponseMeta,
    body: Option<&[u8]>,
    sets_snapshot: &VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
    cancel: Option<Arc<AtomicBool>>,
) -> PostScriptReport {
    run_post_scripts_with_timeout(
        units,
        meta,
        body,
        sets_snapshot,
        chain,
        env_id,
        overlay,
        cancel,
        DEFAULT_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_post_scripts_with_timeout(
    units: &[ScriptUnit],
    meta: &ResponseMeta,
    body: Option<&[u8]>,
    sets_snapshot: &VariableSets,
    chain: &[Ulid],
    env_id: Option<Ulid>,
    overlay: &[Variable],
    cancel: Option<Arc<AtomicBool>>,
    timeout: Duration,
) -> PostScriptReport {
    let mut report = PostScriptReport::default();
    if units.is_empty() {
        return report;
    }

    let (_rt, ctx, interrupted) = match build_sandbox_runtime(timeout, cancel) {
        Ok(ok) => ok,
        Err(e) => {
            report.outcomes.push(ScriptRunOutcome {
                folder: units[0].folder,
                error: Some(e),
                tests: Vec::new(),
                logs: Vec::new(),
            });
            return report;
        }
    };

    let state = Rc::new(RefCell::new(SharedState {
        sets: sets_snapshot.clone(),
        chain: chain.to_vec(),
        env_id,
        overlay: overlay.to_vec(),
        mutations: Vec::new(),
        vars_modified: false,
        logs: LogBuffer::default(),
        tests: Vec::new(),
        next_request: None,
    }));

    let setup_err = ctx.with(|ctx| {
        if let Err(e) = install_common_globals(&ctx, &state) {
            return Some(extract_eval_error(&ctx, e, &interrupted, timeout));
        }
        if let Err(e) = install_response_and_harness(&ctx, &state, meta, body) {
            return Some(extract_eval_error(&ctx, e, &interrupted, timeout));
        }
        None
    });

    if let Some(err) = setup_err {
        report.outcomes.push(ScriptRunOutcome {
            folder: units[0].folder,
            error: Some(err),
            tests: Vec::new(),
            logs: Vec::new(),
        });
        return report;
    }

    for unit in units {
        let error = ctx.with(|ctx| eval_script_unit(&ctx, &unit.code, &interrupted, timeout).err());
        let mut st = state.borrow_mut();
        let logs = st.logs.take();
        let tests = std::mem::take(&mut st.tests);
        drop(st);
        let timed_out_or_cancelled = interrupted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        report.outcomes.push(ScriptRunOutcome {
            folder: unit.folder,
            error,
            tests,
            logs,
        });
        if timed_out_or_cancelled {
            break;
        }
    }

    report.mutations = std::mem::take(&mut state.borrow_mut().mutations);
    report.next_request = state.borrow_mut().next_request.take();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Environment, VarScope};

    fn meta(status: u16, headers: &[(&str, &str)]) -> ResponseMeta {
        ResponseMeta {
            status,
            status_text: "OK".into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            duration: Duration::from_millis(12),
            body_len: 0,
            ..Default::default()
        }
    }

    fn unit(code: &str) -> ScriptUnit {
        ScriptUnit {
            folder: None,
            code: code.into(),
        }
    }

    #[test]
    fn pre_script_signs_sorted_query_and_mutates_headers_query_and_body() {
        let mut env = Environment::new("dev");
        env.variables.push(Variable::new("secret", "s3cr3t"));
        let env_id = env.id;
        let mut sets = VariableSets {
            environments: vec![env],
            active_environment: Some(env_id),
            ..Default::default()
        };
        let mut draft = RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/orders?b=2".into(),
            params: vec![KeyValue::new("a", "1")],
            ..Default::default()
        };

        let code = r#"
            request.setQuery("c", "3");
            const sorted = request.query
                .slice()
                .sort((x, y) => x.key.localeCompare(y.key))
                .map(p => `${p.key}=${p.value}`)
                .join("&");
            const sig = crypto.hmacSha256(vars.get("secret"), sorted);
            request.setHeader("X-Signature", sig);
            request.setBody({ ok: true, id: crypto.uuid(), qs: sorted });
            env.set("last_sig", sig);
            console.log("signed", sorted);
        "#;

        let report = run_pre_scripts(
            &[unit(code)],
            &mut draft,
            &mut sets,
            &[],
            Some(env_id),
            &[],
            None,
        );
        assert_eq!(report.failed, None, "{report:?}");
        assert!(report.vars_modified);
        assert_eq!(report.outcomes[0].logs[0].message, "signed a=1&b=2&c=3");

        let expected_sig =
            crypto::hmac_sha256(b"s3cr3t", b"a=1&b=2&c=3", crypto::DigestEncoding::Hex);
        assert!(
            draft
                .headers
                .iter()
                .any(|h| h.key == "X-Signature" && h.value == expected_sig)
        );
        assert_eq!(draft.url, "https://api.example.com/v1/orders");
        assert_eq!(draft.params.len(), 3);
        let BodyKind::Raw { format, text } = &draft.body else {
            panic!("expected raw body");
        };
        assert_eq!(*format, RawFormat::Json);
        let body_json: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(body_json["ok"], true);
        assert_eq!(body_json["qs"], "a=1&b=2&c=3");
        assert_eq!(
            sets.env(Some(env_id))
                .unwrap()
                .variables
                .iter()
                .find(|v| v.key == "last_sig")
                .map(|v| v.value.as_str()),
            Some(expected_sig.as_str())
        );
    }

    #[test]
    fn multi_unit_folder_and_request_scripts_isolate_top_level_bindings() {
        let folder_id = Ulid::generate();
        let mut sets = VariableSets::default();
        let mut draft = RequestDraft {
            url: "https://example.com".into(),
            ..Default::default()
        };
        let units = vec![
            ScriptUnit {
                folder: Some(folder_id),
                code: "const token = 'from-folder'; globals.set('t', token);".into(),
            },
            ScriptUnit {
                folder: None,
                code:
                    "const token = vars.get('t') + '-plus-req'; request.setHeader('X-Tok', token);"
                        .into(),
            },
        ];
        let report = run_pre_scripts(&units, &mut draft, &mut sets, &[folder_id], None, &[], None);
        assert_eq!(report.failed, None, "{report:?}");
        assert_eq!(draft.headers[0].value, "from-folder-plus-req");
    }

    #[test]
    fn post_script_runs_tests_expects_and_records_var_mutations() {
        let mut env = Environment::new("dev");
        let env_id = env.id;
        env.variables.push(Variable::new("old", "drop-me"));
        let sets = VariableSets {
            environments: vec![env],
            active_environment: Some(env_id),
            ..Default::default()
        };
        let body = br#"{"data":{"token":"tok-99","items":[1,2,3],"meta":{"ok":true}}}"#;
        let m = meta(200, &[("X-Request-Id", "req-7")]);
        let code = r#"
            test("status is 200", () => {
                expect(response.status).toBe(200);
                expect(response.header("x-request-id")).toBe("req-7");
            });
            test("nested json checks", () => {
                const j = response.json();
                expect(j.data.items).toHaveLength(3);
                expect(j.data.items).toContain(2);
                expect(j.data.meta).toEqual({ ok: true });
                expect(j.data).toHaveProperty("meta.ok", true);
                expect(j.data.token).not.toBe("bad");
                env.set("token", j.data.token);
                env.unset("old");
            });
            test("failing assertion", () => {
                expect(response.status).toBe(201);
            });
        "#;
        let report = run_post_scripts(
            &[unit(code)],
            &m,
            Some(body),
            &sets,
            &[],
            Some(env_id),
            &[],
            None,
        );
        assert_eq!(report.outcomes.len(), 1);
        assert_eq!(report.outcomes[0].error, None);
        let tests = &report.outcomes[0].tests;
        assert_eq!(tests.len(), 3);
        assert!(tests[0].passed);
        assert!(tests[1].passed);
        assert!(!tests[2].passed);
        assert!(tests[2].error.as_deref().unwrap().contains("201"));
        assert_eq!(
            report.mutations,
            vec![
                ScriptVarMutation {
                    scope: VarScope::Environment,
                    key: "token".into(),
                    value: Some("tok-99".into()),
                },
                ScriptVarMutation {
                    scope: VarScope::Environment,
                    key: "old".into(),
                    value: None,
                },
            ]
        );
    }

    #[test]
    fn sandbox_enforces_timeout_cancellation_memory_limit_and_no_host_io() {
        let mut sets = VariableSets::default();
        let mut draft = RequestDraft {
            url: "https://example.com".into(),
            ..Default::default()
        };

        // Timeout
        let timed = run_pre_scripts_with_timeout(
            &[unit("while (true) {}")],
            &mut draft,
            &mut sets,
            &[],
            None,
            &[],
            None,
            Duration::from_millis(50),
        );
        assert!(
            timed.failed.as_deref().unwrap().contains("timed out"),
            "{timed:?}"
        );

        // Cancellation
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let cancelled = run_pre_scripts_with_timeout(
            &[unit("while (true) {}")],
            &mut draft,
            &mut sets,
            &[],
            None,
            &[],
            Some(cancel),
            Duration::from_secs(5),
        );
        assert_eq!(cancelled.failed.as_deref(), Some("Cancelled"));

        // Memory limit
        let oom = run_pre_scripts_with_timeout(
            &[unit(
                "const a = []; while (true) { a.push('x'.repeat(1024 * 1024)); }",
            )],
            &mut draft,
            &mut sets,
            &[],
            None,
            &[],
            None,
            Duration::from_secs(5),
        );
        assert!(oom.failed.is_some(), "expected OOM failure");

        // No host I/O globals
        let no_io = run_pre_scripts(
            &[unit(
                "if (typeof require !== 'undefined' || typeof fetch !== 'undefined' || typeof process !== 'undefined') throw new Error('host exposed');",
            )],
            &mut draft,
            &mut sets,
            &[],
            None,
            &[],
            None,
        );
        assert_eq!(no_io.failed, None);
    }

    #[test]
    fn post_script_rejects_spilled_or_oversized_body_cleanly() {
        let sets = VariableSets::default();
        let m = meta(200, &[]);
        let report = run_post_scripts(
            &[unit("response.json();")],
            &m,
            None,
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert!(
            report.outcomes[0]
                .error
                .as_deref()
                .unwrap()
                .contains("spilled to disk")
        );
    }

    #[test]
    fn pm_pre_script_scopes_variables_and_request_access() {
        let folder_id = Ulid::generate();
        let mut env = Environment::new("staging");
        env.variables.push(Variable::new("apiKey", "k-123"));
        let env_id = env.id;
        let mut sets = VariableSets {
            environments: vec![env],
            active_environment: Some(env_id),
            globals: vec![Variable::new("g_init", "gv")],
            ..Default::default()
        };
        sets.folders
            .insert(folder_id, vec![Variable::new("colVar", "cv")]);

        let mut draft = RequestDraft {
            method: Method::Post,
            url: "https://api.example.com/v1/orders".into(),
            headers: vec![KeyValue::new("X-Init", "yes")],
            ..Default::default()
        };

        let code = r#"
            pm.expect(pm.request.method).to.equal("POST");
            pm.expect(pm.request.url).to.include("/v1/orders");
            pm.expect(pm.request.headers.get("x-init")).to.equal("yes");
            pm.expect(pm.request.headers.has("X-Init")).to.be.true;

            pm.expect(pm.environment.has("apiKey")).to.be.true;
            pm.expect(pm.environment.get("apiKey")).to.equal("k-123");
            pm.environment.set("preEnv", "from-pre");

            pm.expect(pm.globals.has("g_init")).to.be.true;
            pm.globals.set("preGlobal", "gg");
            pm.globals.unset("g_init");
            pm.expect(pm.globals.has("g_init")).to.be.false;

            pm.expect(pm.collectionVariables.has("colVar")).to.be.true;
            pm.collectionVariables.set("colVar2", "cv2");

            pm.expect(pm.variables.get("apiKey")).to.equal("k-123");
            pm.expect(pm.variables.has("apiKey")).to.be.true;
            pm.variables.set("ephemeral", "temp-val");
            pm.expect(pm.variables.get("ephemeral")).to.equal("temp-val");
            pm.expect(pm.variables.has("ephemeral")).to.be.true;

            pm.request.headers.add({ key: "X-Auth", value: pm.environment.get("apiKey") });
        "#;

        let report = run_pre_scripts(
            &[unit(code)],
            &mut draft,
            &mut sets,
            &[folder_id],
            Some(env_id),
            &[],
            None,
        );
        assert_eq!(report.failed, None, "{report:?}");
        assert!(report.vars_modified);
        assert!(
            draft
                .headers
                .iter()
                .any(|h| h.key == "X-Auth" && h.value == "k-123")
        );
        assert_eq!(
            sets.env(Some(env_id))
                .unwrap()
                .variables
                .iter()
                .find(|v| v.key == "preEnv")
                .map(|v| v.value.as_str()),
            Some("from-pre")
        );
        assert_eq!(
            sets.globals
                .iter()
                .find(|v| v.key == "preGlobal")
                .map(|v| v.value.as_str()),
            Some("gg")
        );
        assert!(
            sets.folder_vars(folder_id)
                .iter()
                .any(|v| v.key == "colVar2" && v.value == "cv2")
        );
    }

    #[test]
    fn pm_post_script_response_assertions_and_chai_matchers() {
        let folder_id = Ulid::generate();
        let mut env = Environment::new("dev");
        let env_id = env.id;
        env.variables.push(Variable::new("oldKey", "old"));
        let sets = VariableSets {
            environments: vec![env],
            active_environment: Some(env_id),
            ..Default::default()
        };
        let body = br#"{"id":42,"name":"Alice","active":true,"deleted":false,"extra":null,"tags":["admin","user"],"meta":{"score":95}}"#;
        let m = meta(
            200,
            &[("Content-Type", "application/json"), ("X-Trace", "tr-1")],
        );

        let code = r#"
            pm.test("response basics", function () {
                pm.response.to.have.status(200);
                pm.response.to.have.status("OK");
                pm.response.to.be.ok;
                pm.expect(pm.response.code).to.equal(200);
                pm.expect(pm.response.status).to.be.equal("OK");
                pm.expect(pm.response.responseTime).to.be.above(0);
                pm.expect(pm.response.headers.get("x-trace")).to.equal("tr-1");
                pm.expect(pm.response.text()).to.include("Alice");
            });

            pm.test("chai matchers", function () {
                const data = pm.response.json();
                pm.expect(data.id).to.be.a("number");
                pm.expect(data.id).to.be.above(40);
                pm.expect(data.id).to.be.below(50);
                pm.expect(data.name).to.be.a("string");
                pm.expect(data.name).to.match(/^Ali/);
                pm.expect(data.active).to.be.ok;
                pm.expect(data.active).to.be.true;
                pm.expect(data.deleted).to.be.false;
                pm.expect(data.extra).to.be.null;
                pm.expect(data.missing).to.be.undefined;
                pm.expect(data.tags).to.be.an("array");
                pm.expect(data.tags).to.have.lengthOf(2);
                pm.expect(data.tags).to.include("admin");
                pm.expect(data.tags).to.contain("user");
                pm.expect(data.tags).to.not.include("guest");
                pm.expect(data.meta).to.eql({ score: 95 });
                pm.expect(data).to.have.property("name", "Alice");
                pm.expect(data).to.not.have.property("nope");
                pm.collectionVariables.set("userId", String(data.id));
                pm.environment.unset("oldKey");
            });

            pm.test("failing pm assertion", function () {
                pm.response.to.have.status(201);
            });
        "#;

        let report = run_post_scripts(
            &[unit(code)],
            &m,
            Some(body),
            &sets,
            &[folder_id],
            Some(env_id),
            &[],
            None,
        );
        assert_eq!(report.outcomes.len(), 1);
        assert_eq!(report.outcomes[0].error, None, "{:?}", report.outcomes[0]);
        let tests = &report.outcomes[0].tests;
        assert_eq!(tests.len(), 3, "{tests:?}");
        assert!(tests[0].passed, "{:?}", tests[0]);
        assert!(tests[1].passed, "{:?}", tests[1]);
        assert!(!tests[2].passed, "{:?}", tests[2]);
        assert!(tests[2].error.as_deref().unwrap().contains("201"));
        assert_eq!(
            report.mutations,
            vec![
                ScriptVarMutation {
                    scope: VarScope::Folder,
                    key: "userId".into(),
                    value: Some("42".into()),
                },
                ScriptVarMutation {
                    scope: VarScope::Environment,
                    key: "oldKey".into(),
                    value: None,
                },
            ]
        );
    }

    #[test]
    fn post_script_runner_set_next_request_directives() {
        let sets = VariableSets::default();
        let m = meta(200, &[]);

        let target_report = run_post_scripts(
            &[unit("runner.setNextRequest('  Step B  ');")],
            &m,
            Some(b"{}"),
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert_eq!(target_report.outcomes[0].error, None);
        assert_eq!(
            target_report.next_request,
            Some(NextRequestDirective::Target("Step B".into()))
        );

        let null_report = run_post_scripts(
            &[unit("runner.setNextRequest(null);")],
            &m,
            Some(b"{}"),
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert_eq!(null_report.outcomes[0].error, None);
        assert_eq!(null_report.next_request, Some(NextRequestDirective::Stop));

        let empty_report = run_post_scripts(
            &[unit("runner.setNextRequest('   ');")],
            &m,
            Some(b"{}"),
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert_eq!(empty_report.outcomes[0].error, None);
        assert_eq!(empty_report.next_request, Some(NextRequestDirective::Stop));

        let override_report = run_post_scripts(
            &[unit(
                "runner.setNextRequest('First'); runner.setNextRequest('Second');",
            )],
            &m,
            Some(b"{}"),
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert_eq!(
            override_report.next_request,
            Some(NextRequestDirective::Target("Second".into()))
        );

        let bad_type = run_post_scripts(
            &[unit("runner.setNextRequest(123);")],
            &m,
            Some(b"{}"),
            &sets,
            &[],
            None,
            &[],
            None,
        );
        assert!(bad_type.outcomes[0].error.is_some());
        assert_eq!(bad_type.next_request, None);
    }
}
