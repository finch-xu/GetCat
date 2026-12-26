//! URL 栏：标题行（文件夹路径 › 请求名）+ 一整条胶囊（方法 | URL | 请求选项）+ 发送 / 取消 +
//! 保存，以及校验提示。

use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::collections;
use crate::state::request_tab::{RequestSection, RequestTab, UrlBarDensity, UrlKindHint};
use crate::state::response::ResponseState;
use crate::ui::request_options::render_request_options;
use crate::ui::text::{prepare_error_line, unresolved_vars_line};
use crate::ui::{animated_spinner, format_live_elapsed_for, send_shortcut_label};
use crate::{DuplicateTab, SaveRequest};
use getcat_core::model::RequestKind;

impl RequestTab {
    /// 标题行：已保存请求显示「文件夹路径 › 请求名」（未归类只有名字），未保存的显示 URL 末段；
    /// 有未保存的改动时跟一句提示。只是展示，改名仍走保存对话框。
    ///
    /// 由 Workspace 渲染：标题本身（`title`，展示态可点、编辑态是输入框）与右端的
    /// 环境切换器（`trailing`，正好落在「保存」按钮上方）都由它给，所以这里只拿 `&App`。
    /// 标题会截断，永远不会压到右端的切换器。
    pub fn render_title_row(
        &self,
        title: AnyElement,
        trailing: AnyElement,
        cx: &App,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let folder_path = self
            .saved_folder
            .filter(|id| collections::collections(cx).get(*id).is_some())
            .map(|id| collections::collections(cx).path_label(id));
        let base_url = self.saved_folder.and_then(|_| {
            self.inheritance_preview(cx).base_url_from.and_then(|id| {
                collections::collections(cx)
                    .get(id)
                    .map(|f| f.config.base_url.trim().to_string())
            })
        });
        h_flex()
            .h_7()
            .px_1()
            .gap_2()
            .items_center()
            .min_w_0()
            .when_some(folder_path, |h, path| {
                // 深层路径可能很长：给它截断余地，请求名优先保留
                h.child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w_1_2()
                        .truncate()
                        .text_sm()
                        .text_color(muted)
                        .child(path),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .text_color(muted)
                        .flex_none(),
                )
            })
            .child(title)
            .when_some(base_url, |h, base| {
                // 相对路径会拼上文件夹的 base URL：标题行写明实际前缀
                h.child(
                    div()
                        .id("base-url-hint")
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("url_bar.base_url_hint", base = base)),
                )
            })
            .when_some(self.history_origin_badge(), |h, badge| {
                h.child(
                    div()
                        .flex_none()
                        .child(Tag::secondary().xsmall().child(badge)),
                )
            })
            .when(self.dirty, |h| {
                h.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("url_bar.unsaved_changes")),
                )
            })
            .child(div().flex_1())
            .child(div().flex_none().child(trailing))
    }

    pub fn render_url_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let options_owner = this.clone();
        let options = self.options.clone();
        let density = self.url_bar_density();
        let show_send_shortcut = density == UrlBarDensity::Normal;
        let compact_options = density == UrlBarDensity::Compact;
        let tight_url_bar = density == UrlBarDensity::Tight;
        // 取消请求不是破坏性提交：按设计指南用 outline，danger 只留给删除类动作
        //
        // 发送中按钮原位换成「转圈 + 取消 · 实时耗时」：一眼看出还在等、等了多久，点一下就停。
        // 不用 Button 自带的 loading：那会让按钮变成不可点的惰性状态，取消就没了入口。
        // 耗时靠 RequestTab 的计时任务每 tick 重绘；系统要求减弱动态效果时转圈换成静态图标。
        let action_button = if self.is_websocket(cx) {
            self.render_ws_action(cx)
        } else if self.is_mcp() {
            self.render_mcp_action(cx)
        } else if self.is_diagnostics() {
            self.render_diag_action(cx)
        } else if self.is_grpc() {
            self.render_grpc_action(cx)
        } else if self.is_socketio() {
            self.render_socketio_action(cx)
        } else if self.is_mqtt() {
            self.render_mqtt_action(cx)
        } else if self.is_stun_turn() {
            self.render_stun_turn_action(cx)
        } else if self.is_webrtc() {
            self.render_webrtc_action(cx)
        } else if self.is_storage() {
            self.render_storage_action(cx)
        } else if self.gql_sub.phase.is_active() {
            let indicator = if cx.reduce_motion() {
                Icon::new(IconName::Close).xsmall().into_any_element()
            } else {
                animated_spinner(cx).into_any_element()
            };
            Button::new("gql-sub-stop")
                .outline()
                .large()
                .accessibility_label(tr!("request.graphql_unsubscribe"))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(indicator)
                        .child(div().text_sm().child(tr!("request.graphql_unsubscribe"))),
                )
                .on_click(cx.listener(|this, _, _, cx| this.gql_sub_stop(cx)))
                .into_any_element()
        } else if let ResponseState::InFlight { started, .. } = &self.response {
            let label = format!(
                "{} · {}",
                tr!("url_bar.cancel"),
                format_live_elapsed_for(
                    started.elapsed(),
                    crate::state::settings::current(cx).render_mode
                )
            );
            let indicator = if cx.reduce_motion() {
                Icon::new(IconName::Close).xsmall().into_any_element()
            } else {
                animated_spinner(cx).into_any_element()
            };
            Button::new("cancel")
                .outline()
                .large()
                .accessibility_label(tr!("url_bar.cancel"))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(indicator)
                        .child(div().text_sm().child(label)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            Button::new("send")
                .primary()
                .large()
                .label(tr!("url_bar.send"))
                .icon(IconName::Play)
                // 快捷键直接写在按钮上：它是这一行最常用的动作，不该藏进 tooltip；
                // 窄面板下先省掉快捷键字样，把宽度留给 URL 文本区。
                .when(show_send_shortcut, |btn| {
                    btn.when_some(send_shortcut_label(cx), |btn, label| {
                        btn.child(div().text_xs().opacity(0.75).child(label))
                    })
                })
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                .into_any_element()
        };

        let mcp_transport = self.is_mcp().then(|| self.render_mcp_transport_button(cx));
        let mcp_version = (self.is_mcp()
            && self.mcp_settings.transport == getcat_core::mcp::McpTransport::StreamableHttp)
            .then(|| self.render_mcp_version_button(cx));
        let is_mcp_stdio =
            self.is_mcp() && self.mcp_settings.transport == getcat_core::mcp::McpTransport::Stdio;
        let diag_options = self
            .is_diagnostics()
            .then(|| self.render_diag_options_button(cx));
        let stun_options = self
            .is_stun_turn()
            .then(|| self.render_stun_turn_options_button(cx));
        let hide_http_options = self.is_diagnostics() || self.is_stun_turn() || self.is_webrtc();

        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        // 方法 | URL | 请求选项 拼成一整条胶囊：边框与圆角画在这一层，
                        // 里面的 Select / Input 去掉各自的外观，读起来是一个输入而不是三个。
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_10()
                            .items_center()
                            .bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().input)
                            .rounded(cx.theme().radius_lg)
                            .child(self.render_kind_button(cx))
                            // 1 px 细线是物理分隔
                            .child(div().flex_none().w(px(1.)).h_5().bg(cx.theme().border))
                            .child(div().flex_1().min_w_0().child({
                                if is_mcp_stdio {
                                    let cmd_entity = self
                                        .mcp_inputs
                                        .as_ref()
                                        .map(|i| &i.command_line)
                                        .unwrap_or(&self.url);
                                    Input::new(cmd_entity)
                                        .appearance(false)
                                        .cleanable(true)
                                        .aria_label(tr!("mcp.command_aria"))
                                } else {
                                    let input = Input::new(&self.url)
                                        .appearance(false)
                                        .cleanable(true)
                                        .aria_label(tr!("url_bar.url_aria"));
                                    if hide_http_options || tight_url_bar {
                                        input
                                    } else {
                                        // 请求选项贴在输入框内的最右侧。Input 会把 cleanable
                                        // 的清除按钮和这个 suffix 放进同一个容器，互不挤占。
                                        input.suffix(render_request_options(
                                            options_owner.clone(),
                                            options,
                                            compact_options,
                                            cx,
                                        ))
                                    }
                                }
                            }))
                            .when_some(mcp_transport, |h, picker| {
                                h.child(div().flex_none().w(px(1.)).h_5().bg(cx.theme().border))
                                    .child(picker)
                            })
                            .when_some(mcp_version, |h, picker| {
                                h.child(div().flex_none().w(px(1.)).h_5().bg(cx.theme().border))
                                    .child(picker)
                            })
                            .when_some(diag_options, |h, picker| {
                                h.child(div().flex_none().w(px(1.)).h_5().bg(cx.theme().border))
                                    .child(picker)
                            })
                            .when_some(stun_options, |h, picker| {
                                h.child(div().flex_none().w(px(1.)).h_5().bg(cx.theme().border))
                                    .child(picker)
                            }),
                    )
                    // 发送在前：它才是这一行的主操作，主按钮紧贴 URL 更顺手
                    .child(action_button)
                    .child(if tight_url_bar {
                        // In tight panes fold Save + secondary actions into one compact trigger so
                        // the URL text area keeps readable space without wrapping onto a second row.
                        let save_focus = self.focus_handle(cx);
                        let this = this.clone();
                        let show_settings_item = !hide_http_options;
                        div()
                            .debug_selector(|| "save-request".into())
                            .child(
                                Button::new("save-more")
                                    .outline()
                                    .large()
                                    .label(tr!("url_bar.save"))
                                    .dropdown_caret(true)
                                    .accessibility_label(tr!("url_bar.save_tooltip"))
                                    .tooltip(tr!("url_bar.more_tooltip"))
                                    .dropdown_menu(move |menu, _, _| {
                                        let save_focus = save_focus.clone();
                                        let dup_this = this.clone();
                                        let settings_this = this.clone();
                                        let menu = menu
                                            .item(PopupMenuItem::new(tr!("url_bar.save")).on_click(
                                                move |_, window, cx| {
                                                    save_focus.dispatch_action(
                                                        &SaveRequest,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .item(
                                                PopupMenuItem::new(tr!("url_bar.duplicate_tab"))
                                                    .on_click(move |_, window, cx| {
                                                        if let Some(tab) = dup_this.upgrade() {
                                                            tab.update(cx, |t, cx| {
                                                                t.focus_url(window, cx)
                                                            });
                                                        }
                                                        window.dispatch_action(
                                                            Box::new(DuplicateTab),
                                                            cx,
                                                        );
                                                    }),
                                            );
                                        if show_settings_item {
                                            menu.separator().item(
                                                PopupMenuItem::new(tr!("url_bar.request_settings"))
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(tab) = settings_this.upgrade() {
                                                            tab.update(cx, |t, cx| {
                                                                t.request_section =
                                                                    RequestSection::Settings;
                                                                cx.notify();
                                                            });
                                                        }
                                                    }),
                                            )
                                        } else {
                                            menu
                                        }
                                    }),
                            )
                            .into_any_element()
                    } else {
                        // 保存做成 split button：左半按下即保存，右半只管展开菜单。
                        // dropdown_menu 会把整个 Button 包成 popover 触发器，两半
                        // 因此必须是独立按钮，去掉相接侧的圆角拼成一体。
                        h_flex()
                            .child({
                                let save_focus = self.focus_handle(cx);
                                div().debug_selector(|| "save-request".into()).child(
                                    Button::new("save-request")
                                        .outline()
                                        .large()
                                        .label(tr!("url_bar.save"))
                                        .rounded_r_none()
                                        .tooltip_with_action(
                                            tr!("url_bar.save_tooltip"),
                                            &SaveRequest,
                                            None,
                                        )
                                        .on_click(move |_, window, cx| {
                                            // Dispatch from RequestTab's rendered focus handle so SaveRequest
                                            // always bubbles to Workspace even when window focus is missing or stale.
                                            save_focus.dispatch_action(&SaveRequest, window, cx);
                                        }),
                                )
                            })
                            .child(
                                Button::new("save-more")
                                    .outline()
                                    .large()
                                    .rounded_l_none()
                                    .dropdown_caret(true)
                                    .accessibility_label(tr!("url_bar.more_tooltip"))
                                    .tooltip(tr!("url_bar.more_tooltip"))
                                    .dropdown_menu(move |menu, _, _| {
                                        let this = this.clone();
                                        menu.item(
                                            PopupMenuItem::new(tr!("url_bar.duplicate_tab"))
                                                .on_click(move |_, window, cx| {
                                                    // 菜单是 popover，焦点在它自己身上；
                                                    // 先把焦点交还给 URL 输入框，动作才能
                                                    // 冒泡到 Workspace 的 on_action
                                                    if let Some(tab) = this.upgrade() {
                                                        tab.update(cx, |t, cx| {
                                                            t.focus_url(window, cx)
                                                        });
                                                    }
                                                    window.dispatch_action(
                                                        Box::new(DuplicateTab),
                                                        cx,
                                                    );
                                                }),
                                        )
                                    }),
                            )
                            .into_any_element()
                    }),
            )
            .when_some(self.prepare_error.as_ref(), |v, err| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(prepare_error_line(err)),
                )
            })
            .when_some(self.url_kind_hint(cx), |v, hint| {
                v.child(self.render_url_kind_hint(hint, cx))
            })
            .when(!self.unresolved_vars.is_empty(), |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(unresolved_vars_line(&self.unresolved_vars)),
                )
            })
    }

    /// The URL does not fit the request kind: say so and offer the fix, never switch silently.
    fn render_url_kind_hint(&self, hint: UrlKindHint, cx: &mut Context<Self>) -> AnyElement {
        let (text, action) = match hint {
            UrlKindHint::WsUrlInHttp => (
                tr!(
                    "url_bar.hint_ws_url",
                    method = self.current_method(cx).as_str()
                ),
                tr!("url_bar.hint_switch_ws"),
            ),
            UrlKindHint::HttpUrlInWs => (
                tr!("url_bar.hint_http_in_ws"),
                tr!("url_bar.hint_fix_scheme"),
            ),
        };
        h_flex()
            .id("url-kind-hint")
            .gap_2()
            .items_center()
            .px_3()
            .py_1p5()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().info.opacity(0.4))
            .bg(cx.theme().info.opacity(0.08))
            .child(div().flex_1().min_w_0().text_xs().child(text))
            .child(
                Button::new("url-kind-hint-action")
                    .primary()
                    .xsmall()
                    .label(action.clone())
                    .accessibility_label(action)
                    .on_click(cx.listener(move |this, _, window, cx| match hint {
                        UrlKindHint::WsUrlInHttp => {
                            this.set_kind(RequestKind::WebSocket, window, cx)
                        }
                        UrlKindHint::HttpUrlInWs => this.fix_ws_scheme(window, cx),
                    })),
            )
            .child(
                Button::new("url-kind-hint-dismiss")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Close))
                    .accessibility_label(tr!("url_bar.hint_dismiss_aria"))
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_url_hint(cx))),
            )
            .into_any_element()
    }
}
