//! Workspace Export Archive modal dialog (`.zip` / `.getcat.enc`).
//!
//! Offers two presets (Team Share vs. Full Personal Backup), fine-grained privacy checkboxes,
//! optional passphrase protection for local secrets and the entire archive, and a Leak Guard
//! summary before saving.

use std::path::PathBuf;

use getcat_core::export::archive::{ArchivePreset, ExportArchiveReport, WorkspaceArchiveOptions};
use getcat_core::model::Ulid;
use getcat_core::workspace::{WorkspaceEncryptionMode, sanitize_archive_stem};
use gpui_kit::base::MotionReveal;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _, Styled, WeakEntity,
    Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::state::workspace::Workspace;
use crate::state::workspaces::{self, ExportPreflightInfo, VaultUnlockState};

use super::{WorkspacesDialogView, form_row, section_card};

const EXPORT_DIALOG_WIDTH: f32 = 680.;
const EXPORT_DIALOG_HEIGHT: f32 = 520.;

fn suggested_export_archive_filename(
    workspace_name: Option<&str>,
    stamp: &str,
    encrypt_entire_archive: bool,
) -> String {
    let stem = workspace_name
        .map(sanitize_archive_stem)
        .unwrap_or_else(|| "workspace".to_string());
    let ext = if encrypt_entire_archive {
        "getcat.enc"
    } else {
        "zip"
    };
    format!("getcat-{stem}-{stamp}.{ext}")
}

pub(in crate::ui) fn open_export_workspace_dialog(
    target_id: Ulid,
    parent: Option<WeakEntity<WorkspacesDialogView>>,
    host: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| ExportWorkspaceDialogView::new(target_id, parent, host, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("workspaces.export_title"))
            .w(px(EXPORT_DIALOG_WIDTH))
            .close_button(true)
            .keyboard(true)
            .overlay_closable(false)
            .child(view.clone())
    });
}

struct ExportWorkspaceDialogView {
    target_id: Ulid,
    parent: Option<WeakEntity<WorkspacesDialogView>>,
    host: WeakEntity<Workspace>,

    preflight_loading: bool,
    preflight: Option<ExportPreflightInfo>,

    preset: ArchivePreset,
    include_shared_secrets: bool,
    strip_plaintext_secrets: bool,
    include_local_overrides: bool,
    include_drafts: bool,
    include_history: bool,
    include_history_bodies: bool,
    include_cookies_and_tokens: bool,
    include_local_secrets: bool,
    local_secrets_pass: Entity<InputState>,
    local_secrets_pass_confirm: Entity<InputState>,
    encrypt_entire_archive: bool,
    archive_pass: Entity<InputState>,
    archive_pass_confirm: Entity<InputState>,
    leaks_expanded: bool,

    export_busy: bool,
    report: Option<ExportArchiveReport>,
    notice: Option<(bool, SharedString)>,
}

impl ExportWorkspaceDialogView {
    fn new(
        target_id: Ulid,
        parent: Option<WeakEntity<WorkspacesDialogView>>,
        host: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let local_secrets_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_placeholder"))
                .masked(true)
        });
        let local_secrets_pass_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_confirm_placeholder"))
                .masked(true)
        });
        let archive_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_placeholder"))
                .masked(true)
        });
        let archive_pass_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_confirm_placeholder"))
                .masked(true)
        });

        cx.observe_global_in::<Locale>(window, |this, window, cx| {
            for (input, key) in [
                (
                    &this.local_secrets_pass,
                    "workspaces.passphrase_placeholder",
                ),
                (
                    &this.local_secrets_pass_confirm,
                    "workspaces.passphrase_confirm_placeholder",
                ),
                (&this.archive_pass, "workspaces.passphrase_placeholder"),
                (
                    &this.archive_pass_confirm,
                    "workspaces.passphrase_confirm_placeholder",
                ),
            ] {
                input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        })
        .detach();

        let view = Self {
            target_id,
            parent,
            host: host.clone(),
            preflight_loading: true,
            preflight: None,
            preset: ArchivePreset::TeamShare,
            include_shared_secrets: true,
            strip_plaintext_secrets: true,
            include_local_overrides: false,
            include_drafts: false,
            include_history: false,
            include_history_bodies: false,
            include_cookies_and_tokens: false,
            include_local_secrets: false,
            local_secrets_pass,
            local_secrets_pass_confirm,
            encrypt_entire_archive: false,
            archive_pass,
            archive_pass_confirm,
            leaks_expanded: false,
            export_busy: false,
            report: None,
            notice: None,
        };
        // Run preflight after outer entity updates (e.g. `Workspace` click listeners) unwind,
        // because `inspect_workspace_for_export` calls `store::flush_on_exit(&workspace, cx)` and
        // may invoke `on_done` synchronously if the workspace entry is missing.
        cx.defer_in(window, |this, _, cx| {
            this.refresh_preflight(cx);
        });
        view
    }

    fn refresh_preflight(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            self.preflight_loading = false;
            return;
        };
        self.preflight_loading = true;
        let this = cx.entity().downgrade();
        workspaces::inspect_workspace_for_export(self.target_id, ws, cx, move |res, cx| {
            // Defer so a synchronous `on_done` (e.g. missing workspace) never re-entrantly
            // updates `ExportWorkspaceDialogView` while `refresh_preflight` holds `&mut self`.
            cx.defer(move |cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.preflight_loading = false;
                        match res {
                            Ok(info) => {
                                v.include_shared_secrets = info.has_shared_secrets;
                                v.preflight = Some(info);
                            }
                            Err(e) => {
                                v.notice = Some((true, e.into()));
                            }
                        }
                        cx.notify();
                    });
                }
            });
        });
    }

    fn validate_and_build_options(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<WorkspaceArchiveOptions, SharedString> {
        let local_secrets_passphrase = if self.preset == ArchivePreset::FullPersonalBackup
            && self.include_local_secrets
            && self.preflight.as_ref().is_some_and(|p| p.has_local_secrets)
        {
            let p1 = self.local_secrets_pass.read(cx).value().to_string();
            let p2 = self.local_secrets_pass_confirm.read(cx).value().to_string();
            if p1.is_empty() {
                return Err(tr!("workspaces.export_local_secrets_pass_required"));
            }
            if p1 != p2 {
                return Err(tr!("workspaces.passphrase_mismatch"));
            }
            Some(p1)
        } else {
            None
        };

        let archive_passphrase = if self.encrypt_entire_archive {
            let p1 = self.archive_pass.read(cx).value().to_string();
            let p2 = self.archive_pass_confirm.read(cx).value().to_string();
            if p1.is_empty() {
                return Err(tr!("workspaces.passphrase_required"));
            }
            if p1 != p2 {
                return Err(tr!("workspaces.passphrase_mismatch"));
            }
            Some(p1)
        } else {
            None
        };

        Ok(WorkspaceArchiveOptions {
            preset: self.preset,
            include_shared_secrets: self.include_shared_secrets,
            strip_plaintext_secrets: self.strip_plaintext_secrets,
            include_local_overrides: self.include_local_overrides,
            include_drafts: self.include_drafts,
            include_history: self.include_history,
            include_history_bodies: self.include_history && self.include_history_bodies,
            include_cookies_and_tokens: self.include_cookies_and_tokens,
            include_local_secrets: self.include_local_secrets,
            local_secrets_passphrase,
            encrypt_entire_archive: self.encrypt_entire_archive,
            archive_passphrase,
        })
    }

    fn start_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_busy {
            return;
        }
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let opts = match self.validate_and_build_options(cx) {
            Ok(o) => o,
            Err(msg) => {
                self.notice = Some((true, msg));
                cx.notify();
                return;
            }
        };

        let stamp = jiff::ZonedDateTime::now()
            .strftime("%Y%m%d-%H%M")
            .to_string();
        let suggested = suggested_export_archive_filename(
            self.preflight.as_ref().map(|p| p.workspace_name.as_str()),
            &stamp,
            opts.encrypt_entire_archive,
        );
        let dir = std::env::home_dir().unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(suggested.as_str()));

        let target_id = self.target_id;
        let this = cx.entity().downgrade();
        let parent = self.parent.clone();
        let wh = window.window_handle();

        cx.spawn(async move |_, cx| {
            let dest: Option<PathBuf> = match rx.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            let Some(dest) = dest else {
                return;
            };
            let _ = wh.update(cx, |_, _, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.export_busy = true;
                        v.notice = None;
                        cx.notify();
                    });
                }
                workspaces::export_workspace_archive(
                    target_id,
                    opts,
                    dest,
                    ws,
                    cx,
                    move |res, cx| {
                        if let Some(view) = this.upgrade() {
                            view.update(cx, |v, cx| {
                                v.export_busy = false;
                                match res {
                                    Ok(report) => {
                                        v.report = Some(report);
                                        v.notice = None;
                                        if let Some(p) =
                                            parent.as_ref().and_then(WeakEntity::upgrade)
                                        {
                                            p.update(cx, |pv, cx| {
                                                pv.set_notice(false, tr!("common.done"), cx);
                                            });
                                        }
                                    }
                                    Err(e) => {
                                        v.notice = Some((true, e.into()));
                                    }
                                }
                                cx.notify();
                            });
                        }
                    },
                );
            });
        })
        .detach();
    }

    fn render_preset_card(
        &self,
        id: &'static str,
        preset: ArchivePreset,
        title: SharedString,
        desc: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.preset == preset;
        v_flex()
            .id(id)
            .debug_selector(move || id.to_string())
            .role(Role::Button)
            .aria_label(title.clone())
            .flex_1()
            .min_w_0()
            .p_3()
            .gap_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(if selected {
                cx.theme().primary
            } else {
                cx.theme().border
            })
            .bg(if selected {
                cx.theme().primary.opacity(0.08)
            } else {
                cx.theme().background
            })
            .cursor_pointer()
            .hover(|s| s.border_color(cx.theme().primary))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.preset = preset;
                if preset == ArchivePreset::TeamShare {
                    this.include_local_overrides = false;
                    this.include_drafts = false;
                    this.include_history = false;
                    this.include_history_bodies = false;
                    this.include_cookies_and_tokens = false;
                    this.include_local_secrets = false;
                }
                this.notice = None;
                cx.notify();
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(selected, |r| {
                        r.child(
                            div().flex_none().child(
                                Tag::primary()
                                    .xsmall()
                                    .child(tr!("workspaces.active_badge")),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(desc),
            )
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if let Some(ref rep) = self.report {
            let reveal_path = rep.output_path.clone();
            let size_kb = (rep.byte_size / 1024).max(1);
            return v_flex()
                .w_full()
                .min_w_0()
                .gap_3()
                .child(Alert::success(
                    "ws-exp-done",
                    tr!(
                        "workspaces.export_success_banner",
                        files = rep.file_count,
                        kb = size_kb
                    ),
                ))
                .child(
                    section_card(tr!("workspaces.export_result_card"), cx)
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(rep.output_path.display().to_string()),
                        )
                        .when(rep.stripped_secret_count > 0, |c| {
                            c.child(div().text_xs().text_color(muted).child(tr!(
                                "workspaces.export_stripped_summary",
                                count = rep.stripped_secret_count
                            )))
                        })
                        .child(
                            h_flex().pt_1().justify_end().child(
                                Button::new("ws-exp-reveal")
                                    .outline()
                                    .small()
                                    .label(if cfg!(target_os = "macos") {
                                        tr!("settings.reveal_finder")
                                    } else {
                                        tr!("settings.reveal_folder")
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.reveal_path(&reveal_path);
                                    }),
                            ),
                        ),
                )
                .into_any_element();
        }

        if self.preflight_loading && self.preflight.is_none() {
            return div()
                .py_6()
                .text_xs()
                .text_color(muted)
                .child(tr!("workspaces.export_scanning"))
                .into_any_element();
        }

        let pf = self.preflight.as_ref();
        let has_shared_secrets = pf.is_some_and(|p| p.has_shared_secrets);
        let is_plaintext =
            pf.is_some_and(|p| p.encryption_mode == WorkspaceEncryptionMode::Plaintext);
        let plaintext_count = pf.map_or(0, |p| p.plaintext_secret_count);
        let has_local_secrets = pf.is_some_and(|p| p.has_local_secrets);
        let local_locked = pf.is_some_and(|p| p.local_vault_state == VaultUnlockState::Locked);
        let leaks = pf.map(|p| p.leak_findings.as_slice()).unwrap_or(&[]);

        v_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .when_some(pf, |col, info| {
                col.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .flex_wrap()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(info.workspace_name.clone()),
                        )
                        .child(Tag::secondary().xsmall().child(tr!(
                            "workspaces.inspect_stats",
                            requests = info.request_count,
                            envs = info.environment_count,
                            folders = info.folder_count
                        ))),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_stretch()
                    .child(self.render_preset_card(
                        "ws-exp-preset-team",
                        ArchivePreset::TeamShare,
                        tr!("workspaces.export_preset_team"),
                        tr!("workspaces.export_preset_team_desc"),
                        cx,
                    ))
                    .child(self.render_preset_card(
                        "ws-exp-preset-backup",
                        ArchivePreset::FullPersonalBackup,
                        tr!("workspaces.export_preset_backup"),
                        tr!("workspaces.export_preset_backup_desc"),
                        cx,
                    )),
            )
            .child(
                section_card(tr!("workspaces.export_shared_section"), cx)
                    .child(
                        Checkbox::new("ws-exp-shared-secrets")
                            .checked(self.include_shared_secrets && has_shared_secrets)
                            .disabled(!has_shared_secrets)
                            .label(tr!("workspaces.export_include_shared_secrets"))
                            .on_click(cx.listener(|this, v, _, cx| {
                                this.include_shared_secrets = *v;
                                cx.notify();
                            })),
                    )
                    .when(is_plaintext || plaintext_count > 0, |c| {
                        c.child(
                            Checkbox::new("ws-exp-strip-secrets")
                                .checked(self.strip_plaintext_secrets)
                                .label(tr!(
                                    "workspaces.export_strip_plaintext",
                                    count = plaintext_count
                                ))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.strip_plaintext_secrets = *v;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(self.preset == ArchivePreset::FullPersonalBackup, |col| {
                col.child(
                    section_card(tr!("workspaces.export_local_section"), cx)
                        .child(
                            Checkbox::new("ws-exp-local-overrides")
                                .checked(self.include_local_overrides)
                                .label(tr!("workspaces.export_include_overrides"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.include_local_overrides = *v;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Checkbox::new("ws-exp-drafts")
                                .checked(self.include_drafts)
                                .label(tr!("workspaces.export_include_drafts"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.include_drafts = *v;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Checkbox::new("ws-exp-history")
                                .checked(self.include_history)
                                .label(tr!("workspaces.export_include_history"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.include_history = *v;
                                    if !*v {
                                        this.include_history_bodies = false;
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(self.include_history, |c| {
                            c.child(
                                div().pl_5().child(
                                    Checkbox::new("ws-exp-history-bodies")
                                        .checked(self.include_history_bodies)
                                        .label(tr!("workspaces.export_include_history_bodies"))
                                        .on_click(cx.listener(|this, v, _, cx| {
                                            this.include_history_bodies = *v;
                                            cx.notify();
                                        })),
                                ),
                            )
                        })
                        .child(
                            Checkbox::new("ws-exp-cookies")
                                .checked(self.include_cookies_and_tokens)
                                .label(tr!("workspaces.export_include_cookies"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.include_cookies_and_tokens = *v;
                                    cx.notify();
                                })),
                        )
                        .when(self.include_cookies_and_tokens, |c| {
                            c.child(Alert::warning(
                                "ws-exp-cookies-warn",
                                tr!("workspaces.export_cookies_warning"),
                            ))
                        })
                        .child(
                            Checkbox::new("ws-exp-local-secrets")
                                .checked(self.include_local_secrets && has_local_secrets)
                                .disabled(!has_local_secrets)
                                .label(tr!("workspaces.export_include_local_secrets"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.include_local_secrets = *v;
                                    cx.notify();
                                })),
                        )
                        .when(self.include_local_secrets && local_locked, |c| {
                            c.child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(cx.theme().warning)
                                            .child(tr!("workspaces.export_local_vault_locked")),
                                    )
                                    .child(
                                        Button::new("ws-exp-unlock-local")
                                            .outline()
                                            .xsmall()
                                            .label(tr!("workspaces.unlock_vault_action"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let tid = this.target_id;
                                                let ent = cx.entity().downgrade();
                                                workspaces::unlock_target_vaults(
                                                    tid,
                                                    cx,
                                                    move |res, cx| {
                                                        if let Some(v) = ent.upgrade() {
                                                            v.update(cx, |view, cx| match res {
                                                                Ok(()) => {
                                                                    view.refresh_preflight(cx)
                                                                }
                                                                Err(e) => {
                                                                    view.notice =
                                                                        Some((true, e.into()));
                                                                    cx.notify();
                                                                }
                                                            });
                                                        }
                                                    },
                                                );
                                            })),
                                    ),
                            )
                        })
                        .when(self.include_local_secrets && has_local_secrets, |c| {
                            c.child(form_row(
                                tr!("workspaces.export_local_secrets_pass"),
                                Input::new(&self.local_secrets_pass).small(),
                                cx,
                            ))
                            .child(form_row(
                                tr!("workspaces.field_passphrase_confirm"),
                                Input::new(&self.local_secrets_pass_confirm).small(),
                                cx,
                            ))
                        }),
                )
            })
            .child(
                section_card(tr!("workspaces.export_archive_encryption_title"), cx)
                    .child(
                        Checkbox::new("ws-exp-encrypt-archive")
                            .checked(self.encrypt_entire_archive)
                            .label(tr!("workspaces.export_encrypt_entire_archive"))
                            .on_click(cx.listener(|this, v, _, cx| {
                                this.encrypt_entire_archive = *v;
                                cx.notify();
                            })),
                    )
                    .when(self.encrypt_entire_archive, |c| {
                        c.child(form_row(
                            tr!("workspaces.field_passphrase"),
                            Input::new(&self.archive_pass).small(),
                            cx,
                        ))
                        .child(form_row(
                            tr!("workspaces.field_passphrase_confirm"),
                            Input::new(&self.archive_pass_confirm).small(),
                            cx,
                        ))
                    }),
            )
            .when(
                self.preset == ArchivePreset::TeamShare && !leaks.is_empty(),
                |col| {
                    let count = leaks.len();
                    let leaks_progress = crate::ui::reveal_progress(
                        "ws-export-leaks-reveal",
                        self.leaks_expanded,
                        window,
                        cx,
                    );
                    let items: Vec<AnyElement> = leaks
                        .iter()
                        .take(12)
                        .map(|item| {
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .child(format!(
                                    "• {} — {} ({})",
                                    item.entity_label, item.finding.location, item.finding.preview
                                ))
                                .into_any_element()
                        })
                        .collect();
                    col.child(
                        section_card(tr!("workspaces.leak_guard_title"), cx)
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(cx.theme().warning)
                                            .child(tr!(
                                                "workspaces.leak_guard_hint",
                                                count = count
                                            )),
                                    )
                                    .child(
                                        Button::new("ws-exp-toggle-leaks")
                                            .ghost()
                                            .xsmall()
                                            .label(if self.leaks_expanded {
                                                tr!("workspaces.hide_details")
                                            } else {
                                                tr!("workspaces.show_details")
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.leaks_expanded = !this.leaks_expanded;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .when(self.leaks_expanded || leaks_progress != 0.0, |c| {
                                c.child(MotionReveal::new(
                                    "ws-export-leaks-body",
                                    leaks_progress,
                                    v_flex().gap_1().children(items).into_any_element(),
                                ))
                            }),
                    )
                },
            )
            .into_any_element()
    }
}

impl Render for ExportWorkspaceDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.render_body(window, cx);
        let done = self.report.is_some();

        v_flex()
            .id("workspace-export-modal")
            .debug_selector(|| "workspace-export-modal".into())
            .role(Role::Group)
            .aria_label(tr!("workspaces.export_title"))
            .w_full()
            .min_w_0()
            .h(px(EXPORT_DIALOG_HEIGHT))
            .gap_3()
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("ws-exp-notice-err", msg)
                } else {
                    Alert::info("ws-exp-notice-ok", msg)
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .min_w_0()
                    .pr_3()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .gap_2()
                    .when(!done, |row| {
                        row.child(
                            Button::new("ws-exp-cancel")
                                .outline()
                                .small()
                                .label(tr!("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ws-exp-submit")
                                .primary()
                                .small()
                                .disabled(self.export_busy || self.preflight.is_none())
                                .icon(Icon::new(IconName::ArrowRight).size_3p5())
                                .label(if self.export_busy {
                                    tr!("workspaces.export_running")
                                } else {
                                    tr!("workspaces.export_action")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_export(window, cx);
                                })),
                        )
                    })
                    .when(done, |row| {
                        row.child(
                            Button::new("ws-exp-close")
                                .primary()
                                .small()
                                .label(tr!("common.done"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{collections, settings, store, variables};
    use gpui_kit::component::Root;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};

    struct LocaleRestoreGuard;

    impl Drop for LocaleRestoreGuard {
        fn drop(&mut self) {
            rust_i18n::set_locale("en");
        }
    }

    fn setup_workspace_window(
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Ulid,
        Entity<Workspace>,
        &mut VisualTestContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        let initial = workspaces::open_initial(app_root, false);
        let mut loaded = initial.loaded;
        let store_res = initial.store;
        let handle = initial.handle;
        let active_id = handle
            .registry
            .active_workspace_id
            .expect("default workspace should be active");

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(cx);
            crate::bridge::init(cx);
            cx.set_global(handle);
            store::install(cx, store_res);
            settings::install(cx, initial.app_settings);
            variables::install(cx, loaded.variables.take(), true);
            collections::install(cx, loaded.collections.take(), true);
            crate::state::cookies::load(cx, loaded.cookies.take(), true);
            crate::state::oauth::load(cx, loaded.oauth_tokens.take(), true);
        });

        let ws_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let ws_slot_clone = ws_slot.clone();
        let (_, visual_cx) = cx.add_window_view(|window, cx| {
            let ws = cx.new(|cx| Workspace::restore(loaded, window, cx));
            *ws_slot_clone.borrow_mut() = Some(ws.clone());
            Root::new(ws, window, cx)
        });
        let ws = ws_slot.borrow_mut().take().unwrap();
        visual_cx.run_until_parked();
        (dir, active_id, ws, visual_cx)
    }

    #[test]
    fn suggested_export_archive_filename_includes_getcat_prefix() {
        assert_eq!(
            suggested_export_archive_filename(Some("Default"), "20261211-2315", false),
            "getcat-Default-20261211-2315.zip"
        );
        assert_eq!(
            suggested_export_archive_filename(Some("Default"), "20261211-2315", true),
            "getcat-Default-20261211-2315.getcat.enc"
        );
        assert_eq!(
            suggested_export_archive_filename(Some("My Team / API:v1"), "20261211-2315", false),
            "getcat-My Team _ API_v1-20261211-2315.zip"
        );
        assert_eq!(
            suggested_export_archive_filename(None, "20261211-2315", false),
            "getcat-workspace-20261211-2315.zip"
        );
    }

    #[gpui_kit::test]
    fn open_export_workspace_dialog_does_not_reenter_workspace_update(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.executor().allow_parking();
        let (_dir, active_id, ws, visual_cx) = setup_workspace_window(cx);

        // Simulate opening from inside a `Workspace` entity update (e.g. a `cx.listener` callback)
        // as well as with a missing workspace id where `inspect_workspace_for_export` completes synchronously.
        visual_cx.update(|window, cx| {
            ws.update(cx, |_, cx| {
                let host = cx.entity().downgrade();
                open_export_workspace_dialog(active_id, None, host, window, cx);
            });
            assert!(window.has_active_dialog(cx));
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            let _ = window.draw(cx);
            window.close_dialog(cx);
            open_export_workspace_dialog(Ulid::generate(), None, ws.downgrade(), window, cx);
            assert!(window.has_active_dialog(cx));
        });
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    #[gpui_kit::test]
    fn export_dialog_preset_cards_fit_within_modal_bounds(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        let _restore = LocaleRestoreGuard;
        rust_i18n::set_locale("zh-CN");
        cx.executor().allow_parking();

        let (_dir, active_id, ws, visual_cx) = setup_workspace_window(cx);
        visual_cx.update(|window, cx| {
            let host = ws.downgrade();
            open_export_workspace_dialog(active_id, None, host, window, cx);
            assert!(window.has_active_dialog(cx));
        });

        for _ in 0..50 {
            visual_cx.run_until_parked();
            visual_cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            if visual_cx.debug_bounds("ws-exp-preset-team").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let modal = visual_cx
            .debug_bounds("workspace-export-modal")
            .expect("export modal should render");
        let team = visual_cx
            .debug_bounds("ws-exp-preset-team")
            .expect("team preset card should render");
        let backup = visual_cx
            .debug_bounds("ws-exp-preset-backup")
            .expect("backup preset card should render");

        assert!(team.left() >= modal.left());
        assert!(
            backup.right() <= modal.right(),
            "right preset card ({:?}) overflowed modal right edge ({:?})",
            backup.right(),
            modal.right()
        );
        assert!(
            (team.size.width - backup.size.width).abs() < px(2.),
            "preset cards should share width equally: team={:?}, backup={:?}",
            team.size.width,
            backup.size.width
        );

        visual_cx.simulate_click(backup.center(), Modifiers::none());
        visual_cx.run_until_parked();
        visual_cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let modal = visual_cx
            .debug_bounds("workspace-export-modal")
            .expect("export modal should remain rendered");
        let team = visual_cx
            .debug_bounds("ws-exp-preset-team")
            .expect("team preset card should remain rendered");
        let backup = visual_cx
            .debug_bounds("ws-exp-preset-backup")
            .expect("backup preset card should remain rendered");

        assert!(team.left() >= modal.left());
        assert!(
            backup.right() <= modal.right(),
            "right preset card ({:?}) overflowed modal right edge ({:?}) after switching preset",
            backup.right(),
            modal.right()
        );
        assert!(
            (team.size.width - backup.size.width).abs() < px(2.),
            "preset cards should still share width equally after switching: team={:?}, backup={:?}",
            team.size.width,
            backup.size.width
        );
    }
}
