//! Workspace Detail subpage ②: Encryption Mode, Policy Verification, Admins, Recipients, and
//! Team Shared Secrets — works directly for both active and inactive workspaces.

use getcat_core::crypto::vault::TeamSecretEntry;
use getcat_core::workspace::{
    PolicyVerification, RecipientRole, UserWorkspaceRole, WorkspaceEncryptionMode,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Role, StatefulInteractiveElement as _, Styled, div,
};

use crate::i18n::tr;
use crate::state::workspaces::{self, VaultUnlockState, WorkspaceDetailInfo};

use super::{
    WorkspacesDialogView, encryption_mode_desc, encryption_mode_label, form_row, role_label,
    section_card, section_card_with_action,
};

impl WorkspacesDialogView {
    pub(super) fn render_detail_security(
        &self,
        info: &WorkspaceDetailInfo,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snap = &info.snapshot;
        let target_id = snap.entry.local_state_id;
        let read_only = snap.entry.read_only;
        let muted = cx.theme().muted_foreground;
        let mode = snap.encryption_mode;
        let role = snap.user_role;
        let can_manage_policy = !read_only
            && matches!(
                role,
                UserWorkspaceRole::Admin | UserWorkspaceRole::LocalOwner
            );
        let can_edit_team_secrets = !read_only
            && mode.supports_team_secrets()
            && !matches!(role, UserWorkspaceRole::UnauthorizedMember)
            && info.team_vault_state != VaultUnlockState::Locked;

        let admins = snap
            .meta
            .as_ref()
            .map(|m| m.security_policy.admins.clone())
            .unwrap_or_default();
        let recipients = snap
            .meta
            .as_ref()
            .map(|m| m.security_policy.recipients.clone())
            .unwrap_or_default();
        let my_kem = workspaces::personal_kem_public_info(cx);
        let my_admin = workspaces::personal_admin_public_info(cx);
        let vaults_locked = info.local_vault_state == VaultUnlockState::Locked
            || info.team_vault_state == VaultUnlockState::Locked;

        let policy_banner = match &snap.policy_verification {
            PolicyVerification::Valid => {
                Alert::success("ws-det-pol-ok", tr!("workspaces.policy_valid"))
            }
            PolicyVerification::Unsigned => {
                Alert::info("ws-det-pol-unsigned", tr!("workspaces.policy_unsigned"))
            }
            PolicyVerification::Invalid(detail) => Alert::error(
                "ws-det-pol-bad",
                tr!("workspaces.policy_tampered", detail = detail),
            ),
        };

        let my_admin_key = my_admin.as_ref().map(|(k, _)| k.clone());
        let my_kem_key = my_kem.as_ref().map(|(k, _)| k.clone());

        // Flatten team secrets (global + env-scoped) for clear display.
        let mut secret_rows: Vec<(Option<getcat_core::model::Ulid>, TeamSecretEntry)> = Vec::new();
        for s in &info.team_secrets.globals {
            secret_rows.push((None, s.clone()));
        }
        for (eid, list) in &info.team_secrets.environments {
            for s in list {
                secret_rows.push((Some(*eid), s.clone()));
            }
        }

        v_flex()
            .gap_3()
            .child(policy_banner)
            // Current device role summary in THIS workspace
            .child(
                h_flex()
                    .p_3()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if role == UserWorkspaceRole::UnauthorizedMember {
                        cx.theme().warning
                    } else {
                        cx.theme().border
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(tr!("workspaces.your_role_in_workspace")),
                                    )
                                    .child(Tag::primary().xsmall().child(role_label(role))),
                            )
                            .child(div().text_xs().text_color(muted).child(match role {
                                UserWorkspaceRole::Admin => tr!("workspaces.role_admin_desc"),
                                UserWorkspaceRole::AuthorizedMember => {
                                    tr!("workspaces.role_member_desc")
                                }
                                UserWorkspaceRole::UnauthorizedMember => {
                                    tr!("workspaces.inspect_unauthorized_hint")
                                }
                                UserWorkspaceRole::LocalOwner => {
                                    tr!("workspaces.role_local_owner_desc")
                                }
                            })),
                    )
                    .when_some(my_kem.clone(), |row, (kem_b64, _)| {
                        row.child(
                            Button::new("ws-det-copy-my-kem")
                                .outline()
                                .xsmall()
                                .label(tr!("workspaces.copy_public_key"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        kem_b64.clone(),
                                    ));
                                    this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                })),
                        )
                    }),
            )
            // Locked vault banner (PQ / Local master key)
            .when(
                vaults_locked && mode != WorkspaceEncryptionMode::Passphrase,
                |col| {
                    col.child(
                        h_flex()
                            .p_3()
                            .gap_3()
                            .justify_between()
                            .items_center()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().warning)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .child(tr!("workspaces.vault_locked_banner")),
                            )
                            .child(
                                Button::new("ws-det-unlock-vaults")
                                    .outline()
                                    .small()
                                    .label(tr!("workspaces.unlock_vault_action"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        let this = cx.entity().downgrade();
                                        workspaces::unlock_target_vaults(
                                            target_id,
                                            cx,
                                            move |res, cx| {
                                                if let Some(view) = this.upgrade() {
                                                    view.update(cx, |v, cx| match res {
                                                        Ok(()) => v.set_notice(
                                                            false,
                                                            tr!("common.done"),
                                                            cx,
                                                        ),
                                                        Err(e) => v.set_notice(true, e, cx),
                                                    });
                                                }
                                            },
                                        );
                                    })),
                            ),
                    )
                },
            )
            // Encryption mode card (4 modes; admin-only switching)
            .child(
                section_card_with_action(
                    tr!("workspaces.wizard_encryption_section"),
                    Button::new("ws-det-enc-docs")
                        .ghost()
                        .xsmall()
                        .label(tr!("workspaces.learn_encryption_docs"))
                        .on_click(|_, _, cx| {
                            let url = crate::i18n::docs_url("encryption", cx);
                            cx.open_url(&url);
                        }),
                    cx,
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(if can_manage_policy {
                            tr!("workspaces.encryption_admin_can_change")
                        } else {
                            tr!("workspaces.encryption_admin_only")
                        }),
                )
                .children(
                    WorkspaceEncryptionMode::ALL
                        .iter()
                        .enumerate()
                        .map(|(ix, &m)| {
                            let is_cur = mode == m;
                            h_flex()
                                .id(("ws-det-enc-mode", ix))
                                .p_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(if is_cur {
                                    cx.theme().primary
                                } else {
                                    cx.theme().border
                                })
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(encryption_mode_label(m)),
                                                )
                                                .when(is_cur, |r| {
                                                    r.child(
                                                        Tag::primary()
                                                            .xsmall()
                                                            .child(tr!("workspaces.active_badge")),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(encryption_mode_desc(m)),
                                        ),
                                )
                                .when(!is_cur && can_manage_policy, |row| {
                                    row.child(
                                        Button::new(("ws-det-apply-mode", ix))
                                            .outline()
                                            .xsmall()
                                            .label(tr!("workspaces.switch_mode_action"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let pass = if m
                                                    == WorkspaceEncryptionMode::Passphrase
                                                {
                                                    let p = this
                                                        .detail_passphrase
                                                        .read(cx)
                                                        .value()
                                                        .to_string();
                                                    if p.is_empty() {
                                                        this.set_notice(
                                                            true,
                                                            tr!("workspaces.passphrase_required"),
                                                            cx,
                                                        );
                                                        return;
                                                    }
                                                    Some(p)
                                                } else {
                                                    None
                                                };
                                                match workspaces::set_workspace_encryption_mode(
                                                    target_id, m, pass, cx,
                                                ) {
                                                    Ok(()) => {
                                                        this.detail_passphrase.update(
                                                            cx,
                                                            |s, cx| {
                                                                s.set_value(
                                                                    String::new(),
                                                                    window,
                                                                    cx,
                                                                )
                                                            },
                                                        );
                                                        this.set_notice(
                                                            false,
                                                            tr!("common.done"),
                                                            cx,
                                                        );
                                                    }
                                                    Err(e) => {
                                                        this.set_notice(true, e.to_string(), cx)
                                                    }
                                                }
                                            })),
                                    )
                                })
                        }),
                )
                .when(can_manage_policy, |card| {
                    card.child(form_row(
                        tr!("workspaces.field_set_passphrase"),
                        Input::new(&self.detail_passphrase).small(),
                        cx,
                    ))
                }),
            )
            // Passphrase unlock / status card when workspace uses Passphrase mode
            .when(mode == WorkspaceEncryptionMode::Passphrase, |col| {
                col.child(
                    section_card(tr!("workspaces.passphrase_card_title"), cx)
                        .child(h_flex().gap_2().items_center().child(
                            if info.has_saved_passphrase
                                && info.team_vault_state != VaultUnlockState::Locked
                            {
                                Tag::success()
                                    .xsmall()
                                    .child(tr!("workspaces.passphrase_saved_badge"))
                            } else {
                                Tag::warning()
                                    .xsmall()
                                    .child(tr!("workspaces.passphrase_needed_badge"))
                            },
                        ))
                        .child(form_row(
                            tr!("workspaces.field_passphrase"),
                            Input::new(&self.detail_passphrase_unlock).small(),
                            cx,
                        ))
                        .child(
                            h_flex().justify_end().child(
                                Button::new("ws-det-unlock-pass")
                                    .primary()
                                    .small()
                                    .label(tr!("workspaces.passphrase_unlock_action"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let pass = this
                                            .detail_passphrase_unlock
                                            .read(cx)
                                            .value()
                                            .to_string();
                                        match workspaces::unlock_workspace_passphrase(
                                            target_id, &pass, cx,
                                        ) {
                                            Ok(()) => {
                                                this.detail_passphrase_unlock
                                                    .update(cx, |s, cx| {
                                                        s.set_value(String::new(), window, cx)
                                                    });
                                                this.set_notice(false, tr!("common.done"), cx);
                                            }
                                            Err(e) => this.set_notice(true, e.to_string(), cx),
                                        }
                                    })),
                            ),
                        ),
                )
            })
            // Admins management card (redundancy / handover)
            .child(
                section_card(tr!("workspaces.admins_title"), cx)
                    .when(admins.is_empty(), |card| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("workspaces.admins_empty_hint")),
                        )
                    })
                    .children(admins.iter().enumerate().map(|(ix, a)| {
                        let aid = a.id;
                        let is_me = my_admin_key.as_deref() == Some(a.verify_key.as_str());
                        let can_remove = can_manage_policy && admins.len() > 1 && !is_me;
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .child(format!("{} · {}", a.label, a.fingerprint)),
                                    )
                                    .when(is_me, |r| {
                                        r.child(
                                            Tag::primary()
                                                .xsmall()
                                                .child(tr!("workspaces.this_device_badge")),
                                        )
                                    }),
                            )
                            .when(can_remove, |row| {
                                row.child(
                                    Button::new(("ws-det-rm-admin", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("common.delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            match workspaces::remove_workspace_admin(
                                                target_id, aid, cx,
                                            ) {
                                                Ok(_) => {
                                                    this.set_notice(false, tr!("common.done"), cx)
                                                }
                                                Err(e) => this.set_notice(true, e.to_string(), cx),
                                            }
                                        })),
                                )
                            })
                    }))
                    .when(can_manage_policy, |card| {
                        card.child(form_row(
                            tr!("workspaces.field_admin_label"),
                            Input::new(&self.admin_label).small(),
                            cx,
                        ))
                        .child(form_row(
                            tr!("workspaces.field_admin_key"),
                            Input::new(&self.admin_key).small(),
                            cx,
                        ))
                        .child(
                            h_flex().justify_end().child(
                                Button::new("ws-det-add-admin")
                                    .outline()
                                    .small()
                                    .label(tr!("workspaces.add_admin_action"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let label =
                                            this.admin_label.read(cx).value().trim().to_string();
                                        let key =
                                            this.admin_key.read(cx).value().trim().to_string();
                                        if label.is_empty() || key.is_empty() {
                                            this.set_notice(
                                                true,
                                                tr!("workspaces.name_and_key_required"),
                                                cx,
                                            );
                                            return;
                                        }
                                        match workspaces::add_workspace_admin(
                                            target_id, &label, &key, cx,
                                        ) {
                                            Ok(_) => {
                                                this.admin_label.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx)
                                                });
                                                this.admin_key.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx)
                                                });
                                                this.set_notice(false, tr!("common.done"), cx);
                                            }
                                            Err(e) => this.set_notice(true, e.to_string(), cx),
                                        }
                                    })),
                            ),
                        )
                    }),
            )
            // Authorized Recipients card (relevant in PostQuantumTeam mode)
            .when(mode == WorkspaceEncryptionMode::PostQuantumTeam, |col| {
                col.child(
                    section_card(tr!("workspaces.recipients_title"), cx)
                        .children(recipients.into_iter().enumerate().map(|(ix, r)| {
                            let rid = r.id;
                            let is_me = my_kem_key.as_deref() == Some(r.kem_public_key.as_str());
                            let role_tag = match r.role {
                                RecipientRole::Member => "Member",
                                RecipientRole::Ci => "CI",
                            };
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(div().text_xs().child(format!(
                                            "{} [{}] · {}",
                                            r.label, role_tag, r.fingerprint
                                        )))
                                        .when(is_me, |row| {
                                            row.child(
                                                Tag::primary()
                                                    .xsmall()
                                                    .child(tr!("workspaces.this_device_badge")),
                                            )
                                        }),
                                )
                                .when(can_manage_policy, |row| {
                                    row.child(
                                        Button::new(("ws-det-rm-rcpt", ix))
                                            .ghost()
                                            .xsmall()
                                            .label(tr!("common.delete"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match workspaces::remove_workspace_recipient(
                                                    target_id, rid, cx,
                                                ) {
                                                    Ok(_) => this.set_notice(
                                                        false,
                                                        tr!("common.done"),
                                                        cx,
                                                    ),
                                                    Err(e) => {
                                                        this.set_notice(true, e.to_string(), cx)
                                                    }
                                                }
                                            })),
                                    )
                                })
                        }))
                        .when(can_manage_policy, |box_el| {
                            box_el
                                .child(form_row(
                                    tr!("workspaces.field_recipient_label"),
                                    Input::new(&self.recipient_label).small(),
                                    cx,
                                ))
                                .child(form_row(
                                    tr!("workspaces.field_recipient_key"),
                                    Input::new(&self.recipient_key).small(),
                                    cx,
                                ))
                                .child(form_row(
                                    tr!("workspaces.field_recipient_role"),
                                    h_flex()
                                        .gap_2()
                                        .child({
                                            let b = Button::new("ws-det-rcpt-member")
                                                .xsmall()
                                                .label(tr!("workspaces.recipient_role_member"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.recipient_is_ci = false;
                                                    cx.notify();
                                                }));
                                            if !self.recipient_is_ci {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        })
                                        .child({
                                            let b = Button::new("ws-det-rcpt-ci")
                                                .xsmall()
                                                .label(tr!("workspaces.recipient_role_ci"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.recipient_is_ci = true;
                                                    cx.notify();
                                                }));
                                            if self.recipient_is_ci {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        }),
                                    cx,
                                ))
                                .child(
                                    h_flex().justify_end().child(
                                        Button::new("ws-det-add-rcpt")
                                            .primary()
                                            .small()
                                            .label(tr!("workspaces.add_recipient"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let label = this
                                                    .recipient_label
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                let key = this
                                                    .recipient_key
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if label.is_empty() || key.is_empty() {
                                                    this.set_notice(
                                                        true,
                                                        tr!("workspaces.name_and_key_required"),
                                                        cx,
                                                    );
                                                    return;
                                                }
                                                let r = if this.recipient_is_ci {
                                                    RecipientRole::Ci
                                                } else {
                                                    RecipientRole::Member
                                                };
                                                match workspaces::add_workspace_recipient(
                                                    target_id, &label, &key, r, cx,
                                                ) {
                                                    Ok(_) => {
                                                        this.recipient_label.update(cx, |s, cx| {
                                                            s.set_value(String::new(), window, cx)
                                                        });
                                                        this.recipient_key.update(cx, |s, cx| {
                                                            s.set_value(String::new(), window, cx)
                                                        });
                                                        this.set_notice(
                                                            false,
                                                            tr!("common.done"),
                                                            cx,
                                                        );
                                                    }
                                                    Err(e) => {
                                                        this.set_notice(true, e.to_string(), cx)
                                                    }
                                                }
                                            })),
                                    ),
                                )
                        }),
                )
            })
            // Team Shared Secrets list + add/update form (PQ & Passphrase modes)
            .when(mode.supports_team_secrets(), |col| {
                col.child(
                    section_card(tr!("workspaces.team_secret_title"), cx)
                        .when(secret_rows.is_empty(), |card| {
                            card.child(div().text_xs().text_color(muted).child(
                                if info.team_vault_state == VaultUnlockState::Locked {
                                    tr!("workspaces.team_secrets_locked_hint")
                                } else {
                                    tr!("workspaces.team_secrets_empty_hint")
                                },
                            ))
                        })
                        .children(secret_rows.into_iter().enumerate().map(|(ix, (eid, s))| {
                            let key_del = s.key.clone();
                            let hosts_label = if s.allowed_hosts.is_empty() {
                                tr!("workspaces.any_host_label").to_string()
                            } else {
                                s.allowed_hosts.join(", ")
                            };
                            h_flex()
                                .id(("ws-det-tsec", ix))
                                .role(Role::Group)
                                .aria_label(s.key.clone())
                                .py_1()
                                .justify_between()
                                .items_center()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(format!("{} = ••••••••", s.key)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .truncate()
                                                .child(hosts_label),
                                        ),
                                )
                                .when(can_edit_team_secrets, |row| {
                                    row.child(
                                        Button::new(("ws-det-rm-tsec", ix))
                                            .ghost()
                                            .xsmall()
                                            .label(tr!("common.delete"))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match workspaces::remove_workspace_team_secret(
                                                    target_id, eid, &key_del, cx,
                                                ) {
                                                    Ok(_) => this.set_notice(
                                                        false,
                                                        tr!("common.done"),
                                                        cx,
                                                    ),
                                                    Err(e) => {
                                                        this.set_notice(true, e.to_string(), cx)
                                                    }
                                                }
                                            })),
                                    )
                                })
                        }))
                        .when(can_edit_team_secrets, |card| {
                            card.child(form_row(
                                tr!("workspaces.field_secret_key"),
                                Input::new(&self.secret_key).small(),
                                cx,
                            ))
                            .child(form_row(
                                tr!("workspaces.field_secret_value"),
                                Input::new(&self.secret_value).small(),
                                cx,
                            ))
                            .child(form_row(
                                tr!("workspaces.field_allowed_hosts"),
                                Input::new(&self.secret_hosts).small(),
                                cx,
                            ))
                            .child(
                                h_flex().justify_end().child(
                                    Button::new("ws-det-save-team-secret")
                                        .primary()
                                        .small()
                                        .disabled(!can_edit_team_secrets)
                                        .label(tr!("workspaces.save_team_secret"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let key =
                                                this.secret_key.read(cx).value().trim().to_string();
                                            let val =
                                                this.secret_value.read(cx).value().to_string();
                                            let hosts: Vec<String> = this
                                                .secret_hosts
                                                .read(cx)
                                                .value()
                                                .split(',')
                                                .map(|s| s.trim().to_string())
                                                .filter(|s| !s.is_empty())
                                                .collect();
                                            if key.is_empty() {
                                                this.set_notice(
                                                    true,
                                                    tr!("workspaces.secret_key_required"),
                                                    cx,
                                                );
                                                return;
                                            }
                                            let entry = TeamSecretEntry {
                                                key,
                                                value: val,
                                                allowed_hosts: hosts,
                                                conceal_in_ui: true,
                                                description: String::new(),
                                            };
                                            match workspaces::upsert_workspace_team_secret(
                                                target_id, None, entry, cx,
                                            ) {
                                                Ok(()) => {
                                                    this.secret_key.update(cx, |s, cx| {
                                                        s.set_value(String::new(), window, cx)
                                                    });
                                                    this.secret_value.update(cx, |s, cx| {
                                                        s.set_value(String::new(), window, cx)
                                                    });
                                                    this.set_notice(false, tr!("common.done"), cx);
                                                }
                                                Err(e) => this.set_notice(true, e.to_string(), cx),
                                            }
                                        })),
                                ),
                            )
                        }),
                )
            })
            .into_any_element()
    }
}
