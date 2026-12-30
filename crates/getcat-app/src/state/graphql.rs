//! GraphQL 请求体的会话状态：schema 加载状态与编辑器补全。
//!
//! schema 只在会话内有效（不落盘）：服务端 schema 随部署变化，缓存旧的反而误导。
//! 补全提供者与 Tab 共享一个 `Rc<RefCell<…>>` 槽，schema 加载完成后写进去，编辑器下一次
//! 触发补全就能用上，不需要重建编辑器。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use getcat_core::graphql::subscription::{self, GqlSubEvent, GqlSubProtocol, GqlSubRequest};
use getcat_core::graphql::{self, GraphQlOpKind, Schema};
use getcat_core::model::{Method, RequestKind};
use gpui_kit::component::input::{CompletionProvider, InputEvent, InputState, Rope, RopeExt};
use gpui_kit::{App, AppContext as _, Context, Entity, ScrollHandle, SharedString, Task, Window};
use gpui_tokio::Tokio;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Documentation, TextEdit,
};
use tokio::sync::mpsc;

use crate::i18n::tr;
use crate::state::request_tab::{
    BodyMode, HistoryContext, RequestSection, RequestTab, bump_activity_pulse,
    push_protocol_history,
};
use crate::state::settings;

/// 共享的 schema 槽。
pub type SchemaSlot = Rc<RefCell<Option<Rc<Schema>>>>;

#[derive(Debug, Clone, Default)]
pub enum SchemaStatus {
    #[default]
    Idle,
    Loading,
    Ready {
        types: usize,
    },
    Failed(String),
}

/// 光标处的补全项：替换当前正在输入的字段名前缀。
pub fn completion_items(schema: &Schema, rope: &Rope, offset: usize) -> Vec<CompletionItem> {
    let text = rope.to_string();
    let c = graphql::complete(schema, &text, offset);
    let end = offset.min(text.len());
    let range = lsp_types::Range {
        start: rope.offset_to_position(c.prefix_start),
        end: rope.offset_to_position(end),
    };
    c.items
        .into_iter()
        .map(|item| CompletionItem {
            label: item.name.clone(),
            kind: Some(CompletionItemKind::FIELD),
            detail: Some(item.detail),
            documentation: item.description.map(Documentation::String),
            filter_text: Some(item.name.clone()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: item.name,
            })),
            ..Default::default()
        })
        .collect()
}

pub struct GraphQlCompletions {
    pub schema: SchemaSlot,
}

impl CompletionProvider for GraphQlCompletions {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let items = match self.schema.borrow().as_ref() {
            Some(schema) => completion_items(schema, rope, offset),
            None => Vec::new(),
        };
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    /// 输入名字字符、`{` 或空白后都尝试补全；没有 schema 时直接不触发。
    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _: &mut App) -> bool {
        self.schema.borrow().is_some()
            && new_text
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '{')
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GqlSubPhase {
    #[default]
    Idle,
    Connecting,
    Active,
    Completed,
    Failed(SharedString),
}

impl GqlSubPhase {
    pub fn is_active(&self) -> bool {
        matches!(self, GqlSubPhase::Connecting | GqlSubPhase::Active)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GqlSubItemKind {
    Data,
    Error,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GqlSubItem {
    pub kind: GqlSubItemKind,
    pub text: String,
    pub at_ms: u64,
}

#[derive(Default)]
pub struct GqlSubState {
    pub phase: GqlSubPhase,
    pub items: Vec<GqlSubItem>,
    pub scroll: ScrollHandle,
    stop_tx: Option<mpsc::Sender<()>>,
    task: Option<Task<()>>,
    history_ctx: Option<HistoryContext>,
    started_at: Option<Instant>,
    generation: u64,
}

impl GqlSubState {
    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.try_send(());
        }
        self.task = None;
        self.history_ctx = None;
        self.started_at = None;
        self.phase = GqlSubPhase::Idle;
        self.items.clear();
    }
}

impl RequestTab {
    /// Quick preset from the protocol menu: sets HTTP `POST` + GraphQL Body and opens Body tab.
    pub fn apply_graphql_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_kind(RequestKind::Http, window, cx);
        self.set_method(Method::Post, cx);
        self.body_mode = BodyMode::GraphQl;
        self.request_section = RequestSection::Body;
        self.sync_url_placeholder(window, cx);
        self.mark_dirty(cx);
    }

    pub fn ensure_gql_operation_name(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(inp) = &self.gql_operation_name {
            return inp.clone();
        }
        let inp = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("request.graphql_operation_placeholder"))
        });
        self.gql_operation_name_sub =
            Some(
                cx.subscribe_in(&inp, window, |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.mark_dirty(cx);
                    }
                }),
            );
        self.gql_operation_name = Some(inp.clone());
        inp
    }

    pub(super) fn sync_graphql_placeholders(&self, window: &mut Window, cx: &mut App) {
        if let Some(inp) = &self.gql_operation_name {
            inp.update(cx, |s, cx| {
                s.set_placeholder(tr!("request.graphql_operation_placeholder"), window, cx)
            });
        }
    }

    pub fn is_graphql_subscription(&self, cx: &App) -> bool {
        if self.kind != RequestKind::Http || self.body_mode != BodyMode::GraphQl {
            return false;
        }
        let query = self
            .gql_query
            .as_ref()
            .map(|e| e.read(cx).text().to_string())
            .unwrap_or_default();
        let op = self
            .gql_operation_name
            .as_ref()
            .map(|e| e.read(cx).value().to_string())
            .unwrap_or_default();
        graphql::active_operation_kind(&query, &op) == GraphQlOpKind::Subscription
    }

    pub fn gql_subscribe(&mut self, cx: &mut Context<Self>) {
        if self.gql_sub.phase.is_active() {
            self.gql_sub_stop(cx);
            return;
        }
        let history_ctx = self.snapshot_history_context(cx);
        let (resolved, _) = self.resolve_effective_draft(self.draft(cx), cx);
        let getcat_core::model::BodyKind::GraphQl {
            query,
            variables,
            operation_name,
        } = &resolved.body
        else {
            return;
        };
        let query = query.clone();
        let operation_name = operation_name.clone();
        let vars_val = if variables.trim().is_empty() {
            None
        } else {
            let stripped = getcat_core::body::jsonc::strip_json_comments(variables);
            match serde_json::from_str::<serde_json::Value>(&stripped) {
                Ok(v) if v.is_object() => Some(v),
                Ok(serde_json::Value::Null) => None,
                Ok(_) => {
                    self.gql_sub.phase = GqlSubPhase::Failed(tr!("error.kind.graphql_variables"));
                    cx.notify();
                    return;
                }
                Err(e) => {
                    self.gql_sub.phase = GqlSubPhase::Failed(e.to_string().into());
                    cx.notify();
                    return;
                }
            }
        };
        let headers = getcat_core::http::prepare(&resolved)
            .map(|r| r.headers)
            .unwrap_or_else(|_| {
                resolved
                    .headers
                    .iter()
                    .filter(|h| h.enabled && !h.key.trim().is_empty())
                    .map(|h| (h.key.clone(), h.value.clone()))
                    .collect()
            });
        let req_settings = settings::current(cx).request.clone();
        let proxy = crate::bridge::resolved_proxy(cx);
        let timeout = match req_settings.timeout_secs {
            0 => Duration::from_secs(30),
            s => Duration::from_secs(s),
        };
        let req = GqlSubRequest {
            url: resolved.url,
            headers,
            query,
            variables: vars_val,
            operation_name: (!operation_name.trim().is_empty()).then_some(operation_name.clone()),
            connection_init_payload: None,
            protocol: GqlSubProtocol::GraphqlTransportWs,
            verify_tls: resolved
                .options
                .verify_tls
                .unwrap_or(req_settings.verify_tls),
            timeout,
            proxy,
            custom_ca_certs: req_settings.custom_ca_certs,
            client_certs: req_settings.client_certs,
        };

        let detail = if operation_name.trim().is_empty() {
            "subscription".to_string()
        } else {
            format!("sub: {}", operation_name.trim())
        };
        let started = Instant::now();
        self.gql_sub.generation = self.gql_sub.generation.wrapping_add(1);
        let generation = self.gql_sub.generation;
        self.gql_sub.items.clear();
        self.gql_sub.phase = GqlSubPhase::Connecting;
        self.gql_sub.history_ctx = Some(history_ctx);
        self.gql_sub.started_at = Some(started);
        bump_activity_pulse(cx);

        let task = Tokio::spawn(cx, subscription::subscribe(req));
        self.gql_sub.task = Some(cx.spawn(async move |this, cx| {
            let session = match task.await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| {
                        if t.gql_sub.generation == generation {
                            if let Some(ctx) = t.gql_sub.history_ctx.take() {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(msg.to_string()),
                                    cx,
                                );
                            }
                            t.gql_sub.started_at = None;
                            t.gql_sub.phase = GqlSubPhase::Failed(msg);
                            bump_activity_pulse(cx);
                            cx.notify();
                        }
                    });
                    return;
                }
                Err(e) => {
                    let msg: SharedString = e.to_string().into();
                    let _ = this.update(cx, |t, cx| {
                        if t.gql_sub.generation == generation {
                            if let Some(ctx) = t.gql_sub.history_ctx.take() {
                                push_protocol_history(
                                    ctx,
                                    None,
                                    None,
                                    Some(detail),
                                    started.elapsed().as_millis() as u64,
                                    None,
                                    Some(msg.to_string()),
                                    cx,
                                );
                            }
                            t.gql_sub.started_at = None;
                            t.gql_sub.phase = GqlSubPhase::Failed(msg);
                            bump_activity_pulse(cx);
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let subscription::GqlSubSession {
                stop_tx,
                mut events,
            } = session;
            let ok = this
                .update(cx, |t, _| {
                    if t.gql_sub.generation != generation {
                        return false;
                    }
                    t.gql_sub.stop_tx = Some(stop_tx);
                    true
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
            while let Some(ev) = events.recv().await {
                let keep = this
                    .update(cx, |t, cx| {
                        if t.gql_sub.generation != generation {
                            return false;
                        }
                        match ev {
                            GqlSubEvent::Connected => {
                                if let Some(ctx) = t.gql_sub.history_ctx.take() {
                                    push_protocol_history(
                                        ctx,
                                        None,
                                        Some("Connected".into()),
                                        Some(detail.clone()),
                                        started.elapsed().as_millis() as u64,
                                        None,
                                        None,
                                        cx,
                                    );
                                }
                                t.gql_sub.phase = GqlSubPhase::Active;
                                bump_activity_pulse(cx);
                            }
                            GqlSubEvent::Next { data_json, at_ms } => {
                                t.gql_sub.items.push(GqlSubItem {
                                    kind: GqlSubItemKind::Data,
                                    text: data_json,
                                    at_ms,
                                });
                            }
                            GqlSubEvent::Error { message, at_ms } => {
                                t.gql_sub.items.push(GqlSubItem {
                                    kind: GqlSubItemKind::Error,
                                    text: message,
                                    at_ms,
                                });
                            }
                            GqlSubEvent::Complete { at_ms } => {
                                t.gql_sub.items.push(GqlSubItem {
                                    kind: GqlSubItemKind::System,
                                    text: "Subscription completed".to_string(),
                                    at_ms,
                                });
                                t.gql_sub.stop_tx = None;
                                t.gql_sub.phase = GqlSubPhase::Completed;
                                bump_activity_pulse(cx);
                            }
                            GqlSubEvent::Closed { reason } => {
                                t.gql_sub.stop_tx = None;
                                if t.gql_sub.phase.is_active() {
                                    t.gql_sub.phase = GqlSubPhase::Completed;
                                    if !reason.is_empty() {
                                        t.gql_sub.items.push(GqlSubItem {
                                            kind: GqlSubItemKind::System,
                                            text: reason,
                                            at_ms: 0,
                                        });
                                    }
                                    bump_activity_pulse(cx);
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        }));
        cx.notify();
    }

    pub fn gql_sub_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(tx) = self.gql_sub.stop_tx.take() {
            let _ = tx.try_send(());
        }
        self.gql_sub.generation = self.gql_sub.generation.wrapping_add(1);
        self.gql_sub.task = None;
        self.gql_sub.history_ctx = None;
        self.gql_sub.started_at = None;
        self.gql_sub.phase = GqlSubPhase::Completed;
        bump_activity_pulse(cx);
        cx.notify();
    }

    pub fn gql_sub_clear(&mut self, cx: &mut Context<Self>) {
        self.gql_sub.reset();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        graphql::schema_from_response(
            br#"{"data":{"__schema":{"queryType":{"name":"Query"},"types":[
                {"kind":"OBJECT","name":"Query","fields":[
                    {"name":"user","args":[],"type":{"kind":"OBJECT","name":"User"}},
                    {"name":"users","args":[],"type":{"kind":"LIST","ofType":{"kind":"OBJECT","name":"User"}}}
                ]},
                {"kind":"OBJECT","name":"User","fields":[
                    {"name":"id","args":[],"type":{"kind":"SCALAR","name":"ID"}}
                ]}
            ]}}}"#,
        )
        .unwrap()
    }

    #[test]
    fn graphql_completion_items_replace_the_prefix() {
        let rope = Rope::from("query {\n  us");
        let items = completion_items(&schema(), &rope, rope.len());
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["user", "users"]);
        let Some(CompletionTextEdit::Edit(edit)) = &items[1].text_edit else {
            panic!("text edit")
        };
        assert_eq!(edit.range.start, lsp_types::Position::new(1, 2));
        assert_eq!(edit.range.end, lsp_types::Position::new(1, 4));
        assert_eq!(edit.new_text, "users");
        assert_eq!(items[1].detail.as_deref(), Some("[User]"));
    }
}
