//! 「Cookies」抽屉：查看与编辑当前环境的 cookie 罐。
//!
//! 与其他抽屉同一条约束：正文是独立实体，`Sheet` builder 里只 `.child(entity.clone())`。
//! 列表不自己存一份：每次渲染从全局罐现读（罐在 tokio 线程上随响应变化，缓存只会过期）。
//! 写入直接改共享罐，再调 [`cookies::persist_if_changed`] 落盘。

use getcat_core::cookies::{CookieKey, CookieRecord};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::cookies;
use crate::state::variables::{self, VariablesHandle};

pub const COOKIES_SHEET_WIDTH: f32 = 560.;

/// 新增 / 编辑表单。`editing` 为 Some 时是编辑那一条（保存时先删旧键）。
struct Form {
    editing: Option<CookieKey>,
    error: Option<SharedString>,
}

pub struct CookiesSheet {
    name: Entity<InputState>,
    value: Entity<InputState>,
    domain: Entity<InputState>,
    path: Entity<InputState>,
    form: Option<Form>,
    _subscriptions: Vec<Subscription>,
}

impl CookiesSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |key: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!(key)))
        };
        let name = input("cookies.name", window, cx);
        let value = input("cookies.value", window, cx);
        let domain = input("cookies.domain", window, cx);
        let path = input("cookies.path", window, cx);
        let subs = vec![
            // 切换环境 → 换一个罐显示，正在编辑的表单作废
            cx.observe_global_in::<VariablesHandle>(window, |this, _, cx| {
                this.form = None;
                cx.notify();
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                for (input, key) in [
                    (&this.name, "cookies.name"),
                    (&this.value, "cookies.value"),
                    (&this.domain, "cookies.domain"),
                    (&this.path, "cookies.path"),
                ] {
                    input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
                }
            }),
        ];
        Self {
            name,
            value,
            domain,
            path,
            form: None,
            _subscriptions: subs,
        }
    }

    #[cfg(test)]
    pub fn name_input(&self) -> &Entity<InputState> {
        &self.name
    }

    #[cfg(test)]
    pub fn domain_input(&self) -> &Entity<InputState> {
        &self.domain
    }

    #[cfg(test)]
    pub fn form_error(&self) -> Option<SharedString> {
        self.form.as_ref().and_then(|f| f.error.clone())
    }

    /// 当前环境里的 cookie。
    pub fn records(&self, cx: &App) -> Vec<CookieRecord> {
        cookies::jar(cx)
            .map(|jar| jar.list(&cookies::active_scope(cx)))
            .unwrap_or_default()
    }

    /// 打开表单：`record` 为 None 时新增（路径默认 `/`）。
    pub fn start_edit(
        &mut self,
        record: Option<CookieRecord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, value, domain, path) = record
            .as_ref()
            .map(|r| {
                (
                    r.name.clone(),
                    r.value.clone(),
                    r.domain.clone(),
                    r.path.clone(),
                )
            })
            .unwrap_or_else(|| (String::new(), String::new(), String::new(), "/".into()));
        for (input, text) in [
            (&self.name, name),
            (&self.value, value),
            (&self.domain, domain),
            (&self.path, path),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.form = Some(Form {
            editing: record.as_ref().map(CookieRecord::key),
            error: None,
        });
        cx.notify();
    }

    /// 保存表单。编辑时保留原来的过期时间与标志位，只改界面上能改的四项。
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let Some(jar) = cookies::jar(cx) else {
            return;
        };
        let scope = cookies::active_scope(cx);
        let base = form
            .editing
            .as_ref()
            .and_then(|key| jar.list(&scope).into_iter().find(|r| r.key() == *key));
        let record = CookieRecord {
            name: self.name.read(cx).value().to_string(),
            value: self.value.read(cx).value().to_string(),
            domain: self.domain.read(cx).value().to_string(),
            path: self.path.read(cx).value().to_string(),
            host_only: base.as_ref().is_none_or(|b| b.host_only),
            secure: base.as_ref().is_some_and(|b| b.secure),
            http_only: base.as_ref().is_some_and(|b| b.http_only),
            expires_ms: base.as_ref().and_then(|b| b.expires_ms),
        };
        match jar.upsert(&scope, record, form.editing.as_ref()) {
            Ok(()) => {
                self.form = None;
                cookies::persist_if_changed(cx);
            }
            Err(err) => {
                form.error = Some(cookie_error_text(&err));
            }
        }
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        cx.notify();
    }

    pub fn remove(&mut self, key: &CookieKey, cx: &mut Context<Self>) {
        if let Some(jar) = cookies::jar(cx) {
            jar.remove(&cookies::active_scope(cx), key);
            cookies::persist_if_changed(cx);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if let Some(jar) = cookies::jar(cx) {
            jar.clear(&cookies::active_scope(cx));
            cookies::persist_if_changed(cx);
        }
        self.form = None;
        cx.notify();
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: SharedString, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .gap_1()
                .child(div().text_xs().child(label.clone()))
                .child(Input::new(input).small().aria_label(label))
        };
        v_flex()
            .id("cookie-form")
            .gap_2()
            .p_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(field(tr!("cookies.name"), &self.name))
                    .child(field(tr!("cookies.value"), &self.value)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(field(tr!("cookies.domain"), &self.domain))
                    .child(field(tr!("cookies.path"), &self.path)),
            )
            .when_some(form.error.clone(), |el, error| {
                el.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cookie-cancel")
                            .ghost()
                            .small()
                            .label(tr!("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("cookie-save")
                            .primary()
                            .small()
                            .label(tr!("cookies.save"))
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}

fn cookie_error_text(err: &getcat_core::cookies::CookieError) -> SharedString {
    use getcat_core::cookies::CookieError;
    match err {
        CookieError::EmptyName => tr!("cookies.error_name"),
        CookieError::EmptyDomain => tr!("cookies.error_domain"),
        CookieError::Invalid(detail) => tr!("cookies.error_invalid", detail = detail),
    }
}

/// 过期时间的展示：会话 cookie 显示「会话」。
fn expires_label(record: &CookieRecord) -> SharedString {
    record
        .expires_label()
        .map(SharedString::from)
        .unwrap_or_else(|| tr!("cookies.session"))
}

impl Render for CookiesSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let records = self.records(cx);
        let scope_label = variables::variables(cx)
            .active_env()
            .map(|e| tr!("cookies.scope_env", name = e.name.clone()))
            .unwrap_or_else(|| tr!("cookies.scope_global"));
        let disabled = !crate::state::workspaces::effective_request_settings(cx).cookies_enabled;

        let mut list = v_flex().gap_3();
        let mut current_domain: Option<String> = None;
        let mut group = v_flex();
        for (ix, record) in records.iter().enumerate() {
            if current_domain.as_deref() != Some(record.domain.as_str()) {
                if current_domain.is_some() {
                    list = list.child(group);
                }
                current_domain = Some(record.domain.clone());
                group = v_flex().gap_1().child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(record.domain.clone()),
                );
            }
            let edit_record = record.clone();
            let key = record.key();
            let row_label: SharedString = format!("{}={}", record.name, record.value).into();
            group = group.child(
                h_flex()
                    .id(("cookie-row", ix))
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .truncate()
                                    .child(row_label.clone()),
                            )
                            .child(div().text_xs().text_color(muted).child(format!(
                                "{}  ·  {}",
                                record.path,
                                expires_label(record)
                            ))),
                    )
                    .child(
                        Button::new(("cookie-edit", ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.edit"))
                            .accessibility_label(tr!(
                                "cookies.edit_aria",
                                name = record.name.clone()
                            ))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_edit(Some(edit_record.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("cookie-delete", ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.delete"))
                            .accessibility_label(tr!(
                                "cookies.delete_aria",
                                name = record.name.clone()
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(&key, cx))),
                    ),
            );
        }
        if current_domain.is_some() {
            list = list.child(group);
        }

        v_flex()
            .id("cookies-sheet")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_sm().child(scope_label))
                    .child(
                        Button::new("cookie-add")
                            .outline()
                            .small()
                            .label(tr!("cookies.add"))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.start_edit(None, window, cx)
                                }),
                            ),
                    )
                    .child(
                        Button::new("cookie-clear")
                            .outline()
                            .small()
                            .label(tr!("cookies.clear"))
                            .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
                    ),
            )
            .when(disabled, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(tr!("cookies.disabled_hint")),
                )
            })
            .when_some(self.form.as_ref(), |el, form| {
                el.child(self.render_form(form, cx))
            })
            .map(|el| {
                if records.is_empty() {
                    el.child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr!("cookies.empty")),
                    )
                } else {
                    el.child(list)
                }
            })
    }
}
