//! Workspace Detail subpage ③: Remote Private Storage Sync (Aliyun OSS, Tencent COS, AWS S3,
//! Cloudflare R2, MinIO, Custom S3, WebDAV).
//!
//! Separates daily operations (status, sync now, trigger mode, conflicts) from connection
//! configuration (provider presets with proper `path_style`, saved-credential awareness, test
//! connection, sanitized template share/paste, disconnect). Works for both active and inactive workspaces.

use getcat_core::crypto::keystore::KeyStore as _;
use getcat_core::model::{Ulid, utc_minute_label};
use getcat_core::sync::engine::ConflictResolution;
use getcat_core::sync::{
    S3ProviderPreset, S3SyncConfig, SyncConfig, SyncConnectionTemplate, SyncCredentials,
    SyncTriggerMode, WebDavSyncConfig,
};
use getcat_core::workspace::WorkspaceSyncConfig;
use gpui_kit::base::MotionReveal;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    switch::Switch,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, IntoElement, ParentElement, Styled, Window, div,
};

use crate::i18n::tr;
use crate::state::workspaces::{self, SyncUiStatus, WorkspaceDetailInfo};

use super::{
    SyncBackendKind, WorkspacesDialogView, form_row, provider_preset_label, section_card,
    section_card_with_action,
};

impl WorkspacesDialogView {
    fn apply_detail_s3_preset(
        &mut self,
        preset: S3ProviderPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.s3_preset = preset;
        self.s3_path_style = preset.default_path_style();
        self.s3_endpoint.update(cx, |s, cx| {
            s.set_placeholder(preset.endpoint_placeholder(), window, cx);
        });
        self.s3_region.update(cx, |s, cx| {
            s.set_placeholder(preset.region_placeholder(), window, cx);
            if s.value().trim().is_empty()
                || S3ProviderPreset::ALL
                    .iter()
                    .any(|p| p.region_placeholder() == s.value().trim())
            {
                s.set_value(preset.region_placeholder(), window, cx);
            }
        });
        cx.notify();
    }

    fn build_detail_sync_config(&self, cx: &Context<Self>) -> Result<SyncConfig, String> {
        let trigger = match self.sync_auto_interval_secs {
            Some(secs) if secs > 0 => SyncTriggerMode::Auto {
                interval_secs: secs,
            },
            _ => SyncTriggerMode::Manual,
        };
        match self.sync_backend {
            SyncBackendKind::S3 => {
                let endpoint = self.s3_endpoint.read(cx).value().trim().to_string();
                let bucket = self.s3_bucket.read(cx).value().trim().to_string();
                if endpoint.is_empty() || bucket.is_empty() {
                    return Err(tr!("workspaces.sync_endpoint_bucket_required").to_string());
                }
                Ok(SyncConfig::S3(S3SyncConfig {
                    provider_preset: self.s3_preset,
                    endpoint,
                    bucket,
                    prefix: self.s3_prefix.read(cx).value().trim().to_string(),
                    region: self.s3_region.read(cx).value().trim().to_string(),
                    path_style: self.s3_path_style,
                    e2ee: self.sync_e2ee,
                    read_only: self.sync_read_only,
                    trigger,
                }))
            }
            SyncBackendKind::WebDav => {
                let base_url = self.dav_url.read(cx).value().trim().to_string();
                if base_url.is_empty() {
                    return Err(tr!("workspaces.sync_dav_url_required").to_string());
                }
                Ok(SyncConfig::WebDav(WebDavSyncConfig {
                    base_url,
                    e2ee: self.sync_e2ee,
                    read_only: self.sync_read_only,
                    trigger,
                }))
            }
        }
    }

    fn build_detail_sync_creds(
        &self,
        has_saved_creds: bool,
        cx: &Context<Self>,
    ) -> Option<SyncCredentials> {
        match self.sync_backend {
            SyncBackendKind::S3 => {
                let ak = self.s3_ak.read(cx).value().trim().to_string();
                let sk = self.s3_sk.read(cx).value().to_string();
                if ak.is_empty() && sk.is_empty() && has_saved_creds {
                    None
                } else {
                    Some(SyncCredentials::S3 {
                        access_key: ak,
                        secret_key: sk,
                        session_token: String::new(),
                    })
                }
            }
            SyncBackendKind::WebDav => {
                let user = self.dav_user.read(cx).value().trim().to_string();
                let pass = self.dav_pass.read(cx).value().to_string();
                if user.is_empty() && pass.is_empty() && has_saved_creds {
                    None
                } else {
                    Some(SyncCredentials::WebDav {
                        username: user,
                        password: pass,
                    })
                }
            }
        }
    }

    fn save_detail_sync_config(
        &mut self,
        target_id: Ulid,
        has_saved_creds: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cfg = match self.build_detail_sync_config(cx) {
            Ok(c) => c,
            Err(msg) => {
                self.set_notice(true, msg, cx);
                return;
            }
        };
        let creds = self.build_detail_sync_creds(has_saved_creds, cx);
        match workspaces::configure_workspace_remote_sync(target_id, cfg, creds, cx) {
            Ok(()) => {
                for input in [&self.s3_ak, &self.s3_sk, &self.dav_user, &self.dav_pass] {
                    input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                }
                self.sync_config_expanded = false;
                self.set_notice(false, tr!("common.done"), cx);
            }
            Err(e) => self.set_notice(true, e.to_string(), cx),
        }
    }

    fn test_detail_sync_connection(
        &mut self,
        target_id: Ulid,
        has_saved_creds: bool,
        cx: &mut Context<Self>,
    ) {
        let cfg = match self.build_detail_sync_config(cx) {
            Ok(c) => c,
            Err(msg) => {
                self.set_notice(true, msg, cx);
                return;
            }
        };
        let creds = match self.build_detail_sync_creds(has_saved_creds, cx) {
            Some(c) => c,
            None => {
                // Use existing saved credentials from keystore for connection test.
                let Some(h) = workspaces::handle(cx) else {
                    return;
                };
                let account = format!("sync-cred-{target_id}");
                let Ok(Some(raw)) = h.keystore.get_secret(&account) else {
                    self.set_notice(true, tr!("workspaces.sync_creds_required"), cx);
                    return;
                };
                let Ok(parsed) = serde_json::from_slice::<SyncCredentials>(&raw) else {
                    self.set_notice(true, tr!("workspaces.sync_creds_required"), cx);
                    return;
                };
                parsed
            }
        };

        self.sync_test_busy = true;
        self.sync_test_result = None;
        cx.notify();
        let this = cx.entity().downgrade();
        workspaces::probe_remote_sync(cfg, creds, None, cx, move |res, cx| {
            if let Some(view) = this.upgrade() {
                view.update(cx, |v, cx| {
                    v.sync_test_busy = false;
                    v.sync_test_result = Some(res);
                    cx.notify();
                });
            }
        });
    }

    fn paste_detail_sync_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.set_notice(true, tr!("workspaces.sync_template_clipboard_empty"), cx);
            return;
        };
        match SyncConnectionTemplate::from_json(&text) {
            Ok(tpl) => {
                match tpl.config {
                    SyncConfig::S3(s3) => {
                        self.sync_backend = SyncBackendKind::S3;
                        self.s3_preset = s3.provider_preset;
                        self.s3_path_style = s3.path_style;
                        self.s3_endpoint
                            .update(cx, |s, cx| s.set_value(s3.endpoint, window, cx));
                        self.s3_bucket
                            .update(cx, |s, cx| s.set_value(s3.bucket, window, cx));
                        self.s3_prefix
                            .update(cx, |s, cx| s.set_value(s3.prefix, window, cx));
                        self.s3_region
                            .update(cx, |s, cx| s.set_value(s3.region, window, cx));
                        self.sync_e2ee = s3.e2ee;
                        self.sync_read_only = s3.read_only;
                    }
                    SyncConfig::WebDav(dav) => {
                        self.sync_backend = SyncBackendKind::WebDav;
                        self.dav_url
                            .update(cx, |s, cx| s.set_value(dav.base_url, window, cx));
                        self.sync_e2ee = dav.e2ee;
                        self.sync_read_only = dav.read_only;
                    }
                }
                self.sync_config_expanded = true;
                self.set_notice(false, tr!("workspaces.sync_template_pasted"), cx);
            }
            Err(e) => self.set_notice(
                true,
                tr!("workspaces.sync_template_invalid", error = e.to_string()),
                cx,
            ),
        }
    }

    pub(super) fn render_detail_sync(
        &self,
        info: &WorkspaceDetailInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = &info.snapshot.entry;
        let target_id = entry.local_state_id;
        let has_saved_creds = info.has_saved_sync_creds;
        let remote_cfg = match &entry.sync {
            WorkspaceSyncConfig::Remote(cfg) => Some(cfg.clone()),
            _ => None,
        };
        let muted = cx.theme().muted_foreground;
        let host = self.host.clone();

        let status_line: Option<AnyElement> = match &info.sync_status {
            SyncUiStatus::Idle => None,
            SyncUiStatus::Syncing => Some(
                Alert::info("ws-det-syncing", tr!("workspaces.sync_status_syncing"))
                    .into_any_element(),
            ),
            SyncUiStatus::Synced(r) => Some(
                Alert::success(
                    "ws-det-synced",
                    tr!(
                        "workspaces.sync_status_done",
                        pulled = r.pulled.len(),
                        pushed = r.pushed.len(),
                        conflicts = r.conflicts.len()
                    ),
                )
                .into_any_element(),
            ),
            SyncUiStatus::Error(msg) => {
                Some(Alert::error("ws-det-sync-err", msg.clone()).into_any_element())
            }
        };

        let last_sync_text = info
            .last_sync_ms
            .and_then(utc_minute_label)
            .map(|t| tr!("workspaces.sync_last_at", time = t))
            .unwrap_or_else(|| tr!("workspaces.sync_never"));

        // Daily Sync Operations card
        let ops_card: AnyElement = match &remote_cfg {
            Some(cfg) => {
                let provider_tag = match cfg {
                    SyncConfig::S3(s3) => provider_preset_label(s3.provider_preset),
                    SyncConfig::WebDav(_) => "WebDAV".into(),
                };
                let is_syncing = matches!(info.sync_status, SyncUiStatus::Syncing);
                let ro = entry.read_only || cfg.read_only();
                section_card_with_action(
                    tr!("workspaces.sync_status_card_title"),
                    Button::new("ws-det-sync-docs-cfg")
                        .ghost()
                        .xsmall()
                        .label(tr!("workspaces.learn_sync_docs"))
                        .on_click(|_, _, cx| {
                            let url = crate::i18n::docs_url("sync", cx);
                            cx.open_url(&url);
                        }),
                    cx,
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(Tag::info().xsmall().child(provider_tag))
                        .when(cfg.e2ee(), |r| {
                            r.child(Tag::primary().xsmall().child("E2EE"))
                        })
                        .when(ro, |r| {
                            r.child(
                                Tag::warning()
                                    .xsmall()
                                    .child(tr!("workspaces.read_only_badge")),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .truncate()
                                .child(cfg.summary()),
                        ),
                )
                .child(div().text_xs().text_color(muted).child(last_sync_text))
                .child(
                    h_flex()
                        .pt_1()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            Button::new("ws-det-sync-now")
                                .primary()
                                .small()
                                .disabled(is_syncing)
                                .label(if ro {
                                    tr!("workspaces.sync_pull_only_action")
                                } else {
                                    tr!("workspaces.sync_now")
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(ws) = this.host.upgrade() {
                                        workspaces::trigger_workspace_remote_sync(
                                            target_id, ws, window, cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            Button::new("ws-det-copy-tpl")
                                .outline()
                                .small()
                                .label(tr!("workspaces.sync_copy_template"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(tpl) =
                                        workspaces::export_workspace_sync_template(target_id, cx)
                                    {
                                        cx.write_to_clipboard(ClipboardItem::new_string(tpl));
                                        this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                    }
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("ws-det-toggle-cfg")
                                .ghost()
                                .small()
                                .label(if self.sync_config_expanded {
                                    tr!("workspaces.sync_hide_config")
                                } else {
                                    tr!("workspaces.sync_edit_config")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sync_config_expanded = !this.sync_config_expanded;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("ws-det-disconnect-sync")
                                .ghost()
                                .small()
                                .label(tr!("workspaces.sync_disconnect_action"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    match workspaces::disconnect_workspace_remote_sync(
                                        target_id, cx,
                                    ) {
                                        Ok(()) => {
                                            this.load_detail_inputs(target_id, window, cx);
                                            this.set_notice(false, tr!("common.done"), cx);
                                        }
                                        Err(e) => this.set_notice(true, e.to_string(), cx),
                                    }
                                })),
                        ),
                )
                .into_any_element()
            }
            None => section_card_with_action(
                tr!("workspaces.sync_status_card_title"),
                Button::new("ws-det-sync-docs-empty")
                    .ghost()
                    .xsmall()
                    .label(tr!("workspaces.learn_sync_docs"))
                    .on_click(|_, _, cx| {
                        let url = crate::i18n::docs_url("sync", cx);
                        cx.open_url(&url);
                    }),
                cx,
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("workspaces.sync_not_configured_hint")),
            )
            .into_any_element(),
        };

        // Connection Config card
        let s3_btn = {
            let b = Button::new("ws-det-sync-s3")
                .xsmall()
                .label("S3 / OSS / COS / R2 / MinIO")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sync_backend = SyncBackendKind::S3;
                    cx.notify();
                }));
            if self.sync_backend == SyncBackendKind::S3 {
                b.primary()
            } else {
                b.outline()
            }
        };
        let dav_btn = {
            let b = Button::new("ws-det-sync-dav")
                .xsmall()
                .label("WebDAV (Nextcloud / NAS)")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sync_backend = SyncBackendKind::WebDav;
                    cx.notify();
                }));
            if self.sync_backend == SyncBackendKind::WebDav {
                b.primary()
            } else {
                b.outline()
            }
        };

        let backend_fields: AnyElement = match self.sync_backend {
            SyncBackendKind::S3 => v_flex()
                .gap_2()
                .child(form_row(
                    tr!("workspaces.field_s3_provider"),
                    h_flex().gap_1p5().flex_wrap().children(
                        S3ProviderPreset::ALL
                            .iter()
                            .enumerate()
                            .map(|(ix, &preset)| {
                                let active = self.s3_preset == preset;
                                let b = Button::new(("ws-det-preset", ix))
                                    .xsmall()
                                    .label(provider_preset_label(preset))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_detail_s3_preset(preset, window, cx);
                                    }));
                                if active { b.primary() } else { b.outline() }
                            }),
                    ),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_endpoint"),
                    Input::new(&self.s3_endpoint).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_bucket"),
                    Input::new(&self.s3_bucket).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_prefix"),
                    Input::new(&self.s3_prefix).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_region"),
                    Input::new(&self.s3_region).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_access_key"),
                    Input::new(&self.s3_ak).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_s3_secret_key"),
                    Input::new(&self.s3_sk).small(),
                    cx,
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("workspaces.field_s3_path_style")),
                        )
                        .child(
                            Switch::new("ws-det-s3-path-style")
                                .small()
                                .accessibility_label(tr!("workspaces.field_s3_path_style"))
                                .checked(self.s3_path_style)
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.s3_path_style = *v;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
            SyncBackendKind::WebDav => v_flex()
                .gap_2()
                .child(form_row(
                    tr!("workspaces.field_dav_url"),
                    Input::new(&self.dav_url).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_dav_user"),
                    Input::new(&self.dav_user).small(),
                    cx,
                ))
                .child(form_row(
                    tr!("workspaces.field_dav_pass"),
                    Input::new(&self.dav_pass).small(),
                    cx,
                ))
                .into_any_element(),
        };

        let trigger_row = form_row(
            tr!("workspaces.field_sync_trigger"),
            h_flex().gap_1p5().flex_wrap().children(
                [
                    (None, tr!("workspaces.sync_trigger_manual")),
                    (Some(300), tr!("workspaces.sync_trigger_5m")),
                    (Some(900), tr!("workspaces.sync_trigger_15m")),
                    (Some(1800), tr!("workspaces.sync_trigger_30m")),
                ]
                .into_iter()
                .enumerate()
                .map(|(ix, (secs, label))| {
                    let sel = self.sync_auto_interval_secs == secs;
                    let b = Button::new(("ws-det-trig", ix))
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sync_auto_interval_secs = secs;
                            cx.notify();
                        }));
                    if sel { b.primary() } else { b.outline() }
                }),
            ),
            cx,
        );

        let config_open = self.sync_config_expanded || remote_cfg.is_none();
        let config_progress =
            crate::ui::reveal_progress("ws-sync-config-reveal", config_open, window, cx);

        v_flex()
            .gap_3()
            .children(status_line)
            .child(ops_card)
            .when(config_open || config_progress != 0.0, |col| {
                col.child(MotionReveal::new(
                    "ws-sync-config-body",
                    config_progress,
                    section_card(tr!("workspaces.sync_config_card_title"), cx)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(if has_saved_creds {
                                    Tag::success()
                                        .xsmall()
                                        .child(tr!("workspaces.sync_creds_saved_badge"))
                                } else {
                                    Tag::secondary()
                                        .xsmall()
                                        .child(tr!("workspaces.sync_creds_local_only_badge"))
                                })
                                .child(
                                    Button::new("ws-det-paste-tpl")
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("workspaces.sync_paste_template"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.paste_detail_sync_template(window, cx)
                                        })),
                                ),
                        )
                        .child(form_row(
                            tr!("workspaces.field_sync_backend"),
                            h_flex().gap_2().child(s3_btn).child(dav_btn),
                            cx,
                        ))
                        .child(backend_fields)
                        .when(has_saved_creds, |card| {
                            card.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("workspaces.sync_creds_leave_blank_hint")),
                            )
                        })
                        .child(trigger_row)
                        .child(
                            h_flex()
                                .pt_1()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().child(tr!("workspaces.sync_e2ee")))
                                .child(
                                    Switch::new("ws-det-sync-e2ee")
                                        .small()
                                        .accessibility_label(tr!("workspaces.sync_e2ee"))
                                        .checked(self.sync_e2ee)
                                        .on_click(cx.listener(|this, v, _, cx| {
                                            this.sync_e2ee = *v;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().child(tr!("workspaces.sync_read_only")))
                                .child(
                                    Switch::new("ws-det-sync-ro")
                                        .small()
                                        .accessibility_label(tr!("workspaces.sync_read_only"))
                                        .checked(self.sync_read_only)
                                        .on_click(cx.listener(|this, v, _, cx| {
                                            this.sync_read_only = *v;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when_some(self.sync_test_result.clone(), |card, res| {
                            card.child(match res {
                                Ok(probe) => Alert::success(
                                    "ws-det-test-ok",
                                    tr!("workspaces.sync_test_ok", count = probe.object_count),
                                ),
                                Err(err) => Alert::error("ws-det-test-err", err),
                            })
                        })
                        .child(
                            h_flex()
                                .pt_1()
                                .gap_2()
                                .justify_end()
                                .child(
                                    Button::new("ws-det-sync-test")
                                        .outline()
                                        .small()
                                        .disabled(self.sync_test_busy)
                                        .label(if self.sync_test_busy {
                                            tr!("workspaces.sync_probing")
                                        } else {
                                            tr!("workspaces.sync_test_connection")
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.test_detail_sync_connection(
                                                target_id,
                                                has_saved_creds,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new("ws-det-sync-save")
                                        .primary()
                                        .small()
                                        .label(tr!("workspaces.sync_save_config"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.save_detail_sync_config(
                                                target_id,
                                                has_saved_creds,
                                                window,
                                                cx,
                                            )
                                        })),
                                ),
                        )
                        .into_any_element(),
                ))
            })
            // Sync conflicts resolution card
            .when(!info.sync_conflicts.is_empty(), |col| {
                let conflicts = info.sync_conflicts.clone();
                col.child(
                    v_flex()
                        .p_3p5()
                        .gap_2()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().warning)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!("workspaces.sync_conflicts_title")),
                        )
                        .children(conflicts.into_iter().enumerate().map(|(ix, c)| {
                            let h1 = host.clone();
                            let h2 = host.clone();
                            let h3 = host.clone();
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().child(c.path))
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(("det-cf-local", ix))
                                                .xsmall()
                                                .outline()
                                                .label(tr!("workspaces.conflict_keep_local"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h1.upgrade() {
                                                        workspaces::resolve_workspace_remote_conflict(
                                                            target_id,
                                                            ix,
                                                            ConflictResolution::KeepLocal,
                                                            ws,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new(("det-cf-remote", ix))
                                                .xsmall()
                                                .outline()
                                                .label(tr!("workspaces.conflict_use_remote"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h2.upgrade() {
                                                        workspaces::resolve_workspace_remote_conflict(
                                                            target_id,
                                                            ix,
                                                            ConflictResolution::UseRemote,
                                                            ws,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }),
                                        )
                                        .child(
                                            Button::new(("det-cf-both", ix))
                                                .xsmall()
                                                .ghost()
                                                .label(tr!("workspaces.conflict_keep_both"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h3.upgrade() {
                                                        workspaces::resolve_workspace_remote_conflict(
                                                            target_id,
                                                            ix,
                                                            ConflictResolution::KeepBothAsCopy,
                                                            ws,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }),
                                        ),
                                )
                        })),
                )
            })
            .into_any_element()
    }
}
