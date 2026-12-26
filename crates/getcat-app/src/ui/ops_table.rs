//! 前后置操作表：与 [`crate::ui::kv_table`] 同款的"末尾常驻空行"表格，两种模式共用一个行结构。
//!
//! 前置模式一行 = 一条「设置变量」；后置模式的类型下拉决定这一行是提取还是断言、
//! 读响应的哪一部分。行内两个输入框的含义随类型变（见 `OpsTable::placeholders`）。

use std::rc::Rc;

use getcat_core::model::{
    AssertOp, PostOp, PostOpKind, PreOp, PreOpKind, ResponseSource, VarScope,
};
use gpui_kit::prelude::FluentBuilder as _;
// 显式导入而非 `use gpui_kit::*`：本文件含 `#[cfg(test)] mod tests`，通配符会引入 gpui 重导出的
// `#[test]` 属性宏并与标准库同名冲突。编译器报"找不到 X"时把 X 加进这里，不要改回通配符。
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, div,
};

use crate::i18n::{Locale, tr};
use crate::ui::kv_table::{TABLE_SIZE, row_aria_label};

pub enum OpsTableEvent {
    Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsMode {
    Pre,
    Post,
}

/// 后置行的类型；`ALL` 的顺序就是类型下拉的顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostRowKind {
    ExtractJson,
    ExtractHeader,
    ExtractCookie,
    ExtractStatus,
    ExtractDuration,
    ExtractBody,
    ExtractRegex,
    ExtractXPath,
    AssertStatus,
    AssertDuration,
    AssertHeader,
    AssertCookie,
    AssertJson,
    AssertBody,
    AssertRegex,
    AssertXPath,
}

impl PostRowKind {
    pub const ALL: [PostRowKind; 16] = [
        PostRowKind::ExtractJson,
        PostRowKind::ExtractHeader,
        PostRowKind::ExtractCookie,
        PostRowKind::ExtractStatus,
        PostRowKind::ExtractDuration,
        PostRowKind::ExtractBody,
        PostRowKind::ExtractRegex,
        PostRowKind::ExtractXPath,
        PostRowKind::AssertStatus,
        PostRowKind::AssertDuration,
        PostRowKind::AssertHeader,
        PostRowKind::AssertCookie,
        PostRowKind::AssertJson,
        PostRowKind::AssertBody,
        PostRowKind::AssertRegex,
        PostRowKind::AssertXPath,
    ];

    #[cfg(test)]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    #[cfg(test)]
    pub fn from_index(ix: usize) -> Self {
        Self::ALL
            .get(ix)
            .copied()
            .unwrap_or(PostRowKind::ExtractJson)
    }

    pub fn label(self) -> SharedString {
        match self {
            PostRowKind::ExtractJson => tr!("ops.kind_extract_json"),
            PostRowKind::ExtractHeader => tr!("ops.kind_extract_header"),
            PostRowKind::ExtractCookie => tr!("ops.kind_extract_cookie"),
            PostRowKind::ExtractStatus => tr!("ops.kind_extract_status"),
            PostRowKind::ExtractDuration => tr!("ops.kind_extract_duration"),
            PostRowKind::ExtractBody => tr!("ops.kind_extract_body"),
            PostRowKind::ExtractRegex => tr!("ops.kind_extract_regex"),
            PostRowKind::ExtractXPath => tr!("ops.kind_extract_xpath"),
            PostRowKind::AssertStatus => tr!("ops.kind_assert_status"),
            PostRowKind::AssertDuration => tr!("ops.kind_assert_duration"),
            PostRowKind::AssertHeader => tr!("ops.kind_assert_header"),
            PostRowKind::AssertCookie => tr!("ops.kind_assert_cookie"),
            PostRowKind::AssertJson => tr!("ops.kind_assert_json"),
            PostRowKind::AssertBody => tr!("ops.kind_assert_body"),
            PostRowKind::AssertRegex => tr!("ops.kind_assert_regex"),
            PostRowKind::AssertXPath => tr!("ops.kind_assert_xpath"),
        }
    }

    pub fn is_assert(self) -> bool {
        matches!(
            self,
            PostRowKind::AssertStatus
                | PostRowKind::AssertDuration
                | PostRowKind::AssertHeader
                | PostRowKind::AssertCookie
                | PostRowKind::AssertJson
                | PostRowKind::AssertBody
                | PostRowKind::AssertRegex
                | PostRowKind::AssertXPath
        )
    }

    /// Whether input A is meaningful (Status / Duration / BodyText have no source argument).
    fn has_source_arg(self) -> bool {
        !matches!(
            self,
            PostRowKind::ExtractStatus
                | PostRowKind::AssertStatus
                | PostRowKind::ExtractDuration
                | PostRowKind::AssertDuration
                | PostRowKind::ExtractBody
                | PostRowKind::AssertBody
        )
    }

    fn source_placeholder(self) -> SharedString {
        match self {
            PostRowKind::ExtractJson | PostRowKind::AssertJson => tr!("ops.path_placeholder"),
            PostRowKind::ExtractCookie | PostRowKind::AssertCookie => tr!("ops.cookie_placeholder"),
            PostRowKind::ExtractRegex | PostRowKind::AssertRegex => tr!("ops.regex_placeholder"),
            PostRowKind::ExtractXPath | PostRowKind::AssertXPath => tr!("ops.xpath_placeholder"),
            _ => tr!("ops.header_placeholder"),
        }
    }

    pub fn from_op(op: &PostOp) -> Self {
        match &op.kind {
            PostOpKind::Extract { source, .. } => match source {
                ResponseSource::JsonPath { .. } => PostRowKind::ExtractJson,
                ResponseSource::Header { .. } => PostRowKind::ExtractHeader,
                ResponseSource::Cookie { .. } => PostRowKind::ExtractCookie,
                ResponseSource::Status => PostRowKind::ExtractStatus,
                ResponseSource::DurationMs => PostRowKind::ExtractDuration,
                ResponseSource::BodyText => PostRowKind::ExtractBody,
                ResponseSource::Regex { .. } => PostRowKind::ExtractRegex,
                ResponseSource::XPath { .. } => PostRowKind::ExtractXPath,
            },
            PostOpKind::Assert { subject, .. } => match subject {
                ResponseSource::JsonPath { .. } => PostRowKind::AssertJson,
                ResponseSource::Header { .. } => PostRowKind::AssertHeader,
                ResponseSource::Cookie { .. } => PostRowKind::AssertCookie,
                ResponseSource::Status => PostRowKind::AssertStatus,
                ResponseSource::DurationMs => PostRowKind::AssertDuration,
                ResponseSource::BodyText => PostRowKind::AssertBody,
                ResponseSource::Regex { .. } => PostRowKind::AssertRegex,
                ResponseSource::XPath { .. } => PostRowKind::AssertXPath,
            },
        }
    }
}

pub fn scope_label(scope: VarScope) -> SharedString {
    match scope {
        VarScope::Global => tr!("ops.scope_global"),
        VarScope::Environment => tr!("ops.scope_environment"),
        VarScope::Folder => tr!("ops.scope_folder"),
    }
}

pub fn assert_op_label(op: AssertOp) -> SharedString {
    match op {
        AssertOp::Equals => tr!("ops.op_equals"),
        AssertOp::NotEquals => tr!("ops.op_not_equals"),
        AssertOp::Contains => tr!("ops.op_contains"),
        AssertOp::NotContains => tr!("ops.op_not_contains"),
        AssertOp::MatchesRegex => tr!("ops.op_matches_regex"),
        AssertOp::LessThan => tr!("ops.op_less_than"),
        AssertOp::LessThanOrEqual => tr!("ops.op_less_than_or_equal"),
        AssertOp::GreaterThan => tr!("ops.op_greater_than"),
        AssertOp::GreaterThanOrEqual => tr!("ops.op_greater_than_or_equal"),
        AssertOp::Exists => tr!("ops.op_exists"),
        AssertOp::JsonSchema => tr!("ops.op_json_schema"),
    }
}

/// 一条后置操作在行里的两个文本：`(参数 A, 参数 B)`。
pub fn row_texts(op: &PostOp) -> (String, String) {
    let source_text = |s: &ResponseSource| match s {
        ResponseSource::Status | ResponseSource::DurationMs | ResponseSource::BodyText => {
            String::new()
        }
        ResponseSource::Header { name } | ResponseSource::Cookie { name } => name.clone(),
        ResponseSource::JsonPath { path } | ResponseSource::XPath { path } => path.clone(),
        ResponseSource::Regex { pattern, .. } => pattern.clone(),
    };
    match &op.kind {
        PostOpKind::Extract { key, source, .. } => (source_text(source), key.clone()),
        PostOpKind::Assert {
            subject, expected, ..
        } => (source_text(subject), expected.clone()),
    }
}

fn source_of(kind: PostRowKind, a: &str, regex_group: usize) -> ResponseSource {
    match kind {
        PostRowKind::ExtractJson | PostRowKind::AssertJson => ResponseSource::JsonPath {
            path: a.to_string(),
        },
        PostRowKind::ExtractHeader | PostRowKind::AssertHeader => ResponseSource::Header {
            name: a.to_string(),
        },
        PostRowKind::ExtractCookie | PostRowKind::AssertCookie => ResponseSource::Cookie {
            name: a.to_string(),
        },
        PostRowKind::ExtractStatus | PostRowKind::AssertStatus => ResponseSource::Status,
        PostRowKind::ExtractDuration | PostRowKind::AssertDuration => ResponseSource::DurationMs,
        PostRowKind::ExtractBody | PostRowKind::AssertBody => ResponseSource::BodyText,
        PostRowKind::ExtractRegex | PostRowKind::AssertRegex => ResponseSource::Regex {
            pattern: a.to_string(),
            group: regex_group,
        },
        PostRowKind::ExtractXPath | PostRowKind::AssertXPath => ResponseSource::XPath {
            path: a.to_string(),
        },
    }
}

#[cfg(test)]
pub(crate) fn build_post_op(
    kind: PostRowKind,
    enabled: bool,
    a: &str,
    scope: VarScope,
    op: AssertOp,
    b: &str,
) -> PostOp {
    build_post_op_with_group(kind, enabled, a, scope, op, b, 0)
}

fn build_post_op_with_group(
    kind: PostRowKind,
    enabled: bool,
    a: &str,
    scope: VarScope,
    op: AssertOp,
    b: &str,
    regex_group: usize,
) -> PostOp {
    let kind = if kind.is_assert() {
        PostOpKind::Assert {
            subject: source_of(kind, a, regex_group),
            op,
            expected: b.to_string(),
        }
    } else {
        PostOpKind::Extract {
            scope,
            key: b.to_string(),
            source: source_of(kind, a, regex_group),
        }
    };
    PostOp { enabled, kind }
}

/// 一行里哪些输入框生效：`(参数 A, 参数 B)`。前置模式两个都生效；后置模式 Status 类型没有参数 A，
/// Exists 断言没有期望值。失效的输入框禁用但文字保留（切回来还在），判空与生成操作时当作空串。
fn active_inputs(mode: OpsMode, kind: PostRowKind, op: AssertOp) -> (bool, bool) {
    match mode {
        OpsMode::Pre => (true, true),
        OpsMode::Post => (
            kind.has_source_arg(),
            !(kind.is_assert() && op == AssertOp::Exists),
        ),
    }
}

struct OpsRow {
    enabled: bool,
    kind: PostRowKind,
    scope: VarScope,
    op: AssertOp,
    regex_group: usize,
    a: Entity<InputState>,
    b: Entity<InputState>,
    _subs: Vec<Subscription>,
}

type ScopeAvailabilityFn = Rc<dyn Fn(&App) -> (bool, bool)>;

pub struct OpsTable {
    mode: OpsMode,
    rows: Vec<OpsRow>,
    /// When true, defer creating the trailing editable empty row until the table is first
    /// rendered or populated with non-empty data.
    defer_empty_row: bool,
    /// Optional live callback returning `(has_active_env, has_folder)` so rows targeting an
    /// inactive scope show an upfront inline warning before sending.
    scope_availability: Option<ScopeAvailabilityFn>,
    /// Input placeholders are cached on each `InputState`; refresh them on locale switch.
    _locale_sub: Subscription,
}

impl EventEmitter<OpsTableEvent> for OpsTable {}

impl OpsTable {
    pub fn new(mode: OpsMode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new_empty(mode, window, cx);
        this.defer_empty_row = false;
        this.push_empty_row(window, cx);
        this
    }

    /// Creates an empty ops table with zero initial rows (`InputState` entities).
    ///
    /// The trailing editable empty row is materialized lazily on first render or when non-empty
    /// operations are loaded.
    pub fn new_empty(mode: OpsMode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let locale_sub = cx.observe_global_in::<Locale>(window, Self::refresh_locale);
        Self {
            mode,
            rows: Vec::new(),
            defer_empty_row: true,
            scope_availability: None,
            _locale_sub: locale_sub,
        }
    }

    pub fn scope_availability(mut self, f: impl Fn(&App) -> (bool, bool) + 'static) -> Self {
        self.scope_availability = Some(Rc::new(f));
        self
    }

    /// Refreshes cached input placeholders when the UI locale changes; dropdown labels are
    /// translated dynamically during render.
    fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for row in &self.rows {
            let (a_ph, b_ph) = self.placeholders(row.kind);
            row.a
                .update(cx, |s, cx| s.set_placeholder(a_ph, window, cx));
            row.b
                .update(cx, |s, cx| s.set_placeholder(b_ph, window, cx));
        }
        cx.notify();
    }

    // 私有构造器，逐个字段传参比临时建一个只用一次的参数结构体更直观。
    #[allow(clippy::too_many_arguments)]
    fn push_row(
        &mut self,
        enabled: bool,
        kind: PostRowKind,
        scope: VarScope,
        op: AssertOp,
        a: &str,
        b: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (a_ph, b_ph) = self.placeholders(kind);
        let a_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(a_ph)
                .default_value(a.to_string())
        });
        let b_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(b_ph)
                .default_value(b.to_string())
        });
        let subs = vec![
            cx.subscribe_in(&a_state, window, Self::on_input_event),
            cx.subscribe_in(&b_state, window, Self::on_input_event),
        ];
        self.rows.push(OpsRow {
            enabled,
            kind,
            scope,
            op,
            regex_group: 0,
            a: a_state,
            b: b_state,
            _subs: subs,
        });
    }

    fn placeholders(&self, kind: PostRowKind) -> (SharedString, SharedString) {
        match self.mode {
            OpsMode::Pre => (
                tr!("ops.variable_placeholder"),
                tr!("ops.value_placeholder"),
            ),
            OpsMode::Post => (
                kind.source_placeholder(),
                if kind.is_assert() {
                    tr!("ops.expected_placeholder")
                } else {
                    tr!("ops.variable_placeholder")
                },
            ),
        }
    }

    fn push_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_row(
            true,
            PostRowKind::ExtractJson,
            VarScope::Global,
            AssertOp::Equals,
            "",
            "",
            window,
            cx,
        );
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, InputEvent::Change) {
            self.ensure_trailing_empty_row(window, cx);
            cx.emit(OpsTableEvent::Changed);
        }
    }

    /// 一行参与生成操作的两个文本 `(参数 A, 参数 B)`：失效的输入框当作空串。
    fn active_texts(&self, r: &OpsRow, cx: &App) -> (SharedString, SharedString) {
        let (a_on, b_on) = active_inputs(self.mode, r.kind, r.op);
        let text = |on: bool, input: &Entity<InputState>| {
            if on {
                input.read(cx).value()
            } else {
                SharedString::default()
            }
        };
        (text(a_on, &r.a), text(b_on, &r.b))
    }

    /// 生效的输入框全空即为空行（后置行一个生效输入框都没有时也算空，不产出操作）。
    fn row_is_empty(&self, r: &OpsRow, cx: &App) -> bool {
        let (a, b) = self.active_texts(r, cx);
        a.is_empty() && b.is_empty()
    }

    fn row_is_empty_at(&self, ix: usize, cx: &App) -> bool {
        self.rows.get(ix).is_none_or(|r| self.row_is_empty(r, cx))
    }

    /// 下拉改完之后调用。改动前或改动后这一行不为空，才可能影响 `pre_ops` / `post_ops`，
    /// 这时才发 `Changed`：空行上挑下拉不该把页签标成已修改。
    /// 下拉可能让失效输入框里保留的文字重新生效，末尾行因此变成非空时要补新的空行。
    fn after_row_select_change(
        &mut self,
        ix: usize,
        was_empty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now_empty = self.row_is_empty_at(ix, cx);
        self.ensure_trailing_empty_row(window, cx);
        if !(was_empty && now_empty) {
            cx.emit(OpsTableEvent::Changed);
        }
        cx.notify();
    }

    fn ensure_trailing_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.defer_empty_row = false;
        let last_is_empty = self
            .rows
            .last()
            .map(|r| self.row_is_empty(r, cx))
            .unwrap_or(false);
        if !last_is_empty {
            self.push_empty_row(window, cx);
            cx.notify();
        }
    }

    pub fn set_row_kind(
        &mut self,
        ix: usize,
        kind: PostRowKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (a_ph, b_ph) = self.placeholders(kind);
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        if row.kind == kind {
            return;
        }
        let was_empty = self.row_is_empty(row, cx);
        let row = &mut self.rows[ix];
        row.kind = kind;
        row.a
            .update(cx, |s, cx| s.set_placeholder(a_ph, window, cx));
        row.b
            .update(cx, |s, cx| s.set_placeholder(b_ph, window, cx));
        self.after_row_select_change(ix, was_empty, window, cx);
    }

    pub fn set_row_scope(
        &mut self,
        ix: usize,
        scope: VarScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        if row.scope == scope {
            return;
        }
        let was_empty = self.row_is_empty(row, cx);
        self.rows[ix].scope = scope;
        self.after_row_select_change(ix, was_empty, window, cx);
    }

    pub fn set_row_op(
        &mut self,
        ix: usize,
        op: AssertOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        if row.op == op {
            return;
        }
        // 算子决定期望值输入框是否生效（Exists），可能改变这一行是否为空
        let was_empty = self.row_is_empty(row, cx);
        self.rows[ix].op = op;
        self.after_row_select_change(ix, was_empty, window, cx);
    }

    /// 删掉空行不影响操作列表，不发 `Changed`。
    pub(crate) fn remove_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_empty = self.row_is_empty_at(ix, cx);
        if ix < self.rows.len() {
            self.rows.remove(ix);
        }
        self.ensure_trailing_empty_row(window, cx);
        if !was_empty {
            cx.emit(OpsTableEvent::Changed);
        }
        cx.notify();
    }

    /// 启用状态不影响判空；空行不进操作列表，勾选它不发 `Changed`。
    fn toggle_row(&mut self, ix: usize, checked: bool, cx: &mut Context<Self>) {
        let Some(r) = self.rows.get_mut(ix) else {
            return;
        };
        r.enabled = checked;
        if !self.row_is_empty_at(ix, cx) {
            cx.emit(OpsTableEvent::Changed);
        }
        cx.notify();
    }

    pub fn pre_ops(&self, cx: &App) -> Vec<PreOp> {
        self.rows
            .iter()
            .filter(|r| !self.row_is_empty(r, cx))
            .map(|r| {
                let (key, value) = self.active_texts(r, cx);
                PreOp {
                    enabled: r.enabled,
                    kind: PreOpKind::SetVariable {
                        scope: r.scope,
                        key: key.to_string(),
                        value: value.to_string(),
                    },
                }
            })
            .collect()
    }

    /// 程序化载入（不发 `Changed`）；末尾补空行。
    pub fn set_pre_ops(&mut self, ops: &[PreOp], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        for op in ops {
            // 目前只有「设置变量」一种；以后加种类时这里按 kind 分派
            let PreOpKind::SetVariable { scope, key, value } = &op.kind;
            self.push_row(
                op.enabled,
                PostRowKind::ExtractJson,
                *scope,
                AssertOp::Equals,
                key,
                value,
                window,
                cx,
            );
        }
        if !ops.is_empty() || !self.defer_empty_row {
            self.defer_empty_row = false;
            self.push_empty_row(window, cx);
        }
        cx.notify();
    }

    pub fn post_ops(&self, cx: &App) -> Vec<PostOp> {
        self.rows
            .iter()
            .filter(|r| !self.row_is_empty(r, cx))
            .map(|r| {
                let (a, b) = self.active_texts(r, cx);
                build_post_op_with_group(r.kind, r.enabled, &a, r.scope, r.op, &b, r.regex_group)
            })
            .collect()
    }

    /// 程序化载入（不发 `Changed`）；末尾补空行。
    pub fn set_post_ops(&mut self, ops: &[PostOp], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        for op in ops {
            let kind = PostRowKind::from_op(op);
            let (scope, aop, regex_group) = match &op.kind {
                PostOpKind::Extract { scope, source, .. } => {
                    let grp = match source {
                        ResponseSource::Regex { group, .. } => *group,
                        _ => 0,
                    };
                    (*scope, AssertOp::Equals, grp)
                }
                PostOpKind::Assert { subject, op, .. } => {
                    let grp = match subject {
                        ResponseSource::Regex { group, .. } => *group,
                        _ => 0,
                    };
                    (VarScope::Global, *op, grp)
                }
            };
            let (a, b) = row_texts(op);
            self.push_row(op.enabled, kind, scope, aop, &a, &b, window, cx);
            if let Some(last) = self.rows.last_mut() {
                last.regex_group = regex_group;
            }
        }
        if !ops.is_empty() || !self.defer_empty_row {
            self.defer_empty_row = false;
            self.push_empty_row(window, cx);
        }
        cx.notify();
    }

    /// 启用且非空的行数（页签角标）。
    pub fn count(&self, cx: &App) -> usize {
        self.rows
            .iter()
            .filter(|r| r.enabled && !self.row_is_empty(r, cx))
            .count()
    }

    #[cfg(test)]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub fn row_a_input(&self, ix: usize) -> Entity<InputState> {
        self.rows[ix].a.clone()
    }

    #[cfg(test)]
    pub fn row_b_input(&self, ix: usize) -> Entity<InputState> {
        self.rows[ix].b.clone()
    }
}

impl OpsTable {
    // 返回 AnyElement 而不是 impl IntoElement：2024 edition 的 impl Trait 会捕获 `cx` 的
    // 生命周期，在 `rows.iter().map(...)` 里逐行调用时借用检查过不去。
    fn render_row(&self, ix: usize, row: &OpsRow, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.mode;
        let kind = row.kind;
        let hover_bg = cx.theme().table_hover;
        let is_assert_row = mode == OpsMode::Post && kind.is_assert();
        let (a_on, b_on) = active_inputs(mode, kind, row.op);
        let (a_disabled, b_disabled) = (!a_on, !b_on);
        let (a_ph, b_ph) = self.placeholders(kind);
        h_flex()
            .id(("ops-row", ix))
            .w_full()
            .h(TABLE_SIZE.table_row_height())
            .flex_none()
            .gap_1()
            .px_1()
            .border_b_1()
            .border_color(cx.theme().table_row_border)
            .hover(|d| d.bg(hover_bg))
            .child(
                // Checkbox 只有可见 label 会进入 a11y 树（tooltip 不算），外面包一个带名字的组
                div()
                    .id(("ops-enabled-cell", ix))
                    .role(Role::Group)
                    .aria_label(row_aria_label(ix, &tr!("kv.enabled")))
                    .w_8()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Checkbox::new(("ops-enabled", ix))
                            .checked(row.enabled)
                            .tooltip(row_aria_label(ix, &tr!("kv.enabled")))
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                this.toggle_row(ix, *checked, cx)
                            })),
                    ),
            )
            .when(mode == OpsMode::Post, |h| {
                let label = row_aria_label(ix, &tr!("ops.kind_aria"));
                let me = cx.entity().downgrade();
                let current_kind = kind;
                h.child(
                    div()
                        .id(("ops-kind", ix))
                        .role(Role::Group)
                        .aria_label(label.clone())
                        .w_40()
                        .flex_none()
                        .child(
                            Button::new(("ops-kind-btn", ix))
                                .outline()
                                .small()
                                .w_full()
                                .label(current_kind.label())
                                .dropdown_caret(true)
                                .accessibility_label(label)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for option in PostRowKind::ALL {
                                        let me = me.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(option.label())
                                                .checked(option == current_kind)
                                                .on_click(move |_, window, cx| {
                                                    if let Some(me) = me.upgrade() {
                                                        me.update(cx, |this, cx| {
                                                            this.set_row_kind(
                                                                ix, option, window, cx,
                                                            );
                                                        });
                                                    }
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        ),
                )
            })
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&row.a)
                        .small()
                        .appearance(false)
                        .w_full()
                        .disabled(a_disabled)
                        .aria_label(row_aria_label(ix, &a_ph)),
                ),
            )
            .child({
                let label = row_aria_label(
                    ix,
                    &if is_assert_row {
                        tr!("ops.assert_op_aria")
                    } else {
                        tr!("ops.scope_aria")
                    },
                );
                let me = cx.entity().downgrade();
                let picker: AnyElement = if is_assert_row {
                    let current_op = row.op;
                    Button::new(("ops-op-btn", ix))
                        .outline()
                        .small()
                        .w_full()
                        .label(assert_op_label(current_op))
                        .dropdown_caret(true)
                        .accessibility_label(label.clone())
                        .dropdown_menu(move |mut menu, _, _| {
                            for option in AssertOp::ALL {
                                let me = me.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(assert_op_label(option))
                                        .checked(option == current_op)
                                        .on_click(move |_, window, cx| {
                                            if let Some(me) = me.upgrade() {
                                                me.update(cx, |this, cx| {
                                                    this.set_row_op(ix, option, window, cx);
                                                });
                                            }
                                        }),
                                );
                            }
                            menu
                        })
                        .into_any_element()
                } else {
                    let current_scope = row.scope;
                    Button::new(("ops-scope-btn", ix))
                        .outline()
                        .small()
                        .w_full()
                        .label(scope_label(current_scope))
                        .dropdown_caret(true)
                        .accessibility_label(label.clone())
                        .dropdown_menu(move |mut menu, _, _| {
                            for option in VarScope::ALL {
                                let me = me.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(scope_label(option))
                                        .checked(option == current_scope)
                                        .on_click(move |_, window, cx| {
                                            if let Some(me) = me.upgrade() {
                                                me.update(cx, |this, cx| {
                                                    this.set_row_scope(ix, option, window, cx);
                                                });
                                            }
                                        }),
                                );
                            }
                            menu
                        })
                        .into_any_element()
                };
                div()
                    .id(("ops-scope-or-op", ix))
                    .role(Role::Group)
                    .aria_label(label)
                    .w_32()
                    .flex_none()
                    .child(picker)
            })
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&row.b)
                        .small()
                        .appearance(false)
                        .w_full()
                        .disabled(b_disabled)
                        .aria_label(row_aria_label(ix, &b_ph)),
                ),
            )
            .child(
                div()
                    .w_8()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child({
                        let label = row_aria_label(ix, &tr!("kv.remove"));
                        Button::new(("ops-remove", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            // 纯图标按钮：可访问名称取 accessibility_label.or(label)，
                            // 不会退回 tooltip，必须显式给一份。
                            .accessibility_label(label.clone())
                            .tooltip(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_row(ix, window, cx)
                            }))
                    }),
            )
            .into_any_element()
    }
}

impl Render for OpsTable {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            self.defer_empty_row = false;
            self.push_empty_row(window, cx);
        }
        let hint = match self.mode {
            OpsMode::Pre => tr!("ops.pre_hint"),
            OpsMode::Post => tr!("ops.post_hint"),
        };
        let (has_env, has_folder) = self
            .scope_availability
            .as_ref()
            .map_or((true, true), |f| f(cx));
        let mut missing_env_rows = 0usize;
        let mut missing_folder_rows = 0usize;
        for row in &self.rows {
            if !row.enabled || self.row_is_empty(row, cx) {
                continue;
            }
            let writes_var = self.mode == OpsMode::Pre || !row.kind.is_assert();
            if !writes_var {
                continue;
            }
            if row.scope == VarScope::Environment && !has_env {
                missing_env_rows += 1;
            } else if row.scope == VarScope::Folder && !has_folder {
                missing_folder_rows += 1;
            }
        }
        let warning = cx.theme().warning;
        v_flex()
            .w_full()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
            .child(
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().table)
                    .overflow_hidden()
                    .children(
                        self.rows
                            .iter()
                            .enumerate()
                            .map(|(ix, row)| self.render_row(ix, row, cx))
                            .collect::<Vec<_>>(),
                    ),
            )
            .when(missing_env_rows > 0, |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(warning)
                        .child(tr!("ops.inactive_env_hint", count = missing_env_rows)),
                )
            })
            .when(missing_folder_rows > 0, |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(warning)
                        .child(tr!("ops.inactive_folder_hint", count = missing_folder_rows)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_row_kind_round_trips_through_index_and_op() {
        for (ix, kind) in PostRowKind::ALL.iter().enumerate() {
            assert_eq!(kind.index(), ix);
            assert_eq!(PostRowKind::from_index(ix), *kind);
        }
        let op = PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Header { name: "x".into() },
                op: AssertOp::Contains,
                expected: "y".into(),
            },
        };
        assert_eq!(PostRowKind::from_op(&op), PostRowKind::AssertHeader);
        let (a, b) = row_texts(&op);
        assert_eq!((a.as_str(), b.as_str()), ("x", "y"));
        assert_eq!(
            build_post_op(
                PostRowKind::ExtractJson,
                true,
                "$.a",
                VarScope::Folder,
                AssertOp::Equals,
                "k"
            ),
            PostOp {
                enabled: true,
                kind: PostOpKind::Extract {
                    scope: VarScope::Folder,
                    key: "k".into(),
                    source: ResponseSource::JsonPath { path: "$.a".into() },
                },
            }
        );
        assert_eq!(
            build_post_op(
                PostRowKind::AssertStatus,
                false,
                "ignored",
                VarScope::Global,
                AssertOp::Exists,
                ""
            ),
            PostOp {
                enabled: false,
                kind: PostOpKind::Assert {
                    subject: ResponseSource::Status,
                    op: AssertOp::Exists,
                    expected: String::new(),
                },
            }
        );
    }

    #[gpui_kit::test]
    fn new_empty_defers_row_until_render_and_draws_dropdown_menus(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (_, visual_cx) = cx.add_window_view(|_, _| gpui_kit::EmptyView);

        let pre =
            visual_cx.update(|window, cx| cx.new(|cx| OpsTable::new(OpsMode::Pre, window, cx)));
        visual_cx.read(|app| {
            assert_eq!(pre.read(app).row_count(), 1);
        });

        let post_lazy = visual_cx
            .update(|window, cx| cx.new(|cx| OpsTable::new_empty(OpsMode::Post, window, cx)));
        visual_cx.read(|app| {
            assert_eq!(post_lazy.read(app).row_count(), 0);
            assert!(post_lazy.read(app).post_ops(app).is_empty());
        });

        // Empty programmatic loads keep deferred table at zero rows.
        visual_cx.update(|window, cx| {
            post_lazy.update(cx, |t, cx| t.set_post_ops(&[], window, cx));
        });
        visual_cx.read(|app| assert_eq!(post_lazy.read(app).row_count(), 0));

        // First render materializes the editable trailing empty row and draws dropdown buttons.
        visual_cx.draw(
            gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
            gpui_kit::size(gpui_kit::px(640.), gpui_kit::px(240.)),
            |_, _| post_lazy.clone().into_any_element(),
        );
        visual_cx.read(|app| {
            assert_eq!(post_lazy.read(app).row_count(), 1);
        });
    }
}
