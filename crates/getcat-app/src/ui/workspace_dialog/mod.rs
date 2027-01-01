//! Workspace management dialog: Master-Detail architecture separating the global workspace list
//! from per-workspace detail settings (Overview & Storage, Security & Access, Remote Sync, and
//! Request & Network Overrides), plus a stacked Create / Open Existing Workspace wizard modal.

mod detail_network;
mod detail_overview;
mod detail_security;
mod detail_sync;
mod export_dialog;
mod migrate_dialog;
mod wizard;

use std::path::Path;

use getcat_core::model::{DnsMode, ProxyMode, Ulid};
use getcat_core::sync::engine::RemoteProbeResult;
use getcat_core::sync::{S3ProviderPreset, SyncConfig, SyncTriggerMode};
use getcat_core::workspace::{
    PolicyVerification, UserWorkspaceRole, WORKSPACE_COLORS, WorkspaceEncryptionMode,
    WorkspaceStorage, WorkspaceSyncConfig,
};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window, div, px, rgb,
};

use crate::i18n::{Locale, tr};
use crate::state::workspace::Workspace;
use crate::state::workspaces;

pub(in crate::ui) use self::export_dialog::open_export_workspace_dialog;
pub(in crate::ui) use self::migrate_dialog::open_migrate_workspace_dialog;
use self::wizard::open_workspace_wizard_dialog;
pub(crate) use self::wizard::{WizardMode, open_workspace_wizard_standalone};

const DIALOG_WIDTH: f32 = 880.;
const CONTENT_HEIGHT: f32 = 560.;
const DETAIL_NAV_WIDTH: f32 = 164.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum WorkspaceDialogTab {
    #[default]
    List = 0,
    Security = 1,
    Sync = 2,
    Network = 3,
    Overview = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum DetailSubpage {
    #[default]
    Overview = 0,
    Security = 1,
    Sync = 2,
    Network = 3,
}

impl DetailSubpage {
    const ALL: [Self; 4] = [Self::Overview, Self::Security, Self::Sync, Self::Network];

    fn label(self) -> SharedString {
        match self {
            Self::Overview => tr!("workspaces.detail_overview"),
            Self::Security => tr!("workspaces.detail_security"),
            Self::Sync => tr!("workspaces.detail_sync"),
            Self::Network => tr!("workspaces.detail_network"),
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Overview => IconName::Folder,
            Self::Security => IconName::Settings,
            Self::Sync => IconName::Redo2,
            Self::Network => IconName::Globe,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SyncBackendKind {
    #[default]
    S3,
    WebDav,
}

/// Pending deletion confirmation state shown inside the stacked confirm dialog.
#[derive(Debug, Clone)]
pub(super) struct PendingDelete {
    pub id: Ulid,
    pub name: String,
    pub path: String,
    pub is_external: bool,
    pub has_remote_sync: bool,
    pub can_permanently_delete_files: bool,
    pub delete_files: bool,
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

pub(crate) fn parse_hex_color(hex: &str) -> Rgba {
    let raw = hex.trim().trim_start_matches('#');
    let val = u32::from_str_radix(raw, 16).unwrap_or(0x3B82F6);
    rgb(val)
}

pub(super) fn color_index_for(hex: Option<&str>) -> usize {
    let Some(h) = hex else {
        return 0;
    };
    WORKSPACE_COLORS
        .iter()
        .position(|c| c.eq_ignore_ascii_case(h))
        .unwrap_or(0)
}

pub(crate) fn encryption_mode_label(mode: WorkspaceEncryptionMode) -> SharedString {
    match mode {
        WorkspaceEncryptionMode::PostQuantumTeam => tr!("workspaces.enc_mode_pq"),
        WorkspaceEncryptionMode::Passphrase => tr!("workspaces.enc_mode_passphrase"),
        WorkspaceEncryptionMode::LocalOnly => tr!("workspaces.enc_mode_local"),
        WorkspaceEncryptionMode::Plaintext => tr!("workspaces.enc_mode_plaintext"),
    }
}

pub(super) fn encryption_mode_desc(mode: WorkspaceEncryptionMode) -> SharedString {
    match mode {
        WorkspaceEncryptionMode::PostQuantumTeam => tr!("workspaces.enc_mode_pq_desc"),
        WorkspaceEncryptionMode::Passphrase => tr!("workspaces.enc_mode_passphrase_desc"),
        WorkspaceEncryptionMode::LocalOnly => tr!("workspaces.enc_mode_local_desc"),
        WorkspaceEncryptionMode::Plaintext => tr!("workspaces.enc_mode_plaintext_desc"),
    }
}

pub(super) fn role_label(role: UserWorkspaceRole) -> SharedString {
    match role {
        UserWorkspaceRole::Admin => tr!("workspaces.role_admin"),
        UserWorkspaceRole::AuthorizedMember => tr!("workspaces.role_member"),
        UserWorkspaceRole::UnauthorizedMember => tr!("workspaces.role_unauthorized"),
        UserWorkspaceRole::LocalOwner => tr!("workspaces.role_local_owner"),
    }
}

pub(crate) fn provider_preset_label(preset: S3ProviderPreset) -> SharedString {
    match preset {
        S3ProviderPreset::AliyunOss => tr!("workspaces.preset_aliyun_oss"),
        S3ProviderPreset::TencentCos => tr!("workspaces.preset_tencent_cos"),
        S3ProviderPreset::AwsS3 => tr!("workspaces.preset_aws_s3"),
        S3ProviderPreset::CloudflareR2 => tr!("workspaces.preset_cloudflare_r2"),
        S3ProviderPreset::Minio => tr!("workspaces.preset_minio"),
        S3ProviderPreset::Custom => tr!("workspaces.preset_custom_s3"),
    }
}

/// Standard two-column form row: fixed left label + flexible right control.
pub(super) fn form_row(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .child(
            div()
                .w(px(156.))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().muted_foreground)
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(control))
}

/// Grouped settings card with consistent padding, border, and section title.
pub(super) fn section_card(title: impl Into<SharedString>, cx: &App) -> Div {
    v_flex()
        .w_full()
        .p_3p5()
        .gap_2p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(title.into()),
        )
}

/// Grouped settings card with a right-aligned header action (e.g. a documentation link).
pub(super) fn section_card_with_action(
    title: impl Into<SharedString>,
    action: impl IntoElement,
    cx: &App,
) -> Div {
    v_flex()
        .w_full()
        .p_3p5()
        .gap_2p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(title.into()),
                )
                .child(action),
        )
}

struct DeleteWorkspaceConfirmView {
    pending: PendingDelete,
    parent: WeakEntity<WorkspacesDialogView>,
    host: WeakEntity<Workspace>,
}

impl Render for DeleteWorkspaceConfirmView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: SharedString = if self.pending.is_external {
            tr!(
                "workspaces.confirm_delete_external_body",
                path = self.pending.path
            )
        } else if self.pending.has_remote_sync {
            tr!("workspaces.confirm_delete_synced_body")
        } else {
            tr!(
                "workspaces.confirm_delete_managed_body",
                path = self.pending.path
            )
        };
        let confirm_label: SharedString =
            if self.pending.can_permanently_delete_files && self.pending.delete_files {
                tr!("workspaces.confirm_delete_permanently_action")
            } else {
                tr!("workspaces.confirm_remove_action")
            };

        v_flex()
            .id("ws-delete-confirm-modal")
            .role(Role::Group)
            .aria_label(tr!(
                "workspaces.confirm_delete_title",
                name = self.pending.name
            ))
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(body),
            )
            .when(self.pending.can_permanently_delete_files, |col| {
                let checked = self.pending.delete_files;
                col.child(
                    Checkbox::new("ws-delete-files-checkbox")
                        .checked(checked)
                        .label(tr!("workspaces.delete_files_checkbox"))
                        .on_click(cx.listener(|this, val, _, cx| {
                            this.pending.delete_files = *val;
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .pt_2()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("ws-delete-cancel")
                            .outline()
                            .small()
                            .label(tr!("common.cancel"))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("ws-delete-confirm")
                            .danger()
                            .small()
                            .label(confirm_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let Some(ws) = this.host.upgrade() else {
                                    window.close_dialog(cx);
                                    return;
                                };
                                let delete_files = this.pending.can_permanently_delete_files
                                    && this.pending.delete_files;
                                let removed_id = this.pending.id;
                                let result = workspaces::remove_workspace(
                                    removed_id,
                                    delete_files,
                                    ws,
                                    window,
                                    cx,
                                );
                                window.close_dialog(cx);
                                if let Some(parent) = this.parent.upgrade() {
                                    parent.update(cx, |view, cx| match result {
                                        Ok(()) => {
                                            if view.selected_detail_id == Some(removed_id) {
                                                view.selected_detail_id = None;
                                            }
                                            view.set_notice(false, tr!("common.done"), cx);
                                        }
                                        Err(e) => view.set_notice(true, e.to_string(), cx),
                                    });
                                }
                            })),
                    ),
            )
    }
}

pub(super) fn open_delete_confirm_dialog(
    pending: PendingDelete,
    parent: WeakEntity<WorkspacesDialogView>,
    host: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = tr!("workspaces.confirm_delete_title", name = pending.name);
    let view = cx.new(|_| DeleteWorkspaceConfirmView {
        pending,
        parent,
        host,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(460.))
            .close_button(true)
            .keyboard(true)
            .overlay_closable(true)
            .child(view.clone())
    });
}

pub(super) struct WorkspacesDialogView {
    pub(super) host: WeakEntity<Workspace>,
    /// `None` shows the global Workspace List; `Some(id)` shows the Detail view for that workspace.
    pub(super) selected_detail_id: Option<Ulid>,
    pub(super) detail_page: DetailSubpage,

    // List view search
    search_input: Entity<InputState>,

    // Detail ① Overview inputs
    pub(super) detail_name: Entity<InputState>,
    pub(super) detail_desc: Entity<InputState>,
    pub(super) detail_color: usize,

    // Detail ② Security inputs
    pub(super) admin_label: Entity<InputState>,
    pub(super) admin_key: Entity<InputState>,
    pub(super) recipient_label: Entity<InputState>,
    pub(super) recipient_key: Entity<InputState>,
    pub(super) recipient_is_ci: bool,
    pub(super) secret_key: Entity<InputState>,
    pub(super) secret_value: Entity<InputState>,
    pub(super) secret_hosts: Entity<InputState>,
    pub(super) detail_passphrase: Entity<InputState>,
    pub(super) detail_passphrase_unlock: Entity<InputState>,

    // Detail ③ Sync inputs
    pub(super) sync_backend: SyncBackendKind,
    pub(super) s3_preset: S3ProviderPreset,
    pub(super) s3_path_style: bool,
    pub(super) s3_endpoint: Entity<InputState>,
    pub(super) s3_bucket: Entity<InputState>,
    pub(super) s3_prefix: Entity<InputState>,
    pub(super) s3_region: Entity<InputState>,
    pub(super) s3_ak: Entity<InputState>,
    pub(super) s3_sk: Entity<InputState>,
    pub(super) dav_url: Entity<InputState>,
    pub(super) dav_user: Entity<InputState>,
    pub(super) dav_pass: Entity<InputState>,
    pub(super) sync_e2ee: bool,
    pub(super) sync_read_only: bool,
    pub(super) sync_auto_interval_secs: Option<u64>,
    pub(super) sync_config_expanded: bool,
    pub(super) sync_test_busy: bool,
    pub(super) sync_test_result: Option<Result<RemoteProbeResult, String>>,

    // Detail ④ Request & Network Overrides inputs
    pub(super) shared_timeout: Entity<InputState>,
    pub(super) shared_follow_redirects: Option<bool>,
    pub(super) shared_max_redirects: Entity<InputState>,
    pub(super) override_proxy_mode: Option<ProxyMode>,
    pub(super) override_proxy_url: Entity<InputState>,
    pub(super) override_no_proxy: Entity<InputState>,
    pub(super) override_dns_mode: Option<DnsMode>,
    pub(super) override_dns_servers: Entity<InputState>,
    pub(super) override_verify_tls: Option<bool>,
    pub(super) override_timeout: Entity<InputState>,

    pub(super) notice: Option<(bool, SharedString)>,
    _subs: Vec<Subscription>,
}

impl WorkspacesDialogView {
    fn new(
        host: WeakEntity<Workspace>,
        initial_tab: WorkspaceDialogTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.search_placeholder"))
        });
        let detail_name = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.name_placeholder")));
        let detail_desc = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.desc_placeholder")));

        let admin_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.admin_label_placeholder"))
        });
        let admin_key = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.admin_key_placeholder"))
        });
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
        let detail_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_placeholder"))
                .masked(true)
        });
        let detail_passphrase_unlock = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_unlock_placeholder"))
                .masked(true)
        });

        let s3_endpoint = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(S3ProviderPreset::AliyunOss.endpoint_placeholder())
        });
        let s3_bucket = cx.new(|cx| InputState::new(window, cx).placeholder("my-team-bucket"));
        let s3_prefix = cx.new(|cx| InputState::new(window, cx).placeholder("getcat/payment-api"));
        let s3_region = cx.new(|cx| InputState::new(window, cx).placeholder("oss-cn-hangzhou"));
        let s3_ak = cx.new(|cx| InputState::new(window, cx).placeholder("LTAI... / AKIA..."));
        let s3_sk = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("••••••••••••••••")
                .masked(true)
        });
        let dav_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://dav.company.com/remote.php/dav/files/team/api")
        });
        let dav_user = cx.new(|cx| InputState::new(window, cx).placeholder("alice"));
        let dav_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("••••••••••••••••")
                .masked(true)
        });

        let shared_timeout = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.overrides_timeout_placeholder"))
        });
        let shared_max_redirects = cx.new(|cx| InputState::new(window, cx).placeholder("10"));
        let override_proxy_url = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.overrides_proxy_placeholder"))
        });
        let override_no_proxy =
            cx.new(|cx| InputState::new(window, cx).placeholder("localhost, 127.0.0.1, .internal"));
        let override_dns_servers = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("dns.ws_override_servers_placeholder"))
        });
        let override_timeout = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.overrides_timeout_placeholder"))
        });

        let subs = vec![
            cx.subscribe(&search_input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                for (input, key) in [
                    (&this.search_input, "workspaces.search_placeholder"),
                    (&this.detail_name, "workspaces.name_placeholder"),
                    (&this.detail_desc, "workspaces.desc_placeholder"),
                    (&this.admin_label, "workspaces.admin_label_placeholder"),
                    (&this.admin_key, "workspaces.admin_key_placeholder"),
                    (
                        &this.recipient_label,
                        "workspaces.recipient_label_placeholder",
                    ),
                    (&this.recipient_key, "workspaces.recipient_key_placeholder"),
                    (&this.secret_key, "workspaces.secret_key_placeholder"),
                    (&this.secret_value, "workspaces.secret_value_placeholder"),
                    (&this.secret_hosts, "workspaces.allowed_hosts_placeholder"),
                    (&this.detail_passphrase, "workspaces.passphrase_placeholder"),
                    (
                        &this.detail_passphrase_unlock,
                        "workspaces.passphrase_unlock_placeholder",
                    ),
                    (
                        &this.shared_timeout,
                        "workspaces.overrides_timeout_placeholder",
                    ),
                    (
                        &this.override_proxy_url,
                        "workspaces.overrides_proxy_placeholder",
                    ),
                    (
                        &this.override_dns_servers,
                        "dns.ws_override_servers_placeholder",
                    ),
                    (
                        &this.override_timeout,
                        "workspaces.overrides_timeout_placeholder",
                    ),
                ] {
                    input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
                }
            }),
        ];

        let mut view = Self {
            host,
            selected_detail_id: None,
            detail_page: DetailSubpage::Overview,
            search_input,
            detail_name,
            detail_desc,
            detail_color: 0,
            admin_label,
            admin_key,
            recipient_label,
            recipient_key,
            recipient_is_ci: false,
            secret_key,
            secret_value,
            secret_hosts,
            detail_passphrase,
            detail_passphrase_unlock,
            sync_backend: SyncBackendKind::S3,
            s3_preset: S3ProviderPreset::AliyunOss,
            s3_path_style: S3ProviderPreset::AliyunOss.default_path_style(),
            s3_endpoint,
            s3_bucket,
            s3_prefix,
            s3_region,
            s3_ak,
            s3_sk,
            dav_url,
            dav_user,
            dav_pass,
            sync_e2ee: false,
            sync_read_only: false,
            sync_auto_interval_secs: None,
            sync_config_expanded: true,
            sync_test_busy: false,
            sync_test_result: None,
            shared_timeout,
            shared_follow_redirects: None,
            shared_max_redirects,
            override_proxy_mode: None,
            override_proxy_url,
            override_no_proxy,
            override_dns_mode: None,
            override_dns_servers,
            override_verify_tls: None,
            override_timeout,
            notice: None,
            _subs: subs,
        };

        // If caller explicitly asked for a detail subpage on the active workspace, jump straight there.
        if initial_tab != WorkspaceDialogTab::List
            && let Some(active_id) = workspaces::active_entry(cx).map(|e| e.local_state_id)
        {
            let page = match initial_tab {
                WorkspaceDialogTab::List | WorkspaceDialogTab::Overview => DetailSubpage::Overview,
                WorkspaceDialogTab::Security => DetailSubpage::Security,
                WorkspaceDialogTab::Sync => DetailSubpage::Sync,
                WorkspaceDialogTab::Network => DetailSubpage::Network,
            };
            view.open_detail(active_id, page, window, cx);
        }

        view
    }

    pub(super) fn set_notice(
        &mut self,
        is_error: bool,
        msg: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some((is_error, msg.into()));
        cx.notify();
    }

    pub(super) fn open_detail(
        &mut self,
        target_id: Ulid,
        page: DetailSubpage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_detail_id = Some(target_id);
        self.detail_page = page;
        self.notice = None;
        self.sync_test_result = None;
        self.sync_test_busy = false;
        self.load_detail_inputs(target_id, window, cx);
        cx.notify();
    }

    pub(super) fn load_detail_inputs(
        &mut self,
        target_id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(info) = workspaces::inspect_entry_detail(cx, target_id) else {
            return;
        };
        let entry = &info.snapshot.entry;
        let desc = info
            .snapshot
            .meta
            .as_ref()
            .map(|m| m.description.clone())
            .unwrap_or_default();

        self.detail_name
            .update(cx, |s, cx| s.set_value(entry.name.clone(), window, cx));
        self.detail_desc
            .update(cx, |s, cx| s.set_value(desc, window, cx));
        self.detail_color = color_index_for(entry.color.as_deref());

        // Clear sensitive one-shot inputs
        for input in [
            &self.s3_ak,
            &self.s3_sk,
            &self.dav_user,
            &self.dav_pass,
            &self.detail_passphrase,
            &self.detail_passphrase_unlock,
        ] {
            input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        }

        // Populate Sync inputs
        match &entry.sync {
            WorkspaceSyncConfig::Remote(cfg) => {
                self.sync_config_expanded = false;
                match cfg {
                    SyncConfig::S3(s3) => {
                        self.sync_backend = SyncBackendKind::S3;
                        self.s3_preset = s3.provider_preset;
                        self.s3_path_style = s3.path_style;
                        self.s3_endpoint
                            .update(cx, |s, cx| s.set_value(s3.endpoint.clone(), window, cx));
                        self.s3_bucket
                            .update(cx, |s, cx| s.set_value(s3.bucket.clone(), window, cx));
                        self.s3_prefix
                            .update(cx, |s, cx| s.set_value(s3.prefix.clone(), window, cx));
                        self.s3_region
                            .update(cx, |s, cx| s.set_value(s3.region.clone(), window, cx));
                        self.sync_e2ee = s3.e2ee;
                        self.sync_read_only = s3.read_only;
                        self.sync_auto_interval_secs = match s3.trigger {
                            SyncTriggerMode::Manual => None,
                            SyncTriggerMode::Auto { interval_secs } => Some(interval_secs),
                        };
                    }
                    SyncConfig::WebDav(dav) => {
                        self.sync_backend = SyncBackendKind::WebDav;
                        self.dav_url
                            .update(cx, |s, cx| s.set_value(dav.base_url.clone(), window, cx));
                        self.sync_e2ee = dav.e2ee;
                        self.sync_read_only = dav.read_only;
                        self.sync_auto_interval_secs = match dav.trigger {
                            SyncTriggerMode::Manual => None,
                            SyncTriggerMode::Auto { interval_secs } => Some(interval_secs),
                        };
                    }
                }
            }
            _ => {
                self.sync_config_expanded = true;
                self.sync_backend = SyncBackendKind::S3;
                self.s3_preset = S3ProviderPreset::AliyunOss;
                self.s3_path_style = S3ProviderPreset::AliyunOss.default_path_style();
                for input in [
                    &self.s3_endpoint,
                    &self.s3_bucket,
                    &self.s3_prefix,
                    &self.dav_url,
                ] {
                    input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                }
                self.s3_region.update(cx, |s, cx| {
                    s.set_value(S3ProviderPreset::AliyunOss.region_placeholder(), window, cx)
                });
                self.sync_e2ee = false;
                self.sync_read_only = false;
                self.sync_auto_interval_secs = None;
            }
        }

        // Populate Network shared defaults + local overrides
        let shared_def = info
            .snapshot
            .meta
            .as_ref()
            .map(|m| m.default_request.clone())
            .unwrap_or_default();
        self.shared_timeout.update(cx, |s, cx| {
            s.set_value(
                shared_def
                    .timeout_secs
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
        self.shared_follow_redirects = shared_def.follow_redirects;
        self.shared_max_redirects.update(cx, |s, cx| {
            s.set_value(
                shared_def
                    .max_redirects
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });

        let ov = &info.snapshot.overrides;
        self.override_proxy_mode = ov.proxy.as_ref().map(|p| p.mode);
        self.override_proxy_url.update(cx, |s, cx| {
            s.set_value(
                ov.proxy.as_ref().map(|p| p.url.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.override_no_proxy.update(cx, |s, cx| {
            s.set_value(
                ov.proxy
                    .as_ref()
                    .map(|p| p.no_proxy.clone())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
        self.override_dns_mode = ov.dns.as_ref().map(|d| d.mode);
        self.override_dns_servers.update(cx, |s, cx| {
            let joined = ov
                .dns
                .as_ref()
                .map(|d| {
                    d.servers
                        .iter()
                        .filter(|srv| srv.enabled)
                        .map(|srv| srv.address.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            s.set_value(joined, window, cx)
        });
        self.override_verify_tls = ov.verify_tls;
        self.override_timeout.update(cx, |s, cx| {
            s.set_value(
                ov.timeout_secs.map(|v| v.to_string()).unwrap_or_default(),
                window,
                cx,
            )
        });
    }

    fn render_list_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(h) = workspaces::handle(cx) else {
            return div().into_any_element();
        };
        let query = self
            .search_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let active_id = h.registry.active_workspace_id;
        let pub_id = h.public_identity.clone();
        let using_os_keychain = h.keystore.uses_os_keychain();
        let host = self.host.clone();

        let cards: Vec<AnyElement> = h
            .registry
            .workspaces
            .iter()
            .filter(|e| {
                query.is_empty()
                    || e.name.to_ascii_lowercase().contains(&query)
                    || e.shared_root(&h.app_root)
                        .display()
                        .to_string()
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .enumerate()
            .map(|(ix, entry)| {
                let id = entry.local_state_id;
                let snap = h.manager.load_entry_snapshot(entry, &pub_id);
                let is_active = Some(id) == active_id;
                let is_default = entry.is_default_workspace();
                let read_only = entry.read_only;
                let has_remote = entry.has_remote_sync();
                let can_perm_delete = entry.can_permanently_delete_files();
                let color = parse_hex_color(entry.color.as_deref().unwrap_or(WORKSPACE_COLORS[0]));
                let full_path = snap.shared_root.display().to_string();
                let storage_label: SharedString = match &entry.storage {
                    WorkspaceStorage::LegacyRoot => tr!("workspaces.storage_legacy"),
                    WorkspaceStorage::Managed => tr!("workspaces.storage_managed"),
                    WorkspaceStorage::External { .. } => tr!("workspaces.storage_external"),
                };
                let mut subtitle = format!("{storage_label} · {full_path}");
                if let Some(ref b) = snap.git_branch {
                    subtitle = format!("{storage_label} (Git: {b}) · {full_path}");
                }
                let sync_badge: Option<SharedString> = match &entry.sync {
                    WorkspaceSyncConfig::Remote(SyncConfig::S3(s3)) => {
                        Some(provider_preset_label(s3.provider_preset))
                    }
                    WorkspaceSyncConfig::Remote(SyncConfig::WebDav(_)) => Some("WebDAV".into()),
                    _ => None,
                };
                let policy_bad = matches!(snap.policy_verification, PolicyVerification::Invalid(_));
                let missing_dir = !snap.dir_exists;

                let pending_delete = PendingDelete {
                    id,
                    name: entry.name.clone(),
                    path: full_path.clone(),
                    is_external: entry.is_external(),
                    has_remote_sync: has_remote,
                    can_permanently_delete_files: can_perm_delete,
                    delete_files: false,
                };
                let reveal_path = full_path.clone();
                let switch_host = host.clone();
                let sync_host = host.clone();
                let parent_weak = cx.entity().downgrade();
                let delete_host = host.clone();
                let delete_label: SharedString = if can_perm_delete {
                    tr!("common.delete")
                } else {
                    tr!("workspaces.remove_from_list")
                };

                h_flex()
                    .id(("ws-list-card", ix))
                    .p_3()
                    .gap_3()
                    .items_center()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if policy_bad || missing_dir {
                        cx.theme().danger
                    } else if is_active {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    })
                    .child(div().size_3().flex_none().rounded_full().bg(color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .flex_wrap()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(entry.name.clone()),
                                    )
                                    .when(is_active, |r| {
                                        r.child(
                                            Tag::primary()
                                                .xsmall()
                                                .child(tr!("workspaces.active_badge")),
                                        )
                                    })
                                    .when(is_default, |r| {
                                        r.child(
                                            Tag::secondary()
                                                .xsmall()
                                                .child(tr!("workspaces.default_badge")),
                                        )
                                    })
                                    .when(read_only, |r| {
                                        r.child(
                                            Tag::warning()
                                                .xsmall()
                                                .child(tr!("workspaces.read_only_badge")),
                                        )
                                    })
                                    .child(
                                        Tag::secondary().xsmall().child(role_label(snap.user_role)),
                                    )
                                    .child(
                                        Tag::secondary()
                                            .xsmall()
                                            .child(encryption_mode_label(snap.encryption_mode)),
                                    )
                                    .when_some(sync_badge, |r, badge| {
                                        r.child(Tag::info().xsmall().child(badge))
                                    })
                                    .when(policy_bad, |r| {
                                        r.child(
                                            Tag::danger()
                                                .xsmall()
                                                .child(tr!("workspaces.policy_tampered_short")),
                                        )
                                    })
                                    .when(missing_dir, |r| {
                                        r.child(
                                            Tag::danger()
                                                .xsmall()
                                                .child(tr!("workspaces.dir_missing_badge")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_none()
                            .items_center()
                            .when(has_remote, |r| {
                                r.child(
                                    Button::new(("ws-card-sync", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Redo2).size_3p5())
                                        .accessibility_label(tr!("workspaces.sync_now"))
                                        .tooltip(tr!("workspaces.sync_now"))
                                        .on_click(move |_, window, cx| {
                                            if let Some(ws) = sync_host.upgrade() {
                                                workspaces::trigger_workspace_remote_sync(
                                                    id, ws, window, cx,
                                                );
                                            }
                                        }),
                                )
                            })
                            .when(!is_active, |r| {
                                r.child(
                                    Button::new(("ws-card-switch", ix))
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
                            .child(
                                Button::new(("ws-card-detail", ix))
                                    .outline()
                                    .xsmall()
                                    .label(tr!("workspaces.view_details"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_detail(id, DetailSubpage::Overview, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("ws-card-more", ix))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Ellipsis).size_3p5())
                                    .accessibility_label(tr!("workspaces.more_actions"))
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopRight,
                                        move |menu, _, _| {
                                            let reveal_str = reveal_path.clone();
                                            let mut menu = menu
                                                .item(
                                                    PopupMenuItem::new(
                                                        if cfg!(target_os = "macos") {
                                                            tr!("settings.reveal_finder")
                                                        } else {
                                                            tr!("settings.reveal_folder")
                                                        },
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        cx.reveal_path(Path::new(&reveal_str));
                                                    }),
                                                )
                                                .item(
                                                    PopupMenuItem::new(if read_only {
                                                        tr!("workspaces.disable_readonly_action")
                                                    } else {
                                                        tr!("workspaces.enable_readonly_action")
                                                    })
                                                    .on_click(move |_, _, cx| {
                                                        workspaces::set_read_only(
                                                            id, !read_only, cx,
                                                        );
                                                    }),
                                                );
                                            if !is_default {
                                                let payload = pending_delete.clone();
                                                let parent = parent_weak.clone();
                                                let dhost = delete_host.clone();
                                                menu = menu.separator().item(
                                                    PopupMenuItem::new(delete_label.clone())
                                                        .on_click(move |_, window, cx| {
                                                            open_delete_confirm_dialog(
                                                                payload.clone(),
                                                                parent.clone(),
                                                                dhost.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        let my_kem = workspaces::personal_kem_public_info(cx);
        let my_admin = workspaces::personal_admin_public_info(cx);

        let identity_footer = h_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .justify_between()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(match &my_kem {
                                Some((_, fp)) => {
                                    tr!("workspaces.footer_identity_ready", fp = fp.clone())
                                }
                                None => tr!("workspaces.identity_not_initialized"),
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(if using_os_keychain {
                                tr!("workspaces.key_storage_os")
                            } else {
                                tr!("workspaces.key_storage_local")
                            }),
                    ),
            )
            .child(match my_kem {
                Some((kem_b64, _)) => h_flex()
                    .gap_1p5()
                    .flex_none()
                    .child(
                        Button::new("ws-footer-copy-kem")
                            .outline()
                            .xsmall()
                            .label(tr!("workspaces.copy_public_key"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(kem_b64.clone()));
                                this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                            })),
                    )
                    .when_some(my_admin, |row, (admin_b64, _)| {
                        row.child(
                            Button::new("ws-footer-copy-admin")
                                .ghost()
                                .xsmall()
                                .label(tr!("workspaces.copy_admin_key"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        admin_b64.clone(),
                                    ));
                                    this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                })),
                        )
                    })
                    .into_any_element(),
                None => Button::new("ws-footer-init-id")
                    .outline()
                    .xsmall()
                    .label(tr!("workspaces.generate_identity"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        let this = cx.entity().downgrade();
                        workspaces::initialize_personal_identity(cx, move |res, cx| {
                            if let Some(v) = this.upgrade() {
                                v.update(cx, |v, cx| match res {
                                    Ok(()) => v.set_notice(false, tr!("common.done"), cx),
                                    Err(e) => v.set_notice(true, e, cx),
                                });
                            }
                        });
                    }))
                    .into_any_element(),
            });

        v_flex()
            .size_full()
            .gap_3()
            // Top toolbar: Search + [Open Existing] + [+ Create Workspace]
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search_input)
                                .small()
                                .prefix(IconName::Search)
                                .aria_label(tr!("workspaces.search_placeholder")),
                        ),
                    )
                    .child(
                        Button::new("ws-open-existing-btn")
                            .outline()
                            .small()
                            .icon(Icon::new(IconName::FolderOpen).size_3p5())
                            .label(tr!("workspaces.open_existing_btn"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                open_workspace_wizard_dialog(
                                    WizardMode::OpenExisting,
                                    this.host.clone(),
                                    Some(cx.entity().downgrade()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("ws-create-new-btn")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Plus).size_3p5())
                            .label(tr!("workspaces.create_new_btn"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                open_workspace_wizard_dialog(
                                    WizardMode::Create,
                                    this.host.clone(),
                                    Some(cx.entity().downgrade()),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("ws-list-notice-err", msg)
                } else {
                    Alert::info("ws-list-notice-ok", msg)
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .pr_1()
                    .overflow_y_scrollbar()
                    .child(if cards.is_empty() {
                        div()
                            .py_8()
                            .text_center()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("settings.no_results"))
                            .into_any_element()
                    } else {
                        v_flex().gap_2().children(cards).into_any_element()
                    }),
            )
            .child(identity_footer)
            .into_any_element()
    }

    fn render_detail_view(
        &self,
        target_id: Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(info) = workspaces::inspect_entry_detail(cx, target_id) else {
            return v_flex()
                .gap_3()
                .child(
                    Button::new("ws-detail-back-missing")
                        .ghost()
                        .small()
                        .label(tr!("workspaces.back_to_list"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selected_detail_id = None;
                            this.notice = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        };

        let entry = &info.snapshot.entry;
        let color = parse_hex_color(entry.color.as_deref().unwrap_or(WORKSPACE_COLORS[0]));
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        let switch_host = self.host.clone();

        let header = h_flex()
            .flex_none()
            .pb_2p5()
            .gap_2()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .child(
                        Button::new("ws-detail-back")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::ArrowLeft).size_3p5())
                            .label(tr!("workspaces.back_to_list"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_detail_id = None;
                                this.notice = None;
                                cx.notify();
                            })),
                    )
                    .child(div().h_4().w(px(1.)).bg(border))
                    .child(div().size_2p5().flex_none().rounded_full().bg(color))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .when(info.is_active, |r| {
                        r.child(
                            Tag::primary()
                                .xsmall()
                                .child(tr!("workspaces.active_badge")),
                        )
                    })
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(role_label(info.snapshot.user_role)),
                    ),
            )
            .when(!info.is_active, |row| {
                row.child(
                    Button::new("ws-detail-switch-here")
                        .primary()
                        .xsmall()
                        .label(tr!("workspaces.switch_to_this"))
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = switch_host.upgrade() {
                                workspaces::switch_to(target_id, ws, window, cx);
                            }
                        }),
                )
            });

        let left_nav = v_flex()
            .w(px(DETAIL_NAV_WIDTH))
            .flex_none()
            .h_full()
            .pr_2p5()
            .gap_1()
            .border_r_1()
            .border_color(border)
            .children(DetailSubpage::ALL.iter().copied().map(|page| {
                let active = self.detail_page == page;
                h_flex()
                    .id(("ws-detail-nav", page as usize))
                    .role(Role::Tab)
                    .aria_label(page.label())
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(radius)
                    .cursor_pointer()
                    .when(active, |h| {
                        h.bg(cx.theme().accent).text_color(cx.theme().foreground)
                    })
                    .when(!active, |h| {
                        h.text_color(muted)
                            .hover(|s| s.bg(cx.theme().secondary).text_color(cx.theme().foreground))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.detail_page = page;
                        this.notice = None;
                        cx.notify();
                    }))
                    .child(Icon::new(page.icon()).size_3p5().text_color(if active {
                        cx.theme().primary
                    } else {
                        muted
                    }))
                    .child(
                        div()
                            .text_xs()
                            .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(page.label()),
                    )
            }));

        let right_body: AnyElement = match self.detail_page {
            DetailSubpage::Overview => self.render_detail_overview(&info, cx),
            DetailSubpage::Security => self.render_detail_security(&info, cx),
            DetailSubpage::Sync => self.render_detail_sync(&info, window, cx),
            DetailSubpage::Network => self.render_detail_network(&info, cx),
        };

        v_flex()
            .size_full()
            .gap_3()
            .child(header)
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("ws-detail-notice-err", msg)
                } else {
                    Alert::info("ws-detail-notice-ok", msg)
                })
            })
            .child(
                h_flex().flex_1().min_h_0().gap_3().child(left_nav).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .pr_2()
                        .overflow_y_scrollbar()
                        .child(right_body),
                ),
            )
            .into_any_element()
    }
}

impl Render for WorkspacesDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.selected_detail_id {
            Some(id) => self.render_detail_view(id, window, cx),
            None => self.render_list_view(cx),
        };

        v_flex()
            .id("workspaces-dialog")
            .role(Role::Group)
            .aria_label(tr!("workspaces.title"))
            .h(px(CONTENT_HEIGHT))
            .child(content)
    }
}
