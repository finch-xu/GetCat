//! Workspace management dialog: create/open/move/relink local workspaces, post-quantum
//! security policy & team recipients (`ML-KEM-768 + X25519`, `ML-DSA-65`), BYOS S3/WebDAV
//! sync & conflict resolution, and per-workspace network overrides.

use getcat_core::crypto::vault::TeamSecretEntry;
use getcat_core::model::{ProxyMode, ProxySettings};
use getcat_core::sync::engine::ConflictResolution;
use getcat_core::sync::{
    S3SyncConfig, SyncConfig, SyncCredentials, SyncTriggerMode, WebDavSyncConfig,
};
use getcat_core::workspace::{
    OpenExternalOutcome, PolicyVerification, RecipientRole, WORKSPACE_COLORS, WorkspaceStorage,
    WorkspaceSyncConfig,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    tab::TabBar,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled, WeakEntity, Window, div, px,
};

use crate::i18n::tr;
use crate::state::workspace::Workspace;
use crate::state::workspaces::{self, SyncUiStatus};

const DIALOG_WIDTH: f32 = 780.;
const CONTENT_HEIGHT: f32 = 520.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceDialogTab {
    #[default]
    List = 0,
    Security = 1,
    Sync = 2,
    Network = 3,
}

impl WorkspaceDialogTab {
    const ALL: [Self; 4] = [Self::List, Self::Security, Self::Sync, Self::Network];

    fn from_index(ix: usize) -> Self {
        Self::ALL.get(ix).copied().unwrap_or(Self::List)
    }

    fn label(self) -> SharedString {
        match self {
            Self::List => tr!("workspaces.tab_list"),
            Self::Security => tr!("workspaces.tab_security"),
            Self::Sync => tr!("workspaces.tab_sync"),
            Self::Network => tr!("workspaces.tab_network"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SyncBackendKind {
    #[default]
    S3,
    WebDav,
}

/// Opens the Local Workspaces management dialog.
pub fn open_workspaces_dialog(
    workspace: Entity<Workspace>,
    initial_tab: WorkspaceDialogTab,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let weak = workspace.downgrade();
    let view = cx.new(|cx| WorkspacesDialogView::new(weak, initial_tab, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let view = view.clone();
        dialog
            .title(tr!("workspaces.title"))
            .w(px(DIALOG_WIDTH))
            .content(move |content, _, _| content.child(view.clone()))
            .footer(
                DialogFooter::new().w_full().justify_end().child(
                    Button::new("close-workspaces-dialog")
                        .primary()
                        .label(tr!("common.done"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

struct WorkspacesDialogView {
    host: WeakEntity<Workspace>,
    tab: WorkspaceDialogTab,
    // Create workspace inputs
    new_name: Entity<InputState>,
    selected_color: usize,
    // Security inputs
    recipient_label: Entity<InputState>,
    recipient_key: Entity<InputState>,
    recipient_is_ci: bool,
    secret_key: Entity<InputState>,
    secret_value: Entity<InputState>,
    secret_hosts: Entity<InputState>,
    // Sync inputs
    sync_backend: SyncBackendKind,
    s3_endpoint: Entity<InputState>,
    s3_bucket: Entity<InputState>,
    s3_prefix: Entity<InputState>,
    s3_region: Entity<InputState>,
    s3_ak: Entity<InputState>,
    s3_sk: Entity<InputState>,
    dav_url: Entity<InputState>,
    dav_user: Entity<InputState>,
    dav_pass: Entity<InputState>,
    sync_e2ee: bool,
    sync_read_only: bool,
    // Network override inputs
    override_proxy: Entity<InputState>,
    notice: Option<(bool, SharedString)>,
}

impl WorkspacesDialogView {
    fn new(
        host: WeakEntity<Workspace>,
        tab: WorkspaceDialogTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut sync_backend = SyncBackendKind::S3;
        let mut s3_ep_val = String::new();
        let mut s3_bucket_val = String::new();
        let mut s3_prefix_val = String::new();
        let mut s3_region_val = "us-east-1".to_string();
        let mut dav_url_val = String::new();
        let mut sync_e2ee = false;
        let mut sync_read_only = false;
        let mut proxy_val = String::new();

        if let Some(entry) = workspaces::active_entry(cx)
            && let WorkspaceSyncConfig::Remote(ref cfg) = entry.sync
        {
            match cfg {
                SyncConfig::S3(s3) => {
                    sync_backend = SyncBackendKind::S3;
                    s3_ep_val = s3.endpoint.clone();
                    s3_bucket_val = s3.bucket.clone();
                    s3_prefix_val = s3.prefix.clone();
                    s3_region_val = s3.region.clone();
                    sync_e2ee = s3.e2ee;
                    sync_read_only = s3.read_only;
                }
                SyncConfig::WebDav(dav) => {
                    sync_backend = SyncBackendKind::WebDav;
                    dav_url_val = dav.base_url.clone();
                    sync_e2ee = dav.e2ee;
                    sync_read_only = dav.read_only;
                }
            }
        }
        if let Some(h) = workspaces::handle(cx)
            && let Some(ref p) = h.overrides.proxy
            && p.mode == ProxyMode::Manual
        {
            proxy_val = p.url.clone();
        }

        let new_name = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.name_placeholder")));
        let recipient_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.recipient_label_placeholder"))
        });
        let recipient_key = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.recipient_key_placeholder"))
        });
        let secret_key = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.secret_key_placeholder"))
        });
        let secret_value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.secret_value_placeholder"))
                .masked(true)
        });
        let secret_hosts = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.allowed_hosts_placeholder"))
        });

        let s3_endpoint = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder("https://s3.us-east-1.amazonaws.com or http://127.0.0.1:9000");
            s.set_value(s3_ep_val, window, cx);
            s
        });
        let s3_bucket = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("my-team-bucket");
            s.set_value(s3_bucket_val, window, cx);
            s
        });
        let s3_prefix = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("getcat/payment-api");
            s.set_value(s3_prefix_val, window, cx);
            s
        });
        let s3_region = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("us-east-1");
            s.set_value(s3_region_val, window, cx);
            s
        });
        let s3_ak = cx.new(|cx| InputState::new(window, cx).placeholder("Access Key ID"));
        let s3_sk = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Secret Access Key")
                .masked(true)
        });
        let dav_url = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder("https://dav.company.com/remote.php/dav/files/team/api");
            s.set_value(dav_url_val, window, cx);
            s
        });
        let dav_user = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let dav_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password / App Password")
                .masked(true)
        });
        let override_proxy = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("workspaces.overrides_proxy_placeholder"));
            s.set_value(proxy_val, window, cx);
            s
        });

        Self {
            host,
            tab,
            new_name,
            selected_color: 0,
            recipient_label,
            recipient_key,
            recipient_is_ci: false,
            secret_key,
            secret_value,
            secret_hosts,
            sync_backend,
            s3_endpoint,
            s3_bucket,
            s3_prefix,
            s3_region,
            s3_ak,
            s3_sk,
            dav_url,
            dav_user,
            dav_pass,
            sync_e2ee,
            sync_read_only,
            override_proxy,
            notice: None,
        }
    }

    fn set_notice(&mut self, is_error: bool, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((is_error, msg.into()));
        cx.notify();
    }

    fn create_managed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let name = self.new_name.read(cx).value().to_string();
        let color =
            Some(WORKSPACE_COLORS[self.selected_color % WORKSPACE_COLORS.len()].to_string());
        match workspaces::create_managed(&name, color, ws, window, cx) {
            Ok(_) => {
                self.new_name
                    .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                self.set_notice(false, tr!("common.done"), cx);
            }
            Err(e) => self.set_notice(true, e.to_string(), cx),
        }
    }

    fn create_external(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let name = self.new_name.read(cx).value().to_string();
        if name.trim().is_empty() {
            self.set_notice(true, "Workspace name cannot be empty", cx);
            return;
        }
        let color =
            Some(WORKSPACE_COLORS[self.selected_color % WORKSPACE_COLORS.len()].to_string());
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        let this = cx.entity().downgrade();
        let wh = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let _ = wh.update(cx, |_, window, cx| {
                let res = workspaces::create_external(&name, color, &path, ws, window, cx);
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| match res {
                        Ok(_) => {
                            v.new_name
                                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                            v.set_notice(false, tr!("common.done"), cx);
                        }
                        Err(e) => v.set_notice(true, e.to_string(), cx),
                    });
                }
            });
        })
        .detach();
    }

    fn open_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        let this = cx.entity().downgrade();
        let wh = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let _ = wh.update(cx, |_, window, cx| {
                let res = workspaces::open_external(&path, false, ws.clone(), window, cx);
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| match res {
                        Ok(OpenExternalOutcome::Opened(_)) => {
                            v.set_notice(false, tr!("common.done"), cx);
                        }
                        Ok(OpenExternalOutcome::DuplicateWorkspaceId { .. }) => {
                            // Open as independent copy with fresh local-state slot.
                            match workspaces::open_external(&path, true, ws, window, cx) {
                                Ok(_) => v.set_notice(false, tr!("common.done"), cx),
                                Err(e) => v.set_notice(true, e.to_string(), cx),
                            }
                        }
                        Err(e) => v.set_notice(true, e.to_string(), cx),
                    });
                }
            });
        })
        .detach();
    }

    fn move_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        let this = cx.entity().downgrade();
        let wh = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let _ = wh.update(cx, |_, window, cx| {
                let res = workspaces::move_active_to_external(&path, ws, window, cx);
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| match res {
                        Ok(_) => v.set_notice(false, tr!("common.done"), cx),
                        Err(e) => v.set_notice(true, e.to_string(), cx),
                    });
                }
            });
        })
        .detach();
    }

    fn relink_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let Some(active_id) = workspaces::active_entry(cx).map(|e| e.local_state_id) else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        let this = cx.entity().downgrade();
        let wh = window.window_handle();
        cx.spawn(async move |_, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let _ = wh.update(cx, |_, window, cx| {
                let res = workspaces::relink_workspace(active_id, &path, ws, window, cx);
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| match res {
                        Ok(_) => v.set_notice(false, tr!("common.done"), cx),
                        Err(e) => v.set_notice(true, e.to_string(), cx),
                    });
                }
            });
        })
        .detach();
    }

    fn save_sync_config(&mut self, cx: &mut Context<Self>) {
        let (cfg, creds) = match self.sync_backend {
            SyncBackendKind::S3 => (
                SyncConfig::S3(S3SyncConfig {
                    endpoint: self.s3_endpoint.read(cx).value().to_string(),
                    bucket: self.s3_bucket.read(cx).value().to_string(),
                    prefix: self.s3_prefix.read(cx).value().to_string(),
                    region: self.s3_region.read(cx).value().to_string(),
                    path_style: true,
                    e2ee: self.sync_e2ee,
                    read_only: self.sync_read_only,
                    trigger: SyncTriggerMode::Manual,
                }),
                SyncCredentials::S3 {
                    access_key: self.s3_ak.read(cx).value().to_string(),
                    secret_key: self.s3_sk.read(cx).value().to_string(),
                    session_token: String::new(),
                },
            ),
            SyncBackendKind::WebDav => (
                SyncConfig::WebDav(WebDavSyncConfig {
                    base_url: self.dav_url.read(cx).value().to_string(),
                    e2ee: self.sync_e2ee,
                    read_only: self.sync_read_only,
                    trigger: SyncTriggerMode::Manual,
                }),
                SyncCredentials::WebDav {
                    username: self.dav_user.read(cx).value().to_string(),
                    password: self.dav_pass.read(cx).value().to_string(),
                },
            ),
        };
        match workspaces::configure_remote_sync(cfg, creds, cx) {
            Ok(()) => self.set_notice(false, tr!("common.done"), cx),
            Err(e) => self.set_notice(true, e.to_string(), cx),
        }
    }

    fn render_list_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = workspaces::handle(cx) else {
            return div().into_any_element();
        };
        let active_id = h.registry.active_workspace_id;
        let entries = h.registry.workspaces.clone();
        let app_root = h.app_root.clone();
        let can_delete = entries.len() > 1;
        let host = self.host.clone();

        v_flex()
            .gap_3()
            .child(
                // Create workspace row
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(Input::new(&self.new_name).small()))
                            .child(
                                Button::new("ws-create-managed")
                                    .primary()
                                    .small()
                                    .label(tr!("workspaces.create_managed"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.create_managed(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("ws-create-external")
                                    .outline()
                                    .small()
                                    .label(tr!("workspaces.create_external"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.create_external(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("ws-open-existing")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(IconName::FolderOpen).size_4())
                                    .label(tr!("workspaces.open_existing"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_existing(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("ws-move-active")
                                    .ghost()
                                    .small()
                                    .label(tr!("workspaces.move_to_folder"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.move_active(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("ws-relink-active")
                                    .ghost()
                                    .small()
                                    .label(tr!("workspaces.relink_folder"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.relink_active(window, cx)
                                    })),
                            ),
                    ),
            )
            .children(entries.into_iter().enumerate().map(|(ix, entry)| {
                let is_active = Some(entry.local_state_id) == active_id;
                let storage_label: SharedString = match &entry.storage {
                    WorkspaceStorage::LegacyRoot => tr!("workspaces.storage_legacy"),
                    WorkspaceStorage::Managed => tr!("workspaces.storage_managed"),
                    WorkspaceStorage::External { path } => {
                        format!("{}: {}", tr!("workspaces.storage_external"), path.display()).into()
                    }
                };
                let full_path = entry.shared_root(&app_root).display().to_string();
                let id = entry.local_state_id;
                let read_only = entry.read_only;
                let switch_host = host.clone();
                let del_host = host.clone();
                h_flex()
                    .id(("ws-row", ix))
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if is_active {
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
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(entry.name.clone()),
                                    )
                                    .when(is_active, |row| {
                                        row.child(
                                            Tag::primary()
                                                .xsmall()
                                                .child(tr!("workspaces.active_badge")),
                                        )
                                    })
                                    .when(read_only, |row| {
                                        row.child(
                                            Tag::secondary()
                                                .xsmall()
                                                .child(tr!("workspaces.read_only_badge")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!("{storage_label} · {full_path}")),
                            ),
                    )
                    .child(
                        Button::new(("ws-ro", ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("workspaces.read_only_badge"))
                            .on_click(move |_, _, cx| {
                                workspaces::set_read_only(id, !read_only, cx);
                            }),
                    )
                    .when(!is_active, |row| {
                        row.child(
                            Button::new(("ws-switch", ix))
                                .primary()
                                .xsmall()
                                .label(tr!("workspaces.switch_action"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = switch_host.upgrade() {
                                        workspaces::switch_to(id, ws, window, cx);
                                    }
                                }),
                        )
                    })
                    .when(can_delete, |row| {
                        row.child(
                            Button::new(("ws-delete", ix))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Delete).size_4())
                                .accessibility_label(tr!("common.delete"))
                                .on_click(move |_, window, cx| {
                                    if let Some(ws) = del_host.upgrade() {
                                        let _ =
                                            workspaces::remove_workspace(id, false, ws, window, cx);
                                    }
                                }),
                        )
                    })
            }))
            .into_any_element()
    }

    fn render_security_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = workspaces::handle(cx) else {
            return div().into_any_element();
        };
        let is_admin = workspaces::is_current_user_admin(cx);
        let enc_enabled = h
            .active_meta
            .as_ref()
            .map(|m| m.security_policy.encryption_enabled)
            .unwrap_or(true);
        let verification = h.policy_verification.clone();
        let recipients = h
            .active_meta
            .as_ref()
            .map(|m| m.security_policy.recipients.clone())
            .unwrap_or_default();
        let my_key_info = workspaces::personal_kem_public_info(cx);
        let my_admin_info = workspaces::personal_admin_public_info(cx);

        let policy_banner = match verification {
            PolicyVerification::Valid => {
                Alert::success("ws-policy-ok", tr!("workspaces.policy_valid"))
            }
            PolicyVerification::Unsigned => {
                Alert::info("ws-policy-unsigned", tr!("workspaces.policy_unsigned"))
            }
            PolicyVerification::Invalid(detail) => Alert::error(
                "ws-policy-bad",
                tr!("workspaces.policy_tampered", detail = detail),
            ),
        };

        v_flex()
            .gap_3()
            .child(policy_banner)
            .child(
                h_flex()
                    .p_3()
                    .justify_between()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr!("workspaces.encryption_toggle")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr!("workspaces.encryption_admin_only")),
                            ),
                    )
                    .child(
                        Switch::new("ws-encryption-switch")
                            .checked(enc_enabled)
                            .disabled(!is_admin)
                            .on_click(cx.listener(move |this, checked, _, cx| {
                                match workspaces::toggle_workspace_encryption(cx, *checked) {
                                    Ok(()) => this.set_notice(false, tr!("common.done"), cx),
                                    Err(e) => this.set_notice(true, e.to_string(), cx),
                                }
                            })),
                    ),
            )
            .when_some(my_key_info, |col, (pub_b64, fp)| {
                col.child(
                    h_flex()
                        .p_3()
                        .justify_between()
                        .items_center()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr!("workspaces.my_public_key")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(match &my_admin_info {
                                            Some((_, admin_fp)) => format!(
                                                "ML-KEM-768+X25519 · {fp}  |  ML-DSA-65 · {admin_fp}"
                                            ),
                                            None => format!("ML-KEM-768+X25519 · {fp}"),
                                        }),
                                ),
                        )
                        .child(
                            Button::new("ws-copy-my-kem")
                                .outline()
                                .small()
                                .label(tr!("workspaces.copy_public_key"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(pub_b64.clone()));
                                    this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                })),
                        ),
                )
            })
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("workspaces.recipients_title")),
                    )
                    .children(recipients.into_iter().enumerate().map(|(ix, r)| {
                        let rid = r.id;
                        let role_tag = match r.role {
                            RecipientRole::Member => "Member",
                            RecipientRole::Ci => "CI",
                        };
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .child(format!("{} [{}] · {}", r.label, role_tag, r.fingerprint)),
                            )
                            .when(is_admin, |row| {
                                row.child(
                                    Button::new(("ws-rm-rcpt", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Delete).size_3())
                                        .accessibility_label(tr!("common.delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            match workspaces::remove_team_recipient(cx, rid) {
                                                Ok(_) => this.set_notice(false, tr!("common.done"), cx),
                                                Err(e) => this.set_notice(true, e.to_string(), cx),
                                            }
                                        })),
                                )
                            })
                    }))
                    .when(is_admin, |box_el| {
                        box_el.child(
                            h_flex()
                                .gap_2()
                                .child(div().w_40().child(Input::new(&self.recipient_label).small()))
                                .child(div().flex_1().child(Input::new(&self.recipient_key).small()))
                                .child(
                                    Button::new("ws-add-rcpt")
                                        .primary()
                                        .small()
                                        .label(tr!("workspaces.add_recipient"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let label = this.recipient_label.read(cx).value().to_string();
                                            let key = this.recipient_key.read(cx).value().to_string();
                                            let role = if this.recipient_is_ci {
                                                RecipientRole::Ci
                                            } else {
                                                RecipientRole::Member
                                            };
                                            match workspaces::add_team_recipient(cx, &label, &key, role) {
                                                Ok(_) => {
                                                    this.recipient_label.update(cx, |s, cx| {
                                                        s.set_value(String::new(), window, cx)
                                                    });
                                                    this.recipient_key.update(cx, |s, cx| {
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
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("workspaces.team_secret_title")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().w_40().child(Input::new(&self.secret_key).small()))
                            .child(div().flex_1().child(Input::new(&self.secret_value).small())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.secret_hosts).small()))
                            .child(
                                Button::new("ws-save-team-secret")
                                    .primary()
                                    .small()
                                    .label(tr!("workspaces.save_team_secret"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let key = this.secret_key.read(cx).value().trim().to_string();
                                        let val = this.secret_value.read(cx).value().to_string();
                                        let hosts: Vec<String> = this
                                            .secret_hosts
                                            .read(cx)
                                            .value()
                                            .split(',')
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .collect();
                                        if key.is_empty() {
                                            this.set_notice(true, "Key cannot be empty", cx);
                                            return;
                                        }
                                        let entry = TeamSecretEntry {
                                            key,
                                            value: val,
                                            allowed_hosts: hosts,
                                            conceal_in_ui: true,
                                            description: String::new(),
                                        };
                                        match workspaces::upsert_team_secret(cx, None, entry) {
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
                    ),
            )
            .into_any_element()
    }

    fn render_sync_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = workspaces::handle(cx) else {
            return div().into_any_element();
        };
        let status = h.sync_status.clone();
        let conflicts = h.sync_conflicts.clone();
        let host = self.host.clone();

        let status_line: Option<AnyElement> = match status {
            SyncUiStatus::Idle => None,
            SyncUiStatus::Syncing => Some(
                Alert::info("ws-syncing", tr!("workspaces.sync_status_syncing")).into_any_element(),
            ),
            SyncUiStatus::Synced(ref r) => Some(
                Alert::success(
                    "ws-synced",
                    tr!(
                        "workspaces.sync_status_done",
                        pulled = r.pulled.len(),
                        pushed = r.pushed.len(),
                        conflicts = r.conflicts.len()
                    ),
                )
                .into_any_element(),
            ),
            SyncUiStatus::Error(ref msg) => {
                Some(Alert::error("ws-sync-err", msg.clone()).into_any_element())
            }
        };

        v_flex()
            .gap_3()
            .children(status_line)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ws-sync-s3")
                            .small()
                            .outline()
                            .label("S3 / MinIO / R2 / OSS")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_backend = SyncBackendKind::S3;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ws-sync-dav")
                            .small()
                            .outline()
                            .label("WebDAV (Nextcloud / NAS)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_backend = SyncBackendKind::WebDav;
                                cx.notify();
                            })),
                    ),
            )
            .child(match self.sync_backend {
                SyncBackendKind::S3 => v_flex()
                    .gap_2()
                    .child(Input::new(&self.s3_endpoint).small())
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.s3_bucket).small()))
                            .child(div().flex_1().child(Input::new(&self.s3_prefix).small()))
                            .child(div().w_32().child(Input::new(&self.s3_region).small())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.s3_ak).small()))
                            .child(div().flex_1().child(Input::new(&self.s3_sk).small())),
                    )
                    .into_any_element(),
                SyncBackendKind::WebDav => v_flex()
                    .gap_2()
                    .child(Input::new(&self.dav_url).small())
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.dav_user).small()))
                            .child(div().flex_1().child(Input::new(&self.dav_pass).small())),
                    )
                    .into_any_element(),
            })
            .child(
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("ws-sync-e2ee")
                                    .checked(self.sync_e2ee)
                                    .on_click(cx.listener(|this, v, _, cx| {
                                        this.sync_e2ee = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xs().child(tr!("workspaces.sync_e2ee"))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("ws-sync-ro")
                                    .checked(self.sync_read_only)
                                    .on_click(cx.listener(|this, v, _, cx| {
                                        this.sync_read_only = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(div().text_xs().child(tr!("workspaces.sync_read_only"))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("ws-sync-save")
                            .primary()
                            .small()
                            .label(tr!("workspaces.sync_save_config"))
                            .on_click(cx.listener(|this, _, _, cx| this.save_sync_config(cx))),
                    )
                    .child(
                        Button::new("ws-sync-run")
                            .outline()
                            .small()
                            .label(tr!("workspaces.sync_now"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(ws) = this.host.upgrade() {
                                    workspaces::trigger_remote_sync(ws, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("ws-sync-copy-tpl")
                            .ghost()
                            .small()
                            .label(tr!("workspaces.sync_copy_template"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(tpl) = workspaces::export_sync_template(cx) {
                                    cx.write_to_clipboard(ClipboardItem::new_string(tpl));
                                    this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                }
                            })),
                    ),
            )
            .when(!conflicts.is_empty(), |col| {
                col.child(
                    v_flex()
                        .p_3()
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
                                            Button::new(("cf-local", ix))
                                                .xsmall()
                                                .outline()
                                                .label(tr!("workspaces.conflict_keep_local"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h1.upgrade() {
                                                        workspaces::resolve_remote_conflict(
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
                                            Button::new(("cf-remote", ix))
                                                .xsmall()
                                                .outline()
                                                .label(tr!("workspaces.conflict_use_remote"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h2.upgrade() {
                                                        workspaces::resolve_remote_conflict(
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
                                            Button::new(("cf-both", ix))
                                                .xsmall()
                                                .ghost()
                                                .label(tr!("workspaces.conflict_keep_both"))
                                                .on_click(move |_, window, cx| {
                                                    if let Some(ws) = h3.upgrade() {
                                                        workspaces::resolve_remote_conflict(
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

    fn render_network_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let eff_verify_tls = workspaces::effective_request_settings(cx).verify_tls;
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .p_3()
                    .justify_between()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().text_sm().child(tr!("workspaces.overrides_tls")))
                    .child(Switch::new("ws-ov-tls").checked(eff_verify_tls).on_click(
                        |checked, _, cx| {
                            let v = *checked;
                            workspaces::update_overrides(cx, |o| o.verify_tls = Some(v));
                        },
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.override_proxy).small()),
                    )
                    .child(
                        Button::new("ws-ov-save-proxy")
                            .primary()
                            .small()
                            .label(tr!("common.save"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let url = this.override_proxy.read(cx).value().trim().to_string();
                                workspaces::update_overrides(cx, |o| {
                                    o.proxy = if url.is_empty() {
                                        None
                                    } else {
                                        Some(ProxySettings {
                                            mode: ProxyMode::Manual,
                                            url,
                                            no_proxy: String::new(),
                                        })
                                    };
                                });
                                this.set_notice(false, tr!("common.done"), cx);
                            })),
                    )
                    .child(
                        Button::new("ws-ov-clear")
                            .ghost()
                            .small()
                            .label(tr!("workspaces.overrides_clear"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.override_proxy
                                    .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                workspaces::update_overrides(cx, |o| *o = Default::default());
                                this.set_notice(false, tr!("common.done"), cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for WorkspacesDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tab {
            WorkspaceDialogTab::List => self.render_list_tab(cx),
            WorkspaceDialogTab::Security => self.render_security_tab(cx),
            WorkspaceDialogTab::Sync => self.render_sync_tab(cx),
            WorkspaceDialogTab::Network => self.render_network_tab(cx),
        };

        v_flex()
            .id("workspaces-dialog")
            .role(Role::Group)
            .aria_label(tr!("workspaces.title"))
            .h(px(CONTENT_HEIGHT))
            .gap_3()
            .child(
                TabBar::new("ws-dialog-tabs")
                    .selected_index(self.tab as usize)
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.tab = WorkspaceDialogTab::from_index(*ix);
                        this.notice = None;
                        cx.notify();
                    }))
                    .children(WorkspaceDialogTab::ALL.iter().map(|t| t.label())),
            )
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("ws-notice-err", msg)
                } else {
                    Alert::info("ws-notice-ok", msg)
                })
            })
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
    }
}
