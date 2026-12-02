//! 请求面板：Params / Auth / Headers / Body / Ops 五段。

use getcat_core::folders::effective;
use getcat_core::http::{DEFAULT_HEADERS, default_header_enabled};
use getcat_core::model::{ApiKeyLocation, AuthConfig, RawFormat};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, Input},
    tab::{Tab, TabBar},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::ICON_WRAP_TEXT;
use crate::i18n::tr;
use crate::state::request_tab::{AuthMode, BodyMode, RequestSection, RequestTab};
use crate::state::{collections, settings};
use crate::ui::format_bytes;
use crate::ui::kv_table::{DEFAULT_COLUMN_FRACTIONS, TABLE_SIZE};

fn section_label(text: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// 增删全局的默认头禁用清单。存禁用项而非启用项，往 `DEFAULT_HEADERS` 里加条目时
/// 老的 settings.json 不必迁移。
fn toggle_default_header(key_lower: &str, checked: bool, cx: &mut App) {
    settings::update(cx, |s| {
        let list = &mut s.request.disabled_default_headers;
        if checked {
            list.retain(|d| !d.eq_ignore_ascii_case(key_lower));
        } else if !list.iter().any(|d| d.eq_ignore_ascii_case(key_lower)) {
            list.push(key_lower.to_string());
        }
    });
}

impl RequestTab {
    pub fn render_request_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let params_count = self.params.read(cx).count(cx) + self.path_params.read(cx).count(cx);
        let headers_count = self.headers.read(cx).count(cx);
        let section = self.request_section;
        let label = |name: &str, n: usize| -> SharedString {
            if n > 0 {
                format!("{name} ({n})").into()
            } else {
                name.to_string().into()
            }
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                TabBar::new("request-sections")
                    .underline()
                    .small()
                    .px_3()
                    .selected_index(section.index())
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.request_section = RequestSection::from_index(*ix);
                        cx.notify();
                    }))
                    .child(Tab::new().label(label("Params", params_count)))
                    .child(Tab::new().label(label(
                        &tr!("request.section_auth"),
                        usize::from(!matches!(
                            self.auth_mode,
                            AuthMode::None | AuthMode::Inherit
                        )),
                    )))
                    .child(Tab::new().label(label("Headers", headers_count)))
                    .child(
                        Tab::new()
                            .label(label("Body", usize::from(self.body_mode != BodyMode::None))),
                    )
                    .child(Tab::new().label(label(
                        &tr!("request.section_ops"),
                        self.pre_ops.read(cx).count(cx) + self.post_ops.read(cx).count(cx),
                    ))),
            )
            .child(
                div()
                    .id("request-section")
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .py_3()
                    .when(section != RequestSection::Body, |d| d.overflow_y_scroll())
                    .child(match section {
                        RequestSection::Params => v_flex()
                            .gap_3()
                            .when(self.has_path_params(cx), |v| {
                                v.child(section_label(tr!("request.path_params"), cx))
                                    .child(self.path_params.clone())
                            })
                            .child(section_label(tr!("request.query_params"), cx))
                            .child(self.params.clone())
                            .into_any_element(),
                        RequestSection::Auth => self.render_auth_section(cx),
                        RequestSection::Headers => v_flex()
                            .gap_3()
                            .child(self.render_default_headers(cx))
                            .child(self.headers.clone())
                            .into_any_element(),
                        RequestSection::Body => self.render_body_section(cx),
                        RequestSection::Ops => v_flex()
                            .gap_3()
                            .child(section_label(tr!("ops.pre_title"), cx))
                            .child(self.pre_ops.clone())
                            .child(section_label(tr!("ops.post_title"), cx))
                            .child(self.post_ops.clone())
                            .into_any_element(),
                    }),
            )
    }

    /// 「继承」模式的只读说明：生效的鉴权来自哪个文件夹、是哪种；没有可继承的就说明会以无鉴权发送。
    fn render_inherited_auth(&self, cx: &mut Context<Self>) -> AnyElement {
        let tree = collections::collections(cx);
        let chain = tree.config_chain(self.saved_folder);
        let text = match effective::inherited_auth(&chain) {
            Some((id, auth)) => tr!(
                "request.auth_inherited_from",
                folder = tree.path_label(id),
                kind = auth_kind_label(auth)
            ),
            None => tr!("request.auth_inherit_none"),
        };
        div()
            .id("auth-inherited")
            .py_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    /// 鉴权面板：None / Bearer Token / Basic Auth / API Key（支持 Header 或 Query）。
    /// 所有字段都支持 `{{var}}`，敏感字段默认掩码并可一键切换明文。
    fn render_auth_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.auth_mode;
        let reveal = self.auth_reveal_secret;
        let overridden = self.auth_overridden_header(cx);
        let secret_toggle = |id: &'static str, cx: &mut Context<Self>| {
            let label = if reveal {
                tr!("request.auth_hide_secret")
            } else {
                tr!("request.auth_show_secret")
            };
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(if reveal {
                    IconName::EyeOff
                } else {
                    IconName::Eye
                })
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_auth_secret(window, cx)))
        };

        v_flex()
            .gap_3()
            .child(
                h_flex().child(
                    TabBar::new("auth-mode")
                        .segmented()
                        .small()
                        .selected_index(mode.index())
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            let next = AuthMode::from_index(*ix);
                            if this.auth_mode != next {
                                this.auth_mode = next;
                                this.mark_dirty(cx);
                            }
                        }))
                        .child(tr!("request.auth_inherit"))
                        .child(tr!("request.auth_none"))
                        .child(tr!("request.auth_bearer"))
                        .child(tr!("request.auth_basic"))
                        .child(tr!("request.auth_api_key")),
                ),
            )
            .when_some(overridden, |v, header| {
                v.child(
                    Alert::warning(
                        "auth-overridden",
                        tr!("request.auth_overridden_hint", header = header),
                    )
                    .xsmall(),
                )
            })
            .child(match mode {
                AuthMode::Inherit => self.render_inherited_auth(cx),
                AuthMode::None => div()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("request.auth_none_desc"))
                    .into_any_element(),
                AuthMode::Bearer => v_flex()
                    .gap_2()
                    .max_w(px(560.))
                    .child(section_label(tr!("request.auth_token_label"), cx))
                    .child(
                        Input::new(&self.auth_bearer)
                            .small()
                            .aria_label(tr!("request.auth_token_label"))
                            .suffix(secret_toggle("auth-reveal-bearer", cx)),
                    )
                    .into_any_element(),
                AuthMode::Basic => v_flex()
                    .gap_3()
                    .max_w(px(560.))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_username_label"), cx))
                            .child(
                                Input::new(&self.auth_username)
                                    .small()
                                    .aria_label(tr!("request.auth_username_label")),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_password_label"), cx))
                            .child(
                                Input::new(&self.auth_password)
                                    .small()
                                    .aria_label(tr!("request.auth_password_label"))
                                    .suffix(secret_toggle("auth-reveal-password", cx)),
                            ),
                    )
                    .into_any_element(),
                AuthMode::ApiKey => v_flex()
                    .gap_3()
                    .max_w(px(560.))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_key_label"), cx))
                            .child(
                                Input::new(&self.auth_apikey_key)
                                    .small()
                                    .aria_label(tr!("request.auth_key_label")),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_value_label"), cx))
                            .child(
                                Input::new(&self.auth_apikey_value)
                                    .small()
                                    .aria_label(tr!("request.auth_value_label"))
                                    .suffix(secret_toggle("auth-reveal-apikey", cx)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_add_to_label"), cx))
                            .child(
                                h_flex().child(
                                    TabBar::new("auth-apikey-location")
                                        .segmented()
                                        .small()
                                        .selected_index(self.auth_apikey_location.index())
                                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                            let next = ApiKeyLocation::from_index(*ix);
                                            if this.auth_apikey_location != next {
                                                this.auth_apikey_location = next;
                                                this.mark_dirty(cx);
                                            }
                                        }))
                                        .child(tr!("request.auth_location_header"))
                                        .child(tr!("request.auth_location_query")),
                                ),
                            ),
                    )
                    .into_any_element(),
            })
            .into_any_element()
    }

    /// 「默认参数（Header）」：每次请求都自动带上的那几个头。
    ///
    /// 这块存在的意义是把原本隐形的客户端行为摆到台面上——在此之前 User-Agent 由
    /// client 层写死、Accept-Encoding 由解压中间件在背后补，界面上完全看不出请求
    /// 究竟发了什么，连 Accept 压根没发都不知道。
    ///
    /// 值固定不可编辑，只能整条开关；开关是**全局**的（落在 settings.json 的 request
    /// 段），所以标题旁挂了「全局」标签，避免被当成本请求的参数。
    fn render_default_headers(&self, cx: &mut Context<Self>) -> AnyElement {
        let disabled = settings::settings(cx).request.disabled_default_headers;
        // 本请求自己填了同名 header 时，默认那条不会生效——reqwest 是以 vacant-entry
        // 语义合并 client 级默认头的。界面上得说清楚，否则「我明明把 Accept 改成
        // application/json 了，上面怎么还写 */*」。
        let table = self.headers.read(cx);
        let overridden: Vec<String> = table
            .values(cx)
            .into_iter()
            .filter(|kv| kv.enabled && !kv.key.trim().is_empty())
            .map(|kv| kv.key.trim().to_ascii_lowercase())
            .collect();

        let muted = cx.theme().muted_foreground;
        let row_border = cx.theme().table_row_border;
        let last = DEFAULT_HEADERS.len().saturating_sub(1);

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(section_label(tr!("request.default_headers"), cx))
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(tr!("request.default_headers_global")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("request.default_headers_desc")),
            )
            .child(
                // 外框与 KvTable 保持同一套圆角 / 边框 / 底色，读起来是同一类东西
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().table)
                    .overflow_hidden()
                    .children(
                        DEFAULT_HEADERS
                            .iter()
                            .enumerate()
                            .map(|(ix, (key, value))| {
                                let key_lower = key.to_ascii_lowercase();
                                let enabled = default_header_enabled(&disabled, key);
                                let is_overridden = enabled && overridden.contains(&key_lower);
                                // 关掉的和被覆盖的都发不出去，一律淡化；被覆盖的额外加删除线
                                let inactive = !enabled || is_overridden;

                                h_flex()
                                    .w_full()
                                    .h(TABLE_SIZE.table_row_height())
                                    .flex_none()
                                    .when(ix < last, |d| d.border_b_1().border_color(row_border))
                                    .text_sm()
                                    .child(
                                        div()
                                            .w_8()
                                            .flex_none()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Checkbox::new(("default-header", ix))
                                                    .checked(enabled)
                                                    .tooltip(tr!("kv.enabled"))
                                                    .on_click(cx.listener(
                                                        move |_, checked: &bool, _, cx| {
                                                            toggle_default_header(
                                                                &key_lower, *checked, cx,
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    // 中间这段的结构照抄 KvTable：两侧各让出 w_8，列宽比例算在
                                    // 剩下的这块上。不这么套的话两张表的列边界会差出 64 px。
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .flex_basis(relative(
                                                        DEFAULT_COLUMN_FRACTIONS[0],
                                                    ))
                                                    .min_w_0()
                                                    .h_full()
                                                    .flex()
                                                    .items_center()
                                                    .border_r_1()
                                                    .border_color(row_border)
                                                    .px_2()
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .when(inactive, |d| d.text_color(muted))
                                                            .when(is_overridden, |d| {
                                                                d.line_through()
                                                            })
                                                            .child(*key),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .h_full()
                                                    .gap_2()
                                                    .px_2()
                                                    .text_color(muted)
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .when(is_overridden, |d| {
                                                                d.line_through()
                                                            })
                                                            .child(*value),
                                                    )
                                                    .when(is_overridden, |h| {
                                                        h.child(div().flex_none().text_xs().child(
                                                            tr!(
                                                                "request.default_headers_overridden"
                                                            ),
                                                        ))
                                                    }),
                                            ),
                                    )
                                    // 与 KvTable 右侧那一列删除按钮对齐，两张表的列不会错位
                                    .child(div().w_8().flex_none())
                            }),
                    ),
            )
            .into_any_element()
    }

    pub fn render_body_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.body_mode;
        let current_format = self.raw_format;
        let wrap_request = settings::settings(cx).wrap_request_body;
        v_flex()
            .size_full()
            .gap_3()
            // 两行工具条：Body 类型一行，raw 的格式与格式化按钮另起一行。
            // 挤在一行时窄面板下会把分段控件裁掉，拆开后各自都有完整宽度。
            .child(
                v_flex()
                    .gap_2()
                    // 包一层 h_flex 让分段控件按内容收缩：TabBar 自身不带宽度约束，
                    // 直接挂在 v_flex（无 items_*）下会被交叉轴 stretch 撑满整行，
                    // segmented 的背景条一路铺到右边缘。h_flex 自带 items_center，
                    // 与下面 raw 格式那行结构一致。
                    .child(
                        h_flex().child(
                            TabBar::new("body-mode")
                                .segmented()
                                .small()
                                .selected_index(mode.index())
                                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                    this.body_mode = BodyMode::from_index(*ix);
                                    this.refresh_body_hint(cx);
                                    this.mark_dirty(cx);
                                }))
                                .child("none")
                                .child("form-data")
                                // 标签缩短；发出的 Content-Type 仍是 application/x-www-form-urlencoded
                                .child("urlencoded")
                                .child("raw")
                                .child("binary"),
                        ),
                    )
                    .when(mode == BodyMode::Raw, |v| {
                        v.child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    TabBar::new("raw-format")
                                        .segmented()
                                        .small()
                                        .selected_index(current_format.index())
                                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                            this.raw_format = RawFormat::from_index(*ix);
                                            this.refresh_body_hint(cx);
                                            this.mark_dirty(cx);
                                        }))
                                        .children(RawFormat::ALL.map(|f| f.label())),
                                )
                                // 只有 JSON 能格式化：core 里只有 JSON 美化器，
                                // 与其给个点不动的灰按钮，不如在别的格式下不显示
                                .when(current_format == RawFormat::Json, |h| {
                                    h.child(
                                        Button::new("format-json")
                                            .ghost()
                                            .small()
                                            .label(tr!("request.format_json"))
                                            .tooltip(tr!("request.format_json_tooltip"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.format_body(window, cx)
                                            })),
                                    )
                                })
                                // 换行是全局偏好而非本 Tab 的状态：两边的正文编辑器各有
                                // 一个开关，改一处所有 Tab 一起跟。Button 没有 aria_label
                                // （只实现 InteractiveElement），tooltip 就是它对屏幕阅读器
                                // 的名字，不能省。
                                .child(
                                    Button::new("wrap-request-body")
                                        .ghost()
                                        .small()
                                        .icon(Icon::empty().path(ICON_WRAP_TEXT))
                                        .selected(wrap_request)
                                        .tooltip(tr!("request.wrap_lines"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_request_wrap(cx)
                                        })),
                                ),
                        )
                    }),
            )
            .child(match mode {
                BodyMode::None => div()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("request.no_body"))
                    .into_any_element(),
                BodyMode::Raw => v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(self.editor_for(self.raw_format))
                                    .aria_label(tr!("request.body_editor_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            ),
                    )
                    .when_some(self.body_hint, |v, hint| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(hint.text()),
                        )
                    })
                    .into_any_element(),
                BodyMode::FormData => v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(
                        div()
                            .id("form-data-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(self.form_data.clone()),
                    )
                    .when_some(self.body_hint, |v, hint| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(hint.text()),
                        )
                    })
                    .into_any_element(),
                BodyMode::FormUrlEncoded => div()
                    .id("form-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.form.clone())
                    .into_any_element(),
                BodyMode::Binary => self.render_file_body(cx),
            })
            .into_any_element()
    }

    fn render_file_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("choose-file")
                            .outline()
                            .small()
                            .label(tr!("common.choose_file"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.choose_file(window, cx)),
                            ),
                    )
                    .when(self.file_path.is_some(), |h| {
                        h.child(
                            Button::new("clear-file")
                                .ghost()
                                .small()
                                .label(tr!("common.clear"))
                                .on_click(cx.listener(|this, _, _, cx| this.clear_file(cx))),
                        )
                    }),
            )
            .child(match &self.file_path {
                Some(path) => h_flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(path.display().to_string()),
                    )
                    .when_some(self.file_size, |h, size| {
                        h.child(
                            div()
                                .flex_none()
                                .text_color(muted)
                                .child(format_bytes(size)),
                        )
                    })
                    .into_any_element(),
                None => div()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("request.no_file"))
                    .into_any_element(),
            })
            .into_any_element()
    }
}

/// 鉴权类型的显示名（继承提示用）。
pub(crate) fn auth_kind_label(auth: &AuthConfig) -> SharedString {
    match auth {
        AuthConfig::Inherit => tr!("request.auth_inherit"),
        AuthConfig::None => tr!("request.auth_none"),
        AuthConfig::Bearer { .. } => tr!("request.auth_bearer"),
        AuthConfig::Basic { .. } => tr!("request.auth_basic"),
        AuthConfig::ApiKey { .. } => tr!("request.auth_api_key"),
    }
}
