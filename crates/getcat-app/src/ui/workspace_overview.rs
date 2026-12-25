//! Workspace Overview dashboard rendered in the right-hand main panel when selected from the
//! left rail or titlebar workspace menu. Displays live workspace metadata, environment groups,
//! API folder summaries, recent activity, storage/Git/sync status, security/vault state,
//! network overrides, and quick actions without discarding open request tabs.

use std::collections::HashSet;
use std::path::Path;

use getcat_core::folders::effective::active_global_headers;
use getcat_core::model::{AuthConfig, ProxyMode, RenderMode, RequestKind, Ulid, now_ms};
use getcat_core::sync::SyncConfig;
use getcat_core::workspace::git::GitChangeKind;
use getcat_core::workspace::{
    PolicyVerification, WORKSPACE_COLORS, WorkspaceEncryptionMode, WorkspaceStorage,
    WorkspaceSyncConfig,
};
use gpui_kit::base::{Presence, Transition};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    scroll::Scrollbar,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Div, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Role, SharedString, StatefulInteractiveElement as _, Styled,
    Window, div, px,
};

use crate::i18n::tr;
use crate::state::collections;
use crate::state::cookies;
use crate::state::settings;
use crate::state::variables;
use crate::state::workspace::{FolderNameTarget, GitBusyOp, Workspace};
use crate::state::workspaces::{self, SyncUiStatus, VaultUnlockState};
use crate::ui::variables_sheet::SheetScope;
use crate::ui::workspace_dialog::{
    WorkspaceDialogTab, encryption_mode_label, open_export_workspace_dialog,
    open_migrate_workspace_dialog, parse_hex_color, provider_preset_label,
};
use crate::ui::{
    badge_chip_bg, badge_color, card, format_history_time, section_label, status_color,
};

const MAX_RECENT_ITEMS: usize = 6;

fn overview_card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .p_4()
        .gap_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
}

fn kpi_card(
    id: &'static str,
    label: SharedString,
    value: impl Into<SharedString>,
    detail: SharedString,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .id(id)
        .flex_1()
        .min_w(px(165.))
        .p_3p5()
        .gap_1()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .child(label),
        )
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::BOLD)
                .text_color(cx.theme().foreground)
                .child(value.into()),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .child(detail),
        )
}

fn vault_status_tag(state: VaultUnlockState, cx: &App) -> AnyElement {
    let _ = cx;
    match state {
        VaultUnlockState::Empty => Tag::secondary()
            .xsmall()
            .child(tr!("workspaces.overview_vault_empty"))
            .into_any_element(),
        VaultUnlockState::Unlocked => Tag::success()
            .xsmall()
            .child(tr!("workspaces.overview_vault_unlocked"))
            .into_any_element(),
        VaultUnlockState::Locked => Tag::warning()
            .xsmall()
            .child(tr!("workspaces.overview_vault_locked"))
            .into_any_element(),
    }
}

fn kv_summary_row(
    label: SharedString,
    value: SharedString,
    badge: Option<SharedString>,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .min_w_0()
                .when_some(badge, |r, b| r.child(Tag::secondary().xsmall().child(b)))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(value),
                ),
        )
}

impl Workspace {
    /// Renders the Workspace Overview dashboard inside the right-hand main area.
    pub fn render_workspace_overview(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.render_overview_header(cx);
        let kpis = self.render_overview_kpis(cx);
        let left_col = v_flex()
            .flex_1()
            .min_w(px(340.))
            .gap_4()
            .child(self.render_overview_environments(cx))
            .child(self.render_overview_folders(cx))
            .child(self.render_overview_recent(cx));
        let is_git_external = self.active_git_workspace_dir(cx).is_some();
        let right_col = v_flex()
            .flex_none()
            .w(px(360.))
            .min_w(px(280.))
            .max_w_full()
            .gap_4()
            .when(is_git_external, |col| {
                col.child(self.render_overview_git_sync(cx))
            })
            .child(self.render_overview_storage_sync(cx))
            .child(self.render_overview_security(cx))
            .child(self.render_overview_network_and_tools(cx));

        let content = v_flex()
            .id("workspace-overview-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.overview_scroll)
            .p_5()
            .gap_4()
            .child(header)
            .child(kpis)
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(left_col)
                    .child(right_col),
            );

        let motion = cx.theme().motion_tokens().clone();
        let travel = motion.distance_medium.to_pixels(window.rem_size());
        let duration = match settings::current(cx).render_mode {
            RenderMode::Default => motion.duration_fast,
            RenderMode::Quality => motion.duration_normal,
        };
        let enter = Presence::new(
            ElementId::from(("workspace-overview-enter", self.overview_open_seq as usize)),
            true,
        )
        .transition(Transition::new(duration).easing(motion.easing_enter.clone()))
        .sample(window, cx);
        let body: AnyElement = content
            .relative()
            .top(travel * (1.0 - enter.progress))
            .opacity(enter.progress.clamp(0.0, 1.0))
            .into_any_element();

        card(cx)
            .id("workspace-overview-page")
            .debug_selector(|| "workspace-overview-page".into())
            .role(Role::Region)
            .aria_label(tr!("workspaces.overview_title"))
            .relative()
            .child(body)
            .child(Scrollbar::vertical(&self.overview_scroll))
            .into_any_element()
    }

    fn render_overview_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let h = workspaces::handle(cx);
        let active = h.and_then(|h| h.registry.active());
        let name: SharedString = active
            .map(|e| e.name.clone().into())
            .unwrap_or_else(|| tr!("workspaces.default_badge"));
        let desc: Option<String> = h
            .and_then(|h| h.active_meta.as_ref())
            .map(|m| m.description.trim().to_string())
            .filter(|s| !s.is_empty());
        let dot_color = parse_hex_color(
            active
                .and_then(|e| e.color.as_deref())
                .unwrap_or(WORKSPACE_COLORS[0]),
        );
        let storage_label: Option<SharedString> = active.map(|e| match &e.storage {
            WorkspaceStorage::LegacyRoot => tr!("workspaces.storage_legacy"),
            WorkspaceStorage::Managed => tr!("workspaces.storage_managed"),
            WorkspaceStorage::External { .. } => tr!("workspaces.storage_external"),
        });
        let read_only = active.is_some_and(|e| e.read_only);
        let git_branch = h.and_then(|h| h.git_branch.clone());
        let enc_mode = h
            .and_then(|h| h.active_meta.as_ref())
            .map(|m| m.security_policy.effective_encryption_mode())
            .unwrap_or(WorkspaceEncryptionMode::PostQuantumTeam);
        let conflict_count = h
            .map(|h| h.load_errors.iter().filter(|e| e.is_git_conflict).count())
            .unwrap_or(0);
        let policy_bad =
            h.is_some_and(|h| matches!(h.policy_verification, PolicyVerification::Invalid(_)));
        let vaults_locked = workspaces::has_locked_vaults(cx);

        v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(240.))
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(div().size_3().flex_none().rounded_full().bg(dot_color))
                                    .child(
                                        div().text_lg().font_weight(FontWeight::BOLD).child(name),
                                    )
                                    .when_some(storage_label, |row, lbl| {
                                        row.child(Tag::secondary().xsmall().child(lbl))
                                    })
                                    .when_some(git_branch, |row, b| {
                                        row.child(Tag::info().xsmall().child(format!("Git: {b}")))
                                    })
                                    .when(read_only, |row| {
                                        row.child(
                                            Tag::warning()
                                                .xsmall()
                                                .child(tr!("workspaces.read_only_badge")),
                                        )
                                    })
                                    .child(
                                        Tag::secondary()
                                            .xsmall()
                                            .child(encryption_mode_label(enc_mode)),
                                    ),
                            )
                            .when_some(desc, |col, text| {
                                col.child(div().text_xs().text_color(muted).child(text))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("overview-new-request")
                                    .primary()
                                    .small()
                                    .icon(Icon::new(IconName::Plus).size_3p5())
                                    .label(tr!("workspaces.overview_new_request"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_tab(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-import")
                                    .outline()
                                    .small()
                                    .label(tr!("tools.import_collection.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_import_sheet(window, cx);
                                    })),
                            )
                            .when_some(active.map(|e| e.local_state_id), |row, active_id| {
                                let host = cx.entity().downgrade();
                                row.child(
                                    Button::new("overview-export")
                                        .outline()
                                        .small()
                                        .label(tr!("workspaces.overview_export_archive"))
                                        .on_click(move |_, window, cx| {
                                            open_export_workspace_dialog(
                                                active_id,
                                                None,
                                                host.clone(),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                            })
                            .child(
                                Button::new("overview-ws-settings")
                                    .outline()
                                    .small()
                                    .icon(Icon::new(IconName::Settings).size_3p5())
                                    .label(tr!("workspaces.overview_settings"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_workspaces_dialog_page(
                                            WorkspaceDialogTab::Overview,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("overview-back-requests")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(IconName::ArrowRight).size_3p5())
                                    .label(tr!("workspaces.overview_back_to_requests"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_requests_view(cx);
                                    })),
                            ),
                    ),
            )
            .when(conflict_count > 0, |col| {
                col.child(Alert::warning(
                    "overview-git-conflict",
                    tr!("workspaces.git_conflict_banner", count = conflict_count),
                ))
            })
            .when(policy_bad, |col| {
                col.child(Alert::error(
                    "overview-policy-bad",
                    tr!("workspaces.policy_tampered", detail = "ML-DSA-65"),
                ))
            })
            .when(vaults_locked, |col| {
                col.child(
                    h_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().warning)
                        .bg(cx.theme().warning.opacity(0.08))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(tr!("workspaces.overview_vaults_locked_hint")),
                        )
                        .child(
                            Button::new("overview-unlock-vaults")
                                .primary()
                                .xsmall()
                                .label(tr!("workspaces.unlock_vault_action"))
                                .on_click(|_, _, cx| {
                                    workspaces::unlock_workspace_vaults(cx, |_, _| {});
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_overview_kpis(&self, cx: &mut Context<Self>) -> AnyElement {
        let saved = self.saved();
        let mut http_count = 0usize;
        let mut ws_count = 0usize;
        let mut mcp_count = 0usize;
        let mut diag_count = 0usize;
        let mut grpc_count = 0usize;
        let mut sio_count = 0usize;
        let mut mqtt_count = 0usize;
        let mut stun_count = 0usize;
        let mut rtc_count = 0usize;
        let mut s3_count = 0usize;
        let mut dav_count = 0usize;
        for req in saved.iter() {
            match req.draft.kind {
                RequestKind::Http => http_count += 1,
                RequestKind::WebSocket => ws_count += 1,
                RequestKind::Mcp => mcp_count += 1,
                RequestKind::Diagnostics => diag_count += 1,
                RequestKind::Grpc => grpc_count += 1,
                RequestKind::SocketIo => sio_count += 1,
                RequestKind::Mqtt => mqtt_count += 1,
                RequestKind::StunTurn => stun_count += 1,
                RequestKind::WebRtc => rtc_count += 1,
                RequestKind::S3 => s3_count += 1,
                RequestKind::WebDav => dav_count += 1,
            }
        }
        let mut parts = vec![
            format!("HTTP {http_count}"),
            format!("WS {ws_count}"),
            format!("MCP {mcp_count}"),
            format!("Diag {diag_count}"),
        ];
        if grpc_count > 0 {
            parts.push(format!("gRPC {grpc_count}"));
        }
        if sio_count > 0 {
            parts.push(format!("SIO {sio_count}"));
        }
        if mqtt_count > 0 {
            parts.push(format!("MQTT {mqtt_count}"));
        }
        if stun_count > 0 {
            parts.push(format!("STUN {stun_count}"));
        }
        if rtc_count > 0 {
            parts.push(format!("RTC {rtc_count}"));
        }
        if s3_count > 0 {
            parts.push(format!("S3 {s3_count}"));
        }
        if dav_count > 0 {
            parts.push(format!("DAV {dav_count}"));
        }
        let req_detail: SharedString = parts.join(" · ").into();

        let cols = collections::collections(cx);
        let top_folders = cols.children(None).len();
        let total_folders = cols.folders.len();
        let openapi_folders = cols.folders.iter().filter(|f| f.source.is_some()).count();
        let folder_detail: SharedString = if openapi_folders > 0 {
            tr!(
                "workspaces.overview_kpi_folders_openapi",
                top = top_folders,
                openapi = openapi_folders
            )
        } else {
            tr!("workspaces.overview_kpi_folders_top", top = top_folders)
        };

        let vars = variables::variables(cx);
        let env_count = vars.environments.len();
        let active_env_name: SharedString = vars
            .active_env()
            .map(|e| e.name.clone().into())
            .unwrap_or_else(|| tr!("workspaces.overview_no_active_env"));
        let env_detail: SharedString = tr!(
            "workspaces.overview_kpi_env_detail",
            active = active_env_name,
            globals = vars.globals.len()
        );

        let history_count = self.history().len();
        let cookie_count = cookies::jar(cx)
            .map(|jar| jar.list(&cookies::active_scope(cx)).len())
            .unwrap_or(0);
        let hist_detail: SharedString =
            tr!("workspaces.overview_kpi_cookies", cookies = cookie_count);

        h_flex()
            .w_full()
            .flex_wrap()
            .gap_3()
            .child(kpi_card(
                "overview-kpi-requests",
                tr!("workspaces.overview_kpi_requests"),
                saved.len().to_string(),
                req_detail,
                cx,
            ))
            .child(kpi_card(
                "overview-kpi-folders",
                tr!("workspaces.overview_kpi_folders"),
                total_folders.to_string(),
                folder_detail,
                cx,
            ))
            .child(kpi_card(
                "overview-kpi-envs",
                tr!("workspaces.overview_kpi_envs"),
                env_count.to_string(),
                env_detail,
                cx,
            ))
            .child(kpi_card(
                "overview-kpi-history",
                tr!("workspaces.overview_kpi_history"),
                history_count.to_string(),
                hist_detail,
                cx,
            ))
            .into_any_element()
    }

    fn render_overview_environments(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let vars = variables::variables(cx);
        let active_id = vars.active_environment;
        let ws_h = workspaces::handle(cx);
        let envs = &vars.environments;

        let env_cards = if envs.is_empty() {
            div()
                .w_full()
                .py_3()
                .text_xs()
                .text_color(muted)
                .child(tr!("workspaces.overview_envs_empty"))
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .children(envs.iter().enumerate().map(|(ix, env)| {
                    let is_active = active_id == Some(env.id);
                    let env_id = env.id;
                    let shared_count = env.variables.len();
                    let shared_secret_count = env.variables.iter().filter(|v| v.secret).count();
                    let local_secret_count = ws_h
                        .and_then(|h| h.local_secrets.environments.get(&env_id))
                        .map_or(0, std::collections::BTreeMap::len);
                    let team_secret_count = ws_h
                        .and_then(|h| h.team_secrets.environments.get(&env_id))
                        .map_or(0, Vec::len);
                    let total_vars = shared_count + local_secret_count + team_secret_count;
                    let total_secrets =
                        shared_secret_count + local_secret_count + team_secret_count;
                    let counts_line: SharedString = if total_secrets > 0 {
                        tr!(
                            "workspaces.overview_env_counts_secrets",
                            vars = total_vars,
                            secrets = total_secrets
                        )
                    } else {
                        tr!("workspaces.overview_env_counts", vars = total_vars)
                    };

                    v_flex()
                        .id(("overview-env-card", ix))
                        .role(Role::Button)
                        .aria_label(env.name.clone())
                        .min_w(px(175.))
                        .flex_1()
                        .p_2p5()
                        .gap_1()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(if is_active {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        })
                        .bg(if is_active {
                            cx.theme().primary.opacity(0.08)
                        } else {
                            cx.theme().background
                        })
                        .cursor_pointer()
                        .hover(|s| s.border_color(cx.theme().primary))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_environment(Some(env_id), window, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1p5()
                                        .items_center()
                                        .when(is_active, |r| {
                                            r.child(
                                                div()
                                                    .size_2()
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(cx.theme().primary),
                                            )
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(env.name.clone()),
                                        ),
                                )
                                .child(
                                    Button::new(("overview-env-edit", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Settings2).size_3())
                                        .accessibility_label(tr!("tools.variables.title"))
                                        .tooltip(tr!("tools.variables.title"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_variables_sheet_env(env_id, window, cx);
                                        })),
                                ),
                        )
                        .child(div().text_xs().text_color(muted).child(counts_line))
                }))
                .into_any_element()
        };

        let global_secrets = vars.globals.iter().filter(|v| v.secret).count()
            + ws_h.map_or(0, |h| {
                h.local_secrets.globals.len() + h.team_secrets.globals.len()
            });
        let global_vars = vars.globals.len()
            + ws_h.map_or(0, |h| {
                h.local_secrets.globals.len() + h.team_secrets.globals.len()
            });

        overview_card(cx)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label(tr!("workspaces.overview_envs_section"), cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .when(active_id.is_some(), |r| {
                                r.child(
                                    Button::new("overview-env-clear")
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("workspaces.overview_env_clear"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.select_environment(None, window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("overview-manage-vars")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("workspaces.overview_manage_vars"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_variables_sheet(
                                            SheetScope::Global,
                                            None,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .child(env_cards)
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "workspaces.overview_globals_summary",
                        vars = global_vars,
                        secrets = global_secrets
                    )))
                    .child(
                        Button::new("overview-edit-globals")
                            .ghost()
                            .xsmall()
                            .label(tr!("workspaces.overview_edit_globals"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_variables_sheet(SheetScope::Global, None, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_overview_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let cols = collections::collections(cx);
        let saved = self.saved();
        let top = cols.children(None);
        let uncategorized = saved.iter().filter(|r| r.folder.is_none()).count();

        let body: AnyElement = if top.is_empty() && uncategorized == 0 {
            div()
                .w_full()
                .py_3()
                .text_xs()
                .text_color(muted)
                .child(tr!("workspaces.overview_folders_empty"))
                .into_any_element()
        } else {
            let mut list = v_flex().w_full().gap_1p5();
            for (ix, folder) in top.into_iter().enumerate() {
                let folder_id = folder.id;
                let descendants = cols.descendants(folder_id);
                let subfolder_count = descendants.len();
                let mut scope_ids: HashSet<Ulid> = descendants.into_iter().collect();
                scope_ids.insert(folder_id);
                let req_count = saved
                    .iter()
                    .filter(|r| r.folder.is_some_and(|fid| scope_ids.contains(&fid)))
                    .count();

                let has_base_url = !folder.config.base_url.trim().is_empty();
                let has_auth = !matches!(folder.config.auth, AuthConfig::Inherit);
                let has_ops =
                    !folder.config.pre_ops.is_empty() || !folder.config.post_ops.is_empty();
                let has_scripts =
                    !folder.config.pre_script.is_empty() || !folder.config.post_script.is_empty();
                let has_openapi = folder.source.is_some();

                let stats_text: SharedString = if subfolder_count > 0 {
                    tr!(
                        "workspaces.overview_folder_stats_sub",
                        requests = req_count,
                        subfolders = subfolder_count
                    )
                } else {
                    tr!("workspaces.overview_folder_stats", requests = req_count)
                };

                list = list.child(
                    h_flex()
                        .id(("overview-folder-row", ix))
                        .role(Role::Button)
                        .aria_label(folder.name.clone())
                        .w_full()
                        .p_2p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background)
                        .cursor_pointer()
                        .hover(|s| s.border_color(cx.theme().primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reveal_folder_in_sidebar(folder_id, cx);
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size_4()
                                        .text_color(crate::theme::accent_foreground(cx)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .truncate()
                                                        .child(folder.name.clone()),
                                                )
                                                .when(has_base_url, |r| {
                                                    r.child(Tag::secondary().xsmall().child("URL"))
                                                })
                                                .when(has_auth, |r| {
                                                    r.child(Tag::secondary().xsmall().child("Auth"))
                                                })
                                                .when(has_ops, |r| {
                                                    r.child(Tag::secondary().xsmall().child("Ops"))
                                                })
                                                .when(has_scripts, |r| {
                                                    r.child(Tag::info().xsmall().child("JS"))
                                                })
                                                .when(has_openapi, |r| {
                                                    r.child(
                                                        Tag::primary().xsmall().child("OpenAPI"),
                                                    )
                                                }),
                                        )
                                        .child(div().text_xs().text_color(muted).child(stats_text)),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new(("overview-folder-run", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Play).size_3p5())
                                        .accessibility_label(tr!("runner.title"))
                                        .tooltip(tr!("runner.title"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_runner(Some(folder_id), window, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("overview-folder-settings", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Settings).size_3p5())
                                        .accessibility_label(tr!("folder_settings.title"))
                                        .tooltip(tr!("folder_settings.title"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_folder_settings(folder_id, window, cx);
                                        })),
                                ),
                        ),
                );
            }

            if uncategorized > 0 {
                list = list.child(
                    h_flex()
                        .id("overview-folder-uncategorized")
                        .role(Role::Button)
                        .aria_label(tr!("workspaces.overview_uncategorized"))
                        .w_full()
                        .p_2p5()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background)
                        .cursor_pointer()
                        .hover(|s| s.border_color(cx.theme().primary))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_sidebar_section(
                                crate::state::workspace::SidebarSection::Saved,
                                cx,
                            );
                        }))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(IconName::File).size_4().text_color(muted))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr!("workspaces.overview_uncategorized")),
                                ),
                        )
                        .child(div().text_xs().text_color(muted).child(tr!(
                            "workspaces.overview_folder_stats",
                            requests = uncategorized
                        ))),
                );
            }

            list.into_any_element()
        };

        overview_card(cx)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label(
                        tr!("workspaces.overview_folders_section"),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("overview-new-folder")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Plus).size_3())
                                    .label(tr!("sidebar.saved.new_folder"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.prompt_folder_name(
                                            FolderNameTarget::New { parent: None },
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("overview-run-all")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Play).size_3())
                                    .label(tr!("workspaces.overview_run_all"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_runner(None, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_overview_recent(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let saved = self.saved();
        let history = self.history();
        let cols = collections::collections(cx);
        let now = now_ms();

        let body: AnyElement =
            if !saved.is_empty() {
                v_flex()
                    .w_full()
                    .gap_1()
                    .children(
                        saved
                            .iter()
                            .take(MAX_RECENT_ITEMS)
                            .enumerate()
                            .map(|(ix, req)| {
                                let req_id = req.id;
                                let badge = req.draft.badge();
                                let chip_bg = badge_chip_bg(badge, cx);
                                let folder_path = req
                                    .folder
                                    .map(|fid| cols.path_label(fid))
                                    .filter(|p| !p.is_empty());
                                let (time_label, _) = format_history_time(req.updated_at, now);

                                h_flex()
                                    .id(("overview-recent-saved", ix))
                                    .role(Role::Button)
                                    .aria_label(req.name.clone())
                                    .w_full()
                                    .px_2p5()
                                    .py_1p5()
                                    .gap_2()
                                    .items_center()
                                    .justify_between()
                                    .rounded(cx.theme().radius)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(cx.theme().secondary))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_saved(req_id, window, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w_11()
                                                    .flex_none()
                                                    .px_1()
                                                    .py_0p5()
                                                    .rounded(cx.theme().radius)
                                                    .when_some(chip_bg, |d, bg| d.bg(bg))
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(badge_color(badge, cx))
                                                    .child(badge.short()),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(req.name.clone()),
                                            )
                                            .when_some(folder_path, |r, path| {
                                                r.child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child(path),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(time_label),
                                    )
                            }),
                    )
                    .into_any_element()
            } else if !history.is_empty() {
                v_flex()
                    .w_full()
                    .gap_1()
                    .children(history.iter().take(MAX_RECENT_ITEMS).enumerate().map(
                        |(ix, entry)| {
                            let entry_id = entry.id;
                            let badge = entry.draft.badge();
                            let target = entry.display_target();
                            let display_target = if target.is_empty() {
                                crate::state::request_tab::tab_title("")
                            } else {
                                SharedString::from(target)
                            };
                            let (time_label, _) = format_history_time(entry.timestamp, now);
                            let status = entry.status;
                            let is_success = entry.is_success();
                            let status_label = entry.status_label.clone();
                            h_flex()
                                .id(("overview-recent-history", ix))
                                .role(Role::Button)
                                .aria_label(display_target.clone())
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded(cx.theme().radius)
                                .cursor_pointer()
                                .hover(|s| s.bg(cx.theme().secondary))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_history_entry(entry_id, window, cx);
                                }))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w_11()
                                                .flex_none()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(badge_color(badge, cx))
                                                .child(badge.short()),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .child(display_target),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_none()
                                        .gap_2()
                                        .items_center()
                                        .child(match status {
                                            Some(code) => div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(status_color(code, cx))
                                                .child(code.to_string()),
                                            None if is_success => div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(status_color(200, cx))
                                                .child(status_label.unwrap_or_else(|| "OK".into())),
                                            None => div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().danger)
                                                .child(
                                                    status_label
                                                        .map(SharedString::from)
                                                        .unwrap_or_else(|| {
                                                            tr!("sidebar.history.failed")
                                                        }),
                                                ),
                                        })
                                        .child(div().text_xs().text_color(muted).child(time_label)),
                                )
                        },
                    ))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .py_3()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("workspaces.overview_recent_empty"))
                    .into_any_element()
            };

        overview_card(cx)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label(tr!("workspaces.overview_recent_section"), cx))
                    .child(
                        Button::new("overview-view-history")
                            .ghost()
                            .xsmall()
                            .label(tr!("workspaces.overview_all_history"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_history_panel(cx);
                            })),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_overview_storage_sync(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let h = workspaces::handle(cx);
        let active = h.and_then(|h| h.registry.active());
        let shared_path: Option<String> = h.and_then(|h| {
            h.registry
                .active()
                .map(|e| e.layout(&h.app_root).shared_root().display().to_string())
        });
        let git_branch = h.and_then(|h| h.git_branch.clone());
        let external_changed = h.is_some_and(|h| h.external_change_pending);
        let sync_status = h.map(|h| h.sync_status.clone()).unwrap_or_default();

        let remote_cfg = active.and_then(|e| match &e.sync {
            WorkspaceSyncConfig::Remote(cfg) => Some(cfg.clone()),
            WorkspaceSyncConfig::None | WorkspaceSyncConfig::GitWatch => None,
        });
        let sync_summary: SharedString = match &remote_cfg {
            Some(SyncConfig::S3(s3)) => format!(
                "{} · {}",
                provider_preset_label(s3.provider_preset),
                remote_cfg.as_ref().map(|c| c.summary()).unwrap_or_default()
            )
            .into(),
            Some(SyncConfig::WebDav(_)) => format!(
                "WebDAV · {}",
                remote_cfg.as_ref().map(|c| c.summary()).unwrap_or_default()
            )
            .into(),
            None => tr!("workspaces.sync_not_configured"),
        };
        let sync_state_label: SharedString = match sync_status {
            SyncUiStatus::Idle => tr!("workspaces.overview_sync_idle"),
            SyncUiStatus::Syncing => tr!("workspaces.sync_status_syncing"),
            SyncUiStatus::Synced(r) => tr!(
                "workspaces.sync_status_done",
                pulled = r.pulled.len(),
                pushed = r.pushed.len(),
                conflicts = r.conflicts.len()
            ),
            SyncUiStatus::Error(e) => e.into(),
        };

        let copy_path = shared_path.clone();
        let reveal_path = shared_path.clone();
        let is_local_workspace = active.is_some_and(|e| {
            matches!(
                e.storage,
                WorkspaceStorage::LegacyRoot | WorkspaceStorage::Managed
            )
        });
        let active_id_for_git = active.map(|e| e.local_state_id);

        overview_card(cx)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label(tr!("workspaces.overview_storage_sync"), cx))
                    .child(
                        Button::new("overview-sync-settings")
                            .ghost()
                            .xsmall()
                            .label(tr!("workspaces.detail_sync"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_workspaces_dialog_page(
                                    WorkspaceDialogTab::Sync,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .when(is_local_workspace, |card| {
                card.when_some(active_id_for_git, |card, active_id| {
                    let host = cx.entity().downgrade();
                    card.child(
                        v_flex()
                            .w_full()
                            .p_2p5()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().primary.opacity(0.35))
                            .bg(crate::ui::tint_bg(
                                cx.theme().primary,
                                0.08,
                                cx.theme().background,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(tr!("collab_tools_ui.git.local_to_git_hint")),
                            )
                            .child(
                                Button::new("overview-link-migrate-git")
                                    .primary()
                                    .xsmall()
                                    .icon(
                                        Icon::new(gpui_kit::assets::IconName::GitBranch).size_3p5(),
                                    )
                                    .label(tr!("collab_tools_ui.git.link_migrate_btn"))
                                    .accessibility_label(tr!(
                                        "collab_tools_ui.git.link_migrate_btn"
                                    ))
                                    .on_click(move |_, window, cx| {
                                        open_migrate_workspace_dialog(
                                            active_id,
                                            None,
                                            host.clone(),
                                            window,
                                            cx,
                                        );
                                    }),
                            ),
                    )
                })
            })
            .when_some(shared_path, |card, path| {
                let exists = Path::new(&path).exists();
                card.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .font_family(cx.theme().mono_font_family.clone())
                                .truncate()
                                .child(path),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .when_some(copy_path, |r, p| {
                                    r.child(
                                        Button::new("overview-copy-path")
                                            .outline()
                                            .xsmall()
                                            .label(tr!("common.copy"))
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    p.clone(),
                                                ));
                                            }),
                                    )
                                })
                                .when_some(reveal_path, |r, p| {
                                    r.child(
                                        Button::new("overview-reveal-path")
                                            .outline()
                                            .xsmall()
                                            .disabled(!exists)
                                            .label(if cfg!(target_os = "macos") {
                                                tr!("settings.reveal_finder")
                                            } else {
                                                tr!("settings.reveal_folder")
                                            })
                                            .on_click(move |_, _, cx| {
                                                cx.reveal_path(Path::new(&p));
                                            }),
                                    )
                                })
                                .when_some(active.map(|e| e.local_state_id), |r, active_id| {
                                    let host = cx.entity().downgrade();
                                    r.child(
                                        Button::new("overview-migrate-dir")
                                            .outline()
                                            .xsmall()
                                            .label(tr!("workspaces.migrate_folder"))
                                            .on_click(move |_, window, cx| {
                                                open_migrate_workspace_dialog(
                                                    active_id,
                                                    None,
                                                    host.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                    )
                                }),
                        ),
                )
            })
            .when_some(git_branch, |card, b| {
                card.child(kv_summary_row(
                    "Git".into(),
                    b.into(),
                    external_changed.then(|| tr!("workspaces.overview_external_changed")),
                    cx,
                ))
            })
            .child(kv_summary_row(
                tr!("workspaces.detail_sync"),
                sync_summary,
                None,
                cx,
            ))
            .when(remote_cfg.is_some(), |card| {
                card.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(sync_state_label),
                        )
                        .child({
                            let ws_sync = cx.entity().downgrade();
                            Button::new("overview-sync-now")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(IconName::Redo2).size_3())
                                .label(tr!("workspaces.sync_now"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = ws_sync.upgrade() {
                                        workspaces::trigger_remote_sync(ws, window, cx);
                                    }
                                })
                        }),
                )
            })
            .into_any_element()
    }

    fn render_overview_security(&self, cx: &mut Context<Self>) -> AnyElement {
        let h = workspaces::handle(cx);
        let enc_mode = h
            .and_then(|h| h.active_meta.as_ref())
            .map(|m| m.security_policy.effective_encryption_mode())
            .unwrap_or(WorkspaceEncryptionMode::PostQuantumTeam);
        let policy_label: SharedString = match h.map(|h| &h.policy_verification) {
            Some(PolicyVerification::Valid) => tr!("workspaces.policy_valid_short"),
            Some(PolicyVerification::Unsigned) | None => tr!("workspaces.policy_unsigned_short"),
            Some(PolicyVerification::Invalid(_)) => tr!("workspaces.policy_tampered_short"),
        };
        let local_vault = h.map(|h| h.local_vault_state).unwrap_or_default();
        let team_vault = h.map(|h| h.team_vault_state).unwrap_or_default();
        let any_locked = workspaces::has_locked_vaults(cx);

        overview_card(cx)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_label(tr!("workspaces.detail_security"), cx))
                    .child(
                        Button::new("overview-security-settings")
                            .ghost()
                            .xsmall()
                            .label(tr!("workspaces.overview_manage"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_workspaces_dialog_page(
                                    WorkspaceDialogTab::Security,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .child(kv_summary_row(
                tr!("workspaces.overview_encryption"),
                encryption_mode_label(enc_mode),
                Some(policy_label),
                cx,
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("workspaces.overview_local_vault")),
                    )
                    .child(vault_status_tag(local_vault, cx)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("workspaces.overview_team_vault")),
                    )
                    .child(vault_status_tag(team_vault, cx)),
            )
            .when(any_locked, |card| {
                card.child(
                    h_flex().justify_end().child(
                        Button::new("overview-sec-unlock")
                            .primary()
                            .xsmall()
                            .label(tr!("workspaces.unlock_vault_action"))
                            .on_click(|_, _, cx| {
                                workspaces::unlock_workspace_vaults(cx, |_, _| {});
                            }),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_overview_network_and_tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let h = workspaces::handle(cx);
        let eff = workspaces::effective_request_settings(cx);
        let shared_def = h
            .and_then(|h| h.active_meta.as_ref())
            .map(|m| m.default_request.clone())
            .unwrap_or_default();
        let overrides = h.map(|h| h.overrides.clone()).unwrap_or_default();

        let timeout_src = if overrides.timeout_secs.is_some() {
            tr!("workspaces.source_local_override")
        } else if shared_def.timeout_secs.is_some() {
            tr!("workspaces.source_workspace_shared")
        } else {
            tr!("workspaces.source_global_default")
        };
        let tls_src = if overrides.verify_tls.is_some() {
            tr!("workspaces.source_local_override")
        } else {
            tr!("workspaces.source_global_default")
        };
        let proxy_src = if overrides.proxy.is_some() {
            tr!("workspaces.source_local_override")
        } else {
            tr!("workspaces.source_global_default")
        };

        let proxy_val: SharedString = match eff.proxy.mode {
            ProxyMode::System => tr!("settings.proxy_system"),
            ProxyMode::None => tr!("settings.proxy_none"),
            ProxyMode::Manual => eff.proxy.url.clone().into(),
        };
        let timeout_val: SharedString = if eff.timeout_secs == 0 {
            tr!("workspaces.overview_timeout_unlimited")
        } else {
            format!("{}s", eff.timeout_secs).into()
        };
        let tls_val: SharedString = if eff.verify_tls {
            tr!("workspaces.overview_enabled")
        } else {
            tr!("workspaces.overview_disabled")
        };
        let global_headers_count = active_global_headers(&shared_def.headers).len();
        let global_headers_val: SharedString = if global_headers_count == 0 {
            tr!("workspaces.overview_none")
        } else {
            tr!(
                "workspaces.overview_global_headers_count",
                count = global_headers_count
            )
        };

        v_flex()
            .w_full()
            .gap_4()
            .child(
                overview_card(cx)
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(section_label(tr!("workspaces.detail_network"), cx))
                            .child(
                                Button::new("overview-network-settings")
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("workspaces.overview_configure"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_workspaces_dialog_page(
                                            WorkspaceDialogTab::Network,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(kv_summary_row(
                        tr!("settings.proxy"),
                        proxy_val,
                        Some(proxy_src),
                        cx,
                    ))
                    .child(kv_summary_row(
                        tr!("settings.verify_tls"),
                        tls_val,
                        Some(tls_src),
                        cx,
                    ))
                    .child(kv_summary_row(
                        tr!("settings.timeout_total"),
                        timeout_val,
                        Some(timeout_src),
                        cx,
                    ))
                    .child(kv_summary_row(
                        tr!("workspaces.overview_global_headers"),
                        global_headers_val,
                        None,
                        cx,
                    )),
            )
            .child(
                overview_card(cx)
                    .child(section_label(tr!("workspaces.overview_quick_tools"), cx))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_1p5()
                            .child(
                                Button::new("overview-tool-runner")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Play).size_3())
                                    .label(tr!("runner.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_runner(None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-model-compare")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("model_compare.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_model_compare(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-curl")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("tools.import_curl.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_curl_sheet(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-import")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("tools.import_collection.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_import_sheet(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-cookies")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("cookies.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_cookies_sheet(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-global-headers")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("tools.global_headers.title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_global_headers(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("overview-tool-mock-proxy")
                                    .outline()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Network).size_3())
                                    .label(tr!("collab_tools_ui.mock.drawer_title"))
                                    .accessibility_label(tr!("collab_tools_ui.mock.drawer_title"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_mock_proxy_sheet(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Async "Git Sync" card rendered for Git-backed external workspaces.
    fn render_overview_git_sync(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let radius = cx.theme().radius;
        let h = workspaces::handle(cx);
        let fallback_branch = h
            .and_then(|h| h.git_branch.clone())
            .unwrap_or_else(|| "HEAD".to_string());
        let read_only = workspaces::is_read_only(cx);
        let git = &self.overview_git;
        let busy = git.busy;
        let is_busy = busy.is_some();
        let status = git.status.as_ref();
        let branch: SharedString = status
            .map(|s| s.branch.clone().into())
            .unwrap_or_else(|| fallback_branch.into());
        let ahead = status.map_or(0, |s| s.ahead);
        let behind = status.map_or(0, |s| s.behind);
        let is_detached = status.is_some_and(|s| s.is_detached);
        let has_conflicts = git.has_active_conflicts();
        let can_pull = git.can_pull();
        let can_push = git.can_push();
        let needs_publish = git.needs_publish();
        let pull_tooltip = git
            .pull_disabled_reason()
            .unwrap_or_else(|| tr!("collab_tools_ui.git.pull"));
        let push_label: SharedString = if needs_publish {
            tr!("git_workspace_ui.publish_branch")
        } else {
            tr!("collab_tools_ui.git.push")
        };
        let push_tooltip = git.push_disabled_reason().unwrap_or_else(|| {
            if needs_publish {
                tr!(
                    "git_workspace_ui.publish_branch_tooltip",
                    branch = branch.clone()
                )
            } else {
                tr!("collab_tools_ui.git.push")
            }
        });
        let entries = status.map(|s| s.entries.as_slice()).unwrap_or(&[]);
        let commit_empty = git.commit_input.read(cx).value().trim().is_empty();

        const MAX_SHOWN: usize = 20;
        let change_kind_badge = |kind: GitChangeKind, cx: &App| -> (&'static str, gpui_kit::Hsla) {
            match kind {
                GitChangeKind::Added | GitChangeKind::Untracked => ("A", cx.theme().success),
                GitChangeKind::Modified => ("M", cx.theme().info),
                GitChangeKind::Deleted => ("D", cx.theme().danger),
                GitChangeKind::Renamed => ("R", cx.theme().warning),
                GitChangeKind::Conflicted => ("!", cx.theme().danger),
            }
        };

        let changes_body: AnyElement = if status.is_none() && busy == Some(GitBusyOp::Refreshing) {
            div()
                .text_xs()
                .text_color(muted)
                .child(tr!("collab_tools_ui.git.loading"))
                .into_any_element()
        } else if entries.is_empty() {
            div()
                .text_xs()
                .text_color(muted)
                .child(tr!("collab_tools_ui.git.clean"))
                .into_any_element()
        } else {
            let overflow = entries.len().saturating_sub(MAX_SHOWN);
            v_flex()
                .id("overview-git-changes")
                .role(Role::List)
                .aria_label(tr!("collab_tools_ui.git.card_title"))
                .w_full()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(tr!(
                            "collab_tools_ui.git.changes_count",
                            count = entries.len()
                        )),
                )
                .children(
                    entries
                        .iter()
                        .take(MAX_SHOWN)
                        .enumerate()
                        .map(|(ix, entry)| {
                            let (code, color) = change_kind_badge(entry.kind, cx);
                            h_flex()
                                .id(("overview-git-entry", ix))
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .px_2()
                                .py_1()
                                .rounded(radius)
                                .border_1()
                                .border_color(border.opacity(0.7))
                                .bg(cx.theme().background)
                                .child(
                                    div()
                                        .w_4()
                                        .flex_none()
                                        .text_center()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color)
                                        .child(code),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .truncate()
                                        .child(entry.display_label.clone()),
                                )
                        }),
                )
                .when(overflow > 0, |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("collab_tools_ui.git.more_changes", count = overflow)),
                    )
                })
                .into_any_element()
        };

        overview_card(cx)
            .id("overview-git-sync-card")
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Icon::new(gpui_kit::assets::IconName::GitBranch)
                                    .size_3p5()
                                    .text_color(cx.theme().primary),
                            )
                            .child(section_label(tr!("collab_tools_ui.git.card_title"), cx))
                            .child(Tag::info().xsmall().child(branch))
                            .when(is_detached, |r| {
                                r.child(
                                    Tag::warning()
                                        .xsmall()
                                        .child(tr!("git_workspace_ui.detached_head_badge")),
                                )
                            })
                            .when(ahead > 0, |r| {
                                r.child(
                                    Tag::success()
                                        .xsmall()
                                        .child(tr!("collab_tools_ui.git.ahead", count = ahead)),
                                )
                            })
                            .when(behind > 0, |r| {
                                r.child(
                                    Tag::warning()
                                        .xsmall()
                                        .child(tr!("collab_tools_ui.git.behind", count = behind)),
                                )
                            }),
                    )
                    .child(
                        Button::new("overview-git-refresh")
                            .ghost()
                            .xsmall()
                            .disabled(is_busy)
                            .icon(Icon::new(IconName::RefreshCw).size_3p5())
                            .accessibility_label(tr!("collab_tools_ui.git.refresh"))
                            .tooltip(tr!("collab_tools_ui.git.refresh"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.git_fetch_and_refresh(cx);
                            })),
                    ),
            )
            .when(has_conflicts, |card| {
                card.child(
                    Alert::warning(
                        "overview-git-conflicts",
                        tr!("collab_tools_ui.git.conflicts_warning"),
                    )
                    .xsmall(),
                )
            })
            .when_some(git.feedback.clone(), |card, feedback| {
                let (is_ok, msg) = match feedback {
                    Ok(m) => (true, m),
                    Err(m) => (false, m),
                };
                let tone_color = if is_ok {
                    cx.theme().success
                } else {
                    cx.theme().danger
                };
                card.child(
                    h_flex()
                        .id("overview-git-feedback")
                        .w_full()
                        .p_2()
                        .gap_1p5()
                        .items_center()
                        .justify_between()
                        .rounded(radius)
                        .border_1()
                        .border_color(tone_color.opacity(0.45))
                        .bg(crate::ui::tint_bg(
                            tone_color,
                            0.10,
                            cx.theme().background,
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(msg),
                        )
                        .child(
                            Button::new("overview-git-feedback-dismiss")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(tr!("collab_tools_ui.git.dismiss"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_overview_git_feedback(cx);
                                })),
                        ),
                )
            })
            .child(changes_body)
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&git.commit_input)
                                .small()
                                .disabled(is_busy || read_only)
                                .aria_label(tr!("collab_tools_ui.git.commit_placeholder")),
                        ),
                    )
                    .child(
                        Button::new("overview-git-commit")
                            .primary()
                            .small()
                            .disabled(
                                is_busy
                                    || read_only
                                    || commit_empty
                                    || entries.is_empty()
                                    || has_conflicts,
                            )
                            .label(tr!("collab_tools_ui.git.commit"))
                            .accessibility_label(tr!("collab_tools_ui.git.commit"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_commit_overview(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        Button::new("overview-git-pull")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .disabled(is_busy || read_only || !can_pull)
                            .icon(Icon::new(IconName::ArrowDown).size_3())
                            .label(tr!("collab_tools_ui.git.pull"))
                            .accessibility_label(pull_tooltip.clone())
                            .tooltip(pull_tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.git_pull_overview(window, cx);
                            })),
                    )
                    .child(
                        Button::new("overview-git-push")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .disabled(is_busy || read_only || !can_push)
                            .icon(Icon::new(IconName::ArrowUp).size_3())
                            .label(push_label)
                            .accessibility_label(push_tooltip.clone())
                            .tooltip(push_tooltip)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.git_push_overview(cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
