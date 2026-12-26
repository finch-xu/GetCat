//! 响应 Body 的 JSONPath 过滤与「提取为变量」。
//!
//! 只对整段在内存里、走编辑器档（A 档）的 JSON 响应生效：B/C 档几十 MB 起步，每次按键
//! 都整段解析不现实，界面上直接说明不可用。解析结果按响应缓存，改表达式只重跑查询。

use std::sync::Arc;

use getcat_core::body::tier::ViewTier;
use getcat_core::detect::ContentKind;
use getcat_core::jsonpath;
use getcat_core::jsonpath::Value;
use getcat_core::model::{PostOp, PostOpKind, ResponseSource, VarScope};
use getcat_core::ops::OpSkip;
use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, SharedString, Subscription, Window};

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::response::ResponseState;
use crate::state::variables;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterStatus {
    /// 表达式为空：正文照常显示。
    Off,
    /// 有结果，正文区换成过滤结果。
    Matches(usize),
    /// 表达式不合法。
    Error(SharedString),
    /// 当前响应不能过滤（不是 JSON、太大、解析失败）。
    Unavailable(SharedString),
}

pub struct ResponseFilter {
    pub input: Option<Entity<InputState>>,
    /// Read-only editor for matched JSONPath results; created lazily on first match.
    pub output: Option<Entity<EditorState>>,
    pub status: FilterStatus,
    /// 当前响应解析出的 JSON；`None` 表示还没解析（或响应换了）。
    source: Option<Result<Arc<Value>, SharedString>>,
    /// Set when `dehydrate()` drops a materialized `output` editor so reactivation re-runs the
    /// filter once instead of looping on `Error` / `Unavailable` states where `output` is `None`.
    pub(crate) dehydrated: bool,
    _input_sub: Option<Subscription>,
}

impl ResponseFilter {
    pub fn new() -> Self {
        Self {
            input: None,
            output: None,
            status: FilterStatus::Off,
            source: None,
            dehydrated: false,
            _input_sub: None,
        }
    }

    pub fn expression(&self, cx: &gpui_kit::App) -> String {
        self.input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default()
    }

    /// Drops cached parsed JSON and the output editor (used on background tab dehydration).
    pub fn dehydrate(&mut self) {
        self.source = None;
        if self.output.take().is_some() {
            self.dehydrated = true;
        }
    }

    /// 能直接写成后置操作取值路径的表达式。
    pub fn simple_path(&self, cx: &gpui_kit::App) -> Option<String> {
        match self.status {
            FilterStatus::Matches(_) => jsonpath::to_simple_path(&self.expression(cx)),
            _ => None,
        }
    }
}

impl RequestTab {
    pub(crate) fn ensure_filter_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.filter.input {
            return input.clone();
        }
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("response.filter_placeholder")));
        self.filter._input_sub = Some(cx.subscribe_in(&input, window, Self::on_filter_event));
        self.filter.input = Some(input.clone());
        input
    }

    pub(crate) fn ensure_filter_output(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        if let Some(output) = &self.filter.output {
            return output.clone();
        }
        let output = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
        });
        self.filter.output = Some(output.clone());
        output
    }

    pub(crate) fn on_filter_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.apply_response_filter(window, cx);
        }
    }

    /// 新响应到达 / 清空时：丢掉缓存的解析结果，已有表达式对新响应重跑。
    pub(crate) fn reset_filter_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.source = None;
        self.filter.dehydrated = false;
        self.apply_response_filter(window, cx);
    }

    #[cfg(test)]
    pub fn set_response_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_filter_input(window, cx);
        input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.apply_response_filter(window, cx);
    }

    pub(crate) fn apply_response_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.dehydrated = false;
        let expr = self.filter.expression(cx);
        if expr.is_empty() {
            self.filter.source = None;
            self.filter.output = None;
            if self.filter.status == FilterStatus::Off {
                return;
            }
            self.filter.status = FilterStatus::Off;
            cx.notify();
            return;
        }
        let status = match self.filter_source() {
            Err(reason) => {
                self.filter.output = None;
                FilterStatus::Unavailable(reason)
            }
            Ok(value) => match jsonpath::query(&value, &expr) {
                Ok(matches) => {
                    let text = jsonpath::render(&matches);
                    let output = self.ensure_filter_output(window, cx);
                    output.update(cx, |e, cx| e.set_value(text, window, cx));
                    FilterStatus::Matches(matches.len())
                }
                Err(e) => {
                    self.filter.output = None;
                    FilterStatus::Error(tr!("response.filter_error", error = e))
                }
            },
        };
        if status != self.filter.status {
            self.filter.status = status;
        }
        cx.notify();
    }

    fn filter_source(&mut self) -> Result<Arc<Value>, SharedString> {
        if let Some(cached) = &self.filter.source {
            return cached.clone();
        }
        let parsed = match &self.response {
            ResponseState::Done { body, view, .. }
                if view.kind == ContentKind::Json && view.sse.is_none() =>
            {
                if let Some(doc) = view.raw.as_ref() {
                    if doc.tier == ViewTier::Editor {
                        jsonpath::parse_document(doc.doc.text())
                            .map(Arc::new)
                            .ok_or_else(|| tr!("response.filter_invalid_json"))
                    } else {
                        Err(tr!("response.filter_too_large"))
                    }
                } else if let Some(bytes) = body.memory()
                    && bytes.len() <= getcat_core::body::tier::EDITOR_MAX_BYTES
                {
                    let lines = bytes.iter().filter(|&&b| b == b'\n').count() + 1;
                    if getcat_core::body::tier::select_tier(bytes.len(), lines) == ViewTier::Editor
                    {
                        match std::str::from_utf8(bytes) {
                            Ok(text) => jsonpath::parse_document(text)
                                .map(Arc::new)
                                .ok_or_else(|| tr!("response.filter_invalid_json")),
                            Err(_) => Err(tr!("response.filter_invalid_json")),
                        }
                    } else {
                        Err(tr!("response.filter_too_large"))
                    }
                } else {
                    Err(tr!("response.filter_too_large"))
                }
            }
            ResponseState::Done { .. } => Err(tr!("response.filter_not_json")),
            _ => Err(tr!("response.filter_no_response")),
        };
        // 响应每次变化（到达、清空）都会 reset_filter_source，缓存不会跨响应
        self.filter.source = Some(parsed.clone());
        parsed
    }

    /// Evaluates the current simple JSONPath against the cached response JSON and returns
    /// `(simple_path, scalar_value)` using the exact same serialization as post-op extraction.
    pub fn current_filter_extract_preview(
        &mut self,
        cx: &gpui_kit::App,
    ) -> Option<(String, String)> {
        let path = self.filter.simple_path(cx)?;
        let root = self.filter_source().ok()?;
        let value = getcat_core::ops::json_path::get(&root, &path)
            .map(getcat_core::ops::json_path::value_to_string)?;
        Some((path, value))
    }

    /// Writes an extracted value immediately into `scope` without re-sending the request.
    /// Never silently widens the scope: returns `Err(OpSkip::...)` when the target scope is
    /// unavailable (no active environment or request not in a folder).
    pub fn write_extracted_variable_now(
        &self,
        name: &str,
        value: &str,
        scope: VarScope,
        cx: &mut gpui_kit::App,
    ) -> Result<(), OpSkip> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(());
        }
        let env_id = self.effective_environment(cx);
        let folder = self.saved_folder;
        match scope {
            VarScope::Environment if env_id.is_none() => return Err(OpSkip::NoActiveEnvironment),
            VarScope::Folder if folder.is_none() => return Err(OpSkip::NoFolder),
            _ => {}
        }
        let key = name.to_string();
        let val = value.to_string();
        variables::update(cx, |sets| {
            let _ = sets.set_var_for_env(scope, folder, env_id, &key, &val);
        });
        Ok(())
    }

    /// 把当前过滤表达式追加成一条「提取」后置操作；表达式不能落进简单路径或变量名为空时返回 false。
    pub fn extract_filter_as_variable(
        &mut self,
        name: &str,
        scope: VarScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = name.trim();
        let Some(path) = self.filter.simple_path(cx) else {
            return false;
        };
        if name.is_empty() {
            return false;
        }
        let mut ops = self.post_ops.read(cx).post_ops(cx);
        ops.push(PostOp {
            enabled: true,
            kind: PostOpKind::Extract {
                scope,
                key: name.to_string(),
                source: ResponseSource::JsonPath { path },
            },
        });
        self.post_ops
            .update(cx, |t, cx| t.set_post_ops(&ops, window, cx));
        self.mark_dirty(cx);
        true
    }
}
