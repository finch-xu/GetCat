//! Unified "Create Workspace / Open Existing Workspace" wizard modal.
//!
//! - **Create mode**: basic info (name, description, color, creator display name), storage
//!   location (managed vs external local folder with pre-flight inspection, plus optional initial
//!   OSS/S3/WebDAV sync), and explicit per-workspace encryption mode selection (Post-Quantum Team,
//!   Team Passphrase, Local-Only, Plaintext).
//! - **Open Existing mode**: supports both local folder and remote OSS/S3/WebDAV (with one-click
//!   sanitized template paste). Runs a strictly read-only inspection first and displays encryption
//!   mode (read-only), `ML-DSA-65` signature verification, user role/permissions, passphrase check,
//!   and duplicate workspace ID handling before mounting.

use std::path::PathBuf;

use getcat_core::export::archive::{ImportArchiveOptions, InspectedArchive};
use getcat_core::sync::engine::{RemoteE2eeKind, RemoteProbeResult};
use getcat_core::sync::{
    S3ProviderPreset, S3SyncConfig, SyncConfig, SyncConnectionTemplate, SyncCredentials,
    SyncTriggerMode, WebDavSyncConfig,
};
use getcat_core::workspace::git::{self, GitDirInspection};
use getcat_core::workspace::{
    CreateWorkspaceOptions, DuplicateStrategy, InspectedDirKind, MigrationTarget,
    OpenExternalOptions, PolicyVerification, UserWorkspaceRole, WORKSPACE_COLORS,
    WorkspaceEncryptionMode, WorkspaceInspection,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    switch::Switch,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled, WeakEntity, Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::state::workspace::Workspace;
use crate::state::workspaces;

use super::{
    WorkspacesDialogView, encryption_mode_desc, encryption_mode_label, form_row, parse_hex_color,
    provider_preset_label, role_label, section_card, section_card_with_action,
};

const WIZARD_WIDTH: f32 = 680.;
const WIZARD_HEIGHT: f32 = 560.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardMode {
    Create,
    OpenExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateKind {
    Local,
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SharedTransport {
    GitRepo,
    SyncFolder,
    RemoteStorage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateStorageChoice {
    Managed,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreateDirTarget {
    LocalExternal,
    SharedFolder,
    SharedRemoteCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenSourceChoice {
    LocalFolder,
    RemoteStorage,
    ArchiveFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteBackendKind {
    S3,
    WebDav,
}

fn default_creator_name() -> String {
    "admin".to_string()
}

/// Opens the Create / Open Existing Workspace wizard modal directly (without a parent list dialog).
pub(crate) fn open_workspace_wizard_standalone(
    initial_mode: WizardMode,
    host: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    open_workspace_wizard_dialog(initial_mode, host, None, window, cx);
}

/// Opens the stacked Create / Open Existing Workspace wizard modal.
pub(super) fn open_workspace_wizard_dialog(
    initial_mode: WizardMode,
    host: WeakEntity<Workspace>,
    parent: Option<WeakEntity<WorkspacesDialogView>>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| WorkspaceWizardView::new(initial_mode, host, parent, window, cx));
    let title = match initial_mode {
        WizardMode::Create => tr!("workspaces.wizard_create_title"),
        WizardMode::OpenExisting => tr!("workspaces.wizard_open_title"),
    };
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .w(px(WIZARD_WIDTH))
            .close_button(true)
            .keyboard(true)
            .overlay_closable(false)
            .child(view.clone())
    });
}

struct WorkspaceWizardView {
    mode: WizardMode,
    host: WeakEntity<Workspace>,
    parent: Option<WeakEntity<WorkspacesDialogView>>,

    // --- Create mode fields ---
    create_kind: CreateKind,
    create_name: Entity<InputState>,
    create_desc: Entity<InputState>,
    create_creator: Entity<InputState>,
    create_color: usize,
    local_storage: CreateStorageChoice,
    local_ext_dir: Option<PathBuf>,
    local_ext_has_existing: bool,
    local_ext_git: Option<GitDirInspection>,
    local_encryption: WorkspaceEncryptionMode,
    shared_transport: SharedTransport,
    shared_ext_dir: Option<PathBuf>,
    shared_ext_has_existing: bool,
    shared_ext_git: Option<GitDirInspection>,
    shared_ext_just_inited: bool,
    shared_use_subdir: bool,
    shared_subdir_input: Entity<InputState>,
    git_init_branch_input: Entity<InputState>,
    git_init_remote_input: Entity<InputState>,
    git_init_busy: bool,
    shared_remote_cache_storage: CreateStorageChoice,
    shared_remote_cache_dir: Option<PathBuf>,
    shared_remote_cache_has_existing: bool,
    shared_encryption: WorkspaceEncryptionMode,
    create_passphrase: Entity<InputState>,
    create_passphrase_confirm: Entity<InputState>,
    create_switch_after: bool,

    // --- Open Existing mode fields ---
    open_source: OpenSourceChoice,
    open_local_dir: Option<PathBuf>,
    open_local_inspection: Option<WorkspaceInspection>,
    open_duplicate_strategy: DuplicateStrategy,
    open_alias: Entity<InputState>,
    open_color: usize,
    open_read_only: bool,
    open_passphrase: Entity<InputState>,
    open_archive_path: Option<PathBuf>,
    open_archive_inspection: Option<InspectedArchive>,
    open_archive_inspecting: bool,
    open_archive_passphrase: Entity<InputState>,
    open_archive_local_secrets_pass: Entity<InputState>,
    open_archive_target_storage: CreateStorageChoice,
    open_archive_target_dir: Option<PathBuf>,
    open_archive_restore_local: bool,
    open_archive_importing: bool,

    // --- Shared remote sync fields (used by Create optional remote & Open remote) ---
    remote_backend: RemoteBackendKind,
    s3_preset: S3ProviderPreset,
    s3_path_style: bool,
    s3_endpoint: Entity<InputState>,
    s3_bucket: Entity<InputState>,
    s3_prefix: Entity<InputState>,
    s3_region: Entity<InputState>,
    s3_ak: Entity<InputState>,
    s3_sk: Entity<InputState>,
    dav_url: Entity<InputState>,
    dav_user: Entity<InputState>,
    dav_pass: Entity<InputState>,
    remote_e2ee: bool,
    remote_read_only: bool,
    remote_local_storage: CreateStorageChoice,
    remote_local_dir: Option<PathBuf>,
    remote_probing: bool,
    remote_probe_result: Option<Result<RemoteProbeResult, String>>,

    notice: Option<(bool, SharedString)>,
}

impl WorkspaceWizardView {
    fn new(
        initial_mode: WizardMode,
        host: WeakEntity<Workspace>,
        parent: Option<WeakEntity<WorkspacesDialogView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let create_name = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.name_placeholder")));
        let create_desc = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.desc_placeholder")));
        let creator_default = default_creator_name();
        let create_creator = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("workspaces.creator_label_placeholder"));
            s.set_value(creator_default, window, cx);
            s
        });
        let create_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_placeholder"))
                .masked(true)
        });
        let create_passphrase_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_confirm_placeholder"))
                .masked(true)
        });
        let shared_subdir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("git_workspace_ui.preflight_subdir_placeholder"));
            s.set_value(".getcat".to_string(), window, cx);
            s
        });
        let git_init_branch_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("git_workspace_ui.preflight_init_branch_placeholder"));
            s.set_value("main".to_string(), window, cx);
            s
        });
        let git_init_remote_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("git_workspace_ui.preflight_init_remote_placeholder"))
        });

        let open_alias = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("workspaces.alias_placeholder")));
        let open_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_unlock_placeholder"))
                .masked(true)
        });
        let open_archive_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.archive_passphrase_placeholder"))
                .masked(true)
        });
        let open_archive_local_secrets_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.archive_local_secrets_pass_placeholder"))
                .masked(true)
        });

        let default_preset = S3ProviderPreset::AliyunOss;
        let s3_endpoint = cx.new(|cx| {
            InputState::new(window, cx).placeholder(default_preset.endpoint_placeholder())
        });
        let s3_bucket = cx.new(|cx| InputState::new(window, cx).placeholder("my-team-bucket"));
        let s3_prefix = cx.new(|cx| InputState::new(window, cx).placeholder("getcat/payment-api"));
        let s3_region = cx.new(|cx| {
            let mut s =
                InputState::new(window, cx).placeholder(default_preset.region_placeholder());
            s.set_value(default_preset.region_placeholder(), window, cx);
            s
        });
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

        cx.observe_global_in::<Locale>(window, |this, window, cx| {
            for (input, key) in [
                (&this.create_name, "workspaces.name_placeholder"),
                (&this.create_desc, "workspaces.desc_placeholder"),
                (&this.create_creator, "workspaces.creator_label_placeholder"),
                (&this.create_passphrase, "workspaces.passphrase_placeholder"),
                (
                    &this.create_passphrase_confirm,
                    "workspaces.passphrase_confirm_placeholder",
                ),
                (&this.open_alias, "workspaces.alias_placeholder"),
                (
                    &this.open_passphrase,
                    "workspaces.passphrase_unlock_placeholder",
                ),
                (
                    &this.open_archive_passphrase,
                    "workspaces.archive_passphrase_placeholder",
                ),
                (
                    &this.open_archive_local_secrets_pass,
                    "workspaces.archive_local_secrets_pass_placeholder",
                ),
                (
                    &this.shared_subdir_input,
                    "git_workspace_ui.preflight_subdir_placeholder",
                ),
                (
                    &this.git_init_branch_input,
                    "git_workspace_ui.preflight_init_branch_placeholder",
                ),
                (
                    &this.git_init_remote_input,
                    "git_workspace_ui.preflight_init_remote_placeholder",
                ),
            ] {
                input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        })
        .detach();

        Self {
            mode: initial_mode,
            host,
            parent,
            create_kind: CreateKind::Local,
            create_name,
            create_desc,
            create_creator,
            create_color: 0,
            local_storage: CreateStorageChoice::Managed,
            local_ext_dir: None,
            local_ext_has_existing: false,
            local_ext_git: None,
            local_encryption: WorkspaceEncryptionMode::Plaintext,
            shared_transport: SharedTransport::GitRepo,
            shared_ext_dir: None,
            shared_ext_has_existing: false,
            shared_ext_git: None,
            shared_ext_just_inited: false,
            shared_use_subdir: true,
            shared_subdir_input,
            git_init_branch_input,
            git_init_remote_input,
            git_init_busy: false,
            shared_remote_cache_storage: CreateStorageChoice::Managed,
            shared_remote_cache_dir: None,
            shared_remote_cache_has_existing: false,
            shared_encryption: WorkspaceEncryptionMode::PostQuantumTeam,
            create_passphrase,
            create_passphrase_confirm,
            create_switch_after: true,
            open_source: OpenSourceChoice::LocalFolder,
            open_local_dir: None,
            open_local_inspection: None,
            open_duplicate_strategy: DuplicateStrategy::RelinkExisting,
            open_alias,
            open_color: 1,
            open_read_only: false,
            open_passphrase,
            open_archive_path: None,
            open_archive_inspection: None,
            open_archive_inspecting: false,
            open_archive_passphrase,
            open_archive_local_secrets_pass,
            open_archive_target_storage: CreateStorageChoice::Managed,
            open_archive_target_dir: None,
            open_archive_restore_local: true,
            open_archive_importing: false,
            remote_backend: RemoteBackendKind::S3,
            s3_preset: default_preset,
            s3_path_style: default_preset.default_path_style(),
            s3_endpoint,
            s3_bucket,
            s3_prefix,
            s3_region,
            s3_ak,
            s3_sk,
            dav_url,
            dav_user,
            dav_pass,
            remote_e2ee: false,
            remote_read_only: false,
            remote_local_storage: CreateStorageChoice::Managed,
            remote_local_dir: None,
            remote_probing: false,
            remote_probe_result: None,
            notice: None,
        }
    }

    fn set_notice(&mut self, is_err: bool, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((is_err, msg.into()));
        cx.notify();
    }

    fn apply_s3_preset(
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

    fn build_remote_config_and_creds(
        &self,
        cx: &App,
    ) -> Result<(SyncConfig, SyncCredentials), SharedString> {
        match self.remote_backend {
            RemoteBackendKind::S3 => {
                let endpoint = self.s3_endpoint.read(cx).value().trim().to_string();
                let bucket = self.s3_bucket.read(cx).value().trim().to_string();
                if endpoint.is_empty() || bucket.is_empty() {
                    return Err(tr!("workspaces.sync_endpoint_bucket_required"));
                }
                let cfg = SyncConfig::S3(S3SyncConfig {
                    provider_preset: self.s3_preset,
                    endpoint,
                    bucket,
                    prefix: self.s3_prefix.read(cx).value().trim().to_string(),
                    region: self.s3_region.read(cx).value().trim().to_string(),
                    path_style: self.s3_path_style,
                    e2ee: self.remote_e2ee,
                    read_only: self.remote_read_only,
                    trigger: SyncTriggerMode::Manual,
                });
                let creds = SyncCredentials::S3 {
                    access_key: self.s3_ak.read(cx).value().trim().to_string(),
                    secret_key: self.s3_sk.read(cx).value().to_string(),
                    session_token: String::new(),
                };
                Ok((cfg, creds))
            }
            RemoteBackendKind::WebDav => {
                let base_url = self.dav_url.read(cx).value().trim().to_string();
                if base_url.is_empty() {
                    return Err(tr!("workspaces.sync_dav_url_required"));
                }
                let cfg = SyncConfig::WebDav(WebDavSyncConfig {
                    base_url,
                    e2ee: self.remote_e2ee,
                    read_only: self.remote_read_only,
                    trigger: SyncTriggerMode::Manual,
                });
                let creds = SyncCredentials::WebDav {
                    username: self.dav_user.read(cx).value().trim().to_string(),
                    password: self.dav_pass.read(cx).value().to_string(),
                };
                Ok((cfg, creds))
            }
        }
    }

    fn paste_sync_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.set_notice(true, tr!("workspaces.sync_template_clipboard_empty"), cx);
            return;
        };
        match SyncConnectionTemplate::from_json(&text) {
            Ok(tpl) => {
                if !tpl.workspace_name.trim().is_empty() {
                    self.open_alias.update(cx, |s, cx| {
                        s.set_value(tpl.workspace_name.clone(), window, cx)
                    });
                }
                match tpl.config {
                    SyncConfig::S3(s3) => {
                        self.remote_backend = RemoteBackendKind::S3;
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
                        self.remote_e2ee = s3.e2ee;
                        self.remote_read_only = s3.read_only;
                    }
                    SyncConfig::WebDav(dav) => {
                        self.remote_backend = RemoteBackendKind::WebDav;
                        self.dav_url
                            .update(cx, |s, cx| s.set_value(dav.base_url, window, cx));
                        self.remote_e2ee = dav.e2ee;
                        self.remote_read_only = dav.read_only;
                    }
                }
                self.remote_probe_result = None;
                self.set_notice(false, tr!("workspaces.sync_template_pasted"), cx);
            }
            Err(e) => self.set_notice(
                true,
                tr!("workspaces.sync_template_invalid", error = e.to_string()),
                cx,
            ),
        }
    }

    fn probe_remote(&mut self, cx: &mut Context<Self>) {
        let (cfg, creds) = match self.build_remote_config_and_creds(cx) {
            Ok(pair) => pair,
            Err(msg) => {
                self.set_notice(true, msg, cx);
                return;
            }
        };
        let pass = {
            let p = self.open_passphrase.read(cx).value().to_string();
            if p.is_empty() { None } else { Some(p) }
        };
        self.remote_probing = true;
        self.remote_probe_result = None;
        self.notice = None;
        cx.notify();

        let this = cx.entity().downgrade();
        workspaces::probe_remote_sync(cfg, creds, pass, cx, move |res, cx| {
            if let Some(view) = this.upgrade() {
                view.update(cx, |v, cx| {
                    v.remote_probing = false;
                    if let Ok(ref probe) = res {
                        if probe.e2ee_kind != RemoteE2eeKind::None {
                            v.remote_e2ee = true;
                        }
                        if let Some(ref meta) = probe.meta
                            && v.open_alias.read(cx).value().trim().is_empty()
                        {
                            // Name is shown in preview; user can override alias if desired.
                            let _ = meta;
                        }
                    }
                    v.remote_probe_result = Some(res);
                    cx.notify();
                });
            }
        });
    }

    fn choose_create_external_dir(
        &mut self,
        target: CreateDirTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            let snapshot = cx.update(|cx| workspaces::inspect_external_dir_snapshot(cx));
            let path_for_bg = path.clone();
            let (has_existing, git_insp) = cx
                .background_spawn(async move {
                    let insp = snapshot.and_then(|(mgr, reg, identity)| {
                        mgr.inspect_external_dir(&reg, &path_for_bg, &identity).ok()
                    });
                    let has_existing = insp
                        .as_ref()
                        .is_some_and(|i| !matches!(i.kind, InspectedDirKind::EmptyOrUnknown));
                    let git_insp = git::inspect_git_dir(&path_for_bg);
                    (has_existing, git_insp)
                })
                .await;
            let _ = wh.update(cx, |_, _, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        match target {
                            CreateDirTarget::LocalExternal => {
                                v.local_ext_has_existing = has_existing;
                                v.local_ext_git = Some(git_insp);
                                v.local_ext_dir = Some(path);
                            }
                            CreateDirTarget::SharedFolder => {
                                v.shared_ext_has_existing = has_existing;
                                v.shared_use_subdir = git_insp.is_non_empty_code_root;
                                v.shared_ext_git = Some(git_insp);
                                v.shared_ext_just_inited = false;
                                v.shared_ext_dir = Some(path);
                            }
                            CreateDirTarget::SharedRemoteCache => {
                                v.shared_remote_cache_has_existing = has_existing;
                                v.shared_remote_cache_dir = Some(path);
                            }
                        }
                        v.notice = None;
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn choose_open_local_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let insp_res = workspaces::inspect_external_directory(cx, &path);
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| match insp_res {
                        Ok(insp) => {
                            v.apply_local_inspection(path, insp, window, cx);
                        }
                        Err(e) => {
                            v.set_notice(true, e.to_string(), cx);
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn choose_remote_local_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            let _ = wh.update(cx, |_, _, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.remote_local_dir = Some(path);
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn choose_open_archive_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("common.choose_file")),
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
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.open_archive_path = Some(path);
                        v.open_archive_inspection = None;
                        v.open_archive_passphrase
                            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        v.open_archive_local_secrets_pass
                            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        v.inspect_selected_archive(None, window, cx);
                    });
                }
            });
        })
        .detach();
    }

    fn inspect_selected_archive(
        &mut self,
        passphrase: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.open_archive_path.clone() else {
            return;
        };
        self.open_archive_inspecting = true;
        self.notice = None;
        cx.notify();
        let this = cx.entity().downgrade();
        let wh = window.window_handle();
        workspaces::inspect_archive_file(path, passphrase, cx, move |res, cx| {
            let _ = wh.update(cx, |_, window, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.open_archive_inspecting = false;
                        match res {
                            Ok(insp) => {
                                if !insp.locked && !insp.workspace_name.trim().is_empty() {
                                    v.open_alias.update(cx, |s, cx| {
                                        s.set_value(insp.workspace_name.clone(), window, cx)
                                    });
                                }
                                v.open_archive_restore_local = insp.has_local_backup;
                                v.open_duplicate_strategy = if insp.duplicate_of.is_some() {
                                    DuplicateStrategy::OpenAsIndependentCopy
                                } else {
                                    DuplicateStrategy::RelinkExisting
                                };
                                v.open_archive_inspection = Some(insp);
                                v.notice = None;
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

    fn choose_archive_target_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            let _ = wh.update(cx, |_, _, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.open_archive_target_storage = CreateStorageChoice::External;
                        v.open_archive_target_dir = Some(path);
                        v.notice = None;
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn apply_local_inspection(
        &mut self,
        path: PathBuf,
        insp: WorkspaceInspection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_name = match &insp.kind {
            InspectedDirKind::Workspace(meta) => meta.name.clone(),
            InspectedDirKind::LegacyData { guessed_name } => guessed_name.clone(),
            InspectedDirKind::EmptyOrUnknown => String::new(),
        };
        if !default_name.is_empty() {
            self.open_alias
                .update(cx, |s, cx| s.set_value(default_name, window, cx));
        }
        // Fail-closed: tampered policy or non-writable folder forces read-only by default.
        self.open_read_only =
            !insp.writable || matches!(insp.policy_verification, PolicyVerification::Invalid(_));
        self.open_duplicate_strategy = DuplicateStrategy::RelinkExisting;
        self.open_local_dir = Some(path);
        self.open_local_inspection = Some(insp);
        self.notice = None;
        cx.notify();
    }

    fn switch_create_dir_to_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = match self.create_kind {
            CreateKind::Local => self.local_ext_dir.clone(),
            CreateKind::Shared => match self.shared_transport {
                SharedTransport::GitRepo | SharedTransport::SyncFolder => {
                    self.shared_ext_dir.clone()
                }
                SharedTransport::RemoteStorage => self.shared_remote_cache_dir.clone(),
            },
        };
        let Some(dir) = dir else {
            return;
        };
        if let Ok(insp) = workspaces::inspect_external_directory(cx, &dir) {
            self.mode = WizardMode::OpenExisting;
            self.open_source = OpenSourceChoice::LocalFolder;
            self.apply_local_inspection(dir, insp, window, cx);
        }
    }

    fn run_git_init_for_shared(&mut self, cx: &mut Context<Self>) {
        if self.git_init_busy {
            return;
        }
        let Some(dir) = self.shared_ext_dir.clone() else {
            return;
        };
        let branch = {
            let raw = self
                .git_init_branch_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            if raw.is_empty() {
                "main".to_string()
            } else {
                raw
            }
        };
        let remote = {
            let raw = self
                .git_init_remote_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            if raw.is_empty() { None } else { Some(raw) }
        };
        self.git_init_busy = true;
        self.notice = None;
        cx.notify();

        let dir_for_task = dir.clone();
        let branch_for_task = branch.clone();
        let bg = cx.background_spawn(async move {
            let res = git::git_init_repo(&dir_for_task, &branch_for_task, remote.as_deref());
            // If `git init` succeeded before setting an invalid remote failed, still refresh
            // inspection so the wizard reflects the initialized `.git` repo.
            let fallback_insp = res.is_err().then(|| git::inspect_git_dir(&dir_for_task));
            (res, fallback_insp)
        });
        cx.spawn(async move |this, cx| {
            let (res, fallback_insp) = bg.await;
            let _ = this.update(cx, |v, cx| {
                v.git_init_busy = false;
                if v.shared_ext_dir.as_ref() != Some(&dir) {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(insp) => {
                        let resolved_branch = insp.branch.clone().unwrap_or_else(|| branch.clone());
                        v.shared_use_subdir = insp.is_non_empty_code_root;
                        v.shared_ext_git = Some(insp);
                        v.shared_ext_just_inited = true;
                        v.set_notice(
                            false,
                            tr!(
                                "git_workspace_ui.preflight_init_done",
                                branch = resolved_branch
                            ),
                            cx,
                        );
                    }
                    Err(err) => {
                        if let Some(insp) = fallback_insp
                            && insp.is_git_repo
                        {
                            v.shared_use_subdir = insp.is_non_empty_code_root;
                            v.shared_ext_git = Some(insp);
                            v.shared_ext_just_inited = true;
                        }
                        v.set_notice(true, crate::state::workspace::format_git_error(&err), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn resolve_effective_shared_git_dir(&self, cx: &App) -> Result<PathBuf, SharedString> {
        let Some(ref dir) = self.shared_ext_dir else {
            return Err(tr!("workspaces.select_folder_required"));
        };
        if self.shared_transport == SharedTransport::GitRepo
            && self
                .shared_ext_git
                .as_ref()
                .is_some_and(|g| g.is_non_empty_code_root)
            && self.shared_use_subdir
        {
            let raw = self.shared_subdir_input.read(cx).value().trim().to_string();
            let sub = if raw.is_empty() {
                ".getcat"
            } else {
                raw.as_str()
            };
            let clean = sub.trim_start_matches(['/', '\\']);
            if clean.is_empty() || clean.contains("..") {
                return Err(tr!("workspaces.migrate_invalid_subdir"));
            }
            return Ok(dir.join(clean));
        }
        Ok(dir.clone())
    }

    fn is_git_create_blocked(&self) -> bool {
        self.mode == WizardMode::Create
            && self.create_kind == CreateKind::Shared
            && self.shared_transport == SharedTransport::GitRepo
            && (self.git_init_busy
                || self.shared_ext_has_existing
                || self
                    .shared_ext_dir
                    .as_ref()
                    .is_some_and(|_| !self.shared_ext_git.as_ref().is_some_and(|g| g.is_git_repo)))
    }

    fn switch_open_dir_to_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.open_local_dir.clone() else {
            return;
        };
        let git_insp = git::inspect_git_dir(&dir);
        let suggested = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if self.create_name.read(cx).value().trim().is_empty() && !suggested.is_empty() {
            self.create_name
                .update(cx, |s, cx| s.set_value(suggested, window, cx));
        }
        self.mode = WizardMode::Create;
        if git_insp.is_git_repo {
            self.create_kind = CreateKind::Shared;
            self.shared_transport = SharedTransport::GitRepo;
            self.shared_ext_dir = Some(dir);
            self.shared_ext_has_existing = false;
            self.shared_use_subdir = git_insp.is_non_empty_code_root;
            self.shared_ext_git = Some(git_insp);
            self.shared_ext_just_inited = false;
        } else {
            self.create_kind = CreateKind::Local;
            self.local_storage = CreateStorageChoice::External;
            self.local_ext_dir = Some(dir);
            self.local_ext_has_existing = false;
            self.local_ext_git = Some(git_insp);
        }
        self.notice = None;
        cx.notify();
    }

    fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        let name = self.create_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.set_notice(true, tr!("workspaces.name_required"), cx);
            return;
        }

        let (external_dir, encryption_mode, initial_sync) = match self.create_kind {
            CreateKind::Local => {
                let ext = match self.local_storage {
                    CreateStorageChoice::Managed => None,
                    CreateStorageChoice::External => {
                        let Some(ref dir) = self.local_ext_dir else {
                            self.set_notice(true, tr!("workspaces.select_folder_required"), cx);
                            return;
                        };
                        if self.local_ext_has_existing {
                            self.set_notice(true, tr!("workspaces.dir_already_has_workspace"), cx);
                            return;
                        }
                        Some(dir.clone())
                    }
                };
                (ext, self.local_encryption, None)
            }
            CreateKind::Shared => {
                let (ext, sync) = match self.shared_transport {
                    SharedTransport::GitRepo => {
                        if self.shared_ext_has_existing {
                            self.set_notice(true, tr!("workspaces.dir_already_has_workspace"), cx);
                            return;
                        }
                        let target_dir = match self.resolve_effective_shared_git_dir(cx) {
                            Ok(d) => d,
                            Err(msg) => {
                                self.set_notice(true, msg, cx);
                                return;
                            }
                        };
                        if !self.shared_ext_git.as_ref().is_some_and(|g| g.is_git_repo) {
                            self.set_notice(
                                true,
                                tr!("git_workspace_ui.preflight_git_required_error"),
                                cx,
                            );
                            return;
                        }
                        if target_dir.is_dir()
                            && workspaces::inspect_external_directory(cx, &target_dir)
                                .ok()
                                .is_some_and(|i| {
                                    !matches!(i.kind, InspectedDirKind::EmptyOrUnknown)
                                })
                        {
                            self.set_notice(true, tr!("workspaces.dir_already_has_workspace"), cx);
                            return;
                        }
                        (Some(target_dir), None)
                    }
                    SharedTransport::SyncFolder => {
                        let Some(ref dir) = self.shared_ext_dir else {
                            self.set_notice(true, tr!("workspaces.select_folder_required"), cx);
                            return;
                        };
                        if self.shared_ext_has_existing {
                            self.set_notice(true, tr!("workspaces.dir_already_has_workspace"), cx);
                            return;
                        }
                        (Some(dir.clone()), None)
                    }
                    SharedTransport::RemoteStorage => {
                        let pair = match self.build_remote_config_and_creds(cx) {
                            Ok(pair) => pair,
                            Err(msg) => {
                                self.set_notice(true, msg, cx);
                                return;
                            }
                        };
                        let ext = match self.shared_remote_cache_storage {
                            CreateStorageChoice::Managed => None,
                            CreateStorageChoice::External => {
                                let Some(ref dir) = self.shared_remote_cache_dir else {
                                    self.set_notice(
                                        true,
                                        tr!("workspaces.select_folder_required"),
                                        cx,
                                    );
                                    return;
                                };
                                if self.shared_remote_cache_has_existing {
                                    self.set_notice(
                                        true,
                                        tr!("workspaces.dir_already_has_workspace"),
                                        cx,
                                    );
                                    return;
                                }
                                Some(dir.clone())
                            }
                        };
                        (ext, Some(pair))
                    }
                };
                (ext, self.shared_encryption, sync)
            }
        };

        let passphrase = if encryption_mode == WorkspaceEncryptionMode::Passphrase {
            let p1 = self.create_passphrase.read(cx).value().to_string();
            let p2 = self.create_passphrase_confirm.read(cx).value().to_string();
            if p1.is_empty() {
                self.set_notice(true, tr!("workspaces.passphrase_required"), cx);
                return;
            }
            if p1 != p2 {
                self.set_notice(true, tr!("workspaces.passphrase_mismatch"), cx);
                return;
            }
            Some(p1)
        } else {
            None
        };

        let opts = CreateWorkspaceOptions {
            name,
            description: self.create_desc.read(cx).value().trim().to_string(),
            color: Some(WORKSPACE_COLORS[self.create_color % WORKSPACE_COLORS.len()].to_string()),
            creator_label: self.create_creator.read(cx).value().trim().to_string(),
            encryption_mode,
            passphrase,
        };

        match workspaces::create_workspace_with_options(
            opts,
            external_dir.as_deref(),
            initial_sync,
            self.create_switch_after,
            ws,
            window,
            cx,
        ) {
            Ok(_) => {
                if let Some(parent) = self.parent.as_ref().and_then(WeakEntity::upgrade) {
                    parent.update(cx, |p, cx| p.set_notice(false, tr!("common.done"), cx));
                }
                window.close_dialog(cx);
            }
            Err(e) => self.set_notice(true, e.to_string(), cx),
        }
    }

    fn submit_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        match self.open_source {
            OpenSourceChoice::LocalFolder => {
                let Some(ref dir) = self.open_local_dir else {
                    self.set_notice(true, tr!("workspaces.select_folder_required"), cx);
                    return;
                };
                if let Some(ref insp) = self.open_local_inspection
                    && matches!(insp.kind, InspectedDirKind::EmptyOrUnknown)
                {
                    self.set_notice(true, tr!("workspaces.not_a_workspace_dir"), cx);
                    return;
                }
                let alias = {
                    let v = self.open_alias.read(cx).value().trim().to_string();
                    if v.is_empty() { None } else { Some(v) }
                };
                let passphrase = {
                    let v = self.open_passphrase.read(cx).value().to_string();
                    if v.is_empty() { None } else { Some(v) }
                };
                let opts = OpenExternalOptions {
                    dir: dir.clone(),
                    display_name: alias,
                    color: Some(
                        WORKSPACE_COLORS[self.open_color % WORKSPACE_COLORS.len()].to_string(),
                    ),
                    read_only: self.open_read_only,
                    duplicate_strategy: self.open_duplicate_strategy,
                };
                match workspaces::open_external_with_options(opts, passphrase, ws, window, cx) {
                    Ok(_) => {
                        if let Some(parent) = self.parent.as_ref().and_then(WeakEntity::upgrade) {
                            parent.update(cx, |p, cx| p.set_notice(false, tr!("common.done"), cx));
                        }
                        window.close_dialog(cx);
                    }
                    Err(e) => self.set_notice(true, e.to_string(), cx),
                }
            }
            OpenSourceChoice::RemoteStorage => {
                let (cfg, creds) = match self.build_remote_config_and_creds(cx) {
                    Ok(pair) => pair,
                    Err(msg) => {
                        self.set_notice(true, msg, cx);
                        return;
                    }
                };
                if let Some(Ok(ref probe)) = self.remote_probe_result
                    && probe.e2ee_locked
                {
                    self.set_notice(true, tr!("workspaces.remote_e2ee_locked_error"), cx);
                    return;
                }
                let remote_meta = self
                    .remote_probe_result
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .and_then(|p| p.meta.clone());
                let name = {
                    let alias = self.open_alias.read(cx).value().trim().to_string();
                    if !alias.is_empty() {
                        alias
                    } else if let Some(ref m) = remote_meta {
                        m.name.clone()
                    } else {
                        cfg.summary()
                    }
                };
                let external_dir = match self.remote_local_storage {
                    CreateStorageChoice::Managed => None,
                    CreateStorageChoice::External => {
                        let Some(ref dir) = self.remote_local_dir else {
                            self.set_notice(true, tr!("workspaces.select_folder_required"), cx);
                            return;
                        };
                        Some(dir.clone())
                    }
                };
                let passphrase = {
                    let v = self.open_passphrase.read(cx).value().to_string();
                    if v.is_empty() { None } else { Some(v) }
                };
                match workspaces::open_remote_workspace(
                    &name,
                    Some(WORKSPACE_COLORS[self.open_color % WORKSPACE_COLORS.len()].to_string()),
                    external_dir.as_deref(),
                    cfg,
                    creds,
                    remote_meta.as_ref(),
                    passphrase,
                    self.open_read_only || self.remote_read_only,
                    ws,
                    window,
                    cx,
                ) {
                    Ok(_) => {
                        if let Some(parent) = self.parent.as_ref().and_then(WeakEntity::upgrade) {
                            parent.update(cx, |p, cx| p.set_notice(false, tr!("common.done"), cx));
                        }
                        window.close_dialog(cx);
                    }
                    Err(e) => self.set_notice(true, e.to_string(), cx),
                }
            }
            OpenSourceChoice::ArchiveFile => {
                if self.open_archive_importing {
                    return;
                }
                let Some(ref archive_path) = self.open_archive_path else {
                    self.set_notice(true, tr!("workspaces.archive_select_required"), cx);
                    return;
                };
                let Some(ref insp) = self.open_archive_inspection else {
                    self.set_notice(true, tr!("workspaces.archive_select_required"), cx);
                    return;
                };
                if insp.locked {
                    self.set_notice(true, tr!("workspaces.archive_unlock_required"), cx);
                    return;
                }
                let target = match self.open_archive_target_storage {
                    CreateStorageChoice::Managed => MigrationTarget::Managed,
                    CreateStorageChoice::External => {
                        let Some(ref dir) = self.open_archive_target_dir else {
                            self.set_notice(true, tr!("workspaces.select_folder_required"), cx);
                            return;
                        };
                        MigrationTarget::External(dir.clone())
                    }
                };
                let archive_passphrase = if insp.is_encrypted_envelope {
                    let p = self.open_archive_passphrase.read(cx).value().to_string();
                    if p.is_empty() { None } else { Some(p) }
                } else {
                    None
                };
                let local_secrets_passphrase =
                    if self.open_archive_restore_local && insp.has_local_secrets_backup {
                        let p = self
                            .open_archive_local_secrets_pass
                            .read(cx)
                            .value()
                            .to_string();
                        if p.is_empty() { None } else { Some(p) }
                    } else {
                        None
                    };
                let alias = {
                    let v = self.open_alias.read(cx).value().trim().to_string();
                    if v.is_empty() { None } else { Some(v) }
                };
                let opts = ImportArchiveOptions {
                    archive_path: archive_path.clone(),
                    archive_passphrase,
                    local_secrets_passphrase,
                    target,
                    display_name: alias,
                    color: Some(
                        WORKSPACE_COLORS[self.open_color % WORKSPACE_COLORS.len()].to_string(),
                    ),
                    restore_local_backup: self.open_archive_restore_local,
                    duplicate_strategy: self.open_duplicate_strategy,
                    read_only: self.open_read_only,
                };
                self.open_archive_importing = true;
                self.notice = None;
                cx.notify();
                let this = cx.entity().downgrade();
                let parent = self.parent.clone();
                let wh = window.window_handle();
                workspaces::import_workspace_from_archive(opts, ws, window, cx, move |res, cx| {
                    let _ = wh.update(cx, |_, window, cx| match res {
                        Ok(_) => {
                            if let Some(p) = parent.as_ref().and_then(WeakEntity::upgrade) {
                                p.update(cx, |pv, cx| pv.set_notice(false, tr!("common.done"), cx));
                            }
                            window.close_dialog(cx);
                        }
                        Err(e) => {
                            if let Some(view) = this.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.open_archive_importing = false;
                                    v.set_notice(true, e, cx);
                                });
                            }
                        }
                    });
                });
            }
        }
    }

    fn render_color_row(
        &self,
        id_prefix: &'static str,
        selected: usize,
        is_create: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_2()
            .items_center()
            .children(WORKSPACE_COLORS.iter().enumerate().map(|(ix, hex)| {
                let is_sel = ix == selected % WORKSPACE_COLORS.len();
                let color = parse_hex_color(hex);
                div()
                    .id((id_prefix, ix))
                    .role(Role::Button)
                    .aria_label(format!("Color {hex}"))
                    .size_5()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(color)
                    .when(is_sel, |d| d.border_2().border_color(cx.theme().foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_create {
                            this.create_color = ix;
                        } else {
                            this.open_color = ix;
                        }
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }

    fn render_remote_fields(&self, show_probe_btn: bool, cx: &mut Context<Self>) -> AnyElement {
        let s3_btn = {
            let b = Button::new("wiz-rem-s3")
                .xsmall()
                .label("S3 / OSS / COS / R2 / MinIO")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.remote_backend = RemoteBackendKind::S3;
                    this.remote_probe_result = None;
                    cx.notify();
                }));
            if self.remote_backend == RemoteBackendKind::S3 {
                b.primary()
            } else {
                b.outline()
            }
        };
        let dav_btn = {
            let b = Button::new("wiz-rem-dav")
                .xsmall()
                .label("WebDAV")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.remote_backend = RemoteBackendKind::WebDav;
                    this.remote_probe_result = None;
                    cx.notify();
                }));
            if self.remote_backend == RemoteBackendKind::WebDav {
                b.primary()
            } else {
                b.outline()
            }
        };

        let fields: AnyElement = match self.remote_backend {
            RemoteBackendKind::S3 => v_flex()
                .gap_2()
                .child(form_row(
                    tr!("workspaces.field_s3_provider"),
                    h_flex().gap_1p5().flex_wrap().children(
                        S3ProviderPreset::ALL
                            .iter()
                            .enumerate()
                            .map(|(ix, &preset)| {
                                let active = self.s3_preset == preset;
                                let b = Button::new(("wiz-preset", ix))
                                    .xsmall()
                                    .label(provider_preset_label(preset))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_s3_preset(preset, window, cx);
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
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("workspaces.field_s3_path_style")),
                        )
                        .child(
                            Switch::new("wiz-s3-path-style")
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
            RemoteBackendKind::WebDav => v_flex()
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

        v_flex()
            .gap_2()
            .child(form_row(
                tr!("workspaces.field_sync_backend"),
                h_flex().gap_2().child(s3_btn).child(dav_btn),
                cx,
            ))
            .child(fields)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().child(tr!("workspaces.sync_e2ee")))
                    .child(
                        Switch::new("wiz-rem-e2ee")
                            .small()
                            .accessibility_label(tr!("workspaces.sync_e2ee"))
                            .checked(self.remote_e2ee)
                            .on_click(cx.listener(|this, v, _, cx| {
                                this.remote_e2ee = *v;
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
                        Switch::new("wiz-rem-ro")
                            .small()
                            .accessibility_label(tr!("workspaces.sync_read_only"))
                            .checked(self.remote_read_only)
                            .on_click(cx.listener(|this, v, _, cx| {
                                this.remote_read_only = *v;
                                cx.notify();
                            })),
                    ),
            )
            .when(show_probe_btn, |col| {
                col.child(
                    h_flex().pt_1().justify_end().child(
                        Button::new("wiz-probe-remote")
                            .outline()
                            .small()
                            .disabled(self.remote_probing)
                            .label(if self.remote_probing {
                                tr!("workspaces.sync_probing")
                            } else {
                                tr!("workspaces.sync_probe_action")
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.probe_remote(cx))),
                    ),
                )
            })
            .into_any_element()
    }

    fn render_docs_link_btn(
        id: &'static str,
        label: SharedString,
        slug: &'static str,
    ) -> AnyElement {
        Button::new(id)
            .ghost()
            .xsmall()
            .label(label)
            .on_click(move |_, _, cx| {
                let url = crate::i18n::docs_url(slug, cx);
                cx.open_url(&url);
            })
            .into_any_element()
    }

    fn render_folder_picker_block(
        &self,
        target: CreateDirTarget,
        chosen_dir: Option<&PathBuf>,
        has_existing: bool,
        git_insp: Option<&GitDirInspection>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (btn_id, warn_btn_id) = match target {
            CreateDirTarget::LocalExternal => ("wiz-choose-local-dir", "wiz-local-switch-to-open"),
            CreateDirTarget::SharedFolder => ("wiz-choose-shared-dir", "wiz-shared-switch-to-open"),
            CreateDirTarget::SharedRemoteCache => {
                ("wiz-choose-shared-cache-dir", "wiz-cache-switch-to-open")
            }
        };
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        let chosen = chosen_dir
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tr!("workspaces.no_folder_selected").to_string());

        let preflight_card: Option<AnyElement> = if has_existing {
            None
        } else {
            match (target, chosen_dir, git_insp) {
                (CreateDirTarget::SharedFolder, Some(dir), Some(insp))
                    if self.shared_transport == SharedTransport::GitRepo =>
                {
                    if insp.is_git_repo && !insp.is_non_empty_code_root {
                        let branch = insp.branch.as_deref().unwrap_or("HEAD").to_string();
                        let root_str = insp
                            .repo_root
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| dir.display().to_string());
                        let scope_str: SharedString = match &insp.rel_scope {
                            Some(rel) => tr!(
                                "git_workspace_ui.preflight_scope_subdir",
                                path = format!("./{rel}/")
                            ),
                            None => tr!("git_workspace_ui.preflight_scope_root"),
                        };
                        let remote_str: SharedString = insp
                            .remote_origin
                            .clone()
                            .map(Into::into)
                            .unwrap_or_else(|| tr!("git_workspace_ui.preflight_remote_none"));
                        let title = if self.shared_ext_just_inited {
                            tr!("git_workspace_ui.preflight_git_inited_title")
                        } else {
                            tr!("git_workspace_ui.preflight_git_ready_title")
                        };
                        Some(
                            v_flex()
                                .id("wiz-git-ready-card")
                                .p_2p5()
                                .gap_1p5()
                                .rounded(radius)
                                .border_1()
                                .border_color(cx.theme().success.opacity(0.45))
                                .bg(crate::ui::tint_bg(
                                    cx.theme().success,
                                    0.08,
                                    cx.theme().background,
                                    cx,
                                ))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    Icon::new(IconName::Check)
                                                        .size_3p5()
                                                        .text_color(cx.theme().success),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(cx.theme().success)
                                                        .child(title),
                                                ),
                                        )
                                        .child(
                                            Tag::success().xsmall().child(format!("Git: {branch}")),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .p_2()
                                        .gap_1()
                                        .rounded(radius)
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().background)
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .w(px(108.))
                                                        .flex_none()
                                                        .text_color(muted)
                                                        .child(tr!(
                                                            "git_workspace_ui.preflight_repo_root"
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .font_family(
                                                            cx.theme().mono_font_family.clone(),
                                                        )
                                                        .child(root_str),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .w(px(108.))
                                                        .flex_none()
                                                        .text_color(muted)
                                                        .child(tr!(
                                                            "git_workspace_ui.preflight_scope"
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(scope_str),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .w(px(108.))
                                                        .flex_none()
                                                        .text_color(muted)
                                                        .child(tr!(
                                                            "git_workspace_ui.preflight_remote"
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(remote_str),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("git_workspace_ui.preflight_auto_features")),
                                )
                                .into_any_element(),
                        )
                    } else if insp.is_git_repo && insp.is_non_empty_code_root {
                        let branch = insp.branch.as_deref().unwrap_or("HEAD").to_string();
                        let sample_files = insp.detected_project_entries.join(", ");
                        let effective_preview = self
                            .resolve_effective_shared_git_dir(cx)
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|_| dir.display().to_string());
                        let use_sub = self.shared_use_subdir;
                        Some(
                            v_flex()
                                .id("wiz-git-code-root-card")
                                .p_2p5()
                                .gap_2()
                                .rounded(radius)
                                .border_1()
                                .border_color(cx.theme().warning.opacity(0.55))
                                .bg(crate::ui::tint_bg(
                                    cx.theme().warning,
                                    0.08,
                                    cx.theme().background,
                                    cx,
                                ))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .items_center()
                                                .child(
                                                    Icon::new(IconName::TriangleAlert)
                                                        .size_3p5()
                                                        .text_color(cx.theme().warning),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(cx.theme().warning)
                                                        .child(tr!(
                                                            "git_workspace_ui.preflight_code_root_title"
                                                        )),
                                                ),
                                        )
                                        .child(
                                            Tag::success()
                                                .xsmall()
                                                .child(format!("Git: {branch}")),
                                        ),
                                )
                                .child(div().text_xs().child(tr!(
                                    "git_workspace_ui.preflight_code_root_desc",
                                    files = sample_files
                                )))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .child({
                                            let b = Button::new("wiz-coderoot-use-subdir")
                                                .xsmall()
                                                .label(tr!(
                                                    "git_workspace_ui.preflight_code_root_use_subdir"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shared_use_subdir = true;
                                                    cx.notify();
                                                }));
                                            if use_sub { b.primary() } else { b.outline() }
                                        })
                                        .child({
                                            let b = Button::new("wiz-coderoot-use-root")
                                                .xsmall()
                                                .label(tr!(
                                                    "git_workspace_ui.preflight_code_root_use_root"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shared_use_subdir = false;
                                                    cx.notify();
                                                }));
                                            if !use_sub { b.primary() } else { b.outline() }
                                        }),
                                )
                                .when(use_sub, |card| {
                                    card.child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .w(px(140.))
                                                    .flex_none()
                                                    .child(
                                                        Input::new(&self.shared_subdir_input)
                                                            .small()
                                                            .aria_label(tr!(
                                                                "git_workspace_ui.preflight_subdir_placeholder"
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .child(tr!(
                                                        "git_workspace_ui.preflight_final_path",
                                                        path = effective_preview
                                                    )),
                                            ),
                                    )
                                })
                                .into_any_element(),
                        )
                    } else {
                        let branch_val = {
                            let raw = self
                                .git_init_branch_input
                                .read(cx)
                                .value()
                                .trim()
                                .to_string();
                            if raw.is_empty() {
                                "main".to_string()
                            } else {
                                raw
                            }
                        };
                        Some(
                            v_flex()
                                .id("wiz-non-git-warning-card")
                                .p_2p5()
                                .gap_2()
                                .rounded(radius)
                                .border_1()
                                .border_color(cx.theme().danger.opacity(0.55))
                                .bg(crate::ui::tint_bg(
                                    cx.theme().danger,
                                    0.08,
                                    cx.theme().background,
                                    cx,
                                ))
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            Icon::new(IconName::TriangleAlert)
                                                .size_3p5()
                                                .text_color(cx.theme().danger),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().danger)
                                                .child(tr!(
                                                    "git_workspace_ui.preflight_non_git_title"
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .child(tr!("git_workspace_ui.preflight_non_git_desc")),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div().w(px(124.)).flex_none().child(
                                                Input::new(&self.git_init_branch_input)
                                                    .small()
                                                    .disabled(self.git_init_busy)
                                                    .aria_label(tr!(
                                                        "git_workspace_ui.preflight_init_branch_placeholder"
                                                    )),
                                            ),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Input::new(&self.git_init_remote_input)
                                                    .small()
                                                    .disabled(self.git_init_busy)
                                                    .aria_label(tr!(
                                                        "git_workspace_ui.preflight_init_remote_placeholder"
                                                    )),
                                            ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(
                                            Button::new("wiz-git-init-btn")
                                                .primary()
                                                .xsmall()
                                                .disabled(self.git_init_busy)
                                                .icon(
                                                    Icon::new(gpui_kit::assets::IconName::GitBranch)
                                                        .size_3(),
                                                )
                                                .label(if self.git_init_busy {
                                                    tr!("git_workspace_ui.preflight_init_running")
                                                } else {
                                                    tr!(
                                                        "git_workspace_ui.preflight_init_action",
                                                        branch = branch_val
                                                    )
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.run_git_init_for_shared(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("wiz-switch-sync-folder")
                                                .outline()
                                                .xsmall()
                                                .disabled(self.git_init_busy)
                                                .label(tr!(
                                                    "git_workspace_ui.preflight_switch_sync_folder"
                                                ))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shared_transport =
                                                        SharedTransport::SyncFolder;
                                                    this.notice = None;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("wiz-repick-git-dir")
                                                .ghost()
                                                .xsmall()
                                                .disabled(self.git_init_busy)
                                                .label(tr!(
                                                    "git_workspace_ui.preflight_repick_dir"
                                                ))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.choose_create_external_dir(
                                                        CreateDirTarget::SharedFolder,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                )
                                .into_any_element(),
                        )
                    }
                }
                (CreateDirTarget::SharedFolder, Some(_), Some(insp))
                    if self.shared_transport == SharedTransport::SyncFolder =>
                {
                    if let Some(branch) = insp.branch.clone() {
                        Some(
                            h_flex()
                                .id("wiz-sync-folder-git-hint")
                                .p_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded(radius)
                                .border_1()
                                .border_color(cx.theme().primary.opacity(0.35))
                                .bg(crate::ui::tint_bg(
                                    cx.theme().primary,
                                    0.06,
                                    cx.theme().background,
                                    cx,
                                ))
                                .child(div().flex_1().min_w_0().text_xs().child(tr!(
                                    "git_workspace_ui.preflight_sync_folder_git_hint",
                                    branch = branch
                                )))
                                .child(
                                    Button::new("wiz-sync-upgrade-git")
                                        .outline()
                                        .xsmall()
                                        .label(tr!("git_workspace_ui.preflight_upgrade_to_git"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.shared_transport = SharedTransport::GitRepo;
                                            this.notice = None;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element(),
                        )
                    } else {
                        Some(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("git_workspace_ui.preflight_sync_folder_note"))
                                .into_any_element(),
                        )
                    }
                }
                (CreateDirTarget::LocalExternal, Some(_), Some(insp)) if insp.is_git_repo => {
                    let branch = insp.branch.as_deref().unwrap_or("HEAD").to_string();
                    Some(
                        h_flex()
                            .id("wiz-local-git-upgrade-hint")
                            .p_2()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded(radius)
                            .border_1()
                            .border_color(cx.theme().primary.opacity(0.35))
                            .bg(crate::ui::tint_bg(
                                cx.theme().primary,
                                0.06,
                                cx.theme().background,
                                cx,
                            ))
                            .child(div().flex_1().min_w_0().text_xs().child(tr!(
                                "git_workspace_ui.preflight_local_git_hint",
                                branch = branch
                            )))
                            .child(
                                Button::new("wiz-local-upgrade-git")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("git_workspace_ui.preflight_upgrade_to_git"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.shared_ext_dir = this.local_ext_dir.clone();
                                        this.shared_ext_has_existing = this.local_ext_has_existing;
                                        this.shared_ext_git = this.local_ext_git.clone();
                                        this.shared_use_subdir = this
                                            .shared_ext_git
                                            .as_ref()
                                            .is_some_and(|g| g.is_non_empty_code_root);
                                        this.shared_ext_just_inited = false;
                                        this.create_kind = CreateKind::Shared;
                                        this.shared_transport = SharedTransport::GitRepo;
                                        this.notice = None;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element(),
                    )
                }
                _ => None,
            }
        };

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(muted)
                            .child(chosen),
                    )
                    .child(
                        Button::new(btn_id)
                            .outline()
                            .small()
                            .label(tr!("common.choose"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_create_external_dir(target, window, cx)
                            })),
                    ),
            )
            .when_some(preflight_card, |c, card| c.child(card))
            .when(has_existing, |c| {
                c.child(
                    h_flex()
                        .p_2()
                        .gap_2()
                        .items_center()
                        .justify_between()
                        .rounded(radius)
                        .border_1()
                        .border_color(cx.theme().warning)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(tr!("workspaces.dir_already_has_workspace")),
                        )
                        .child(
                            Button::new(warn_btn_id)
                                .outline()
                                .xsmall()
                                .label(tr!("workspaces.switch_to_open_existing"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.switch_create_dir_to_open(window, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_encryption_radio(
        &self,
        id: (&'static str, usize),
        mode: WorkspaceEncryptionMode,
        title: SharedString,
        desc: SharedString,
        badge: Option<SharedString>,
        selected: bool,
        is_local_tab: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .id(id)
            .role(Role::Button)
            .aria_label(title.clone())
            .p_2p5()
            .gap_2p5()
            .items_start()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(if selected {
                cx.theme().primary
            } else {
                cx.theme().border
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_local_tab {
                    this.local_encryption = mode;
                } else {
                    this.shared_encryption = mode;
                }
                this.notice = None;
                cx.notify();
            }))
            .child(
                div()
                    .mt_0p5()
                    .size_3p5()
                    .flex_none()
                    .rounded_full()
                    .border_2()
                    .border_color(if selected {
                        cx.theme().primary
                    } else {
                        cx.theme().muted_foreground
                    })
                    .when(selected, |d| d.bg(cx.theme().primary)),
            )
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
                                    .child(title),
                            )
                            .when_some(badge, |row, b| row.child(Tag::primary().xsmall().child(b))),
                    )
                    .child(div().text_xs().text_color(muted).child(desc)),
            )
            .into_any_element()
    }

    fn render_create_kind_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let card = |id: &'static str,
                    kind: CreateKind,
                    icon: IconName,
                    title: SharedString,
                    desc: SharedString,
                    badge: Option<SharedString>| {
            let active = self.create_kind == kind;
            v_flex()
                .id(id)
                .role(Role::Tab)
                .aria_label(title.clone())
                .flex_1()
                .min_w_0()
                .p_2p5()
                .gap_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if active {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
                .bg(if active {
                    cx.theme().secondary
                } else {
                    cx.theme().background
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.create_kind = kind;
                    this.notice = None;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(Icon::new(icon).size_3p5().text_color(if active {
                            cx.theme().primary
                        } else {
                            muted
                        }))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .when_some(badge, |row, b| {
                            row.child(Tag::secondary().xsmall().child(b))
                        }),
                )
                .child(div().text_xs().text_color(muted).child(desc))
        };

        h_flex()
            .w_full()
            .gap_2p5()
            .items_stretch()
            .child(card(
                "wiz-create-kind-local",
                CreateKind::Local,
                IconName::Folder,
                tr!("workspaces.create_tab_local"),
                tr!("workspaces.create_tab_local_desc"),
                Some(tr!("workspaces.default_badge")),
            ))
            .child(card(
                "wiz-create-kind-shared",
                CreateKind::Shared,
                IconName::Globe,
                tr!("workspaces.create_tab_shared"),
                tr!("workspaces.create_tab_shared_desc"),
                None,
            ))
            .into_any_element()
    }

    fn render_create_storage_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let app_root_preview = workspaces::handle(cx)
            .map(|h| h.app_root.join("workspaces/<id>").display().to_string())
            .unwrap_or_default();

        match self.create_kind {
            CreateKind::Local => {
                let managed_btn = {
                    let b = Button::new("wiz-store-managed")
                        .small()
                        .label(tr!("workspaces.storage_managed"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.local_storage = CreateStorageChoice::Managed;
                            cx.notify();
                        }));
                    if self.local_storage == CreateStorageChoice::Managed {
                        b.primary()
                    } else {
                        b.outline()
                    }
                };
                let ext_btn = {
                    let b = Button::new("wiz-store-external")
                        .small()
                        .label(tr!("workspaces.storage_external"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.local_storage = CreateStorageChoice::External;
                            cx.notify();
                        }));
                    if self.local_storage == CreateStorageChoice::External {
                        b.primary()
                    } else {
                        b.outline()
                    }
                };
                section_card(tr!("workspaces.wizard_local_storage_section"), cx)
                    .child(form_row(
                        tr!("workspaces.field_storage_location"),
                        h_flex().gap_2().child(managed_btn).child(ext_btn),
                        cx,
                    ))
                    .when(self.local_storage == CreateStorageChoice::Managed, |card| {
                        card.child(div().text_xs().text_color(muted).child(tr!(
                            "workspaces.managed_path_hint",
                            path = app_root_preview.clone()
                        )))
                    })
                    .when(
                        self.local_storage == CreateStorageChoice::External,
                        |card| {
                            card.child(self.render_folder_picker_block(
                                CreateDirTarget::LocalExternal,
                                self.local_ext_dir.as_ref(),
                                self.local_ext_has_existing,
                                self.local_ext_git.as_ref(),
                                cx,
                            ))
                        },
                    )
                    .into_any_element()
            }
            CreateKind::Shared => {
                let git_btn = {
                    let b = Button::new("wiz-shared-git")
                        .small()
                        .icon(Icon::new(gpui_kit::assets::IconName::GitBranch).size_3p5())
                        .label(tr!("git_workspace_ui.transport_git"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shared_transport = SharedTransport::GitRepo;
                            this.notice = None;
                            cx.notify();
                        }));
                    if self.shared_transport == SharedTransport::GitRepo {
                        b.primary()
                    } else {
                        b.outline()
                    }
                };
                let folder_btn = {
                    let b = Button::new("wiz-shared-folder")
                        .small()
                        .icon(Icon::new(IconName::FolderOpen).size_3p5())
                        .label(tr!("git_workspace_ui.transport_folder"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shared_transport = SharedTransport::SyncFolder;
                            this.notice = None;
                            cx.notify();
                        }));
                    if self.shared_transport == SharedTransport::SyncFolder {
                        b.primary()
                    } else {
                        b.outline()
                    }
                };
                let remote_btn = {
                    let b = Button::new("wiz-shared-remote")
                        .small()
                        .icon(Icon::new(IconName::Globe).size_3p5())
                        .label(tr!("git_workspace_ui.transport_remote"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shared_transport = SharedTransport::RemoteStorage;
                            this.notice = None;
                            cx.notify();
                        }));
                    if self.shared_transport == SharedTransport::RemoteStorage {
                        b.primary()
                    } else {
                        b.outline()
                    }
                };
                let transport_desc = match self.shared_transport {
                    SharedTransport::GitRepo => tr!("git_workspace_ui.transport_git_desc"),
                    SharedTransport::SyncFolder => tr!("git_workspace_ui.transport_folder_desc"),
                    SharedTransport::RemoteStorage => tr!("git_workspace_ui.transport_remote_desc"),
                };
                section_card_with_action(
                    tr!("workspaces.wizard_shared_sync_section"),
                    Self::render_docs_link_btn(
                        "wiz-sync-docs-link",
                        tr!("workspaces.learn_sync_docs"),
                        "sync",
                    ),
                    cx,
                )
                .child(form_row(
                    tr!("workspaces.shared_transport_label"),
                    h_flex()
                        .gap_1p5()
                        .flex_wrap()
                        .child(git_btn)
                        .child(folder_btn)
                        .child(remote_btn),
                    cx,
                ))
                .child(div().text_xs().text_color(muted).child(transport_desc))
                .when(
                    matches!(
                        self.shared_transport,
                        SharedTransport::GitRepo | SharedTransport::SyncFolder
                    ),
                    |card| {
                        card.child(self.render_folder_picker_block(
                            CreateDirTarget::SharedFolder,
                            self.shared_ext_dir.as_ref(),
                            self.shared_ext_has_existing,
                            self.shared_ext_git.as_ref(),
                            cx,
                        ))
                    },
                )
                .when(
                    self.shared_transport == SharedTransport::RemoteStorage,
                    |card| {
                        let cache_managed_btn = {
                            let b = Button::new("wiz-sr-managed")
                                .xsmall()
                                .label(tr!("workspaces.storage_managed"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.shared_remote_cache_storage = CreateStorageChoice::Managed;
                                    cx.notify();
                                }));
                            if self.shared_remote_cache_storage == CreateStorageChoice::Managed {
                                b.primary()
                            } else {
                                b.outline()
                            }
                        };
                        let cache_ext_btn = {
                            let b = Button::new("wiz-sr-external")
                                .xsmall()
                                .label(tr!("workspaces.storage_external"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.shared_remote_cache_storage =
                                        CreateStorageChoice::External;
                                    cx.notify();
                                }));
                            if self.shared_remote_cache_storage == CreateStorageChoice::External {
                                b.primary()
                            } else {
                                b.outline()
                            }
                        };
                        card.child(self.render_remote_fields(true, cx))
                            .when_some(self.remote_probe_result.clone(), |c, res| {
                                c.child(match res {
                                    Ok(probe) => Alert::success(
                                        "wiz-create-probe-ok",
                                        tr!("workspaces.sync_test_ok", count = probe.object_count),
                                    ),
                                    Err(err) => Alert::error("wiz-create-probe-err", err),
                                })
                            })
                            .child(form_row(
                                tr!("workspaces.field_local_cache_dir"),
                                h_flex()
                                    .gap_2()
                                    .child(cache_managed_btn)
                                    .child(cache_ext_btn),
                                cx,
                            ))
                            .when(
                                self.shared_remote_cache_storage == CreateStorageChoice::External,
                                |c| {
                                    c.child(self.render_folder_picker_block(
                                        CreateDirTarget::SharedRemoteCache,
                                        self.shared_remote_cache_dir.as_ref(),
                                        self.shared_remote_cache_has_existing,
                                        None,
                                        cx,
                                    ))
                                },
                            )
                    },
                )
                .into_any_element()
            }
        }
    }

    fn render_create_encryption_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let using_os_keychain =
            workspaces::handle(cx).is_some_and(|h| h.keystore.uses_os_keychain());
        let has_identity = workspaces::personal_kem_public_info(cx).is_some();

        let card = section_card_with_action(
            tr!("workspaces.wizard_encryption_section"),
            Self::render_docs_link_btn(
                "wiz-enc-docs-link",
                tr!("workspaces.learn_encryption_docs"),
                "encryption",
            ),
            cx,
        );

        match self.create_kind {
            CreateKind::Local => card
                .child(self.render_encryption_radio(
                    ("wiz-local-enc", 0),
                    WorkspaceEncryptionMode::Plaintext,
                    tr!("workspaces.local_enc_plaintext_label"),
                    tr!("workspaces.local_enc_plaintext_desc"),
                    Some(tr!("workspaces.default_badge")),
                    self.local_encryption == WorkspaceEncryptionMode::Plaintext,
                    true,
                    cx,
                ))
                .child(self.render_encryption_radio(
                    ("wiz-local-enc", 1),
                    WorkspaceEncryptionMode::LocalOnly,
                    encryption_mode_label(WorkspaceEncryptionMode::LocalOnly),
                    tr!("workspaces.local_enc_local_desc"),
                    None,
                    self.local_encryption == WorkspaceEncryptionMode::LocalOnly,
                    true,
                    cx,
                ))
                .when(
                    self.local_encryption == WorkspaceEncryptionMode::Plaintext,
                    |c| {
                        c.child(Alert::info(
                            "wiz-local-plain-note",
                            tr!("workspaces.local_plaintext_note"),
                        ))
                    },
                )
                .when(
                    self.local_encryption == WorkspaceEncryptionMode::LocalOnly,
                    |c| {
                        c.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(if using_os_keychain {
                                    tr!("workspaces.key_storage_os")
                                } else {
                                    tr!("workspaces.key_storage_local")
                                }),
                        )
                    },
                )
                .child(
                    h_flex()
                        .pt_0p5()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("workspaces.local_switch_shared_hint")),
                        )
                        .child(
                            Button::new("wiz-jump-shared-tab")
                                .ghost()
                                .xsmall()
                                .label(tr!("workspaces.create_tab_shared"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.create_kind = CreateKind::Shared;
                                    this.notice = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
            CreateKind::Shared => card
                .children(
                    WorkspaceEncryptionMode::ALL
                        .iter()
                        .enumerate()
                        .map(|(ix, &mode)| {
                            self.render_encryption_radio(
                                ("wiz-enc-mode", ix),
                                mode,
                                encryption_mode_label(mode),
                                encryption_mode_desc(mode),
                                (mode == WorkspaceEncryptionMode::PostQuantumTeam)
                                    .then(|| tr!("workspaces.recommended_badge")),
                                self.shared_encryption == mode,
                                false,
                                cx,
                            )
                        }),
                )
                .when(
                    self.shared_encryption == WorkspaceEncryptionMode::PostQuantumTeam
                        && !has_identity,
                    |c| {
                        c.child(Alert::info(
                            "wiz-pq-autogen",
                            tr!("workspaces.pq_identity_autogen_hint"),
                        ))
                    },
                )
                .when(
                    self.shared_encryption == WorkspaceEncryptionMode::Passphrase,
                    |c| {
                        c.child(form_row(
                            tr!("workspaces.field_passphrase"),
                            Input::new(&self.create_passphrase).small(),
                            cx,
                        ))
                        .child(form_row(
                            tr!("workspaces.field_passphrase_confirm"),
                            Input::new(&self.create_passphrase_confirm).small(),
                            cx,
                        ))
                    },
                )
                .when(
                    self.shared_encryption == WorkspaceEncryptionMode::Plaintext,
                    |c| {
                        c.child(Alert::warning(
                            "wiz-plain-warn",
                            tr!("workspaces.plaintext_warning"),
                        ))
                    },
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(if using_os_keychain {
                            tr!("workspaces.key_storage_os")
                        } else {
                            tr!("workspaces.key_storage_local")
                        }),
                )
                .into_any_element(),
        }
    }

    fn render_create_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let show_admin_name = self.create_kind == CreateKind::Shared
            && self.shared_encryption == WorkspaceEncryptionMode::PostQuantumTeam;

        v_flex()
            .gap_3()
            // 0. Local Workspace vs Shared Workspace sub-tabs
            .child(self.render_create_kind_tabs(cx))
            // 1. Basic Info
            .child(
                section_card(tr!("workspaces.wizard_basic_info"), cx)
                    .child(form_row(
                        tr!("workspaces.field_name"),
                        Input::new(&self.create_name).small(),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_description"),
                        Input::new(&self.create_desc).small(),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_color"),
                        self.render_color_row("wiz-c-color", self.create_color, true, cx),
                        cx,
                    ))
                    .when(show_admin_name, |card| {
                        card.child(form_row(
                            tr!("workspaces.field_creator_label"),
                            Input::new(&self.create_creator).small(),
                            cx,
                        ))
                    }),
            )
            // 2. Storage (Local) or Collaboration & Sync (Shared)
            .child(self.render_create_storage_section(cx))
            // 3. Encryption Mode
            .child(self.render_create_encryption_section(cx))
            .child(
                Checkbox::new("wiz-switch-after")
                    .checked(self.create_switch_after)
                    .label(tr!("workspaces.switch_after_create"))
                    .on_click(cx.listener(|this, v, _, cx| {
                        this.create_switch_after = *v;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_inspection_preview(
        &self,
        insp: &WorkspaceInspection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if matches!(insp.kind, InspectedDirKind::EmptyOrUnknown) {
            let alert_msg = match &insp.git_branch {
                Some(branch) => tr!(
                    "git_workspace_ui.preflight_open_empty_git_hint",
                    branch = branch
                ),
                None => tr!("workspaces.not_a_workspace_dir"),
            };
            return section_card(tr!("workspaces.inspect_preview_title"), cx)
                .child(Alert::warning("wiz-empty-dir", alert_msg))
                .child(
                    h_flex().justify_end().child(
                        Button::new("wiz-empty-to-create")
                            .outline()
                            .small()
                            .label(tr!("workspaces.switch_to_create_here"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.switch_open_dir_to_create(window, cx)
                            })),
                    ),
                )
                .into_any_element();
        }

        let (ws_name, ws_id_text, ws_desc, meta_opt) = match &insp.kind {
            InspectedDirKind::Workspace(meta) => (
                meta.name.clone(),
                meta.id.to_string(),
                meta.description.clone(),
                Some(meta.as_ref()),
            ),
            InspectedDirKind::LegacyData { guessed_name } => (
                guessed_name.clone(),
                tr!("workspaces.legacy_no_id").to_string(),
                String::new(),
                None,
            ),
            InspectedDirKind::EmptyOrUnknown => unreachable!(),
        };

        let policy_alert = match &insp.policy_verification {
            PolicyVerification::Valid => {
                Alert::success("wiz-insp-ok", tr!("workspaces.policy_valid"))
            }
            PolicyVerification::Unsigned => {
                Alert::info("wiz-insp-unsigned", tr!("workspaces.policy_unsigned"))
            }
            PolicyVerification::Invalid(detail) => Alert::error(
                "wiz-insp-bad",
                tr!("workspaces.policy_tampered", detail = detail),
            ),
        };

        let my_kem = workspaces::personal_kem_public_info(cx);
        let pass_val = self.open_passphrase.read(cx).value().to_string();
        let pass_verified = meta_opt.is_some_and(|m| {
            insp.encryption_mode == WorkspaceEncryptionMode::Passphrase
                && !pass_val.is_empty()
                && m.verify_passphrase(&pass_val)
        });

        let mut summary = tr!(
            "workspaces.inspect_stats",
            requests = insp.request_count,
            envs = insp.environment_count,
            folders = insp.folder_count
        )
        .to_string();
        if let Some(ref b) = insp.git_branch {
            summary.push_str(&format!(" · Git: {b}"));
        }

        section_card(tr!("workspaces.inspect_preview_title"), cx)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(ws_name),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("ID: {ws_id_text}")),
                            ),
                    )
                    .when(!ws_desc.is_empty(), |col| {
                        col.child(div().text_xs().text_color(muted).child(ws_desc))
                    })
                    .child(div().text_xs().text_color(muted).child(summary)),
            )
            // Read-only encryption mode & policy verification
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr!("workspaces.inspect_encryption_readonly")),
                    )
                    .child(
                        Tag::secondary()
                            .xsmall()
                            .child(encryption_mode_label(insp.encryption_mode)),
                    )
                    .child(
                        Tag::primary()
                            .xsmall()
                            .child(role_label(insp.user_role)),
                    )
                    .child(if insp.writable {
                        Tag::success()
                            .xsmall()
                            .child(tr!("workspaces.perm_writable"))
                    } else {
                        Tag::warning()
                            .xsmall()
                            .child(tr!("workspaces.perm_readonly_disk"))
                    }),
            )
            .child(policy_alert)
            // Unauthorized member helper: copy public key to send to admin
            .when(
                insp.user_role == UserWorkspaceRole::UnauthorizedMember,
                |card| {
                    card.child(
                        h_flex()
                            .p_2p5()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().warning)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .child(tr!("workspaces.inspect_unauthorized_hint")),
                            )
                            .child(match my_kem.clone() {
                                Some((pub_b64, _)) => Button::new("wiz-copy-my-kem")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("workspaces.copy_public_key"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            pub_b64.clone(),
                                        ));
                                        this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                    }))
                                    .into_any_element(),
                                None => Button::new("wiz-gen-identity")
                                    .outline()
                                    .xsmall()
                                    .label(tr!("workspaces.generate_identity"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        let this = cx.entity().downgrade();
                                        workspaces::initialize_personal_identity(
                                            cx,
                                            move |res, cx| {
                                                if let Some(v) = this.upgrade() {
                                                    v.update(cx, |v, cx| match res {
                                                        Ok(()) => {
                                                            if let Some((pub_b64, _)) =
                                                                workspaces::personal_kem_public_info(
                                                                    cx,
                                                                )
                                                            {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        pub_b64,
                                                                    ),
                                                                );
                                                            }
                                                            v.set_notice(
                                                                false,
                                                                tr!("workspaces.copied_notice"),
                                                                cx,
                                                            );
                                                        }
                                                        Err(e) => v.set_notice(true, e, cx),
                                                    });
                                                }
                                            },
                                        );
                                    }))
                                    .into_any_element(),
                            }),
                    )
                },
            )
            // Passphrase workspace unlock input
            .when(
                insp.encryption_mode == WorkspaceEncryptionMode::Passphrase,
                |card| {
                    card.child(form_row(
                        tr!("workspaces.field_passphrase"),
                        Input::new(&self.open_passphrase).small(),
                        cx,
                    ))
                    .when(!pass_val.is_empty(), |c| {
                        c.child(div().text_xs().text_color(if pass_verified {
                            cx.theme().success
                        } else {
                            cx.theme().danger
                        }).child(if pass_verified {
                            tr!("workspaces.passphrase_verified")
                        } else {
                            tr!("workspaces.passphrase_invalid")
                        }))
                    })
                },
            )
            // Duplicate Workspace ID resolution
            .when_some(insp.duplicate_of.clone(), |card, dup| {
                let relink_sel = self.open_duplicate_strategy == DuplicateStrategy::RelinkExisting;
                card.child(
                    v_flex()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().warning)
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(tr!(
                            "workspaces.duplicate_id_title",
                            name = dup.existing_name,
                            path = dup.existing_path.display().to_string()
                        )))
                        .child(
                            h_flex()
                                .gap_2()
                                .child({
                                    let b = Button::new("wiz-dup-relink")
                                        .xsmall()
                                        .label(tr!("workspaces.duplicate_relink_action"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_duplicate_strategy =
                                                DuplicateStrategy::RelinkExisting;
                                            cx.notify();
                                        }));
                                    if relink_sel { b.primary() } else { b.outline() }
                                })
                                .child({
                                    let b = Button::new("wiz-dup-copy")
                                        .xsmall()
                                        .label(tr!("workspaces.duplicate_copy_action"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_duplicate_strategy =
                                                DuplicateStrategy::OpenAsIndependentCopy;
                                            cx.notify();
                                        }));
                                    if !relink_sel { b.primary() } else { b.outline() }
                                }),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_open_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let local_btn = {
            let b = Button::new("wiz-src-local")
                .small()
                .icon(Icon::new(IconName::FolderOpen).size_3p5())
                .label(tr!("workspaces.open_source_local"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_source = OpenSourceChoice::LocalFolder;
                    this.notice = None;
                    cx.notify();
                }));
            if self.open_source == OpenSourceChoice::LocalFolder {
                b.primary()
            } else {
                b.outline()
            }
        };
        let remote_btn = {
            let b = Button::new("wiz-src-remote")
                .small()
                .icon(Icon::new(IconName::Globe).size_3p5())
                .label(tr!("workspaces.open_source_remote"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_source = OpenSourceChoice::RemoteStorage;
                    this.notice = None;
                    cx.notify();
                }));
            if self.open_source == OpenSourceChoice::RemoteStorage {
                b.primary()
            } else {
                b.outline()
            }
        };

        let archive_btn = {
            let b = Button::new("wiz-src-archive")
                .small()
                .icon(Icon::new(IconName::File).size_3p5())
                .label(tr!("workspaces.open_source_archive"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_source = OpenSourceChoice::ArchiveFile;
                    this.notice = None;
                    cx.notify();
                }));
            if self.open_source == OpenSourceChoice::ArchiveFile {
                b.primary()
            } else {
                b.outline()
            }
        };

        let mut col = v_flex().gap_3().child(
            h_flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(local_btn)
                .child(remote_btn)
                .child(archive_btn),
        );

        match self.open_source {
            OpenSourceChoice::LocalFolder => {
                let chosen = self
                    .open_local_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| tr!("workspaces.no_folder_selected").to_string());
                col = col.child(
                    section_card(tr!("workspaces.open_local_section"), cx).child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(chosen),
                            )
                            .child(
                                Button::new("wiz-choose-open-dir")
                                    .primary()
                                    .small()
                                    .label(tr!("common.choose"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_open_local_dir(window, cx)
                                    })),
                            ),
                    ),
                );
                if let Some(ref insp) = self.open_local_inspection {
                    col = col.child(self.render_inspection_preview(insp, cx));
                    if !matches!(insp.kind, InspectedDirKind::EmptyOrUnknown) {
                        let forced_ro = !insp.writable;
                        col = col.child(
                            section_card(tr!("workspaces.open_local_display_section"), cx)
                                .child(form_row(
                                    tr!("workspaces.field_local_alias"),
                                    Input::new(&self.open_alias).small(),
                                    cx,
                                ))
                                .child(form_row(
                                    tr!("workspaces.field_color"),
                                    self.render_color_row(
                                        "wiz-o-color",
                                        self.open_color,
                                        false,
                                        cx,
                                    ),
                                    cx,
                                ))
                                .child(
                                    Checkbox::new("wiz-open-ro")
                                        .checked(self.open_read_only || forced_ro)
                                        .disabled(forced_ro)
                                        .label(tr!("workspaces.open_as_readonly"))
                                        .on_click(cx.listener(|this, v, _, cx| {
                                            this.open_read_only = *v;
                                            cx.notify();
                                        })),
                                ),
                        );
                    }
                }
            }
            OpenSourceChoice::RemoteStorage => {
                let pub_id = workspaces::handle(cx)
                    .map(|h| h.public_identity.clone())
                    .unwrap_or_default();
                col = col
                    .child(
                        section_card(tr!("workspaces.open_remote_section"), cx)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("workspaces.sync_paste_template_hint")),
                                    )
                                    .child(
                                        Button::new("wiz-paste-tpl")
                                            .outline()
                                            .xsmall()
                                            .label(tr!("workspaces.sync_paste_template"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.paste_sync_template(window, cx)
                                            })),
                                    ),
                            )
                            .child(self.render_remote_fields(true, cx))
                            .child(form_row(
                                tr!("workspaces.field_passphrase_optional"),
                                Input::new(&self.open_passphrase).small(),
                                cx,
                            )),
                    )
                    .when_some(self.remote_probe_result.clone(), |c, res| {
                        c.child(match res {
                            Ok(probe) => {
                                let mut card =
                                    section_card(tr!("workspaces.inspect_preview_title"), cx)
                                        .child(Alert::success(
                                            "wiz-rem-probe-ok",
                                            tr!(
                                                "workspaces.sync_probe_summary",
                                                objects = probe.object_count,
                                                requests = probe.request_count,
                                                envs = probe.environment_count,
                                                folders = probe.folder_count
                                            ),
                                        ));
                                if probe.e2ee_locked {
                                    let msg = match probe.e2ee_kind {
                                        RemoteE2eeKind::Passphrase => {
                                            tr!("workspaces.remote_e2ee_passphrase_needed")
                                        }
                                        _ => tr!("workspaces.remote_e2ee_pq_unauthorized"),
                                    };
                                    card = card.child(Alert::error("wiz-rem-e2ee-locked", msg));
                                } else if let Some(ref meta) = probe.meta {
                                    let enc_mode = meta.security_policy.effective_encryption_mode();
                                    let role = meta.role_for_identity(&pub_id);
                                    let verif = meta.verify_policy();
                                    card = card
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .flex_wrap()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(meta.name.clone()),
                                                )
                                                .child(
                                                    Tag::secondary()
                                                        .xsmall()
                                                        .child(encryption_mode_label(enc_mode)),
                                                )
                                                .child(
                                                    Tag::primary().xsmall().child(role_label(role)),
                                                ),
                                        )
                                        .child(match verif {
                                            PolicyVerification::Valid => Alert::success(
                                                "wiz-rem-pol-ok",
                                                tr!("workspaces.policy_valid"),
                                            ),
                                            PolicyVerification::Unsigned => Alert::info(
                                                "wiz-rem-pol-u",
                                                tr!("workspaces.policy_unsigned"),
                                            ),
                                            PolicyVerification::Invalid(d) => Alert::error(
                                                "wiz-rem-pol-bad",
                                                tr!("workspaces.policy_tampered", detail = d),
                                            ),
                                        });
                                }
                                card.into_any_element()
                            }
                            Err(err) => Alert::error("wiz-rem-probe-err", err).into_any_element(),
                        })
                    })
                    .child(
                        section_card(tr!("workspaces.open_local_display_section"), cx)
                            .child(form_row(
                                tr!("workspaces.field_local_alias"),
                                Input::new(&self.open_alias).small(),
                                cx,
                            ))
                            .child(form_row(
                                tr!("workspaces.field_color"),
                                self.render_color_row("wiz-r-color", self.open_color, false, cx),
                                cx,
                            ))
                            .child(form_row(
                                tr!("workspaces.field_local_cache_dir"),
                                h_flex()
                                    .gap_2()
                                    .child({
                                        let b = Button::new("wiz-rl-managed")
                                            .xsmall()
                                            .label(tr!("workspaces.storage_managed"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.remote_local_storage =
                                                    CreateStorageChoice::Managed;
                                                cx.notify();
                                            }));
                                        if self.remote_local_storage == CreateStorageChoice::Managed
                                        {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("wiz-rl-ext")
                                            .xsmall()
                                            .label(tr!("workspaces.storage_external"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.remote_local_storage =
                                                    CreateStorageChoice::External;
                                                this.choose_remote_local_dir(window, cx);
                                            }));
                                        if self.remote_local_storage
                                            == CreateStorageChoice::External
                                        {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    }),
                                cx,
                            ))
                            .when_some(
                                (self.remote_local_storage == CreateStorageChoice::External)
                                    .then(|| self.remote_local_dir.clone())
                                    .flatten(),
                                |card, path| {
                                    card.child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(path.display().to_string()),
                                    )
                                },
                            ),
                    );
            }
            OpenSourceChoice::ArchiveFile => {
                let chosen = self
                    .open_archive_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| tr!("workspaces.archive_no_file").to_string());
                col = col.child(
                    section_card(tr!("workspaces.archive_file_section"), cx).child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(chosen),
                            )
                            .child(
                                Button::new("wiz-choose-archive")
                                    .primary()
                                    .small()
                                    .label(tr!("common.choose_file"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_open_archive_file(window, cx)
                                    })),
                            ),
                    ),
                );
                if self.open_archive_inspecting {
                    col = col.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("workspaces.archive_inspecting")),
                    );
                } else if let Some(ref insp) = self.open_archive_inspection {
                    if insp.locked {
                        col = col.child(
                            section_card(tr!("workspaces.archive_unlock_section"), cx)
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("workspaces.archive_encrypted_hint")),
                                )
                                .child(form_row(
                                    tr!("workspaces.field_passphrase"),
                                    Input::new(&self.open_archive_passphrase).small(),
                                    cx,
                                ))
                                .child(
                                    h_flex().justify_end().child(
                                        Button::new("wiz-unlock-archive")
                                            .primary()
                                            .small()
                                            .label(tr!("workspaces.archive_unlock_action"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let pass = this
                                                    .open_archive_passphrase
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                if pass.is_empty() {
                                                    this.set_notice(
                                                        true,
                                                        tr!("workspaces.passphrase_required"),
                                                        cx,
                                                    );
                                                    return;
                                                }
                                                this.inspect_selected_archive(
                                                    Some(pass),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                                ),
                        );
                    } else {
                        let dup = insp.duplicate_of.clone();
                        let ext_target = self
                            .open_archive_target_dir
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| tr!("workspaces.no_folder_selected").to_string());
                        col = col
                            .child(
                                section_card(tr!("workspaces.inspect_preview_title"), cx)
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(insp.workspace_name.clone()),
                                            )
                                            .child(
                                                Tag::secondary()
                                                    .xsmall()
                                                    .child(encryption_mode_label(insp.encryption_mode)),
                                            )
                                            .when(insp.has_shared_secrets, |r| {
                                                r.child(
                                                    Tag::info()
                                                        .xsmall()
                                                        .child(tr!("workspaces.team_secret_title")),
                                                )
                                            })
                                            .when(insp.has_local_backup, |r| {
                                                r.child(
                                                    Tag::secondary()
                                                        .xsmall()
                                                        .child(tr!("workspaces.archive_has_local_backup")),
                                                )
                                            }),
                                    )
                                    .child(div().text_xs().text_color(muted).child(tr!(
                                        "workspaces.inspect_stats",
                                        requests = insp.request_count,
                                        envs = insp.environment_count,
                                        folders = insp.folder_count
                                    ))),
                            )
                            .when_some(dup, |col2, d| {
                                let copy_sel = self.open_duplicate_strategy
                                    == DuplicateStrategy::OpenAsIndependentCopy;
                                col2.child(
                                    section_card(
                                        tr!(
                                            "workspaces.duplicate_id_title",
                                            name = d.existing_name,
                                            path = d.existing_path.display().to_string()
                                        ),
                                        cx,
                                    )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .child({
                                                    let b = Button::new("wiz-arc-dup-copy")
                                                        .xsmall()
                                                        .label(tr!("workspaces.duplicate_copy_action"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.open_duplicate_strategy =
                                                                DuplicateStrategy::OpenAsIndependentCopy;
                                                            cx.notify();
                                                        }));
                                                    if copy_sel { b.primary() } else { b.outline() }
                                                })
                                                .child({
                                                    let b = Button::new("wiz-arc-dup-relink")
                                                        .xsmall()
                                                        .label(tr!("workspaces.duplicate_relink_action"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.open_duplicate_strategy =
                                                                DuplicateStrategy::RelinkExisting;
                                                            cx.notify();
                                                        }));
                                                    if !copy_sel { b.primary() } else { b.outline() }
                                                }),
                                        ),
                                )
                            })
                            .child(
                                section_card(tr!("workspaces.archive_destination_section"), cx)
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child({
                                                let b = Button::new("wiz-arc-dst-managed")
                                                    .xsmall()
                                                    .label(tr!("workspaces.storage_managed"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.open_archive_target_storage =
                                                            CreateStorageChoice::Managed;
                                                        cx.notify();
                                                    }));
                                                if self.open_archive_target_storage
                                                    == CreateStorageChoice::Managed
                                                {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            })
                                            .child({
                                                let b = Button::new("wiz-arc-dst-ext")
                                                    .xsmall()
                                                    .label(tr!("workspaces.storage_external"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.open_archive_target_storage =
                                                            CreateStorageChoice::External;
                                                        if this.open_archive_target_dir.is_none() {
                                                            this.choose_archive_target_dir(
                                                                window, cx,
                                                            );
                                                        } else {
                                                            cx.notify();
                                                        }
                                                    }));
                                                if self.open_archive_target_storage
                                                    == CreateStorageChoice::External
                                                {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            }),
                                    )
                                    .when(
                                        self.open_archive_target_storage
                                            == CreateStorageChoice::External,
                                        |card| {
                                            card.child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(ext_target),
                                                    )
                                                    .child(
                                                        Button::new("wiz-arc-choose-dir")
                                                            .outline()
                                                            .xsmall()
                                                            .label(tr!("common.choose"))
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.choose_archive_target_dir(
                                                                        window, cx,
                                                                    )
                                                                },
                                                            )),
                                                    ),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                section_card(tr!("workspaces.open_local_display_section"), cx)
                                    .child(form_row(
                                        tr!("workspaces.field_local_alias"),
                                        Input::new(&self.open_alias).small(),
                                        cx,
                                    ))
                                    .child(form_row(
                                        tr!("workspaces.field_color"),
                                        self.render_color_row(
                                            "wiz-arc-color",
                                            self.open_color,
                                            false,
                                            cx,
                                        ),
                                        cx,
                                    ))
                                    .child(
                                        Checkbox::new("wiz-arc-ro")
                                            .checked(self.open_read_only)
                                            .label(tr!("workspaces.open_as_readonly"))
                                            .on_click(cx.listener(|this, v, _, cx| {
                                                this.open_read_only = *v;
                                                cx.notify();
                                            })),
                                    )
                                    .when(insp.has_local_backup, |card| {
                                        card.child(
                                            Checkbox::new("wiz-arc-restore-local")
                                                .checked(self.open_archive_restore_local)
                                                .label(tr!("workspaces.archive_restore_local_backup"))
                                                .on_click(cx.listener(|this, v, _, cx| {
                                                    this.open_archive_restore_local = *v;
                                                    cx.notify();
                                                })),
                                        )
                                        .when(
                                            self.open_archive_restore_local
                                                && insp.has_local_secrets_backup,
                                            |card2| {
                                                card2.child(form_row(
                                                    tr!("workspaces.export_local_secrets_pass"),
                                                    Input::new(&self.open_archive_local_secrets_pass)
                                                        .small(),
                                                    cx,
                                                ))
                                            },
                                        )
                                    }),
                            );
                    }
                }
            }
        }

        col.into_any_element()
    }
}

impl Render for WorkspaceWizardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let create_tab = {
            let b = Button::new("wiz-mode-create")
                .small()
                .label(tr!("workspaces.wizard_tab_create"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = WizardMode::Create;
                    this.notice = None;
                    cx.notify();
                }));
            if self.mode == WizardMode::Create {
                b.primary()
            } else {
                b.outline()
            }
        };
        let open_tab = {
            let b = Button::new("wiz-mode-open")
                .small()
                .label(tr!("workspaces.wizard_tab_open"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mode = WizardMode::OpenExisting;
                    this.notice = None;
                    cx.notify();
                }));
            if self.mode == WizardMode::OpenExisting {
                b.primary()
            } else {
                b.outline()
            }
        };

        let body = match self.mode {
            WizardMode::Create => self.render_create_body(cx),
            WizardMode::OpenExisting => self.render_open_body(cx),
        };

        let submit_label = match (self.mode, self.open_source) {
            (WizardMode::Create, _) => tr!("workspaces.wizard_submit_create"),
            (WizardMode::OpenExisting, OpenSourceChoice::LocalFolder) => {
                tr!("workspaces.wizard_submit_open")
            }
            (WizardMode::OpenExisting, OpenSourceChoice::RemoteStorage) => {
                tr!("workspaces.wizard_submit_pull_open")
            }
            (WizardMode::OpenExisting, OpenSourceChoice::ArchiveFile) => {
                tr!("workspaces.wizard_submit_import_archive")
            }
        };

        v_flex()
            .id("workspace-wizard-modal")
            .role(Role::Group)
            .aria_label(tr!("workspaces.wizard_create_title"))
            .h(px(WIZARD_HEIGHT))
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .pb_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(create_tab)
                    .child(open_tab),
            )
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("wiz-notice-err", msg)
                } else {
                    Alert::info("wiz-notice-ok", msg)
                })
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .pr_2()
                    .overflow_y_scrollbar()
                    .child(body),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("wiz-cancel")
                            .outline()
                            .small()
                            .label(tr!("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("wiz-submit")
                            .primary()
                            .small()
                            .disabled(
                                self.is_git_create_blocked()
                                    || (self.mode == WizardMode::OpenExisting
                                        && self.open_source == OpenSourceChoice::ArchiveFile
                                        && self.open_archive_importing),
                            )
                            .label(submit_label)
                            .on_click(cx.listener(|this, _, window, cx| match this.mode {
                                WizardMode::Create => this.submit_create(window, cx),
                                WizardMode::OpenExisting => this.submit_open(window, cx),
                            })),
                    ),
            )
    }
}
