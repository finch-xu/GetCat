//! Dual-mode (Explorer + API Debug) state and Tokio task lifecycle for S3 and WebDAV tabs.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use getcat_core::model::RequestKind;
use getcat_core::storage::s3::{
    self, S3Client, S3ClientConfig, S3Jurisdiction, S3Operation, build_public_url,
    compute_endpoint, default_region, presign_url_offline, preview_sigv4_offline,
};
use getcat_core::storage::webdav::{
    DEFAULT_PROPFIND_BODY, WebDavAuthMode, WebDavClient, WebDavClientConfig, WebDavDepth,
    WebDavMethod, WebDavPreset,
};
use getcat_core::storage::{
    StorageDebugResponse, StorageEntry, WireTraceEvent, build_storage_client, format_curl,
    preview_bytes, run_guarded,
};
use getcat_core::sync::S3ProviderPreset;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, PathPromptOptions, ScrollHandle, SharedString,
    Subscription, Task, Window,
};
use gpui_tokio::Tokio;

use crate::i18n::{Locale, tr};
use crate::state::request_tab::{RequestTab, push_protocol_history};

const MAX_PREVIEW_BYTES: usize = 64 * 1024;
const MAX_TRACES: usize = 100;
const STORAGE_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorageMode {
    #[default]
    Explorer,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum S3DebugTab {
    #[default]
    SigV4,
    Headers,
    Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DavRespView {
    #[default]
    Xml,
    Table,
}

pub struct StorageState {
    pub mode: StorageMode,
    pub s3_debug_tab: S3DebugTab,
    pub dav_resp_view: DavRespView,
    pub conn_expanded: bool,
    pub trace_open: bool,
    pub traces: Vec<WireTraceEvent>,
    pub selected_trace: Option<usize>,
    pub entries: Vec<StorageEntry>,
    pub selected_entry: Option<usize>,
    pub current_path: String,
    pub filter_text: String,
    pub preview_text: Option<String>,
    pub presigned_url: Option<String>,
    pub presign_expiry_secs: u64,
    pub debug_response: Option<StorageDebugResponse>,
    pub busy: bool,
    pub status_message: Option<SharedString>,
    pub error: Option<SharedString>,
    pub list_scroll: ScrollHandle,
    pub trace_scroll: ScrollHandle,
    pub inspector_scroll: ScrollHandle,
    // S3 form inputs
    pub s3_endpoint_input: Option<Entity<InputState>>,
    pub s3_bucket_input: Option<Entity<InputState>>,
    pub s3_prefix_input: Option<Entity<InputState>>,
    pub s3_region_input: Option<Entity<InputState>>,
    pub s3_account_id_input: Option<Entity<InputState>>,
    pub s3_public_base_input: Option<Entity<InputState>>,
    pub s3_access_key_input: Option<Entity<InputState>>,
    pub s3_secret_key_input: Option<Entity<InputState>>,
    pub s3_session_token_input: Option<Entity<InputState>>,
    pub s3_object_key_input: Option<Entity<InputState>>,
    // WebDAV form inputs
    pub dav_username_input: Option<Entity<InputState>>,
    pub dav_password_input: Option<Entity<InputState>>,
    pub dav_target_input: Option<Entity<InputState>>,
    pub dav_xml_editor: Option<Entity<EditorState>>,
    pub s3_body_editor: Option<Entity<EditorState>>,
    // Shared controls
    pub filter_input: Option<Entity<InputState>>,
    pub mkdir_input: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
    task: Option<Task<()>>,
    generation: u64,
}

impl Default for StorageState {
    fn default() -> Self {
        Self {
            mode: StorageMode::Explorer,
            s3_debug_tab: S3DebugTab::SigV4,
            dav_resp_view: DavRespView::Xml,
            conn_expanded: true,
            trace_open: false,
            traces: Vec::new(),
            selected_trace: None,
            entries: Vec::new(),
            selected_entry: None,
            current_path: String::new(),
            filter_text: String::new(),
            preview_text: None,
            presigned_url: None,
            presign_expiry_secs: 3600,
            debug_response: None,
            busy: false,
            status_message: None,
            error: None,
            list_scroll: ScrollHandle::default(),
            trace_scroll: ScrollHandle::default(),
            inspector_scroll: ScrollHandle::default(),
            s3_endpoint_input: None,
            s3_bucket_input: None,
            s3_prefix_input: None,
            s3_region_input: None,
            s3_account_id_input: None,
            s3_public_base_input: None,
            s3_access_key_input: None,
            s3_secret_key_input: None,
            s3_session_token_input: None,
            s3_object_key_input: None,
            dav_username_input: None,
            dav_password_input: None,
            dav_target_input: None,
            dav_xml_editor: None,
            s3_body_editor: None,
            filter_input: None,
            mkdir_input: None,
            subs: Vec::new(),
            task: None,
            generation: 0,
        }
    }
}

impl StorageState {
    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.task = None;
        self.busy = false;
        self.entries.clear();
        self.selected_entry = None;
        self.preview_text = None;
        self.presigned_url = None;
        self.debug_response = None;
        self.traces.clear();
        self.selected_trace = None;
        self.status_message = None;
        self.error = None;
        self.current_path.clear();
    }

    pub fn push_trace(&mut self, event: WireTraceEvent) {
        self.traces.insert(0, event);
        if self.traces.len() > MAX_TRACES {
            self.traces.truncate(MAX_TRACES);
        }
        self.selected_trace = Some(0);
    }

    pub fn push_traces(&mut self, events: Vec<WireTraceEvent>) {
        for ev in events {
            self.push_trace(ev);
        }
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        let q = self.filter_text.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.entries.len()).collect();
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.name.to_ascii_lowercase().contains(&q) || e.path.to_ascii_lowercase().contains(&q)
            })
            .map(|(ix, _)| ix)
            .collect()
    }

    pub fn selected_item(&self) -> Option<&StorageEntry> {
        self.selected_entry.and_then(|i| self.entries.get(i))
    }
}

fn guess_content_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "json" => "application/json",
        "txt" | "log" | "md" | "csv" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "xml" | "svg" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

impl RequestTab {
    pub fn is_s3(&self) -> bool {
        self.kind == RequestKind::S3
    }

    pub fn is_webdav(&self) -> bool {
        self.kind == RequestKind::WebDav
    }

    pub fn is_storage(&self) -> bool {
        matches!(self.kind, RequestKind::S3 | RequestKind::WebDav)
    }

    pub fn storage_cancel(&mut self, cx: &mut Context<Self>) {
        self.storage_state.generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.task = None;
        self.storage_state.busy = false;
        self.storage_state.status_message = Some(tr!("storage.cancelled"));
        cx.notify();
    }

    pub fn storage_reset(&mut self, _cx: &mut Context<Self>) {
        self.storage_state.reset();
    }

    pub fn storage_clear_traces(&mut self, cx: &mut Context<Self>) {
        self.storage_state.traces.clear();
        self.storage_state.selected_trace = None;
        cx.notify();
    }

    fn resolve_draft_for_storage(&self, cx: &Context<Self>) -> getcat_core::model::RequestDraft {
        let raw = self.draft(cx);
        let chain = crate::state::collections::chain(cx, self.saved_folder);
        let (effective, _) = crate::state::collections::effective_draft(cx, self.saved_folder, raw);
        let env_id = self.effective_environment(cx);
        crate::state::variables::resolve_for_env(cx, &chain, env_id, effective).draft
    }

    fn resolve_s3_config(&self, cx: &Context<Self>) -> S3ClientConfig {
        let resolved = self.resolve_draft_for_storage(cx);
        let s = resolved.s3;
        let endpoint = if s.endpoint.trim().is_empty() {
            resolved.url
        } else {
            s.endpoint
        };
        S3ClientConfig::new(
            endpoint,
            s.bucket,
            s.region,
            s.path_style,
            s.access_key,
            s.secret_key,
            s.session_token,
        )
    }

    fn resolve_webdav_config(&self, cx: &Context<Self>) -> WebDavClientConfig {
        let resolved = self.resolve_draft_for_storage(cx);
        let d = resolved.webdav;
        WebDavClientConfig {
            base_url: resolved.url,
            auth_mode: d.auth_mode,
            username: d.username,
            password: d.password,
        }
    }

    pub fn storage_preview_s3_sigv4(
        &self,
        cx: &Context<Self>,
    ) -> Option<(String, getcat_core::auth::sigv4::SigV4Breakdown)> {
        let cfg = self.resolve_s3_config(cx);
        let body = if self.s3_settings.operation.accepts_body() {
            self.storage_state
                .s3_body_editor
                .as_ref()
                .map(|e| e.read(cx).value().to_string().into_bytes())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let (url, breakdown) = preview_sigv4_offline(
            &cfg,
            self.s3_settings.operation,
            Some(&self.s3_settings.object_key),
            &self.s3_settings.prefix,
            &body,
        )
        .ok()?;
        Some((url.to_string(), breakdown))
    }

    pub fn ensure_storage_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.storage_state.s3_endpoint_input.is_some() {
            return;
        }
        let make_input = |val: String,
                          ph: SharedString,
                          masked: bool,
                          window: &mut Window,
                          cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut s = InputState::new(window, cx).placeholder(ph);
                if masked {
                    s = s.masked(true);
                }
                s.set_value(val, window, cx);
                s
            })
        };

        let s3_ep = make_input(
            self.s3_settings.endpoint.clone(),
            SharedString::from(self.s3_settings.provider.endpoint_placeholder()),
            false,
            window,
            cx,
        );
        let s3_bucket = make_input(
            self.s3_settings.bucket.clone(),
            tr!("storage.bucket_placeholder"),
            false,
            window,
            cx,
        );
        let s3_prefix = make_input(
            self.s3_settings.prefix.clone(),
            SharedString::from("uploads/"),
            false,
            window,
            cx,
        );
        let s3_region = make_input(
            self.s3_settings.region.clone(),
            SharedString::from(self.s3_settings.provider.region_placeholder()),
            false,
            window,
            cx,
        );
        let s3_acct = make_input(
            self.s3_settings.account_id.clone(),
            tr!("storage.account_id_placeholder"),
            false,
            window,
            cx,
        );
        let s3_pub = make_input(
            self.s3_settings.public_base_url.clone(),
            SharedString::from("https://cdn.example.com"),
            false,
            window,
            cx,
        );
        let s3_ak = make_input(
            self.s3_settings.access_key.clone(),
            SharedString::from("AKIA... / {{S3_ACCESS_KEY}}"),
            false,
            window,
            cx,
        );
        let s3_sk = make_input(
            self.s3_settings.secret_key.clone(),
            SharedString::from("{{S3_SECRET_KEY}}"),
            true,
            window,
            cx,
        );
        let s3_tok = make_input(
            self.s3_settings.session_token.clone(),
            tr!("storage.session_token_placeholder"),
            true,
            window,
            cx,
        );
        let s3_key = make_input(
            self.s3_settings.object_key.clone(),
            SharedString::from("uploads/example.json"),
            false,
            window,
            cx,
        );

        let dav_user = make_input(
            self.webdav_settings.username.clone(),
            tr!("storage.username_placeholder"),
            false,
            window,
            cx,
        );
        let dav_pass = make_input(
            self.webdav_settings.password.clone(),
            tr!("storage.password_placeholder"),
            true,
            window,
            cx,
        );
        let dav_target = make_input(
            self.webdav_settings.target_path.clone(),
            SharedString::from("docs/notes.md"),
            false,
            window,
            cx,
        );
        let xml_initial = if self.webdav_settings.xml_body.trim().is_empty() {
            DEFAULT_PROPFIND_BODY.to_string()
        } else {
            self.webdav_settings.xml_body.clone()
        };
        let dav_xml = cx.new(|cx| {
            let mut ed = EditorState::new(window, cx)
                .language("xml")
                .soft_wrap(true)
                .line_number(true);
            ed.set_value(xml_initial, window, cx);
            ed
        });
        let s3_body = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("xml")
                .soft_wrap(true)
                .line_number(true)
        });
        let filter_inp = make_input(
            self.storage_state.filter_text.clone(),
            tr!("storage.filter_placeholder"),
            false,
            window,
            cx,
        );
        let mkdir_inp = make_input(
            String::new(),
            tr!("storage.new_folder_placeholder"),
            false,
            window,
            cx,
        );

        let subs = vec![
            cx.subscribe_in(&s3_ep, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.endpoint = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_bucket, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.bucket = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_prefix, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.prefix = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_region, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.region = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(
                &s3_acct,
                window,
                |this, inp, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let v = inp.read(cx).value().to_string();
                        this.s3_settings.account_id = v.clone();
                        if this.s3_settings.provider == S3ProviderPreset::CloudflareR2 {
                            let ep = compute_endpoint(
                                S3ProviderPreset::CloudflareR2,
                                &this.s3_settings.region,
                                &v,
                                this.s3_settings.jurisdiction,
                            );
                            this.s3_settings.endpoint = ep.clone();
                            if let Some(ep_inp) = &this.storage_state.s3_endpoint_input {
                                ep_inp.update(cx, |s, cx| s.set_value(ep.clone(), window, cx));
                            }
                            this.url.update(cx, |u, cx| u.set_value(ep, window, cx));
                        }
                        this.mark_dirty(cx);
                    }
                },
            ),
            cx.subscribe_in(&s3_pub, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.public_base_url = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_ak, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.access_key = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_sk, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.secret_key = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_tok, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.session_token = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&s3_key, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.s3_settings.object_key = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&dav_user, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webdav_settings.username = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&dav_pass, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webdav_settings.password = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&dav_target, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webdav_settings.target_path = inp.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&dav_xml, window, |this, ed, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.webdav_settings.xml_body = ed.read(cx).value().to_string();
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe_in(&filter_inp, window, |this, inp, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.storage_state.filter_text = inp.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.refresh_storage_placeholders(window, cx);
            }),
        ];

        self.storage_state.s3_endpoint_input = Some(s3_ep);
        self.storage_state.s3_bucket_input = Some(s3_bucket);
        self.storage_state.s3_prefix_input = Some(s3_prefix);
        self.storage_state.s3_region_input = Some(s3_region);
        self.storage_state.s3_account_id_input = Some(s3_acct);
        self.storage_state.s3_public_base_input = Some(s3_pub);
        self.storage_state.s3_access_key_input = Some(s3_ak);
        self.storage_state.s3_secret_key_input = Some(s3_sk);
        self.storage_state.s3_session_token_input = Some(s3_tok);
        self.storage_state.s3_object_key_input = Some(s3_key);
        self.storage_state.dav_username_input = Some(dav_user);
        self.storage_state.dav_password_input = Some(dav_pass);
        self.storage_state.dav_target_input = Some(dav_target);
        self.storage_state.dav_xml_editor = Some(dav_xml);
        self.storage_state.s3_body_editor = Some(s3_body);
        self.storage_state.filter_input = Some(filter_inp);
        self.storage_state.mkdir_input = Some(mkdir_inp);
        self.storage_state.subs = subs;
    }

    pub fn refresh_storage_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let update_ph = |inp: &Option<Entity<InputState>>,
                         ph: SharedString,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            if let Some(entity) = inp {
                entity.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            }
        };
        update_ph(
            &self.storage_state.s3_bucket_input,
            tr!("storage.bucket_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.s3_account_id_input,
            tr!("storage.account_id_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.s3_session_token_input,
            tr!("storage.session_token_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.dav_username_input,
            tr!("storage.username_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.dav_password_input,
            tr!("storage.password_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.filter_input,
            tr!("storage.filter_placeholder"),
            window,
            cx,
        );
        update_ph(
            &self.storage_state.mkdir_input,
            tr!("storage.new_folder_placeholder"),
            window,
            cx,
        );
    }

    pub fn sync_storage_inputs_from_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let set_val = |inp: &Option<Entity<InputState>>,
                       val: String,
                       window: &mut Window,
                       cx: &mut Context<Self>| {
            if let Some(entity) = inp {
                entity.update(cx, |s, cx| s.set_value(val, window, cx));
            }
        };
        set_val(
            &self.storage_state.s3_endpoint_input,
            self.s3_settings.endpoint.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_bucket_input,
            self.s3_settings.bucket.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_prefix_input,
            self.s3_settings.prefix.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_region_input,
            self.s3_settings.region.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_account_id_input,
            self.s3_settings.account_id.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_public_base_input,
            self.s3_settings.public_base_url.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_access_key_input,
            self.s3_settings.access_key.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_secret_key_input,
            self.s3_settings.secret_key.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_session_token_input,
            self.s3_settings.session_token.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.s3_object_key_input,
            self.s3_settings.object_key.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.dav_username_input,
            self.webdav_settings.username.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.dav_password_input,
            self.webdav_settings.password.clone(),
            window,
            cx,
        );
        set_val(
            &self.storage_state.dav_target_input,
            self.webdav_settings.target_path.clone(),
            window,
            cx,
        );
        if let Some(ed) = &self.storage_state.dav_xml_editor {
            let xml = self.webdav_settings.xml_body.clone();
            ed.update(cx, |e, cx| e.set_value(xml, window, cx));
        }
    }

    pub fn storage_apply_s3_preset(
        &mut self,
        preset: S3ProviderPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s3_settings.provider = preset;
        let reg = default_region(preset).to_string();
        let path_style = preset.default_path_style();
        let endpoint = compute_endpoint(
            preset,
            &reg,
            &self.s3_settings.account_id,
            self.s3_settings.jurisdiction,
        );
        self.s3_settings.region = reg;
        self.s3_settings.path_style = path_style;
        if !endpoint.is_empty() {
            self.s3_settings.endpoint = endpoint.clone();
            self.url
                .update(cx, |u, cx| u.set_value(endpoint, window, cx));
        }
        if preset == S3ProviderPreset::CloudflareR2 {
            self.s3_settings.bucket_scoped = true;
        }
        self.sync_storage_inputs_from_settings(window, cx);
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_apply_s3_jurisdiction(
        &mut self,
        jurisdiction: S3Jurisdiction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s3_settings.jurisdiction = jurisdiction;
        if self.s3_settings.provider == S3ProviderPreset::CloudflareR2 {
            let endpoint = compute_endpoint(
                S3ProviderPreset::CloudflareR2,
                &self.s3_settings.region,
                &self.s3_settings.account_id,
                jurisdiction,
            );
            self.s3_settings.endpoint = endpoint.clone();
            if let Some(ep_inp) = &self.storage_state.s3_endpoint_input {
                ep_inp.update(cx, |s, cx| s.set_value(endpoint.clone(), window, cx));
            }
            self.url
                .update(cx, |u, cx| u.set_value(endpoint, window, cx));
        }
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_apply_webdav_preset(
        &mut self,
        preset: WebDavPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.webdav_settings.preset = preset;
        let url = preset.url_placeholder().to_string();
        self.url.update(cx, |u, cx| u.set_value(url, window, cx));
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_mode(&mut self, mode: StorageMode, cx: &mut Context<Self>) {
        self.storage_state.mode = mode;
        cx.notify();
    }

    pub fn storage_enter_dir(&mut self, path: String, cx: &mut Context<Self>) {
        if self.is_s3() && self.s3_settings.bucket.trim().is_empty() {
            self.s3_settings.bucket = path.trim_matches('/').to_string();
            self.storage_state.current_path.clear();
        } else {
            self.storage_state.current_path = path;
        }
        self.storage_state.selected_entry = None;
        self.storage_state.preview_text = None;
        self.storage_state.presigned_url = None;
        self.storage_refresh_inner(false, cx);
    }

    pub fn storage_go_up(&mut self, cx: &mut Context<Self>) {
        let cur = self.storage_state.current_path.trim_end_matches('/');
        if let Some((parent, _)) = cur.rsplit_once('/') {
            self.storage_state.current_path = format!("{parent}/");
        } else {
            self.storage_state.current_path.clear();
        }
        self.storage_state.selected_entry = None;
        self.storage_state.preview_text = None;
        self.storage_state.presigned_url = None;
        self.storage_refresh_inner(false, cx);
    }

    pub fn storage_refresh(&mut self, cx: &mut Context<Self>) {
        self.storage_refresh_inner(true, cx);
    }

    fn storage_refresh_inner(&mut self, record_history: bool, cx: &mut Context<Self>) {
        if self.storage_state.busy {
            return;
        }
        let history_ctx = record_history.then(|| self.snapshot_history_context(cx));
        let started = Instant::now();
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        self.storage_state.status_message = Some(tr!("storage.loading"));
        cx.notify();

        if self.is_s3() {
            let cfg = self.resolve_s3_config(cx);
            let prefix = if self.storage_state.current_path.is_empty() {
                self.s3_settings.prefix.clone()
            } else {
                self.storage_state.current_path.clone()
            };
            let bucket_scoped = self.s3_settings.bucket_scoped;
            let list_buckets = cfg.bucket.trim().is_empty() && !bucket_scoped;
            let detail = if list_buckets {
                "ListBuckets".to_string()
            } else if prefix.is_empty() {
                format!("ListObjectsV2 · {}", cfg.bucket)
            } else {
                format!("ListObjectsV2 · {}/{prefix}", cfg.bucket)
            };

            let handle = Tokio::spawn(
                cx,
                run_guarded(async move {
                    let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                    let s3_client = S3Client::new(client, cfg).map_err(|e| e.to_string())?;
                    if list_buckets {
                        let (entries, trace) =
                            s3_client.list_buckets().await.map_err(|e| e.to_string())?;
                        Ok::<_, String>((entries, trace, String::new()))
                    } else {
                        let (list, trace) = s3_client
                            .list_objects(&prefix, None)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok((list.entries, trace, prefix))
                    }
                }),
            );

            self.storage_state.task = Some(cx.spawn(async move |this, cx| {
                let res = handle.await;
                let _ = this.update(cx, |tab, cx| {
                    if tab.storage_state.generation != generation {
                        return;
                    }
                    tab.storage_state.busy = false;
                    match res {
                        Ok(Ok((entries, trace, resolved_prefix))) => {
                            if let Some(ctx) = history_ctx {
                                let status = trace.status;
                                let elapsed = trace.elapsed_ms;
                                let op_detail = if trace.operation.is_empty() {
                                    detail
                                } else {
                                    trace.operation.clone()
                                };
                                push_protocol_history(
                                    ctx,
                                    Some(status),
                                    None,
                                    Some(op_detail),
                                    elapsed,
                                    None,
                                    None,
                                    cx,
                                );
                            }
                            let count = entries.len();
                            tab.storage_state.entries = entries;
                            tab.storage_state.current_path = resolved_prefix;
                            tab.storage_state.selected_entry = (count > 0).then_some(0);
                            tab.storage_state.push_trace(trace);
                            tab.storage_state.conn_expanded = false;
                            tab.storage_state.status_message =
                                Some(tr!("storage.loaded_count", count = count.to_string()));
                        }
                        Ok(Err(e)) => {
                            if let Some(ctx) = history_ctx {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(e.clone()),
                                    cx,
                                );
                            }
                            tab.storage_state.error = Some(e.into());
                            tab.storage_state.status_message = None;
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            if let Some(ctx) = history_ctx {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(msg.clone()),
                                    cx,
                                );
                            }
                            tab.storage_state.error = Some(msg.into());
                            tab.storage_state.status_message = None;
                        }
                    }
                    cx.notify();
                });
            }));
        } else {
            let cfg = self.resolve_webdav_config(cx);
            let dir = self.storage_state.current_path.clone();
            let detail = if dir.is_empty() {
                "PROPFIND /".to_string()
            } else {
                format!("PROPFIND {dir}")
            };
            let handle = Tokio::spawn(
                cx,
                run_guarded(async move {
                    let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                    let dav = WebDavClient::new(client, cfg).map_err(|e| e.to_string())?;
                    dav.list_dir(&dir).await.map_err(|e| e.to_string())
                }),
            );

            self.storage_state.task = Some(cx.spawn(async move |this, cx| {
                let res = handle.await;
                let _ = this.update(cx, |tab, cx| {
                    if tab.storage_state.generation != generation {
                        return;
                    }
                    tab.storage_state.busy = false;
                    match res {
                        Ok(Ok((entries, trace))) => {
                            if let Some(ctx) = history_ctx {
                                let status = trace.status;
                                let elapsed = trace.elapsed_ms;
                                let op_detail = if trace.operation.is_empty() {
                                    detail
                                } else {
                                    trace.operation.clone()
                                };
                                push_protocol_history(
                                    ctx,
                                    Some(status),
                                    None,
                                    Some(op_detail),
                                    elapsed,
                                    None,
                                    None,
                                    cx,
                                );
                            }
                            let count = entries.len();
                            tab.storage_state.entries = entries;
                            tab.storage_state.selected_entry = (count > 0).then_some(0);
                            tab.storage_state.push_trace(trace);
                            tab.storage_state.conn_expanded = false;
                            tab.storage_state.status_message =
                                Some(tr!("storage.loaded_count", count = count.to_string()));
                        }
                        Ok(Err(e)) => {
                            if let Some(ctx) = history_ctx {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(e.clone()),
                                    cx,
                                );
                            }
                            tab.storage_state.error = Some(e.into());
                            tab.storage_state.status_message = None;
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            if let Some(ctx) = history_ctx {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(msg.clone()),
                                    cx,
                                );
                            }
                            tab.storage_state.error = Some(msg.into());
                            tab.storage_state.status_message = None;
                        }
                    }
                    cx.notify();
                });
            }));
        }
    }

    pub fn storage_pick_and_upload(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("storage.upload")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |tab, cx| tab.storage_upload_path(path, cx));
        })
        .detach();
    }

    pub fn storage_upload_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(file_name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            return;
        };
        let ct = guess_content_type(&file_name).to_string();
        let target = format!(
            "{}{file_name}",
            if self.storage_state.current_path.is_empty() {
                String::new()
            } else {
                format!("{}/", self.storage_state.current_path.trim_end_matches('/'))
            }
        );
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        self.storage_state.status_message =
            Some(tr!("storage.uploading", name = file_name.clone()));
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let bytes = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                if let Some(cfg) = s3_cfg {
                    let s3_client = S3Client::new(client, cfg).map_err(|e| e.to_string())?;
                    let (_, traces) = s3_client
                        .put_object(&target, bytes, &ct)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(traces)
                } else if let Some(cfg) = dav_cfg {
                    let dav = WebDavClient::new(client, cfg).map_err(|e| e.to_string())?;
                    let (_, traces) = dav
                        .put_file(&target, bytes, &ct)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(traces)
                } else {
                    Err("Unsupported storage kind".into())
                }
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok(traces)) => {
                        tab.storage_state.push_traces(traces);
                        tab.storage_state.status_message = Some(tr!("storage.upload_done"));
                        tab.storage_refresh(cx);
                    }
                    Ok(Err(e)) => tab.storage_state.error = Some(e.into()),
                    Err(e) => tab.storage_state.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_download_selected(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return;
        };
        if entry.is_dir {
            return;
        }
        let suggested = entry
            .name
            .rsplit('/')
            .next()
            .unwrap_or(&entry.name)
            .to_string();
        let dir = dirs_default();
        let rx = cx.prompt_for_new_path(&dir, Some(suggested.as_str()));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = rx.await else {
                return;
            };
            let _ = this.update(cx, |tab, cx| tab.storage_download_to(entry.path, dest, cx));
        })
        .detach();
    }

    fn storage_download_to(&mut self, remote_path: String, dest: PathBuf, cx: &mut Context<Self>) {
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        self.storage_state.status_message = Some(tr!("storage.downloading"));
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                let (bytes, trace) = if let Some(cfg) = s3_cfg {
                    S3Client::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .get_object(&remote_path, None)
                        .await
                        .map_err(|e| e.to_string())?
                } else if let Some(cfg) = dav_cfg {
                    WebDavClient::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .get_file(&remote_path, None)
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    return Err("Unsupported storage kind".into());
                };
                tokio::fs::write(&dest, bytes)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(trace)
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok(trace)) => {
                        tab.storage_state.push_trace(trace);
                        tab.storage_state.status_message = Some(tr!("storage.download_done"));
                    }
                    Ok(Err(e)) => tab.storage_state.error = Some(e.into()),
                    Err(e) => tab.storage_state.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_preview_selected(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return;
        };
        if entry.is_dir {
            return;
        }
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));
        let remote_path = entry.path;

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                let (bytes, trace) = if let Some(cfg) = s3_cfg {
                    S3Client::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .get_object(&remote_path, Some(MAX_PREVIEW_BYTES))
                        .await
                        .map_err(|e| e.to_string())?
                } else if let Some(cfg) = dav_cfg {
                    WebDavClient::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .get_file(&remote_path, Some(MAX_PREVIEW_BYTES))
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    return Err("Unsupported storage kind".into());
                };
                Ok::<_, String>((preview_bytes(&bytes, MAX_PREVIEW_BYTES), trace))
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok((text, trace))) => {
                        tab.storage_state.preview_text = Some(text);
                        tab.storage_state.push_trace(trace);
                    }
                    Ok(Err(e)) => tab.storage_state.error = Some(e.into()),
                    Err(e) => tab.storage_state.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_create_folder(&mut self, name: String, cx: &mut Context<Self>) {
        let trimmed = name.trim().trim_matches('/');
        if trimmed.is_empty() {
            return;
        }
        let rel = if self.storage_state.current_path.is_empty() {
            format!("{trimmed}/")
        } else {
            format!(
                "{}/{trimmed}/",
                self.storage_state.current_path.trim_end_matches('/')
            )
        };
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                if let Some(cfg) = s3_cfg {
                    let (_, traces) = S3Client::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .put_object(&rel, Vec::new(), "application/x-directory")
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(traces)
                } else if let Some(cfg) = dav_cfg {
                    WebDavClient::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .mkdir(&rel)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Err("Unsupported storage kind".into())
                }
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok(traces)) => {
                        tab.storage_state.push_traces(traces);
                        tab.storage_refresh(cx);
                    }
                    Ok(Err(e)) => tab.storage_state.error = Some(e.into()),
                    Err(e) => tab.storage_state.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return;
        };
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));
        let target = entry.path;

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                if let Some(cfg) = s3_cfg {
                    S3Client::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .delete_object(&target)
                        .await
                        .map_err(|e| e.to_string())
                } else if let Some(cfg) = dav_cfg {
                    WebDavClient::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .delete(&target)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Err("Unsupported storage kind".into())
                }
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok(trace)) => {
                        tab.storage_state.push_trace(trace);
                        tab.storage_state.selected_entry = None;
                        tab.storage_state.preview_text = None;
                        tab.storage_state.presigned_url = None;
                        tab.storage_refresh(cx);
                    }
                    Ok(Err(e)) => tab.storage_state.error = Some(e.into()),
                    Err(e) => tab.storage_state.error = Some(e.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_generate_and_copy_presigned(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return;
        };
        if entry.is_dir {
            return;
        }
        let cfg = self.resolve_s3_config(cx);
        match presign_url_offline(
            &cfg,
            "GET",
            &entry.path,
            self.storage_state.presign_expiry_secs,
        ) {
            Ok(url) => {
                let s = url.to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(s.clone()));
                self.storage_state.presigned_url = Some(s);
                self.storage_state.status_message = Some(tr!("storage.presigned_copied"));
                self.storage_state.error = None;
            }
            Err(e) => {
                self.storage_state.error = Some(e.to_string().into());
            }
        }
        cx.notify();
    }

    pub fn storage_copy_public_url(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return;
        };
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        if let Some(url) = build_public_url(&resolved.s3.public_base_url, &entry.path) {
            cx.write_to_clipboard(ClipboardItem::new_string(url));
            self.storage_state.status_message = Some(tr!("storage.public_url_copied"));
            cx.notify();
        }
    }

    pub fn storage_send_debug(&mut self, cx: &mut Context<Self>) {
        if self.storage_state.busy {
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let started = Instant::now();
        let http_settings = crate::state::workspaces::effective_request_settings(cx);
        let generation = self.storage_state.generation.wrapping_add(1);
        self.storage_state.generation = generation;
        self.storage_state.busy = true;
        self.storage_state.error = None;
        self.storage_state.status_message = Some(tr!("storage.sending"));
        cx.notify();

        let is_s3 = self.is_s3();
        let s3_cfg = is_s3.then(|| self.resolve_s3_config(cx));
        let s3_op = self.s3_settings.operation;
        let s3_key = self.s3_settings.object_key.clone();
        let s3_prefix = self.s3_settings.prefix.clone();
        let dav_cfg = (!is_s3).then(|| self.resolve_webdav_config(cx));
        let dav_method = self.webdav_settings.method;
        let dav_depth = self.webdav_settings.depth;
        let dav_target = self.webdav_settings.target_path.clone();
        let detail = if is_s3 {
            let suffix = if !s3_key.trim().is_empty() {
                s3_key.trim()
            } else if !s3_prefix.trim().is_empty() {
                s3_prefix.trim()
            } else {
                ""
            };
            if suffix.is_empty() {
                s3_op.label().to_string()
            } else {
                format!("{} · {suffix}", s3_op.label())
            }
        } else if dav_target.trim().is_empty() {
            dav_method.as_str().to_string()
        } else {
            format!("{} {}", dav_method.as_str(), dav_target.trim())
        };
        let body = if is_s3 {
            if s3_op.accepts_body() {
                self.storage_state
                    .s3_body_editor
                    .as_ref()
                    .map(|e| e.read(cx).value().to_string().into_bytes())
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            self.webdav_settings.xml_body.clone().into_bytes()
        };

        let handle = Tokio::spawn(
            cx,
            run_guarded(async move {
                let client = build_storage_client(&http_settings).map_err(|e| e.to_string())?;
                if let Some(cfg) = s3_cfg {
                    S3Client::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .execute_debug(s3_op, Some(&s3_key), &s3_prefix, None, Vec::new(), body)
                        .await
                        .map_err(|e| e.to_string())
                } else if let Some(cfg) = dav_cfg {
                    WebDavClient::new(client, cfg)
                        .map_err(|e| e.to_string())?
                        .execute_debug(dav_method, &dav_target, dav_depth, Vec::new(), body)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Err("Unsupported storage kind".into())
                }
            }),
        );

        self.storage_state.task = Some(cx.spawn(async move |this, cx| {
            let res = handle.await;
            let _ = this.update(cx, |tab, cx| {
                if tab.storage_state.generation != generation {
                    return;
                }
                tab.storage_state.busy = false;
                match res {
                    Ok(Ok(dbg)) => {
                        let status = dbg.status;
                        let ms = dbg.elapsed_ms;
                        let content_type = dbg
                            .headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                            .map(|(_, v)| v.clone());
                        push_protocol_history(
                            history_ctx,
                            Some(status),
                            None,
                            Some(detail),
                            ms,
                            Some((dbg.body.as_bytes(), content_type, dbg.headers.clone())),
                            None,
                            cx,
                        );
                        tab.storage_state.push_trace(dbg.trace.clone());
                        tab.storage_state.debug_response = Some(dbg);
                        tab.storage_state.status_message =
                            Some(SharedString::from(format!("HTTP {status} · {ms} ms")));
                    }
                    Ok(Err(e)) => {
                        push_protocol_history(
                            history_ctx,
                            None,
                            None,
                            Some(detail),
                            started.elapsed().as_millis() as u64,
                            None,
                            Some(e.clone()),
                            cx,
                        );
                        tab.storage_state.error = Some(e.into());
                        tab.storage_state.status_message = None;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        push_protocol_history(
                            history_ctx,
                            None,
                            None,
                            Some(detail),
                            started.elapsed().as_millis() as u64,
                            None,
                            Some(msg.clone()),
                            cx,
                        );
                        tab.storage_state.error = Some(msg.into());
                        tab.storage_state.status_message = None;
                    }
                }
                cx.notify();
            });
        }));
    }

    pub fn storage_replay_trace(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(trace) = self.storage_state.traces.get(idx).cloned() else {
            return;
        };
        if self.is_s3() {
            if let Some(op) = S3Operation::ALL
                .into_iter()
                .find(|o| o.label() == trace.operation)
            {
                self.s3_settings.operation = op;
            }
            if let Ok(u) = url::Url::parse(&trace.url) {
                let mut key = u.path().trim_start_matches('/').to_string();
                if self.s3_settings.path_style {
                    let bprefix = format!("{}/", self.s3_settings.bucket.trim_matches('/'));
                    if let Some(rest) = key.strip_prefix(&bprefix) {
                        key = rest.to_string();
                    }
                }
                if !key.is_empty() && key != self.s3_settings.bucket.trim_matches('/') {
                    self.s3_settings.object_key = key;
                }
            }
        } else if self.is_webdav()
            && let Some(m) = WebDavMethod::ALL
                .into_iter()
                .find(|m| m.as_str().eq_ignore_ascii_case(&trace.method))
        {
            self.webdav_settings.method = m;
        }
        self.storage_state.mode = StorageMode::Debug;
        self.sync_storage_inputs_from_settings(window, cx);
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_copy_curl(&mut self, cx: &mut Context<Self>) {
        let cmd = if self.is_s3() {
            if let Some((url, bd)) = self.storage_preview_s3_sigv4(cx) {
                let headers = vec![
                    ("x-amz-date".into(), bd.amz_date),
                    ("x-amz-content-sha256".into(), bd.payload_hash),
                    ("Authorization".into(), bd.authorization),
                ];
                format_curl(self.s3_settings.operation.method(), &url, &headers, None)
            } else {
                format_curl(
                    self.s3_settings.operation.method(),
                    &self.s3_settings.endpoint,
                    &[],
                    None,
                )
            }
        } else {
            let base = self.url.read(cx).value().to_string();
            let base = base.trim().trim_end_matches('/');
            let rel = self
                .webdav_settings
                .target_path
                .trim()
                .trim_start_matches('/');
            let url = if rel.is_empty() {
                format!("{base}/")
            } else {
                format!("{base}/{rel}")
            };
            let mut headers = Vec::new();
            if self.webdav_settings.method.uses_depth() {
                headers.push(("Depth".into(), self.webdav_settings.depth.as_str().into()));
            }
            let body = (!self.webdav_settings.xml_body.trim().is_empty())
                .then_some(self.webdav_settings.xml_body.as_str());
            format_curl(self.webdav_settings.method.as_str(), &url, &headers, body)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(cmd));
        self.storage_state.status_message = Some(tr!("storage.curl_copied"));
        cx.notify();
    }

    pub fn storage_copy_trace_curl(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(trace) = self.storage_state.traces.get(idx) {
            cx.write_to_clipboard(ClipboardItem::new_string(trace.curl.clone()));
            self.storage_state.status_message = Some(tr!("storage.curl_copied"));
            cx.notify();
        }
    }

    /// Used by `RequestTab::render_url_bar` placeholder synchronization.
    pub fn storage_url_placeholder(&self) -> SharedString {
        if self.is_s3() {
            SharedString::from(self.s3_settings.provider.endpoint_placeholder())
        } else {
            SharedString::from(self.webdav_settings.preset.url_placeholder())
        }
    }

    /// Convenience helper for `storage_view.rs` to inspect the active S3 capability matrix.
    pub fn s3_capabilities(&self) -> s3::ProviderCapabilities {
        s3::capabilities(self.s3_settings.provider)
    }

    /// Convenience helper for checking R2/provider compatibility warning for the selected op.
    pub fn s3_compat_warning(&self) -> Option<SharedString> {
        s3::compatibility_warning_key(self.s3_settings.provider, self.s3_settings.operation)
            .map(|k| crate::i18n::into_shared(rust_i18n::t!(k)))
    }

    /// Non-blocking helper to display elapsed ticker text or idle state.
    pub fn storage_default_expiry_options() -> &'static [(u64, &'static str)] {
        &[(900, "15m"), (3600, "1h"), (86_400, "24h"), (604_800, "7d")]
    }

    /// Returns whether `url_bar` should allow pressing Enter to trigger a refresh/send.
    pub fn storage_primary_action(&mut self, cx: &mut Context<Self>) {
        if self.storage_state.busy {
            self.storage_cancel(cx);
            return;
        }
        match self.storage_state.mode {
            StorageMode::Explorer => self.storage_refresh(cx),
            StorageMode::Debug => self.storage_send_debug(cx),
        }
    }

    #[allow(dead_code)]
    pub fn storage_default_timeout() -> Duration {
        Duration::from_secs(STORAGE_TIMEOUT_SECS)
    }

    pub fn storage_set_presign_expiry(&mut self, secs: u64, cx: &mut Context<Self>) {
        self.storage_state.presign_expiry_secs = secs;
        self.storage_state.presigned_url = None;
        cx.notify();
    }

    pub fn storage_set_debug_tab(&mut self, tab: S3DebugTab, cx: &mut Context<Self>) {
        self.storage_state.s3_debug_tab = tab;
        cx.notify();
    }

    pub fn storage_set_dav_resp_view(&mut self, view: DavRespView, cx: &mut Context<Self>) {
        self.storage_state.dav_resp_view = view;
        cx.notify();
    }

    pub fn storage_toggle_conn(&mut self, cx: &mut Context<Self>) {
        self.storage_state.conn_expanded = !self.storage_state.conn_expanded;
        cx.notify();
    }

    pub fn storage_toggle_trace(&mut self, cx: &mut Context<Self>) {
        self.storage_state.trace_open = !self.storage_state.trace_open;
        cx.notify();
    }

    pub fn storage_select_entry(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.storage_state.selected_entry = Some(idx);
        self.storage_state.preview_text = None;
        self.storage_state.presigned_url = None;
        cx.notify();
    }

    pub fn storage_select_trace(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.storage_state.selected_trace = Some(idx);
        cx.notify();
    }

    pub fn storage_set_s3_path_style(&mut self, path_style: bool, cx: &mut Context<Self>) {
        self.s3_settings.path_style = path_style;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_s3_bucket_scoped(&mut self, scoped: bool, cx: &mut Context<Self>) {
        self.s3_settings.bucket_scoped = scoped;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_s3_op(&mut self, op: S3Operation, cx: &mut Context<Self>) {
        self.s3_settings.operation = op;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_dav_auth(&mut self, auth: WebDavAuthMode, cx: &mut Context<Self>) {
        self.webdav_settings.auth_mode = auth;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_dav_method(&mut self, method: WebDavMethod, cx: &mut Context<Self>) {
        self.webdav_settings.method = method;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_set_dav_depth(&mut self, depth: WebDavDepth, cx: &mut Context<Self>) {
        self.webdav_settings.depth = depth;
        self.mark_dirty(cx);
        cx.notify();
    }

    pub fn storage_create_folder_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inp) = self.storage_state.mkdir_input.clone() else {
            return;
        };
        let name = inp.read(cx).value().to_string();
        if name.trim().is_empty() {
            return;
        }
        inp.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.storage_create_folder(name, cx);
    }

    pub fn storage_public_url_for_selected(&self, cx: &Context<Self>) -> Option<String> {
        let entry = self.storage_state.selected_item()?;
        if entry.is_dir {
            return None;
        }
        let resolved = self.resolve_draft_for_storage(cx);
        build_public_url(&resolved.s3.public_base_url, &entry.path)
    }
}

fn dirs_default() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
