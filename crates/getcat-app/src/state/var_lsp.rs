//! Variable autocomplete (`CompletionProvider`) and live hover value preview (`HoverProvider`)
//! for request editors (`{{variable}}`, dynamic Faker `{{$...}}`, inline `| pipes`, and
//! `$response.<request>.body.$.` chaining).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use getcat_core::model::{RequestKind, SavedRequest, Ulid, Variable, VariableSets};
use getcat_core::store::codec;
use getcat_core::vars::{
    self, MAX_DEPTH, Resolver, ResponseSelector, VarContext, apply_pipe, builtin_dynamic_vars,
    builtin_pipes, parse_response_ref,
};
use getcat_core::workspace::LocalVariableOverrides;
use gpui_kit::component::input::{CompletionProvider, HoverProvider, Rope, RopeExt};
use gpui_kit::{App, AppContext as _, Global, Task, WeakEntity, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Documentation, Hover, HoverContents, MarkupContent, MarkupKind, TextEdit,
};

use crate::i18n::tr;
use crate::state::collections;
use crate::state::graphql::GraphQlCompletions;
use crate::state::request_tab::RequestTab;
use crate::state::store;
use crate::state::workspaces::{self, WorkspacesHandle};

/// Lightweight index entry for a saved HTTP request eligible as a `$response.<target>.*`
/// chaining target. Stores only `(id, name)` so variable completion and hover never clone
/// full `RequestDraft` payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedHttpRequestRef {
    pub id: Ulid,
    pub name: String,
}

/// Shared global index of saved HTTP requests kept in sync by `Workspace` on load, save,
/// rename, delete, import, external reload, and workspace switch.
#[derive(Clone, Default)]
pub struct SavedHttpRequestIndex {
    pub requests: Arc<[SavedHttpRequestRef]>,
}

impl Global for SavedHttpRequestIndex {}

/// Updates the shared `$response.*` saved HTTP request index from `Workspace::saved`.
pub fn sync_saved_requests(cx: &mut App, saved: &[SavedRequest]) {
    let mut refs: Vec<SavedHttpRequestRef> = saved
        .iter()
        .filter(|r| r.draft.kind == RequestKind::Http)
        .map(|r| SavedHttpRequestRef {
            id: r.id,
            name: r.name.clone(),
        })
        .collect();
    refs.sort_by(|a, b| a.name.cmp(&b.name));
    cx.set_global(SavedHttpRequestIndex {
        requests: Arc::from(refs),
    });
}

#[cfg(test)]
pub fn install_saved_requests_for_test(cx: &mut App, requests: Vec<SavedRequest>) {
    sync_saved_requests(cx, &requests);
}

/// Finds a saved HTTP request reference matching `target` using the exact precedence of
/// `getcat_core::vars::find_saved_request`: ULID -> exact name -> ASCII case-insensitive name.
pub fn find_saved_http_ref<'a>(
    requests: &'a [SavedHttpRequestRef],
    target: &str,
) -> Option<&'a SavedHttpRequestRef> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if let Ok(id) = target.parse::<Ulid>()
        && let Some(req) = requests.iter().find(|r| r.id == id)
    {
        return Some(req);
    }
    if let Some(req) = requests.iter().find(|r| r.name == target) {
        return Some(req);
    }
    requests
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(target))
}

struct DiskRequestCache {
    dir: PathBuf,
    dir_mtime: Option<SystemTime>,
    checked_at: Instant,
    requests: Arc<[SavedHttpRequestRef]>,
}

fn disk_request_cache() -> &'static Mutex<Option<DiskRequestCache>> {
    static CACHE: OnceLock<Mutex<Option<DiskRequestCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

const DISK_CACHE_TTL: Duration = Duration::from_secs(2);

fn cached_disk_requests(dir: &Path) -> Option<Arc<[SavedHttpRequestRef]>> {
    let mut guard = disk_request_cache().lock().ok()?;
    let entry = guard.as_mut()?;
    if entry.dir != dir {
        return None;
    }
    if entry.checked_at.elapsed() < DISK_CACHE_TTL {
        return Some(Arc::clone(&entry.requests));
    }
    let mtime = std::fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    if mtime.is_some() && mtime == entry.dir_mtime {
        // Advance checked_at on mtime hit so subsequent keystrokes stay within TTL without
        // repeating `stat` syscalls on every keystroke.
        entry.checked_at = Instant::now();
        return Some(Arc::clone(&entry.requests));
    }
    None
}

fn load_saved_http_requests_from_dir(dir: &Path) -> Arc<[SavedHttpRequestRef]> {
    let dir_mtime = std::fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    let mut requests = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path)
                && let Ok(req) = codec::decode::<SavedRequest>(&bytes)
                && req.draft.kind == RequestKind::Http
            {
                requests.push(SavedHttpRequestRef {
                    id: req.id,
                    name: req.name,
                });
            }
        }
    }
    requests.sort_by(|a, b| a.name.cmp(&b.name));
    let shared: Arc<[SavedHttpRequestRef]> = Arc::from(requests);
    if let Ok(mut guard) = disk_request_cache().lock() {
        *guard = Some(DiskRequestCache {
            dir: dir.to_path_buf(),
            dir_mtime,
            checked_at: Instant::now(),
            requests: Arc::clone(&shared),
        });
    }
    shared
}

/// Mask rendered in place of secret variable values in autocomplete details and hover previews.
pub const MASKED_SECRET: &str = "••••••";

/// Maximum characters shown in a compact completion detail preview before truncating.
const DETAIL_VALUE_MAX_CHARS: usize = 36;
/// Maximum characters shown in a hover value preview before truncating.
const HOVER_VALUE_MAX_CHARS: usize = 480;

/// Winning scope category for an effective variable or expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarScopeKind {
    LocalOverride,
    Environment,
    ParentEnvironment,
    Folder,
    Global,
    Dynamic,
    ResponseChain,
}

impl VarScopeKind {
    /// Localized display label for this scope.
    pub fn label(self) -> String {
        match self {
            VarScopeKind::LocalOverride => tr!("var_lsp.scope_local_override").to_string(),
            VarScopeKind::Environment => tr!("var_lsp.scope_environment").to_string(),
            VarScopeKind::ParentEnvironment => tr!("var_lsp.scope_parent_environment").to_string(),
            VarScopeKind::Folder => tr!("var_lsp.scope_folder").to_string(),
            VarScopeKind::Global => tr!("var_lsp.scope_global").to_string(),
            VarScopeKind::Dynamic => tr!("var_lsp.scope_dynamic").to_string(),
            VarScopeKind::ResponseChain => tr!("var_lsp.scope_response_chain").to_string(),
        }
    }
}

/// Resolved metadata for a single effective variable key in the active tab's context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveVarEntry {
    pub key: String,
    pub value: String,
    pub secret: bool,
    pub scope: VarScopeKind,
    /// Optional human-readable owner name (environment name or folder name).
    pub source_name: Option<String>,
}

impl EffectiveVarEntry {
    /// Human-readable scope badge (e.g. `Environment (Staging)` or `Global`).
    pub fn scope_badge(&self) -> String {
        let base = self.scope.label();
        match self.source_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => format!("{base} ({name})"),
            _ => base,
        }
    }
}

/// Pure, self-contained snapshot of everything needed to compute `{{...}}` completions and hovers.
#[derive(Debug, Clone)]
pub struct VarInspectionSnapshot {
    pub sets: VariableSets,
    pub folder_chain: Vec<Ulid>,
    pub env_id: Option<Ulid>,
    /// Winning entry per variable key, computed using the exact same layer precedence as
    /// [`VariableSets::context_for_env`].
    pub effective_vars: BTreeMap<String, EffectiveVarEntry>,
    /// Lightweight index of saved HTTP requests eligible as `$response.<name>.*` chaining targets.
    pub saved_http_requests: Arc<[SavedHttpRequestRef]>,
}

impl Default for VarInspectionSnapshot {
    fn default() -> Self {
        Self {
            sets: VariableSets::default(),
            folder_chain: Vec::new(),
            env_id: None,
            effective_vars: BTreeMap::new(),
            saved_http_requests: Arc::from([]),
        }
    }
}

impl VarInspectionSnapshot {
    /// Builds a snapshot from effective variable sets, optional local overrides, folder chain,
    /// folder display names, active/pinned environment id, and saved requests.
    #[cfg(test)]
    pub fn from_parts(
        sets: VariableSets,
        local_overrides: Option<&LocalVariableOverrides>,
        folder_chain: Vec<Ulid>,
        folder_names: &BTreeMap<Ulid, String>,
        env_id: Option<Ulid>,
        saved_requests: &[SavedRequest],
    ) -> Self {
        let saved_http_requests: Arc<[SavedHttpRequestRef]> = saved_requests
            .iter()
            .filter(|r| r.draft.kind == RequestKind::Http)
            .map(|r| SavedHttpRequestRef {
                id: r.id,
                name: r.name.clone(),
            })
            .collect();
        Self::from_parts_indexed(
            sets,
            local_overrides,
            folder_chain,
            folder_names,
            env_id,
            saved_http_requests,
        )
    }

    /// Builds a snapshot from a pre-built shared HTTP request index without copying `RequestDraft`s.
    pub fn from_parts_indexed(
        sets: VariableSets,
        local_overrides: Option<&LocalVariableOverrides>,
        folder_chain: Vec<Ulid>,
        folder_names: &BTreeMap<Ulid, String>,
        env_id: Option<Ulid>,
        saved_http_requests: Arc<[SavedHttpRequestRef]>,
    ) -> Self {
        let effective_vars =
            collect_effective_vars(&sets, local_overrides, &folder_chain, folder_names, env_id);
        Self {
            sets,
            folder_chain,
            env_id,
            effective_vars,
            saved_http_requests,
        }
    }

    /// Captures a live snapshot for `tab` from GPUI application globals.
    /// Returns `(snapshot, optional_requests_dir_to_refresh_in_background)`.
    pub fn from_app(tab: Option<&RequestTab>, cx: &App) -> (Self, Option<PathBuf>) {
        let (folder_chain, env_id, target_url) = match tab {
            Some(t) => {
                let chain = collections::chain(cx, t.saved_folder);
                let env_id = t.effective_environment(cx);
                let raw_url = t.url.read(cx).value();
                let url = (!raw_url.is_empty()).then(|| raw_url.to_string());
                (chain, env_id, url)
            }
            None => (
                Vec::new(),
                crate::state::variables::variables(cx).active_environment,
                None,
            ),
        };
        let eff = workspaces::effective_variables(cx, target_url.as_deref());
        let local_overrides = cx
            .try_global::<WorkspacesHandle>()
            .map(|h| h.local_overrides.clone());
        let cols = collections::collections(cx);
        let folder_names: BTreeMap<Ulid, String> = cols
            .folders
            .iter()
            .map(|f| (f.id, f.name.clone()))
            .collect();
        let (saved_http_requests, refresh_dir) =
            if let Some(index) = cx.try_global::<SavedHttpRequestIndex>() {
                (Arc::clone(&index.requests), None)
            } else if let Some(st) = store::store(cx) {
                let dir = st.layout().requests_dir();
                match cached_disk_requests(&dir) {
                    Some(cached) => (cached, None),
                    None => (Arc::from([]), Some(dir)),
                }
            } else {
                (Arc::from([]), None)
            };
        let snap = Self::from_parts_indexed(
            eff.sets,
            local_overrides.as_ref(),
            folder_chain,
            &folder_names,
            env_id,
            saved_http_requests,
        );
        (snap, refresh_dir)
    }

    fn var_context(&self) -> VarContext<'_> {
        self.sets.context_for_env(&self.folder_chain, self.env_id)
    }
}

/// Active completion cursor position inside an open `{{...` template token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionMode<'a> {
    /// Inside `{{<prefix>` — suggest effective variables, built-in dynamic vars, and `$response.*`.
    Variable {
        prefix_start: usize,
        prefix: &'a str,
        has_closing_braces: bool,
    },
    /// Inside `{{expr | <prefix>` — suggest built-in pipe transforms.
    Pipe {
        prefix_start: usize,
        prefix: &'a str,
    },
}

/// Detects whether `offset` sits inside an unclosed `{{...` token on the current line.
pub fn detect_completion_mode(text: &str, offset: usize) -> Option<CompletionMode<'_>> {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let line_start = text[..offset]
        .rfind(['\n', '\r'])
        .map(|ix| ix + 1)
        .unwrap_or(0);
    let before = &text[line_start..offset];
    let open_rel = before.rfind("{{")?;
    let after_open = &before[open_rel + 2..];
    if after_open.contains("}}") || after_open.contains('{') || after_open.contains('}') {
        return None;
    }

    if let Some(pipe_rel) = after_open.rfind('|') {
        let raw_pipe = &after_open[pipe_rel + 1..];
        let trimmed = raw_pipe.trim_start_matches([' ', '\t']);
        let ws_len = raw_pipe.len() - trimmed.len();
        let prefix_start = line_start + open_rel + 2 + pipe_rel + 1 + ws_len;
        return Some(CompletionMode::Pipe {
            prefix_start,
            prefix: trimmed,
        });
    }

    let trimmed = after_open.trim_start_matches([' ', '\t']);
    let ws_len = after_open.len() - trimmed.len();
    let prefix_start = line_start + open_rel + 2 + ws_len;
    let has_closing_braces = text[offset..].starts_with("}}");
    Some(CompletionMode::Variable {
        prefix_start,
        prefix: trimmed,
        has_closing_braces,
    })
}

/// Finds the byte range of the complete `{{...}}` token covering `offset` on the current line.
pub fn find_token_span(text: &str, offset: usize) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let line_start = text[..offset]
        .rfind(['\n', '\r'])
        .map(|ix| ix + 1)
        .unwrap_or(0);
    let line_end = text[offset..]
        .find(['\n', '\r'])
        .map(|rel| offset + rel)
        .unwrap_or(text.len());
    let line = &text[line_start..line_end];
    let rel_offset = offset - line_start;

    let mut search = 0;
    while let Some(open_rel) = line[search..].find("{{") {
        let start = search + open_rel;
        let inner_start = start + 2;
        let Some(close_rel) = line[inner_start..].find("}}") else {
            break;
        };
        let inner = &line[inner_start..inner_start + close_rel];
        // Skip nested or malformed tokens containing extra braces (e.g. `{{{foo}}` -> step past first `{`).
        if let Some(nested_open) = inner.find("{{") {
            search = inner_start + nested_open;
            continue;
        }
        let end = inner_start + close_rel + 2;
        if !inner.contains(['{', '}']) && rel_offset >= start && rel_offset < end {
            return Some((line_start + start)..(line_start + end));
        }
        search = end;
    }
    None
}

/// Extracts only the single line containing `offset` from `rope`, avoiding whole-document
/// `rope.to_string()` copies on every completion or hover event.
///
/// Returns `(line_start_byte_offset, line_text, cursor_byte_offset_within_line)`.
fn current_line_slice(rope: &Rope, offset: usize) -> (usize, String, usize) {
    let clamped = offset.min(rope.len());
    let point = rope.offset_to_point(clamped);
    let line_start = rope.line_start_offset(point.row);
    let line = rope.slice_line(point.row).to_string();
    let rel = line.floor_char_boundary(point.column.min(line.len()));
    (line_start, line, rel)
}

/// Computes LSP completion items for `rope` at byte `offset` against `snapshot`.
pub fn completion_items_for_snapshot(
    snapshot: &VarInspectionSnapshot,
    rope: &Rope,
    offset: usize,
) -> Vec<CompletionItem> {
    let (line_start, line, rel_offset) = current_line_slice(rope, offset);
    let clamped_offset = line_start + rel_offset;
    let Some(mode) = detect_completion_mode(&line, rel_offset) else {
        return Vec::new();
    };

    match mode {
        CompletionMode::Pipe {
            prefix_start,
            prefix,
        } => {
            let range = lsp_types::Range {
                start: rope.offset_to_position(line_start + prefix_start),
                end: rope.offset_to_position(clamped_offset),
            };
            let prefix_lower = prefix.to_ascii_lowercase();
            let pipe_badge = tr!("var_lsp.pipe_badge");
            let mut matched: Vec<(u8, CompletionItem)> = Vec::new();
            for (name, summary) in builtin_pipes() {
                let Some(rank) = match_rank(name, &prefix_lower) else {
                    continue;
                };
                matched.push((
                    rank,
                    CompletionItem {
                        label: (*name).to_string(),
                        kind: Some(CompletionItemKind::FUNCTION),
                        detail: Some(format!("{pipe_badge} · {summary}")),
                        documentation: Some(Documentation::String((*summary).to_string())),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: (*name).to_string(),
                        })),
                        ..Default::default()
                    },
                ));
            }
            matched.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
            matched.into_iter().map(|(_, item)| item).collect()
        }
        CompletionMode::Variable {
            prefix_start,
            prefix,
            has_closing_braces,
        } => {
            let range = lsp_types::Range {
                start: rope.offset_to_position(line_start + prefix_start),
                end: rope.offset_to_position(clamped_offset),
            };
            let prefix_lower = prefix.to_ascii_lowercase();
            let mut var_items: Vec<(u8, CompletionItem)> = Vec::new();
            let mut dyn_items: Vec<(u8, CompletionItem)> = Vec::new();
            let mut resp_items: Vec<(u8, CompletionItem)> = Vec::new();

            // 1. Effective user variables (Global -> Folder -> Parent Env -> Active Env / Local Override).
            for entry in snapshot.effective_vars.values() {
                let Some(rank) = match_rank(&entry.key, &prefix_lower) else {
                    continue;
                };
                let preview = if entry.secret {
                    MASKED_SECRET.to_string()
                } else {
                    truncate_single_line(&entry.value, DETAIL_VALUE_MAX_CHARS)
                };
                let badge = entry.scope_badge();
                let detail = if preview.is_empty() {
                    badge.clone()
                } else {
                    format!("{badge} · {preview}")
                };
                let doc = format!(
                    "**{}:** {}\n\n**{}:** {}",
                    tr!("var_lsp.hover_scope_label"),
                    badge,
                    tr!("var_lsp.hover_value_label"),
                    format_inline_code(&preview)
                );
                let new_text = if has_closing_braces {
                    entry.key.clone()
                } else {
                    format!("{}}}}}", entry.key)
                };
                var_items.push((
                    rank,
                    CompletionItem {
                        label: entry.key.clone(),
                        kind: Some(CompletionItemKind::VARIABLE),
                        detail: Some(detail),
                        documentation: Some(Documentation::MarkupContent(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: doc,
                        })),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
                        ..Default::default()
                    },
                ));
            }

            // 2. Built-in dynamic Faker variables (`$timestamp`, `$randomUUID`, ...).
            let dynamic_label = VarScopeKind::Dynamic.label();
            for doc in builtin_dynamic_vars() {
                let Some(rank) = match_rank(doc.name, &prefix_lower) else {
                    continue;
                };
                let new_text = if has_closing_braces {
                    doc.name.to_string()
                } else {
                    format!("{}}}}}", doc.name)
                };
                dyn_items.push((
                    rank,
                    CompletionItem {
                        label: doc.name.to_string(),
                        kind: Some(CompletionItemKind::CONSTANT),
                        detail: Some(format!("{dynamic_label} · {}", doc.summary)),
                        documentation: Some(Documentation::String(doc.summary.to_string())),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
                        ..Default::default()
                    },
                ));
            }

            // 3. Saved HTTP request response chaining targets (`$response.<name>.body.$.`).
            let resp_label = VarScopeKind::ResponseChain.label();
            let mut seen_names: HashSet<String> = HashSet::new();
            for req in snapshot.saved_http_requests.iter() {
                let name = req.name.trim();
                if name.is_empty()
                    || name.contains(['{', '}', '|', '\n', '\r'])
                    || !seen_names.insert(name.to_string())
                {
                    continue;
                }
                let token = format!("$response.{name}.body.$.");
                let Some(rank) = match_rank(&token, &prefix_lower)
                    .or_else(|| match_rank(name, &prefix_lower).map(|r| r + 1))
                else {
                    continue;
                };
                resp_items.push((
                    rank,
                    CompletionItem {
                        label: token.clone(),
                        kind: Some(CompletionItemKind::REFERENCE),
                        detail: Some(resp_label.clone()),
                        documentation: Some(Documentation::String(
                            tr!("var_lsp.response_chain_doc", name = name).to_string(),
                        )),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: token,
                        })),
                        ..Default::default()
                    },
                ));
            }

            var_items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
            dyn_items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
            resp_items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));

            let mut out = Vec::with_capacity(var_items.len() + dyn_items.len() + resp_items.len());
            if prefix_lower.starts_with("$response") {
                out.extend(resp_items.into_iter().map(|(_, i)| i));
                out.extend(dyn_items.into_iter().map(|(_, i)| i));
                out.extend(var_items.into_iter().map(|(_, i)| i));
            } else if prefix_lower.starts_with('$') {
                out.extend(dyn_items.into_iter().map(|(_, i)| i));
                out.extend(resp_items.into_iter().map(|(_, i)| i));
                out.extend(var_items.into_iter().map(|(_, i)| i));
            } else {
                out.extend(var_items.into_iter().map(|(_, i)| i));
                out.extend(dyn_items.into_iter().map(|(_, i)| i));
                out.extend(resp_items.into_iter().map(|(_, i)| i));
            }
            out
        }
    }
}

/// Computes an LSP Markdown hover card for any `{{...}}` token covering `offset`.
pub fn hover_for_snapshot(
    snapshot: &VarInspectionSnapshot,
    rope: &Rope,
    offset: usize,
) -> Option<Hover> {
    let (line_start, line, rel_offset) = current_line_slice(rope, offset);
    let span = find_token_span(&line, rel_offset)?;
    let raw = line[span.start + 2..span.end - 2].trim();
    if raw.is_empty() {
        return None;
    }

    let markdown = render_hover_markdown(snapshot, raw);
    let range = lsp_types::Range {
        start: rope.offset_to_position(line_start + span.start),
        end: rope.offset_to_position(line_start + span.end),
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: markdown,
        }),
        range: Some(range),
    })
}

/// Builds the Markdown body for hovering over a trimmed `raw` expression inside `{{...}}`.
pub fn render_hover_markdown(snapshot: &VarInspectionSnapshot, raw: &str) -> String {
    let (head, pipes) = split_expr_and_pipes(raw);
    let unknown_pipe = pipes
        .iter()
        .copied()
        .find(|p| p.is_empty() || apply_pipe("", p).is_none());

    let title = format!("**{}**", format_inline_code(&format!("{{{{{raw}}}}}")));
    let scope_lbl = tr!("var_lsp.hover_scope_label");
    let value_lbl = tr!("var_lsp.hover_value_label");

    // 1. Built-in dynamic variable (`$timestamp`, `$randomUUID`, ...)
    if let Some(doc) = builtin_dynamic_vars().iter().find(|d| d.name == head) {
        let scope = VarScopeKind::Dynamic.label();
        let mut lines = vec![title, format!("**{scope_lbl}:** {scope}")];
        if let Some(bad_pipe) = unknown_pipe {
            lines.push(format!(
                "⚠️ {}",
                tr!("var_lsp.hover_unknown_pipe", pipe = bad_pipe)
            ));
        } else {
            let empty_ctx = VarContext::EMPTY;
            let mut resolver = Resolver::new(&empty_ctx);
            let expr = format!("{{{{{raw}}}}}");
            let sample = resolver.resolve(&expr).into_owned();
            lines.push(format!("**{value_lbl}:** {}", format_hover_value(&sample)));
        }
        lines.push(doc.summary.to_string());
        return lines.join("\n\n");
    }

    // 2. Response chaining (`$response.<request>.(body.<path>|header.<name>|status)`)
    if head.starts_with("$response.") {
        let scope = VarScopeKind::ResponseChain.label();
        let mut lines = vec![title, format!("**{scope_lbl}:** {scope}")];
        if let Some(parsed) = parse_response_ref(head) {
            if let Some(req) = find_saved_http_ref(&snapshot.saved_http_requests, parsed.target) {
                let selector = match parsed.selector {
                    ResponseSelector::Body(path) => format!("body.{path}"),
                    ResponseSelector::Header(name) => format!("header.{name}"),
                    ResponseSelector::Status => "status".to_string(),
                };
                lines.push(
                    tr!(
                        "var_lsp.hover_response_target_found",
                        name = req.name,
                        selector = selector
                    )
                    .to_string(),
                );
            } else {
                lines.push(format!(
                    "⚠️ {}",
                    tr!(
                        "var_lsp.hover_response_target_missing",
                        name = parsed.target
                    )
                ));
            }
        } else {
            lines.push(format!("⚠️ {}", tr!("var_lsp.hover_response_invalid")));
        }
        if let Some(bad_pipe) = unknown_pipe {
            lines.push(format!(
                "⚠️ {}",
                tr!("var_lsp.hover_unknown_pipe", pipe = bad_pipe)
            ));
        }
        return lines.join("\n\n");
    }

    // 3. 1Password external secret reference (`$op.<vault/item/field>`)
    // Never spawn external CLI processes during hover.
    if let Some(secret_ref) = head.strip_prefix("$op.") {
        let scope = VarScopeKind::Dynamic.label();
        let mut lines = vec![title, format!("**{scope_lbl}:** {scope}")];
        if secret_ref.trim().is_empty() {
            lines.push(format!("⚠️ {}", tr!("var_lsp.hover_op_invalid")));
        } else {
            lines.push(format!(
                "**{value_lbl}:** {}",
                format_inline_code(MASKED_SECRET)
            ));
            lines.push(tr!("var_lsp.hover_op_note").to_string());
        }
        if let Some(bad_pipe) = unknown_pipe {
            lines.push(format!(
                "⚠️ {}",
                tr!("var_lsp.hover_unknown_pipe", pipe = bad_pipe)
            ));
        }
        return lines.join("\n\n");
    }

    // 4. Effective user variable (Global / Folder / Parent Env / Active Env / Local Override)
    if let Some(entry) = snapshot.effective_vars.get(head) {
        let mut lines = vec![title, format!("**{scope_lbl}:** {}", entry.scope_badge())];
        if let Some(bad_pipe) = unknown_pipe {
            lines.push(format!(
                "⚠️ {}",
                tr!("var_lsp.hover_unknown_pipe", pipe = bad_pipe)
            ));
        }
        let mut visited = HashSet::new();
        if touches_secret(head, snapshot, 0, &mut visited) {
            lines.push(format!(
                "**{value_lbl}:** {}",
                format_inline_code(MASKED_SECRET)
            ));
            lines.push(tr!("var_lsp.hover_secret_note").to_string());
        } else if unknown_pipe.is_none() {
            let ctx = snapshot.var_context();
            let mut resolver = Resolver::new(&ctx);
            let expr = format!("{{{{{raw}}}}}");
            let resolved = resolver.resolve(&expr).into_owned();
            let unresolved = resolver.finish();
            lines.push(format!(
                "**{value_lbl}:** {}",
                format_hover_value(&resolved)
            ));
            if !unresolved.is_empty() {
                let names = unresolved.into_iter().collect::<Vec<_>>().join(", ");
                lines.push(format!(
                    "⚠️ {}",
                    tr!("var_lsp.hover_unresolved_nested", names = names)
                ));
            }
        }
        return lines.join("\n\n");
    }

    // 5. Undefined variable warning
    format!(
        "{title}\n\n⚠️ **{}**\n\n{}",
        tr!("var_lsp.hover_undefined_title"),
        tr!("var_lsp.hover_undefined_body")
    )
}

/// GPUI editor LSP provider for `{{variable}}` autocomplete and hover value preview.
pub struct VariableLspProvider {
    tab: WeakEntity<RequestTab>,
}

impl VariableLspProvider {
    pub fn new(tab: WeakEntity<RequestTab>) -> Self {
        Self { tab }
    }

    fn snapshot(&self, cx: &App) -> (VarInspectionSnapshot, Option<PathBuf>) {
        match self.tab.upgrade() {
            Some(entity) => VarInspectionSnapshot::from_app(Some(entity.read(cx)), cx),
            None => VarInspectionSnapshot::from_app(None, cx),
        }
    }
}

impl CompletionProvider for VariableLspProvider {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let (_, line, rel_offset) = current_line_slice(rope, offset);
        if detect_completion_mode(&line, rel_offset).is_none() {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        }
        let (mut snapshot, refresh_dir) = self.snapshot(cx);
        if let Some(dir) = refresh_dir {
            let rope = rope.clone();
            return cx.background_spawn(async move {
                snapshot.saved_http_requests = load_saved_http_requests_from_dir(&dir);
                let items = completion_items_for_snapshot(&snapshot, &rope, offset);
                Ok(CompletionResponse::Array(items))
            });
        }
        let items = completion_items_for_snapshot(&snapshot, rope, offset);
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    /// Triggers on `{`, `$`, `.`, `|` and identifier characters so typing inside `{{...}}`
    /// opens and refines completions immediately (returning empty outside `{{...}}`).
    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().last().is_some_and(|c| {
            matches!(c, '{' | '$' | '.' | '|' | '_' | '-') || c.is_ascii_alphanumeric()
        })
    }
}

impl HoverProvider for VariableLspProvider {
    fn hover(
        &self,
        rope: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let (_, line, rel_offset) = current_line_slice(rope, offset);
        let Some(span) = find_token_span(&line, rel_offset) else {
            return Task::ready(Ok(None));
        };
        let raw = line[span.start + 2..span.end - 2].trim();
        let (mut snapshot, refresh_dir) = self.snapshot(cx);
        if raw.starts_with("$response.")
            && let Some(dir) = refresh_dir
        {
            let rope = rope.clone();
            return cx.background_spawn(async move {
                snapshot.saved_http_requests = load_saved_http_requests_from_dir(&dir);
                Ok(hover_for_snapshot(&snapshot, &rope, offset))
            });
        }
        let hover = hover_for_snapshot(&snapshot, rope, offset);
        Task::ready(Ok(hover))
    }
}

/// Composite completion provider for GraphQL query editors: delegates to [`VariableLspProvider`]
/// inside `{{...}}` tokens and to [`GraphQlCompletions`] everywhere else.
pub struct GraphQlWithVarsCompletions {
    pub graphql: GraphQlCompletions,
    pub vars: VariableLspProvider,
}

impl CompletionProvider for GraphQlWithVarsCompletions {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let (_, line, rel_offset) = current_line_slice(rope, offset);
        if detect_completion_mode(&line, rel_offset).is_some() {
            self.vars.completions(rope, offset, trigger, window, cx)
        } else {
            self.graphql.completions(rope, offset, trigger, window, cx)
        }
    }

    fn is_completion_trigger(&self, offset: usize, new_text: &str, cx: &mut App) -> bool {
        self.vars.is_completion_trigger(offset, new_text, cx)
            || self.graphql.is_completion_trigger(offset, new_text, cx)
    }
}

fn collect_effective_vars(
    sets: &VariableSets,
    local_overrides: Option<&LocalVariableOverrides>,
    folder_chain: &[Ulid],
    folder_names: &BTreeMap<Ulid, String>,
    env_id: Option<Ulid>,
) -> BTreeMap<String, EffectiveVarEntry> {
    let mut out = BTreeMap::new();

    // 1. Globals (lowest precedence)
    let global_overrides = local_overrides.map(|lo| &lo.globals);
    apply_layer(
        &mut out,
        &sets.globals,
        VarScopeKind::Global,
        None,
        global_overrides,
    );

    // 2. Folder chain (root -> leaf)
    for fid in folder_chain {
        let folder_overrides = local_overrides.and_then(|lo| lo.folders.get(fid));
        let source_name = folder_names.get(fid).cloned();
        apply_layer(
            &mut out,
            sets.folder_vars(*fid),
            VarScopeKind::Folder,
            source_name,
            folder_overrides,
        );
    }

    // 3. Environment inheritance chain (root parent -> ... -> active/pinned child env)
    let env_chain = sets.env_chain(env_id);
    for env in env_chain {
        let is_direct = Some(env.id) == env_id;
        let base_scope = if is_direct {
            VarScopeKind::Environment
        } else {
            VarScopeKind::ParentEnvironment
        };
        let env_overrides = local_overrides.and_then(|lo| lo.environments.get(&env.id));
        apply_layer(
            &mut out,
            &env.variables,
            base_scope,
            Some(env.name.clone()),
            env_overrides,
        );
    }

    out
}

/// Inserts enabled variables from a single layer, preserving intra-layer "first enabled wins"
/// semantics to match [`VarContext::lookup`].
fn apply_layer(
    out: &mut BTreeMap<String, EffectiveVarEntry>,
    vars: &[Variable],
    base_scope: VarScopeKind,
    source_name: Option<String>,
    overrides: Option<&BTreeMap<String, String>>,
) {
    let mut seen_in_layer: HashSet<&str> = HashSet::new();
    for var in vars
        .iter()
        .filter(|v| v.enabled && vars::valid_name(&v.key))
    {
        if !seen_in_layer.insert(var.key.as_str()) {
            continue;
        }
        let is_local_override = overrides.is_some_and(|m| m.contains_key(&var.key));
        let scope = if is_local_override {
            VarScopeKind::LocalOverride
        } else {
            base_scope
        };
        out.insert(
            var.key.clone(),
            EffectiveVarEntry {
                key: var.key.clone(),
                value: var.value.clone(),
                secret: var.secret,
                scope,
                source_name: source_name.clone(),
            },
        );
    }
}

fn split_expr_and_pipes(raw: &str) -> (&str, Vec<&str>) {
    if let Some((head, rest)) = raw.split_once('|') {
        let pipes = rest.split('|').map(str::trim).collect();
        (head.trim(), pipes)
    } else {
        (raw.trim(), Vec::new())
    }
}

/// Returns `true` if `name` is secret or expands to any nested `{{...}}` variable marked secret,
/// ensuring hover cards never leak secret values even via indirection or inline pipes.
fn touches_secret(
    name: &str,
    snapshot: &VarInspectionSnapshot,
    depth: usize,
    visited: &mut HashSet<String>,
) -> bool {
    if depth > MAX_DEPTH || !visited.insert(name.to_string()) {
        return false;
    }
    let Some(entry) = snapshot.effective_vars.get(name) else {
        return false;
    };
    if entry.secret {
        return true;
    }
    for nested in extract_nested_heads(&entry.value) {
        if nested.starts_with("$op.") {
            return true;
        }
        if touches_secret(&nested, snapshot, depth + 1, visited) {
            return true;
        }
    }
    false
}

fn extract_nested_heads(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut cursor = 0;
    while let Some(open_rel) = text[cursor..].find("{{") {
        let inner_start = cursor + open_rel + 2;
        let Some(close_rel) = text[inner_start..].find("}}") else {
            break;
        };
        let inner = text[inner_start..inner_start + close_rel].trim();
        let (head, _) = split_expr_and_pipes(inner);
        if !head.is_empty() && !head.contains(['{', '}', '\n', '\r']) {
            out.insert(head.to_string());
        }
        cursor = inner_start + close_rel + 2;
    }
    out
}

fn match_rank(candidate: &str, prefix_lower: &str) -> Option<u8> {
    if prefix_lower.is_empty() {
        return Some(0);
    }
    let lower = candidate.to_ascii_lowercase();
    if lower.starts_with(prefix_lower) {
        Some(0)
    } else if lower.contains(prefix_lower) {
        Some(1)
    } else {
        None
    }
}

fn truncate_single_line(value: &str, max_chars: usize) -> String {
    let first_line = value.lines().next().unwrap_or("");
    let multiline = value.contains('\n');
    let mut chars = first_line.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() || multiline {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn format_inline_code(text: &str) -> String {
    let max_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(max_run + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn format_hover_value(value: &str) -> String {
    let mut chars = value.chars();
    let preview: String = chars.by_ref().take(HOVER_VALUE_MAX_CHARS).collect();
    let clipped = if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    };
    if clipped.contains('\n') {
        format!("\n```text\n{clipped}\n```")
    } else {
        format_inline_code(&clipped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::model::{Environment, RequestDraft};

    fn make_secret(key: &str, value: &str) -> Variable {
        let mut v = Variable::new(key, value);
        v.secret = true;
        v
    }

    fn sample_snapshot() -> (VarInspectionSnapshot, Ulid, Ulid, Ulid) {
        let mut base_env = Environment::new("Base");
        base_env.variables = vec![
            Variable::new("base_url", "https://base.example.com"),
            Variable::new("shared_only", "from-base"),
            make_secret("api_key", "super-secret-token"),
        ];
        let mut prod_env = Environment::new("Production");
        prod_env.parent_id = Some(base_env.id);
        prod_env.variables = vec![
            Variable::new("base_url", "https://prod.example.com"),
            Variable::new("endpoint", "{{base_url}}/v1"),
            Variable::new("auth_header", "Bearer {{api_key}}"),
        ];
        let folder_id = Ulid::generate();
        let mut sets = VariableSets {
            globals: vec![
                Variable::new("global_var", "hello"),
                Variable::new("overridden_var", "from-global"),
            ],
            environments: vec![base_env.clone(), prod_env.clone()],
            active_environment: Some(prod_env.id),
            folders: BTreeMap::from([(folder_id, vec![Variable::new("folder_var", "f-val")])]),
            groups: BTreeMap::new(),
            ..Default::default()
        };
        let mut local_overrides = LocalVariableOverrides::default();
        local_overrides
            .globals
            .insert("overridden_var".into(), "from-local-override".into());
        // Mirror compose_effective_variables applying local_overrides onto sets.
        sets.globals[1].value = "from-local-override".into();

        let folder_names = BTreeMap::from([(folder_id, "Payments".to_string())]);
        let login_req = SavedRequest::new("Login", RequestDraft::default());
        let mut ws_req = SavedRequest::new("LiveStream", RequestDraft::default());
        ws_req.draft.kind = RequestKind::WebSocket;

        let snap = VarInspectionSnapshot::from_parts(
            sets,
            Some(&local_overrides),
            vec![folder_id],
            &folder_names,
            Some(prod_env.id),
            &[login_req, ws_req],
        );
        (snap, base_env.id, prod_env.id, folder_id)
    }

    #[test]
    fn completion_suggests_effective_vars_dynamic_vars_and_response_targets() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();
        let rope = Rope::from("{\"url\": \"{{");
        let items = completion_items_for_snapshot(&snap, &rope, rope.len());

        // Effective variables carry winning scope badges and mask secrets.
        let base_url = items.iter().find(|i| i.label == "base_url").unwrap();
        assert!(
            base_url
                .detail
                .as_deref()
                .unwrap()
                .contains("Environment (Production)")
        );
        assert!(
            base_url
                .detail
                .as_deref()
                .unwrap()
                .contains("https://prod.example.com")
        );

        let shared_only = items.iter().find(|i| i.label == "shared_only").unwrap();
        assert!(
            shared_only
                .detail
                .as_deref()
                .unwrap()
                .contains("Parent Environment (Base)")
        );

        let folder_var = items.iter().find(|i| i.label == "folder_var").unwrap();
        assert!(
            folder_var
                .detail
                .as_deref()
                .unwrap()
                .contains("Folder (Payments)")
        );

        let global_var = items.iter().find(|i| i.label == "global_var").unwrap();
        assert!(global_var.detail.as_deref().unwrap().contains("Global"));

        let local_ov = items.iter().find(|i| i.label == "overridden_var").unwrap();
        assert!(
            local_ov
                .detail
                .as_deref()
                .unwrap()
                .contains("Local Override")
        );

        let secret_item = items.iter().find(|i| i.label == "api_key").unwrap();
        let secret_detail = secret_item.detail.as_deref().unwrap();
        assert!(secret_detail.contains(MASKED_SECRET));
        assert!(!secret_detail.contains("super-secret-token"));

        // Dynamic vars from core are suggested.
        assert!(items.iter().any(|i| i.label == "$randomUUID"));
        assert!(items.iter().any(|i| i.label == "$timestamp"));

        // Response chaining suggests HTTP requests only (not WebSocket requests).
        assert!(items.iter().any(|i| i.label == "$response.Login.body.$."));
        assert!(!items.iter().any(|i| i.label.contains("LiveStream")));
    }

    #[test]
    fn completion_after_pipe_suggests_builtin_pipes() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();
        let rope = Rope::from("{{global_var | ba");
        let items = completion_items_for_snapshot(&snap, &rope, rope.len());
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["base64", "base64url"]);
        let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit else {
            panic!("expected text edit");
        };
        assert_eq!(edit.new_text, "base64");
        assert_eq!(edit.range.start, lsp_types::Position::new(0, 15));
        assert_eq!(edit.range.end, lsp_types::Position::new(0, 17));
    }

    #[test]
    fn completion_ignores_cursor_outside_braces() {
        let (snap, _, _, _) = sample_snapshot();
        let rope = Rope::from("{\"url\": \"{{base_url}}/items\"}");
        assert!(completion_items_for_snapshot(&snap, &rope, rope.len() - 2).is_empty());
        let single_brace = Rope::from("{\"url\": \"{");
        assert!(completion_items_for_snapshot(&snap, &single_brace, single_brace.len()).is_empty());
    }

    #[test]
    fn hover_shows_resolved_value_scope_pipes_secret_masking_and_undefined_warning() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();

        // Nested variable resolution + Environment scope.
        let rope = Rope::from("GET {{endpoint}}");
        let hover = hover_for_snapshot(&snap, &rope, 7).expect("hover");
        let HoverContents::Markup(m) = hover.contents else {
            panic!("markup expected");
        };
        assert!(m.value.contains("Environment (Production)"));
        assert!(m.value.contains("https://prod.example.com/v1"));

        // Pipe evaluation on non-secret variable.
        let pipe_rope = Rope::from("{{global_var | upper}}");
        let HoverContents::Markup(pm) = hover_for_snapshot(&snap, &pipe_rope, 5).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(pm.value.contains("HELLO"));

        // Direct secret variable is masked (even with a pipe).
        let sec_rope = Rope::from("{{api_key | base64}}");
        let HoverContents::Markup(sm) = hover_for_snapshot(&snap, &sec_rope, 4).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(sm.value.contains(MASKED_SECRET));
        assert!(!sm.value.contains("super-secret-token"));
        assert!(!sm.value.contains("c3VwZXItc2VjcmV0"));

        // Indirectly referencing a secret variable is also masked.
        let nested_sec = Rope::from("{{auth_header}}");
        let HoverContents::Markup(nsm) =
            hover_for_snapshot(&snap, &nested_sec, 4).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(nsm.value.contains(MASKED_SECRET));
        assert!(!nsm.value.contains("super-secret-token"));

        // Undefined variable produces a clear warning.
        let undef_rope = Rope::from("{{missing_token}}");
        let HoverContents::Markup(um) = hover_for_snapshot(&snap, &undef_rope, 5).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(um.value.contains("Undefined variable"));

        // Response chain target found vs missing.
        let resp_ok = Rope::from("{{$response.Login.body.$.token}}");
        let HoverContents::Markup(rm) = hover_for_snapshot(&snap, &resp_ok, 10).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(rm.value.contains("Response Chain"));
        assert!(rm.value.contains("Login"));

        let resp_missing = Rope::from("{{$response.Ghost.body.$.token}}");
        let HoverContents::Markup(rmm) = hover_for_snapshot(&snap, &resp_missing, 10)
            .unwrap()
            .contents
        else {
            panic!("markup expected");
        };
        assert!(rmm.value.contains("Ghost"));
        assert!(rmm.value.contains("not found"));
    }

    #[test]
    fn hover_returns_none_outside_template_tokens() {
        let (snap, _, _, _) = sample_snapshot();
        let rope = Rope::from("hello {{global_var}} world");
        assert!(hover_for_snapshot(&snap, &rope, 2).is_none());
        assert!(hover_for_snapshot(&snap, &rope, 22).is_none());
    }

    #[test]
    fn hover_warns_on_unknown_pipe_and_masks_op_reference() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();

        let bad_pipe = Rope::from("{{global_var | bogus}}");
        let HoverContents::Markup(m) = hover_for_snapshot(&snap, &bad_pipe, 6).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(m.value.contains("bogus"));

        let op_rope = Rope::from("{{$op.Work/API/token}}");
        let HoverContents::Markup(op_m) = hover_for_snapshot(&snap, &op_rope, 6).unwrap().contents
        else {
            panic!("markup expected");
        };
        assert!(op_m.value.contains(MASKED_SECRET));
        assert!(op_m.value.contains("1Password"));
    }

    #[test]
    fn completion_preserves_existing_closing_braces() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();
        let rope = Rope::from("{{glo}}");
        let items = completion_items_for_snapshot(&snap, &rope, 5);
        let item = items.iter().find(|i| i.label == "global_var").unwrap();
        let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit else {
            panic!("expected text edit");
        };
        assert_eq!(edit.new_text, "global_var");
    }

    #[gpui_kit::test]
    async fn request_tab_editors_wire_variable_completion_and_hover_providers(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use getcat_core::model::TabEnvironment;

        let _guard = crate::i18n::locale_test_lock();
        let cx = crate::state::tests::init(cx);

        let mut base = Environment::new("Base");
        base.variables = vec![
            Variable::new("host", "base.internal"),
            make_secret("secret_key", "top-secret-42"),
        ];
        let mut staging = Environment::new("Staging");
        staging.parent_id = Some(base.id);
        staging.variables = vec![Variable::new("host", "staging.internal")];
        let staging_id = staging.id;

        cx.update(|_, app| {
            crate::state::variables::install(
                app,
                Some(VariableSets {
                    globals: vec![Variable::new("app_name", "getcat")],
                    environments: vec![base, staging],
                    active_environment: None,
                    folders: BTreeMap::new(),
                    groups: BTreeMap::new(),
                    ..Default::default()
                }),
                false,
            );
            install_saved_requests_for_test(
                app,
                vec![SavedRequest::new("AuthLogin", RequestDraft::default())],
            );
        });

        let tab =
            cx.update(|window, app| app.new(|cx| RequestTab::new(Ulid::generate(), window, cx)));
        cx.update(|_, app| {
            tab.update(app, |t, cx| {
                t.set_environment(TabEnvironment::Selected(staging_id), cx);
            });
        });

        // Materialize all editable request editors and verify both completion and hover providers
        // are attached via `lsp_mut()`.
        let (body, gql_q, gql_v, pre_s, post_s, ws_c) = cx.update(|window, app| {
            tab.update(app, |t, cx| {
                (
                    t.ensure_body_editor(window, cx),
                    t.ensure_gql_query(window, cx),
                    t.ensure_gql_variables(window, cx),
                    t.ensure_pre_script_editor(window, cx),
                    t.ensure_post_script_editor(window, cx),
                    t.ensure_ws_composer(window, cx),
                )
            })
        });

        for editor in [&body, &gql_q, &gql_v, &pre_s, &post_s, &ws_c] {
            cx.read(|app| {
                let lsp = editor.read(app).lsp();
                assert!(lsp.completion_provider.is_some());
                assert!(lsp.hover_provider.is_some());
            });
        }

        // Exercise the live VariableLspProvider wired on `body_editor` through its trait methods.
        let (comp_task, resp_comp_task, hover_host_task, hover_secret_task) =
            cx.update(|window, app| {
                let (cp, hp) = {
                    let lsp = body.read(app).lsp();
                    (
                        lsp.completion_provider.clone().unwrap(),
                        lsp.hover_provider.clone().unwrap(),
                    )
                };
                let comp_rope = Rope::from("{\"url\": \"{{ho");
                let comp = cp.completions(
                    &comp_rope,
                    comp_rope.len(),
                    CompletionContext {
                        trigger_kind: lsp_types::CompletionTriggerKind::INVOKED,
                        trigger_character: None,
                    },
                    window,
                    app,
                );
                let resp_rope = Rope::from("{{$response.");
                let resp_comp = cp.completions(
                    &resp_rope,
                    resp_rope.len(),
                    CompletionContext {
                        trigger_kind: lsp_types::CompletionTriggerKind::TRIGGER_CHARACTER,
                        trigger_character: Some(".".into()),
                    },
                    window,
                    app,
                );
                let hover_rope = Rope::from("{{host}} {{secret_key}}");
                let h1 = hp.hover(&hover_rope, 4, window, app);
                let h2 = hp.hover(&hover_rope, 14, window, app);
                (comp, resp_comp, h1, h2)
            });

        // All localized completions/hovers above were computed synchronously into `Task::ready`,
        // so release the locale lock before awaiting.
        drop(_guard);

        let comp_resp = comp_task.await.unwrap();
        let CompletionResponse::Array(items) = comp_resp else {
            panic!("expected completion array");
        };
        assert!(items.iter().any(|i| i.label == "host"));

        let resp_comp_resp = resp_comp_task.await.unwrap();
        let CompletionResponse::Array(resp_items) = resp_comp_resp else {
            panic!("expected completion array");
        };
        assert!(
            resp_items
                .iter()
                .any(|i| i.label == "$response.AuthLogin.body.$.")
        );

        let hover_host = hover_host_task.await.unwrap().unwrap();
        let HoverContents::Markup(m1) = hover_host.contents else {
            panic!("expected markdown hover");
        };
        assert!(m1.value.contains("staging.internal"));
        assert!(m1.value.contains("Environment (Staging)"));

        let hover_secret = hover_secret_task.await.unwrap().unwrap();
        let HoverContents::Markup(m2) = hover_secret.contents else {
            panic!("expected markdown hover");
        };
        assert!(m2.value.contains(MASKED_SECRET));
        assert!(m2.value.contains("Parent Environment (Base)"));
        assert!(!m2.value.contains("top-secret-42"));
    }

    #[test]
    fn find_saved_http_ref_preserves_id_exact_then_case_insensitive_precedence() {
        let first_id = Ulid::generate();
        let second_id = Ulid::generate();
        let refs = vec![
            SavedHttpRequestRef {
                id: first_id,
                name: "login".into(),
            },
            SavedHttpRequestRef {
                id: second_id,
                name: "Login".into(),
            },
        ];

        // 1. ULID match takes highest precedence.
        assert_eq!(
            find_saved_http_ref(&refs, &second_id.to_string()).map(|r| r.id),
            Some(second_id)
        );
        // 2. Exact case-sensitive name match beats earlier case-insensitive candidate.
        assert_eq!(
            find_saved_http_ref(&refs, "Login").map(|r| r.id),
            Some(second_id)
        );
        // 3. Case-insensitive fallback matches first candidate when no exact match exists.
        assert_eq!(
            find_saved_http_ref(&refs, "LOGIN").map(|r| r.id),
            Some(first_id)
        );
        assert!(find_saved_http_ref(&refs, "   ").is_none());
    }

    #[test]
    fn multiline_rope_completion_and_hover_slice_only_current_line() {
        let _guard = crate::i18n::locale_test_lock();
        let (snap, _, _, _) = sample_snapshot();
        let doc = "line 0 header\r\n中文前缀 {{glo\r\nline 2 {{global_var}} suffix";
        let rope = Rope::from(doc);

        // Completion inside line 1 after multi-byte UTF-8 prefix.
        let comp_offset = doc.find("{{glo").unwrap() + "{{glo".len();
        let items = completion_items_for_snapshot(&snap, &rope, comp_offset);
        let item = items.iter().find(|i| i.label == "global_var").unwrap();
        let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit else {
            panic!("expected text edit");
        };
        assert_eq!(edit.range.start.line, 1);
        assert_eq!(edit.range.end.line, 1);
        assert_eq!(edit.new_text, "global_var}}");

        // Hover on line 2 produces exact line-2 LSP range.
        let hover_offset = doc.find("{{global_var}}").unwrap() + 4;
        let hover = hover_for_snapshot(&snap, &rope, hover_offset).expect("hover");
        let range = hover.range.expect("range");
        assert_eq!(range.start.line, 2);
        assert_eq!(range.end.line, 2);
    }
}
