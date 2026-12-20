//! Dual-mode S3 and WebDAV UI: Explorer (simple provider-aware form, directory browser,
//! upload/download, preview, presigned & public URLs) + API Debug (SigV4 breakdown,
//! WebDAV XML & 207 Multi-Status table, Copy cURL) + collapsible HTTP Wire Trace drawer.

use getcat_core::storage::s3::{S3Jurisdiction, S3Operation};
use getcat_core::storage::webdav::{WebDavAuthMode, WebDavDepth, WebDavMethod, WebDavPreset};
use getcat_core::sync::S3ProviderPreset;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, Input},
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::request_tab::RequestTab;
use crate::state::storage::{DavRespView, S3DebugTab, StorageMode};
use crate::ui::{format_bytes, section_label};

const INSPECTOR_WIDTH: f32 = 310.;

fn preset_label(p: S3ProviderPreset) -> &'static str {
    match p {
        S3ProviderPreset::AliyunOss => "Aliyun OSS",
        S3ProviderPreset::TencentCos => "Tencent COS",
        S3ProviderPreset::AwsS3 => "AWS S3",
        S3ProviderPreset::CloudflareR2 => "Cloudflare R2",
        S3ProviderPreset::Minio => "MinIO",
        S3ProviderPreset::Custom => "Custom",
    }
}

impl RequestTab {
    pub fn render_storage_action(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.storage_state.busy;
        let label = if busy {
            tr!("url_bar.cancel")
        } else {
            match self.storage_state.mode {
                StorageMode::Explorer => tr!("storage.refresh"),
                StorageMode::Debug => tr!("url_bar.send"),
            }
        };
        let btn = Button::new("storage-action")
            .large()
            .label(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(|this, _, _, cx| this.storage_primary_action(cx)));
        if busy {
            btn.outline().into_any_element()
        } else {
            btn.primary().into_any_element()
        }
    }

    pub fn render_storage_session(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_storage_inputs(window, cx);
        let top_bar = self.render_storage_top_bar(cx);
        let conn_band = self.render_storage_conn_band(cx);
        let body = match self.storage_state.mode {
            StorageMode::Explorer => self.render_storage_explorer(cx),
            StorageMode::Debug => self.render_storage_debug(cx),
        };
        let trace_drawer = self.render_storage_trace_drawer(cx);

        v_flex()
            .id("storage-session")
            .size_full()
            .min_h_0()
            .child(top_bar)
            .child(conn_band)
            .child(div().flex_1().min_h_0().child(body))
            .child(trace_drawer)
            .into_any_element()
    }

    fn render_storage_top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mode = self.storage_state.mode;
        let status_el = if let Some(err) = &self.storage_state.error {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(theme.danger)
                .child(err.clone())
                .into_any_element()
        } else if let Some(msg) = &self.storage_state.status_message {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(msg.clone())
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        let mode_btn = |id: &'static str, label: SharedString, target: StorageMode| {
            let active = mode == target;
            let b = Button::new(id)
                .small()
                .label(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, _, cx| this.storage_set_mode(target, cx)));
            if active { b.primary() } else { b.ghost() }
        };

        let toggle_label = if self.storage_state.conn_expanded {
            tr!("storage.hide_connection")
        } else {
            tr!("storage.edit_connection")
        };

        h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_1()
                    .p_0p5()
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .child(mode_btn(
                        "storage-mode-explorer",
                        tr!("storage.mode_explorer"),
                        StorageMode::Explorer,
                    ))
                    .child(mode_btn(
                        "storage-mode-debug",
                        tr!("storage.mode_debug"),
                        StorageMode::Debug,
                    )),
            )
            .child(status_el)
            .child(
                Button::new("storage-toggle-conn")
                    .ghost()
                    .small()
                    .label(toggle_label.clone())
                    .accessibility_label(toggle_label)
                    .on_click(cx.listener(|this, _, _, cx| this.storage_toggle_conn(cx))),
            )
            .into_any_element()
    }

    fn render_storage_conn_band(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        if !self.storage_state.conn_expanded {
            let summary = if self.is_s3() {
                let style = if self.s3_settings.path_style {
                    "Path-Style"
                } else {
                    "Virtual-Hosted"
                };
                format!(
                    "{} · {} · {} · {}",
                    preset_label(self.s3_settings.provider),
                    if self.s3_settings.bucket.is_empty() {
                        "*"
                    } else {
                        &self.s3_settings.bucket
                    },
                    self.s3_settings.region,
                    style
                )
            } else {
                format!(
                    "{} · {} · {}",
                    self.webdav_settings.preset.label(),
                    self.webdav_settings.auth_mode.label(),
                    self.webdav_settings.username
                )
            };
            return h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.35))
                .child(div().text_xs().text_color(muted).truncate().child(summary))
                .into_any_element();
        }

        if self.is_s3() {
            self.render_s3_conn_form(cx)
        } else {
            self.render_webdav_conn_form(cx)
        }
    }

    fn render_s3_conn_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let tab = cx.entity().downgrade();
        let preset = self.s3_settings.provider;
        let is_r2 = preset == S3ProviderPreset::CloudflareR2;
        let caps = self.s3_capabilities();

        let preset_pills = S3ProviderPreset::ALL.into_iter().map(|p| {
            let active = p == preset;
            let btn = Button::new(SharedString::from(format!("s3-preset-{}", preset_label(p))))
                .small()
                .label(preset_label(p))
                .accessibility_label(preset_label(p))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.storage_apply_s3_preset(p, window, cx);
                }));
            if active { btn.primary() } else { btn.outline() }
        });

        let cur_j = self.s3_settings.jurisdiction;
        let field = |label: SharedString, el: AnyElement| {
            v_flex()
                .flex_1()
                .min_w(px(140.))
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(el)
        };

        let mut row1 = h_flex().gap_2().items_end().flex_wrap();
        if is_r2 {
            if let Some(acct) = &self.storage_state.s3_account_id_input {
                row1 = row1.child(field(
                    tr!("storage.account_id"),
                    Input::new(acct)
                        .small()
                        .aria_label(tr!("storage.account_id"))
                        .into_any_element(),
                ));
            }
            let j_tab = tab.clone();
            row1 = row1.child(field(
                tr!("storage.jurisdiction"),
                Button::new("s3-jurisdiction")
                    .small()
                    .outline()
                    .w_full()
                    .dropdown_caret(true)
                    .label(cur_j.label())
                    .accessibility_label(tr!("storage.jurisdiction"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for j in S3Jurisdiction::ALL {
                            let t = j_tab.clone();
                            menu = menu.item(
                                PopupMenuItem::new(j.label()).checked(j == cur_j).on_click(
                                    move |_, window, cx| {
                                        if let Some(tab) = t.upgrade() {
                                            tab.update(cx, |tab, cx| {
                                                tab.storage_apply_s3_jurisdiction(j, window, cx);
                                            });
                                        }
                                    },
                                ),
                            );
                        }
                        menu
                    })
                    .into_any_element(),
            ));
            if let Some(pub_inp) = &self.storage_state.s3_public_base_input {
                row1 = row1.child(field(
                    tr!("storage.public_base_url"),
                    Input::new(pub_inp)
                        .small()
                        .aria_label(tr!("storage.public_base_url"))
                        .into_any_element(),
                ));
            }
        } else {
            if let Some(reg) = &self.storage_state.s3_region_input {
                row1 = row1.child(field(
                    tr!("storage.region"),
                    Input::new(reg)
                        .small()
                        .aria_label(tr!("storage.region"))
                        .into_any_element(),
                ));
            }
            if let Some(ep) = &self.storage_state.s3_endpoint_input {
                row1 = row1.child(field(
                    tr!("storage.endpoint"),
                    Input::new(ep)
                        .small()
                        .aria_label(tr!("storage.endpoint"))
                        .into_any_element(),
                ));
            }
        }
        if let Some(bucket) = &self.storage_state.s3_bucket_input {
            row1 = row1.child(field(
                tr!("storage.bucket"),
                Input::new(bucket)
                    .small()
                    .aria_label(tr!("storage.bucket"))
                    .into_any_element(),
            ));
        }

        let mut row2 = h_flex().gap_2().items_end().flex_wrap();
        if let Some(ak) = &self.storage_state.s3_access_key_input {
            row2 = row2.child(field(
                tr!("storage.access_key"),
                Input::new(ak)
                    .small()
                    .aria_label(tr!("storage.access_key"))
                    .into_any_element(),
            ));
        }
        if let Some(sk) = &self.storage_state.s3_secret_key_input {
            row2 = row2.child(field(
                tr!("storage.secret_key"),
                Input::new(sk)
                    .small()
                    .mask_toggle()
                    .aria_label(tr!("storage.secret_key"))
                    .into_any_element(),
            ));
        }
        if let Some(prefix) = &self.storage_state.s3_prefix_input {
            row2 = row2.child(field(
                tr!("storage.prefix"),
                Input::new(prefix)
                    .small()
                    .aria_label(tr!("storage.prefix"))
                    .into_any_element(),
            ));
        }
        if !is_r2 && let Some(tok) = &self.storage_state.s3_session_token_input {
            row2 = row2.child(field(
                tr!("storage.session_token"),
                Input::new(tok)
                    .small()
                    .mask_toggle()
                    .aria_label(tr!("storage.session_token"))
                    .into_any_element(),
            ));
        }

        let note = if is_r2 {
            tr!("storage.hint_r2")
        } else if !caps.supports_path_style {
            tr!("storage.hint_virtual_hosted")
        } else {
            tr!("storage.hint_custom")
        };

        v_flex()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.32))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .children(preset_pills)
                    .child(div().flex_1())
                    .child(
                        Checkbox::new("s3-path-style")
                            .label(tr!("storage.path_style"))
                            .checked(self.s3_settings.path_style)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.storage_set_s3_path_style(*checked, cx);
                            })),
                    )
                    .when(is_r2, |h| {
                        h.child(
                            Checkbox::new("s3-bucket-scoped")
                                .label(tr!("storage.bucket_scoped"))
                                .checked(self.s3_settings.bucket_scoped)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.storage_set_s3_bucket_scoped(*checked, cx);
                                })),
                        )
                    }),
            )
            .child(row1)
            .child(row2)
            .child(
                div()
                    .text_xs()
                    .text_color(if is_r2 {
                        theme.warning
                    } else {
                        theme.muted_foreground
                    })
                    .child(note),
            )
            .into_any_element()
    }

    fn render_webdav_conn_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let tab = cx.entity().downgrade();
        let cur_preset = self.webdav_settings.preset;
        let cur_auth = self.webdav_settings.auth_mode;

        let preset_pills = WebDavPreset::ALL.into_iter().map(|p| {
            let active = p == cur_preset;
            let btn = Button::new(SharedString::from(format!("dav-preset-{}", p.label())))
                .small()
                .label(p.label())
                .accessibility_label(p.label())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.storage_apply_webdav_preset(p, window, cx);
                }));
            if active { btn.primary() } else { btn.outline() }
        });

        let field = |label: SharedString, el: AnyElement| {
            v_flex()
                .flex_1()
                .min_w(px(140.))
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(el)
        };

        let mut row = h_flex().gap_2().items_end().flex_wrap();
        row = row.child(field(
            tr!("storage.auth_mode"),
            Button::new("dav-auth-mode")
                .small()
                .outline()
                .w_full()
                .dropdown_caret(true)
                .label(cur_auth.label())
                .accessibility_label(tr!("storage.auth_mode"))
                .dropdown_menu(move |mut menu, _, _| {
                    for mode in WebDavAuthMode::ALL {
                        let t = tab.clone();
                        menu = menu.item(
                            PopupMenuItem::new(mode.label())
                                .checked(mode == cur_auth)
                                .on_click(move |_, _, cx| {
                                    if let Some(tab) = t.upgrade() {
                                        tab.update(cx, |tab, cx| {
                                            tab.storage_set_dav_auth(mode, cx);
                                        });
                                    }
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        ));
        if let Some(user) = &self.storage_state.dav_username_input {
            row = row.child(field(
                tr!("storage.username"),
                Input::new(user)
                    .small()
                    .aria_label(tr!("storage.username"))
                    .into_any_element(),
            ));
        }
        if let Some(pass) = &self.storage_state.dav_password_input {
            row = row.child(field(
                tr!("storage.password"),
                Input::new(pass)
                    .small()
                    .mask_toggle()
                    .aria_label(tr!("storage.password"))
                    .into_any_element(),
            ));
        }

        v_flex()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.32))
            .child(h_flex().gap_1p5().flex_wrap().children(preset_pills))
            .child(row)
            .when(cur_preset == WebDavPreset::Jianguoyun, |v| {
                v.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr!("storage.hint_jianguoyun")),
                )
            })
            .into_any_element()
    }

    fn render_storage_explorer(&self, cx: &mut Context<Self>) -> AnyElement {
        let left = self.render_explorer_list(cx);
        let right = self.render_explorer_inspector(cx);
        let border = cx.theme().border;
        div()
            .size_full()
            .min_h_0()
            .child(
                h_resizable(SharedString::from(format!("storage-explorer-{}", self.id)))
                    .child(
                        resizable_panel()
                            .flex_basis(px(0.))
                            .size_range(px(280.)..px(4000.))
                            .child(
                                div()
                                    .size_full()
                                    .min_h_0()
                                    .border_r_1()
                                    .border_color(border)
                                    .child(left),
                            ),
                    )
                    .child(
                        resizable_panel()
                            .size(px(INSPECTOR_WIDTH))
                            .size_range(px(220.)..px(460.))
                            .child(right),
                    ),
            )
            .into_any_element()
    }

    fn render_explorer_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let visible = self.storage_state.visible_indices();
        let selected = self.storage_state.selected_entry;
        let cur_path = if self.storage_state.current_path.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", self.storage_state.current_path)
        };

        let toolbar = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("storage-up")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label(tr!("storage.go_up"))
                    .disabled(self.storage_state.current_path.is_empty() || self.storage_state.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.storage_go_up(cx))),
            )
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .text_xs()
                    .truncate()
                    .max_w(px(240.))
                    .child(cur_path),
            )
            .when_some(self.storage_state.filter_input.clone(), |h, inp| {
                h.child(
                    div().w(px(160.)).child(
                        Input::new(&inp)
                            .small()
                            .cleanable(true)
                            .aria_label(tr!("storage.filter_placeholder")),
                    ),
                )
            })
            .child(div().flex_1())
            .when_some(self.storage_state.mkdir_input.clone(), |h, inp| {
                h.child(
                    div().w(px(130.)).child(
                        Input::new(&inp)
                            .small()
                            .aria_label(tr!("storage.new_folder_placeholder")),
                    ),
                )
                .child(
                    Button::new("storage-mkdir")
                        .outline()
                        .small()
                        .label(tr!("storage.new_folder"))
                        .accessibility_label(tr!("storage.new_folder"))
                        .disabled(self.storage_state.busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.storage_create_folder_from_input(window, cx);
                        })),
                )
            })
            .child(
                Button::new("storage-upload")
                    .primary()
                    .small()
                    .label(tr!("storage.upload"))
                    .accessibility_label(tr!("storage.upload"))
                    .disabled(self.storage_state.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.storage_pick_and_upload(window, cx);
                    })),
            );

        let rows: Vec<AnyElement> = visible
            .into_iter()
            .map(|idx| {
                let entry = &self.storage_state.entries[idx];
                let is_selected = selected == Some(idx);
                let is_dir = entry.is_dir;
                let entry_path = entry.path.clone();
                let name = entry.name.clone();
                let size_label = if is_dir {
                    "—".to_string()
                } else {
                    format_bytes(entry.size)
                };
                let etag = entry.etag.clone();
                h_flex()
                    .id(("storage-entry", idx))
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .when(is_selected, |d| d.bg(theme.list_active))
                    .when(!is_selected, |d| d.hover(|s| s.bg(theme.list_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir && this.storage_state.selected_entry == Some(idx) {
                            this.storage_enter_dir(entry_path.clone(), cx);
                        } else {
                            this.storage_select_entry(idx, cx);
                        }
                    }))
                    .child(
                        Icon::new(if is_dir {
                            IconName::Folder
                        } else {
                            IconName::File
                        })
                        .xsmall()
                        .text_color(if is_dir {
                            theme.warning
                        } else {
                            muted
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(if is_dir {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .w(px(76.))
                            .text_xs()
                            .text_color(muted)
                            .child(size_label),
                    )
                    .child(
                        div()
                            .w(px(120.))
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(etag),
                    )
                    .into_any_element()
            })
            .collect();

        let body = if rows.is_empty() {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr!("storage.empty_title")),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("storage.empty_body")),
                )
                .into_any_element()
        } else {
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("storage-entry-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.storage_state.list_scroll)
                        .children(rows),
                )
                .child(Scrollbar::vertical(&self.storage_state.list_scroll))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(toolbar)
            .child(body)
            .into_any_element()
    }

    fn render_explorer_inspector(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let Some(entry) = self.storage_state.selected_item().cloned() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("storage.select_entry_hint")),
                )
                .into_any_element();
        };

        let is_s3 = self.is_s3();
        let cur_exp = self.storage_state.presign_expiry_secs;
        let exp_label = RequestTab::storage_default_expiry_options()
            .iter()
            .find(|(s, _)| *s == cur_exp)
            .map(|(_, l)| *l)
            .unwrap_or("1h");
        let tab = cx.entity().downgrade();
        let pub_url = is_s3
            .then(|| self.storage_public_url_for_selected(cx))
            .flatten();
        let entry_path_for_open = entry.path.clone();

        v_flex()
            .id("storage-inspector")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.storage_state.inspector_scroll)
            .p_3()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(entry.name.clone()),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .flex_wrap()
                    .when(entry.is_dir, |h| {
                        h.child(
                            Button::new("storage-open-dir")
                                .primary()
                                .small()
                                .label(tr!("storage.open_folder"))
                                .accessibility_label(tr!("storage.open_folder"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.storage_enter_dir(entry_path_for_open.clone(), cx);
                                })),
                        )
                    })
                    .when(!entry.is_dir, |h| {
                        h.child(
                            Button::new("storage-download")
                                .primary()
                                .small()
                                .label(tr!("storage.download"))
                                .accessibility_label(tr!("storage.download"))
                                .disabled(self.storage_state.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.storage_download_selected(window, cx);
                                })),
                        )
                        .child(
                            Button::new("storage-preview")
                                .outline()
                                .small()
                                .label(tr!("storage.preview"))
                                .accessibility_label(tr!("storage.preview"))
                                .disabled(self.storage_state.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.storage_preview_selected(cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("storage-delete")
                            .outline()
                            .small()
                            .label(tr!("storage.delete"))
                            .accessibility_label(tr!("storage.delete"))
                            .disabled(self.storage_state.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.storage_delete_selected(cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .child(section_label(tr!("storage.metadata"), cx))
                    .child(meta_row("Path", &entry.path, cx))
                    .child(meta_row("Size", &format_bytes(entry.size), cx))
                    .when(!entry.etag.is_empty(), |v| {
                        v.child(meta_row("ETag", &entry.etag, cx))
                    })
                    .when(!entry.last_modified.is_empty(), |v| {
                        v.child(meta_row("Modified", &entry.last_modified, cx))
                    })
                    .when(!entry.content_type.is_empty(), |v| {
                        v.child(meta_row("Type", &entry.content_type, cx))
                    }),
            )
            .when_some(self.storage_state.preview_text.clone(), |v, text| {
                v.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(section_label(tr!("storage.preview_title"), cx))
                        .child(div().text_xs().text_color(theme.foreground).child(text)),
                )
            })
            .when(is_s3 && !entry.is_dir, |v| {
                let t_menu = tab.clone();
                v.child(
                    v_flex()
                        .gap_1p5()
                        .p_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(section_label(tr!("storage.presigned_url"), cx))
                                .child(
                                    Button::new("storage-presign-expiry")
                                        .outline()
                                        .small()
                                        .dropdown_caret(true)
                                        .label(exp_label)
                                        .accessibility_label(tr!("storage.presigned_expiry"))
                                        .dropdown_menu(move |mut menu, _, _| {
                                            for &(secs, label) in
                                                RequestTab::storage_default_expiry_options()
                                            {
                                                let t = t_menu.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(label)
                                                        .checked(secs == cur_exp)
                                                        .on_click(move |_, _, cx| {
                                                            if let Some(tab) = t.upgrade() {
                                                                tab.update(cx, |tab, cx| {
                                                                    tab.storage_set_presign_expiry(
                                                                        secs, cx,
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
                        .when_some(self.storage_state.presigned_url.clone(), |c, url| {
                            c.child(div().text_xs().text_color(muted).child(url))
                        })
                        .child(
                            Button::new("storage-copy-presigned")
                                .primary()
                                .small()
                                .label(tr!("storage.copy_presigned"))
                                .accessibility_label(tr!("storage.copy_presigned"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.storage_generate_and_copy_presigned(cx);
                                })),
                        ),
                )
            })
            .when_some(pub_url, |v, url| {
                v.child(
                    v_flex()
                        .gap_1p5()
                        .p_2()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .child(section_label(tr!("storage.public_url"), cx))
                        .child(div().text_xs().text_color(muted).child(url))
                        .child(
                            Button::new("storage-copy-public")
                                .outline()
                                .small()
                                .label(tr!("storage.copy_public"))
                                .accessibility_label(tr!("storage.copy_public"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.storage_copy_public_url(cx);
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_storage_debug(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.is_s3() {
            self.render_s3_debug(cx)
        } else {
            self.render_webdav_debug(cx)
        }
    }

    fn render_s3_debug(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let warning = cx.theme().warning;
        let muted_fg = cx.theme().muted_foreground;
        let tab = cx.entity().downgrade();
        let cur_op = self.s3_settings.operation;
        let warn = self.s3_compat_warning();
        let preview = self.storage_preview_s3_sigv4(cx);
        let cur_tab = self.storage_state.s3_debug_tab;
        let tab_sigv4 = debug_sub_tab(
            "s3-tab-sigv4",
            "SigV4",
            cur_tab == S3DebugTab::SigV4,
            S3DebugTab::SigV4,
            cx,
        );
        let tab_headers = debug_sub_tab(
            "s3-tab-headers",
            "Headers",
            cur_tab == S3DebugTab::Headers,
            S3DebugTab::Headers,
            cx,
        );
        let tab_body = debug_sub_tab(
            "s3-tab-body",
            "Body",
            cur_tab == S3DebugTab::Body,
            S3DebugTab::Body,
            cx,
        );

        let req_pane = v_flex()
            .size_full()
            .min_h_0()
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Button::new("s3-debug-op")
                            .outline()
                            .small()
                            .dropdown_caret(true)
                            .label(format!("{} · {}", cur_op.method(), cur_op.label()))
                            .accessibility_label(tr!("storage.operation"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for op in S3Operation::ALL {
                                    let t = tab.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(format!(
                                                "{} · {}",
                                                op.method(),
                                                op.label()
                                            ))
                                            .checked(op == cur_op)
                                            .on_click(move |_, _, cx| {
                                                if let Some(tab) = t.upgrade() {
                                                    tab.update(cx, |tab, cx| {
                                                        tab.storage_set_s3_op(op, cx);
                                                    });
                                                }
                                            }),
                                        );
                                }
                                menu
                            }),
                    )
                    .when(cur_op.needs_key(), |h| {
                        h.when_some(self.storage_state.s3_object_key_input.clone(), |h, inp| {
                            h.child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&inp)
                                        .small()
                                        .aria_label(tr!("storage.object_key")),
                                ),
                            )
                        })
                    })
                    .child(
                        Button::new("storage-copy-curl")
                            .outline()
                            .small()
                            .label(tr!("storage.copy_curl"))
                            .accessibility_label(tr!("storage.copy_curl"))
                            .on_click(cx.listener(|this, _, _, cx| this.storage_copy_curl(cx))),
                    ),
            )
            .when_some(warn, |v, msg| {
                v.child(
                    div()
                        .mx_3()
                        .mt_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded(radius)
                        .bg(warning.opacity(0.14))
                        .text_xs()
                        .text_color(warning)
                        .child(msg),
                )
            })
            .child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_1()
                    .border_b_1()
                    .border_color(border)
                    .child(tab_sigv4)
                    .child(tab_headers)
                    .child(tab_body),
            )
            .child(
                div()
                    .id("s3-debug-req-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .child(match cur_tab {
                        S3DebugTab::SigV4 => {
                            if let Some((url, bd)) = preview {
                                v_flex()
                                    .gap_2()
                                    .child(meta_row("URL", &url, cx))
                                    .child(meta_row("Scope", &bd.credential_scope, cx))
                                    .child(section_label("CanonicalRequest".into(), cx))
                                    .child(mono_block(bd.canonical_request, cx))
                                    .child(section_label("Authorization".into(), cx))
                                    .child(mono_block(bd.authorization, cx))
                                    .into_any_element()
                            } else {
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(tr!("storage.sigv4_incomplete"))
                                    .into_any_element()
                            }
                        }
                        S3DebugTab::Headers => v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(tr!("storage.sigv4_auto_headers")),
                            )
                            .into_any_element(),
                        S3DebugTab::Body => {
                            if cur_op.accepts_body()
                                && let Some(ed) = &self.storage_state.s3_body_editor
                            {
                                div().h(px(220.)).child(Editor::new(ed)).into_any_element()
                            } else {
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(tr!("storage.no_body_for_op"))
                                    .into_any_element()
                            }
                        }
                    }),
            );

        let resp_pane = self.render_debug_response_pane(false, cx);

        div()
            .size_full()
            .min_h_0()
            .child(
                h_resizable(SharedString::from(format!("s3-debug-{}", self.id)))
                    .child(
                        resizable_panel()
                            .flex_basis(px(0.))
                            .size_range(px(260.)..px(4000.))
                            .child(req_pane),
                    )
                    .child(
                        resizable_panel()
                            .flex_basis(px(0.))
                            .size_range(px(260.)..px(4000.))
                            .child(resp_pane),
                    ),
            )
            .into_any_element()
    }

    fn render_webdav_debug(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let tab_m = cx.entity().downgrade();
        let tab_d = tab_m.clone();
        let cur_method = self.webdav_settings.method;
        let cur_depth = self.webdav_settings.depth;

        let req_pane = v_flex()
            .size_full()
            .min_h_0()
            .border_r_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("dav-debug-method")
                            .outline()
                            .small()
                            .dropdown_caret(true)
                            .label(cur_method.as_str())
                            .accessibility_label(tr!("storage.operation"))
                            .dropdown_menu(move |mut menu, _, _| {
                                for m in WebDavMethod::ALL {
                                    let t = tab_m.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(m.as_str())
                                            .checked(m == cur_method)
                                            .on_click(move |_, _, cx| {
                                                if let Some(tab) = t.upgrade() {
                                                    tab.update(cx, |tab, cx| {
                                                        tab.storage_set_dav_method(m, cx);
                                                    });
                                                }
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .when(cur_method.uses_depth(), |h| {
                        h.child(
                            Button::new("dav-debug-depth")
                                .outline()
                                .small()
                                .dropdown_caret(true)
                                .label(format!("Depth: {}", cur_depth.as_str()))
                                .accessibility_label("Depth")
                                .dropdown_menu(move |mut menu, _, _| {
                                    for d in WebDavDepth::ALL {
                                        let t = tab_d.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(format!("Depth: {}", d.as_str()))
                                                .checked(d == cur_depth)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(tab) = t.upgrade() {
                                                        tab.update(cx, |tab, cx| {
                                                            tab.storage_set_dav_depth(d, cx);
                                                        });
                                                    }
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        )
                    })
                    .when_some(self.storage_state.dav_target_input.clone(), |h, inp| {
                        h.child(
                            div().flex_1().min_w_0().child(
                                Input::new(&inp)
                                    .small()
                                    .aria_label(tr!("storage.target_path")),
                            ),
                        )
                    })
                    .child(
                        Button::new("storage-copy-curl")
                            .outline()
                            .small()
                            .label(tr!("storage.copy_curl"))
                            .accessibility_label(tr!("storage.copy_curl"))
                            .on_click(cx.listener(|this, _, _, cx| this.storage_copy_curl(cx))),
                    ),
            )
            .child(
                div().flex_1().min_h_0().p_2().child(
                    self.storage_state
                        .dav_xml_editor
                        .as_ref()
                        .map(|ed| Editor::new(ed).into_any_element())
                        .unwrap_or_else(|| div().into_any_element()),
                ),
            );

        let resp_pane = self.render_debug_response_pane(true, cx);

        div()
            .size_full()
            .min_h_0()
            .child(
                h_resizable(SharedString::from(format!("dav-debug-{}", self.id)))
                    .child(
                        resizable_panel()
                            .flex_basis(px(0.))
                            .size_range(px(260.)..px(4000.))
                            .child(req_pane),
                    )
                    .child(
                        resizable_panel()
                            .flex_basis(px(0.))
                            .size_range(px(260.)..px(4000.))
                            .child(resp_pane),
                    ),
            )
            .into_any_element()
    }

    fn render_debug_response_pane(&self, is_dav: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Some(resp) = &self.storage_state.debug_response else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr!("storage.debug_empty")),
                )
                .into_any_element();
        };
        let status_color = if (200..300).contains(&resp.status) {
            theme.success
        } else if resp.status >= 400 {
            theme.danger
        } else {
            theme.warning
        };
        let show_table = is_dav
            && self.storage_state.dav_resp_view == DavRespView::Table
            && !resp.parsed_entries.is_empty();

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .child(format!("HTTP {}", resp.status)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} ms", resp.elapsed_ms)),
                    )
                    .child(div().flex_1())
                    .when(is_dav && !resp.parsed_entries.is_empty(), |h| {
                        h.child(
                            Button::new("dav-resp-xml")
                                .small()
                                .selected(self.storage_state.dav_resp_view == DavRespView::Xml)
                                .ghost()
                                .label("XML")
                                .accessibility_label("XML")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.storage_set_dav_resp_view(DavRespView::Xml, cx);
                                })),
                        )
                        .child(
                            Button::new("dav-resp-table")
                                .small()
                                .selected(self.storage_state.dav_resp_view == DavRespView::Table)
                                .ghost()
                                .label(tr!("storage.table_view"))
                                .accessibility_label(tr!("storage.table_view"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.storage_set_dav_resp_view(DavRespView::Table, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("storage-debug-resp")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .child(if show_table {
                        v_flex()
                            .gap_1()
                            .children(resp.parsed_entries.iter().map(|e| {
                                h_flex()
                                    .gap_3()
                                    .py_1()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(
                                        div().flex_1().text_xs().truncate().child(e.path.clone()),
                                    )
                                    .child(
                                        div()
                                            .w(px(70.))
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(if e.is_dir {
                                                "dir".to_string()
                                            } else {
                                                format_bytes(e.size)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w(px(120.))
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(e.etag.clone()),
                                    )
                            }))
                            .into_any_element()
                    } else {
                        mono_block(resp.body.clone(), cx).into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_storage_trace_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let open = self.storage_state.trace_open;
        let count = self.storage_state.traces.len();
        let header = h_flex()
            .id("storage-trace-bar")
            .px_3()
            .py_1p5()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.35))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| this.storage_toggle_trace(cx)))
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(muted),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("storage.wire_trace")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("({count})")),
            )
            .child(div().flex_1())
            .when(count > 0, |h| {
                h.child(
                    Button::new("storage-trace-clear")
                        .ghost()
                        .xsmall()
                        .label(tr!("storage.clear_traces"))
                        .accessibility_label(tr!("storage.clear_traces"))
                        .on_click(cx.listener(|this, _, _, cx| this.storage_clear_traces(cx))),
                )
            });

        if !open {
            return header.into_any_element();
        }

        let sel = self.storage_state.selected_trace;
        let active_trace = sel.and_then(|i| self.storage_state.traces.get(i));

        let trace_list = v_flex()
            .id("storage-trace-list")
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.storage_state.trace_scroll)
            .border_r_1()
            .border_color(theme.border)
            .children(self.storage_state.traces.iter().enumerate().map(|(i, t)| {
                let active = sel == Some(i);
                h_flex()
                    .id(("storage-trace-row", i))
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.list_active))
                    .when(!active, |d| d.hover(|s| s.bg(theme.list_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.storage_select_trace(i, cx)))
                    .child(
                        div()
                            .w(px(58.))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t.method.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(t.operation.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if (200..300).contains(&t.status) {
                                theme.success
                            } else {
                                theme.danger
                            })
                            .child(t.status.to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} ms", t.elapsed_ms)),
                    )
            }));

        let trace_detail = if let Some(t) = active_trace {
            let idx = sel.unwrap_or(0);
            v_flex()
                .id("storage-trace-detail")
                .flex_1()
                .h_full()
                .p_2()
                .gap_1p5()
                .overflow_y_scroll()
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{} {}", t.method, t.url)),
                        )
                        .child(
                            Button::new("storage-trace-curl")
                                .outline()
                                .xsmall()
                                .label(tr!("storage.copy_curl"))
                                .accessibility_label(tr!("storage.copy_curl"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.storage_copy_trace_curl(idx, cx);
                                })),
                        )
                        .child(
                            Button::new("storage-trace-replay")
                                .primary()
                                .xsmall()
                                .label(tr!("storage.open_in_debug"))
                                .accessibility_label(tr!("storage.open_in_debug"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.storage_replay_trace(idx, window, cx);
                                })),
                        ),
                )
                .child(mono_block(t.response_preview.clone(), cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .p_3()
                .text_xs()
                .text_color(muted)
                .child(tr!("storage.trace_empty"))
                .into_any_element()
        };

        v_flex()
            .child(header)
            .child(
                h_flex()
                    .h(px(150.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(trace_list)
                    .child(trace_detail),
            )
            .into_any_element()
    }
}

fn meta_row(label: &str, value: &str, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .items_start()
        .child(
            div()
                .w(px(64.))
                .flex_none()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(theme.foreground)
                .child(value.to_string()),
        )
}

fn mono_block(text: String, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .p_2()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted.opacity(0.4))
        .text_xs()
        .text_color(theme.foreground)
        .child(text)
}

fn debug_sub_tab(
    id: &'static str,
    label: &'static str,
    active: bool,
    target: S3DebugTab,
    cx: &mut Context<RequestTab>,
) -> Button {
    let b = Button::new(id)
        .small()
        .label(label)
        .accessibility_label(label)
        .on_click(cx.listener(move |this, _, _, cx| this.storage_set_debug_tab(target, cx)));
    if active { b.primary() } else { b.ghost() }
}
