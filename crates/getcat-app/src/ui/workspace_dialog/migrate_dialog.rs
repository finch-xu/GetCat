//! Guided 3-step Workspace Directory Migration Wizard.
//!
//! Supports migrating any workspace (`LegacyRoot`, `Managed`, or `External`) to a Git repository
//! folder, another external folder, or back to app-managed storage — while simultaneously
//! configuring encryption, normalizing legacy files, stripping/promoting secrets, and running
//! a Leak Guard scan.

use std::path::PathBuf;

use getcat_core::model::Ulid;
use getcat_core::workspace::git;
use getcat_core::workspace::{
    InitialRecipient, MigrationMode, MigrationOptions, MigrationPreflight, MigrationReport,
    MigrationTarget, RecipientRole, SecretMigrationPolicy, WorkspaceEncryptionMode,
    WorkspaceStorage,
};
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
    ParentElement, PathPromptOptions, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled, WeakEntity, Window, div, px,
};

use crate::i18n::{Locale, tr};
use crate::state::workspace::Workspace;
use crate::state::workspaces::{self, VaultUnlockState};

use super::{
    WorkspacesDialogView, encryption_mode_desc, encryption_mode_label, form_row, section_card,
};

const MIGRATE_DIALOG_WIDTH: f32 = 680.;
const MIGRATE_DIALOG_HEIGHT: f32 = 560.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrateStep {
    Target = 0,
    Encryption = 1,
    Review = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    External,
    Managed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretChoice {
    KeepLocalOnly,
    PromoteToTeam,
    KeepPlaintext,
}

pub(in crate::ui) fn open_migrate_workspace_dialog(
    target_id: Ulid,
    parent: Option<WeakEntity<WorkspacesDialogView>>,
    host: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| MigrateWorkspaceDialogView::new(target_id, parent, host, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("workspaces.migrate_title"))
            .w(px(MIGRATE_DIALOG_WIDTH))
            .close_button(true)
            .keyboard(true)
            .overlay_closable(false)
            .child(view.clone())
    });
}

struct MigrateWorkspaceDialogView {
    target_id: Ulid,
    parent: Option<WeakEntity<WorkspacesDialogView>>,
    host: WeakEntity<Workspace>,

    step: MigrateStep,
    source_name: String,
    source_storage: WorkspaceStorage,
    source_path: String,
    source_is_default: bool,
    current_encryption_mode: WorkspaceEncryptionMode,
    vaults_locked: bool,

    // Step 1: Target & Mode
    target_kind: TargetKind,
    external_dir: Option<PathBuf>,
    subdir_input: Entity<InputState>,
    git_init_branch_input: Entity<InputState>,
    git_init_remote_input: Entity<InputState>,
    git_init_busy: bool,
    mode: MigrationMode,
    clone_name: Entity<InputState>,
    enable_git_watch: bool,
    write_gitignore: bool,
    cleanup_source_managed: bool,
    preflight_busy: bool,
    preflight: Option<MigrationPreflight>,

    // Step 2: Encryption & Secrets
    encryption_mode: WorkspaceEncryptionMode,
    encryption_touched: bool,
    creator_label: Entity<InputState>,
    passphrase: Entity<InputState>,
    passphrase_confirm: Entity<InputState>,
    initial_recipients: Vec<InitialRecipient>,
    rcpt_label: Entity<InputState>,
    rcpt_key: Entity<InputState>,
    rcpt_is_ci: bool,
    secret_choice: SecretChoice,
    include_existing_local_secrets: bool,
    allowed_hosts: Entity<InputState>,

    // Step 3 & completion
    migrate_busy: bool,
    report: Option<MigrationReport>,
    notice: Option<(bool, SharedString)>,
}

impl MigrateWorkspaceDialogView {
    fn new(
        target_id: Ulid,
        parent: Option<WeakEntity<WorkspacesDialogView>>,
        host: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let info = workspaces::inspect_entry_detail(cx, target_id);
        let source_name = info
            .as_ref()
            .map(|i| i.snapshot.entry.name.clone())
            .unwrap_or_else(|| "Workspace".into());
        let source_storage = info
            .as_ref()
            .map(|i| i.snapshot.entry.storage.clone())
            .unwrap_or(WorkspaceStorage::Managed);
        let source_path = info
            .as_ref()
            .map(|i| i.snapshot.shared_root.display().to_string())
            .unwrap_or_default();
        let source_is_default = info
            .as_ref()
            .is_some_and(|i| i.snapshot.entry.is_default_workspace());
        let current_encryption_mode = info
            .as_ref()
            .map(|i| i.snapshot.encryption_mode)
            .unwrap_or(WorkspaceEncryptionMode::LocalOnly);
        let vaults_locked = info.as_ref().is_some_and(|i| {
            i.local_vault_state == VaultUnlockState::Locked
                || i.team_vault_state == VaultUnlockState::Locked
        });

        let subdir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("workspaces.migrate_subdir_placeholder"));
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
        let clone_name = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(tr!("workspaces.name_placeholder"));
            s.set_value(format!("{source_name} (Copy)"), window, cx);
            s
        });
        let creator_label = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr!("workspaces.creator_label_placeholder"));
            s.set_value("admin".to_string(), window, cx);
            s
        });
        let passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_placeholder"))
                .masked(true)
        });
        let passphrase_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("workspaces.passphrase_confirm_placeholder"))
                .masked(true)
        });
        let rcpt_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.recipient_label_placeholder"))
        });
        let rcpt_key = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.recipient_key_placeholder"))
        });
        let allowed_hosts = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("workspaces.allowed_hosts_placeholder"))
        });

        cx.observe_global_in::<Locale>(window, |this, window, cx| {
            for (input, key) in [
                (&this.subdir_input, "workspaces.migrate_subdir_placeholder"),
                (
                    &this.git_init_branch_input,
                    "git_workspace_ui.preflight_init_branch_placeholder",
                ),
                (
                    &this.git_init_remote_input,
                    "git_workspace_ui.preflight_init_remote_placeholder",
                ),
                (&this.clone_name, "workspaces.name_placeholder"),
                (&this.creator_label, "workspaces.creator_label_placeholder"),
                (&this.passphrase, "workspaces.passphrase_placeholder"),
                (
                    &this.passphrase_confirm,
                    "workspaces.passphrase_confirm_placeholder",
                ),
                (&this.rcpt_label, "workspaces.recipient_label_placeholder"),
                (&this.rcpt_key, "workspaces.recipient_key_placeholder"),
                (&this.allowed_hosts, "workspaces.allowed_hosts_placeholder"),
            ] {
                input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        })
        .detach();

        let secret_choice = if current_encryption_mode.supports_team_secrets() {
            SecretChoice::PromoteToTeam
        } else if current_encryption_mode.strips_shared_secrets() {
            SecretChoice::KeepLocalOnly
        } else {
            SecretChoice::KeepPlaintext
        };

        Self {
            target_id,
            parent,
            host,
            step: MigrateStep::Target,
            source_name,
            source_storage,
            source_path,
            source_is_default,
            current_encryption_mode,
            vaults_locked,
            target_kind: TargetKind::External,
            external_dir: None,
            subdir_input,
            git_init_branch_input,
            git_init_remote_input,
            git_init_busy: false,
            mode: MigrationMode::MoveAndSwitch,
            clone_name,
            enable_git_watch: true,
            write_gitignore: true,
            cleanup_source_managed: false,
            preflight_busy: false,
            preflight: None,
            encryption_mode: current_encryption_mode,
            encryption_touched: false,
            creator_label,
            passphrase,
            passphrase_confirm,
            initial_recipients: Vec::new(),
            rcpt_label,
            rcpt_key,
            rcpt_is_ci: false,
            secret_choice,
            include_existing_local_secrets: false,
            allowed_hosts,
            migrate_busy: false,
            report: None,
            notice: None,
        }
    }

    fn current_target(&self) -> Option<MigrationTarget> {
        match self.target_kind {
            TargetKind::External => self.external_dir.clone().map(MigrationTarget::External),
            TargetKind::Managed => Some(MigrationTarget::Managed),
        }
    }

    fn run_preflight(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.current_target() else {
            self.preflight = None;
            return;
        };
        let Some(ws) = self.host.upgrade() else {
            return;
        };
        self.preflight_busy = true;
        self.notice = None;
        let this = cx.entity().downgrade();
        workspaces::preflight_workspace_migration(
            self.target_id,
            target,
            ws,
            cx,
            move |res, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.preflight_busy = false;
                        match res {
                            Ok(pf) => {
                                if !v.encryption_touched {
                                    if pf.is_git_repo
                                        && matches!(
                                            v.current_encryption_mode,
                                            WorkspaceEncryptionMode::Plaintext
                                                | WorkspaceEncryptionMode::LocalOnly
                                        )
                                    {
                                        v.encryption_mode =
                                            WorkspaceEncryptionMode::PostQuantumTeam;
                                        v.secret_choice = SecretChoice::KeepLocalOnly;
                                    } else {
                                        v.encryption_mode = v.current_encryption_mode;
                                    }
                                }
                                v.preflight = Some(pf);
                            }
                            Err(e) => {
                                v.preflight = None;
                                v.notice = Some((true, e.into()));
                            }
                        }
                        cx.notify();
                    });
                }
            },
        );
    }

    fn choose_external_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                        v.target_kind = TargetKind::External;
                        v.external_dir = Some(path);
                        v.run_preflight(cx);
                    });
                }
            });
        })
        .detach();
    }

    fn apply_git_subdir(&mut self, cx: &mut Context<Self>) {
        let Some(ref pf) = self.preflight else {
            return;
        };
        let Some(ref git_root) = pf.git_root else {
            return;
        };
        let raw_sub = self.subdir_input.read(cx).value().trim().to_string();
        let sub = if raw_sub.is_empty() {
            ".getcat".to_string()
        } else {
            raw_sub
        };
        let clean = sub.trim_start_matches(['/', '\\']);
        if clean.is_empty() || clean.contains("..") {
            self.notice = Some((true, tr!("workspaces.migrate_invalid_subdir")));
            cx.notify();
            return;
        }
        self.external_dir = Some(git_root.join(clean));
        self.run_preflight(cx);
    }

    fn init_git_in_target_dir(&mut self, cx: &mut Context<Self>) {
        if self.git_init_busy {
            return;
        }
        let Some(dir) = self.external_dir.clone() else {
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
            let fallback_is_git = res.is_err() && git::inspect_git_dir(&dir_for_task).is_git_repo;
            (res, fallback_is_git)
        });
        cx.spawn(async move |this, cx| {
            let (res, fallback_is_git) = bg.await;
            let _ = this.update(cx, |v, cx| {
                v.git_init_busy = false;
                if v.external_dir.as_ref() != Some(&dir) {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(insp) => {
                        let resolved_branch = insp.branch.unwrap_or(branch);
                        v.notice = Some((
                            false,
                            tr!(
                                "git_workspace_ui.preflight_init_done",
                                branch = resolved_branch
                            ),
                        ));
                        v.run_preflight(cx);
                    }
                    Err(err) => {
                        v.notice = Some((true, crate::state::workspace::format_git_error(&err)));
                        if fallback_is_git {
                            v.run_preflight(cx);
                        } else {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn validate_step1(&self) -> Result<(), SharedString> {
        if self.target_kind == TargetKind::External && self.external_dir.is_none() {
            return Err(tr!("workspaces.select_folder_required"));
        }
        if self.target_kind == TargetKind::Managed
            && self.mode == MigrationMode::MoveAndSwitch
            && matches!(self.source_storage, WorkspaceStorage::Managed)
        {
            return Err(tr!("workspaces.migrate_already_managed"));
        }
        let Some(ref pf) = self.preflight else {
            return Err(tr!("workspaces.migrate_preflight_pending"));
        };
        if pf.overlapping {
            return Err(tr!("workspaces.migrate_err_overlapping"));
        }
        if pf.target_has_workspace_data {
            return Err(tr!("workspaces.migrate_err_not_empty"));
        }
        if !pf.target_writable {
            return Err(tr!("workspaces.migrate_err_not_writable"));
        }
        Ok(())
    }

    fn validate_step2(&self, cx: &App) -> Result<(), SharedString> {
        if self.encryption_mode == WorkspaceEncryptionMode::Passphrase {
            let p1 = self.passphrase.read(cx).value().to_string();
            let p2 = self.passphrase_confirm.read(cx).value().to_string();
            if p1.is_empty() {
                return Err(tr!("workspaces.passphrase_required"));
            }
            if p1 != p2 {
                return Err(tr!("workspaces.passphrase_mismatch"));
            }
        }
        if self.mode == MigrationMode::CloneAsNew
            && self.clone_name.read(cx).value().trim().is_empty()
        {
            return Err(tr!("workspaces.name_required"));
        }
        Ok(())
    }

    fn submit_migration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.migrate_busy {
            return;
        }
        if let Err(msg) = self.validate_step1().and_then(|()| self.validate_step2(cx)) {
            self.notice = Some((true, msg));
            cx.notify();
            return;
        }
        let Some(target) = self.current_target() else {
            return;
        };
        let Some(ws) = self.host.upgrade() else {
            return;
        };

        let hosts: Vec<String> = self
            .allowed_hosts
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let secret_policy = match self.secret_choice {
            SecretChoice::KeepLocalOnly => SecretMigrationPolicy::KeepLocalOnly,
            SecretChoice::PromoteToTeam => {
                if self.encryption_mode.supports_team_secrets() {
                    SecretMigrationPolicy::PromoteToTeamSecrets {
                        allowed_hosts: hosts,
                        include_existing_local_secrets: self.include_existing_local_secrets,
                    }
                } else {
                    SecretMigrationPolicy::KeepLocalOnly
                }
            }
            SecretChoice::KeepPlaintext => {
                if self.encryption_mode.strips_shared_secrets() {
                    SecretMigrationPolicy::KeepLocalOnly
                } else {
                    SecretMigrationPolicy::KeepPlaintext
                }
            }
        };

        let passphrase = if self.encryption_mode == WorkspaceEncryptionMode::Passphrase {
            Some(self.passphrase.read(cx).value().to_string())
        } else {
            None
        };
        let new_name = if self.mode == MigrationMode::CloneAsNew {
            Some(self.clone_name.read(cx).value().trim().to_string())
        } else {
            None
        };
        let creator_label = {
            let v = self.creator_label.read(cx).value().trim().to_string();
            if v.is_empty() { "admin".to_string() } else { v }
        };

        let opts = MigrationOptions {
            target,
            mode: self.mode,
            target_encryption_mode: self.encryption_mode,
            creator_label,
            passphrase,
            initial_recipients: self.initial_recipients.clone(),
            secret_policy,
            enable_git_watch: self.enable_git_watch,
            write_gitignore: self.write_gitignore,
            cleanup_source_managed: self.cleanup_source_managed,
            new_name,
        };

        self.migrate_busy = true;
        self.notice = None;
        cx.notify();

        let this = cx.entity().downgrade();
        let parent = self.parent.clone();
        workspaces::migrate_workspace_with_options(
            self.target_id,
            opts,
            ws,
            window,
            cx,
            move |res, cx| {
                if let Some(view) = this.upgrade() {
                    view.update(cx, |v, cx| {
                        v.migrate_busy = false;
                        match res {
                            Ok(report) => {
                                v.report = Some(report);
                                v.notice = None;
                                if let Some(p) = parent.as_ref().and_then(WeakEntity::upgrade) {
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
    }

    fn render_stepper(&self, cx: &mut Context<Self>) -> AnyElement {
        let steps = [
            (MigrateStep::Target, tr!("workspaces.migrate_step_target")),
            (
                MigrateStep::Encryption,
                tr!("workspaces.migrate_step_encryption"),
            ),
            (MigrateStep::Review, tr!("workspaces.migrate_step_review")),
        ];
        h_flex()
            .gap_2()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(steps.into_iter().enumerate().map(|(ix, (step, label))| {
                let active = self.step == step;
                let completed = (step as usize) < (self.step as usize) || self.report.is_some();
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .px_2p5()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .bg(if active {
                        cx.theme().primary.opacity(0.12)
                    } else {
                        cx.theme().background
                    })
                    .border_1()
                    .border_color(if active {
                        cx.theme().primary
                    } else {
                        cx.theme().border
                    })
                    .child(Tag::secondary().xsmall().child(if completed {
                        "✓".to_string()
                    } else {
                        format!("{}", ix + 1)
                    }))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(label),
                    )
            }))
            .into_any_element()
    }

    fn render_step1(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let can_move_to_managed = !matches!(self.source_storage, WorkspaceStorage::Managed)
            || self.mode == MigrationMode::CloneAsNew;
        let can_cleanup_managed = matches!(self.source_storage, WorkspaceStorage::Managed)
            && !self.source_is_default
            && self.mode == MigrationMode::MoveAndSwitch;

        let chosen_path = self
            .external_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tr!("workspaces.no_folder_selected").to_string());

        v_flex()
            .gap_3()
            .child(
                section_card(tr!("workspaces.migrate_source_card"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(self.source_name.clone()),
                            )
                            .child(Tag::secondary().xsmall().child(match &self.source_storage {
                                WorkspaceStorage::LegacyRoot => tr!("workspaces.storage_legacy"),
                                WorkspaceStorage::Managed => tr!("workspaces.storage_managed"),
                                WorkspaceStorage::External { .. } => {
                                    tr!("workspaces.storage_external")
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .font_family(cx.theme().mono_font_family.clone())
                            .truncate()
                            .child(self.source_path.clone()),
                    ),
            )
            .child(
                section_card(tr!("workspaces.migrate_target_card"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child({
                                let b = Button::new("ws-mig-target-ext")
                                    .small()
                                    .icon(Icon::new(IconName::FolderOpen).size_3p5())
                                    .label(tr!("workspaces.migrate_target_external"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.target_kind = TargetKind::External;
                                        this.run_preflight(cx);
                                        cx.notify();
                                    }));
                                if self.target_kind == TargetKind::External {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child({
                                let b = Button::new("ws-mig-target-managed")
                                    .small()
                                    .disabled(!can_move_to_managed)
                                    .icon(Icon::new(IconName::Folder).size_3p5())
                                    .label(tr!("workspaces.migrate_target_managed"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.target_kind = TargetKind::Managed;
                                        this.run_preflight(cx);
                                        cx.notify();
                                    }));
                                if self.target_kind == TargetKind::Managed {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            }),
                    )
                    .when(self.target_kind == TargetKind::External, |c| {
                        c.child(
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
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(chosen_path),
                                )
                                .child(
                                    Button::new("ws-mig-choose-dir")
                                        .primary()
                                        .small()
                                        .label(tr!("common.choose"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.choose_external_dir(window, cx);
                                        })),
                                ),
                        )
                    })
                    .when(self.preflight_busy, |c| {
                        c.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("workspaces.migrate_preflight_pending")),
                        )
                    })
                    .when_some(self.preflight.clone(), |c, pf| {
                        c.when(pf.is_git_repo, |card| {
                            card.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .flex_wrap()
                                    .child(Tag::info().xsmall().child(format!(
                                        "Git: {}",
                                        pf.git_branch.as_deref().unwrap_or("HEAD")
                                    )))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("workspaces.migrate_git_detected")),
                                    ),
                            )
                            .when(pf.target_is_git_root_with_files, |card2| {
                                card2.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_2()
                                        .rounded(cx.theme().radius)
                                        .border_1()
                                        .border_color(cx.theme().warning)
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(tr!("workspaces.migrate_git_root_warning")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    div().flex_1().child(
                                                        Input::new(&self.subdir_input)
                                                            .small()
                                                            .aria_label(tr!(
                                                                "workspaces.migrate_subdir_placeholder"
                                                            )),
                                                    ),
                                                )
                                                .child(
                                                    Button::new("ws-mig-apply-subdir")
                                                        .outline()
                                                        .small()
                                                        .label(tr!("workspaces.migrate_use_subdir"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.apply_git_subdir(cx);
                                                        })),
                                                ),
                                        ),
                                )
                            })
                            .child(
                                Checkbox::new("ws-mig-git-watch")
                                    .checked(self.enable_git_watch)
                                    .label(tr!("workspaces.migrate_enable_git_watch"))
                                    .on_click(cx.listener(|this, v, _, cx| {
                                        this.enable_git_watch = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("ws-mig-gitignore")
                                    .checked(self.write_gitignore)
                                    .label(tr!("workspaces.migrate_write_gitignore"))
                                    .on_click(cx.listener(|this, v, _, cx| {
                                        this.write_gitignore = *v;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(
                            self.target_kind == TargetKind::External
                                && !pf.is_git_repo
                                && !pf.overlapping
                                && !pf.target_has_workspace_data
                                && pf.target_writable,
                            |card| {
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
                                card.child(
                                    v_flex()
                                        .p_2p5()
                                        .gap_2()
                                        .rounded(cx.theme().radius)
                                        .border_1()
                                        .border_color(cx.theme().warning.opacity(0.55))
                                        .bg(crate::ui::tint_bg(
                                            cx.theme().warning,
                                            0.08,
                                            cx.theme().background,
                                            cx,
                                        ))
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(tr!(
                                                    "git_workspace_ui.preflight_migrate_non_git_hint"
                                                )),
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
                                            h_flex().child(
                                                Button::new("ws-mig-git-init")
                                                    .primary()
                                                    .xsmall()
                                                    .disabled(self.git_init_busy)
                                                    .icon(
                                                        Icon::new(
                                                            gpui_kit::assets::IconName::GitBranch,
                                                        )
                                                        .size_3(),
                                                    )
                                                    .label(if self.git_init_busy {
                                                        tr!(
                                                            "git_workspace_ui.preflight_init_running"
                                                        )
                                                    } else {
                                                        tr!(
                                                            "git_workspace_ui.preflight_init_action",
                                                            branch = branch_val
                                                        )
                                                    })
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.init_git_in_target_dir(cx);
                                                    })),
                                            ),
                                        ),
                                )
                            },
                        )
                        .when(pf.overlapping, |card| {
                            card.child(Alert::error(
                                "ws-mig-err-overlap",
                                tr!("workspaces.migrate_err_overlapping"),
                            ))
                        })
                        .when(pf.target_has_workspace_data, |card| {
                            card.child(Alert::error(
                                "ws-mig-err-nonempty",
                                tr!("workspaces.migrate_err_not_empty"),
                            ))
                        })
                        .when(!pf.target_writable, |card| {
                            card.child(Alert::error(
                                "ws-mig-err-ro",
                                tr!("workspaces.migrate_err_not_writable"),
                            ))
                        })
                    }),
            )
            .child(
                section_card(tr!("workspaces.migrate_mode_card"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child({
                                let b = Button::new("ws-mig-mode-move")
                                    .small()
                                    .label(tr!("workspaces.migrate_mode_move"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mode = MigrationMode::MoveAndSwitch;
                                        if matches!(this.source_storage, WorkspaceStorage::Managed)
                                            && this.target_kind == TargetKind::Managed
                                        {
                                            this.target_kind = TargetKind::External;
                                        }
                                        this.run_preflight(cx);
                                        cx.notify();
                                    }));
                                if self.mode == MigrationMode::MoveAndSwitch {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child({
                                let b = Button::new("ws-mig-mode-clone")
                                    .small()
                                    .label(tr!("workspaces.migrate_mode_clone"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mode = MigrationMode::CloneAsNew;
                                        this.run_preflight(cx);
                                        cx.notify();
                                    }));
                                if self.mode == MigrationMode::CloneAsNew {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            }),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        if self.mode == MigrationMode::MoveAndSwitch {
                            tr!("workspaces.migrate_mode_move_desc")
                        } else {
                            tr!("workspaces.migrate_mode_clone_desc")
                        },
                    ))
                    .when(self.mode == MigrationMode::CloneAsNew, |c| {
                        c.child(form_row(
                            tr!("workspaces.field_name"),
                            Input::new(&self.clone_name).small(),
                            cx,
                        ))
                    })
                    .when(can_cleanup_managed, |c| {
                        c.child(
                            Checkbox::new("ws-mig-cleanup-src")
                                .checked(self.cleanup_source_managed)
                                .label(tr!("workspaces.migrate_cleanup_managed"))
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.cleanup_source_managed = *v;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(
                        matches!(self.source_storage, WorkspaceStorage::External { .. }),
                        |c| {
                            c.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("workspaces.migrate_external_source_kept")),
                            )
                        },
                    ),
            )
            .into_any_element()
    }

    fn render_step2(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let is_git = self.preflight.as_ref().is_some_and(|p| p.is_git_repo);
        let plaintext_count = self
            .preflight
            .as_ref()
            .map_or(0, |p| p.plaintext_secret_count);
        let has_local_secrets = self
            .preflight
            .as_ref()
            .is_some_and(|p| p.has_local_secrets_file);

        v_flex()
            .gap_3()
            .child(
                section_card(tr!("workspaces.wizard_encryption_section"), cx)
                    .children(WorkspaceEncryptionMode::ALL.iter().enumerate().map(|(ix, &mode)| {
                        let selected = self.encryption_mode == mode;
                        h_flex()
                            .id(("ws-mig-enc", ix))
                            .role(Role::Button)
                            .aria_label(encryption_mode_label(mode))
                            .p_2()
                            .gap_2()
                            .items_center()
                            .justify_between()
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
                                this.encryption_mode = mode;
                                this.encryption_touched = true;
                                if !mode.strips_shared_secrets() {
                                    this.secret_choice = SecretChoice::KeepPlaintext;
                                } else if !mode.supports_team_secrets()
                                    || this.secret_choice == SecretChoice::KeepPlaintext
                                {
                                    this.secret_choice = SecretChoice::KeepLocalOnly;
                                }
                                cx.notify();
                            }))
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
                                                    .child(encryption_mode_label(mode)),
                                            )
                                            .when(
                                                is_git && mode == WorkspaceEncryptionMode::PostQuantumTeam,
                                                |r| {
                                                    r.child(
                                                        Tag::success()
                                                            .xsmall()
                                                            .child(tr!("workspaces.migrate_recommended")),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(encryption_mode_desc(mode)),
                                    ),
                            )
                            .when(selected, |r| {
                                r.child(Tag::primary().xsmall().child(tr!("workspaces.active_badge")))
                            })
                    }))
                    .when(
                        is_git && self.encryption_mode == WorkspaceEncryptionMode::Plaintext,
                        |c| {
                            c.child(Alert::warning(
                                "ws-mig-git-plaintext-warn",
                                tr!("workspaces.migrate_git_plaintext_warning"),
                            ))
                        },
                    )
                    .when(self.encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam, |c| {
                        c.child(form_row(
                            tr!("workspaces.field_creator_label"),
                            Input::new(&self.creator_label).small(),
                            cx,
                        ))
                    })
                    .when(self.encryption_mode == WorkspaceEncryptionMode::Passphrase, |c| {
                        c.child(form_row(
                            tr!("workspaces.field_passphrase"),
                            Input::new(&self.passphrase).small(),
                            cx,
                        ))
                        .child(form_row(
                            tr!("workspaces.field_passphrase_confirm"),
                            Input::new(&self.passphrase_confirm).small(),
                            cx,
                        ))
                    }),
            )
            .when(self.encryption_mode == WorkspaceEncryptionMode::PostQuantumTeam, |col| {
                col.child(
                    section_card(tr!("workspaces.migrate_recipients_optional"), cx)
                        .children(self.initial_recipients.iter().enumerate().map(|(ix, r)| {
                            let role_lbl = match r.role {
                                RecipientRole::Member => "Member",
                                RecipientRole::Ci => "CI",
                            };
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().child(format!("{} [{}]", r.label, role_lbl)))
                                .child(
                                    Button::new(("ws-mig-rm-rcpt", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(tr!("common.delete"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if ix < this.initial_recipients.len() {
                                                this.initial_recipients.remove(ix);
                                                cx.notify();
                                            }
                                        })),
                                )
                        }))
                        .child(form_row(
                            tr!("workspaces.field_recipient_label"),
                            Input::new(&self.rcpt_label).small(),
                            cx,
                        ))
                        .child(form_row(
                            tr!("workspaces.field_recipient_key"),
                            Input::new(&self.rcpt_key).small(),
                            cx,
                        ))
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child({
                                            let b = Button::new("ws-mig-rcpt-member")
                                                .xsmall()
                                                .label(tr!("workspaces.recipient_role_member"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.rcpt_is_ci = false;
                                                    cx.notify();
                                                }));
                                            if !self.rcpt_is_ci { b.primary() } else { b.outline() }
                                        })
                                        .child({
                                            let b = Button::new("ws-mig-rcpt-ci")
                                                .xsmall()
                                                .label(tr!("workspaces.recipient_role_ci"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.rcpt_is_ci = true;
                                                    cx.notify();
                                                }));
                                            if self.rcpt_is_ci { b.primary() } else { b.outline() }
                                        }),
                                )
                                .child(
                                    Button::new("ws-mig-add-rcpt")
                                        .outline()
                                        .xsmall()
                                        .label(tr!("workspaces.add_recipient"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let label = this.rcpt_label.read(cx).value().trim().to_string();
                                            let key = this.rcpt_key.read(cx).value().trim().to_string();
                                            if label.is_empty() || key.is_empty() {
                                                this.notice = Some((true, tr!("workspaces.name_and_key_required")));
                                                cx.notify();
                                                return;
                                            }
                                            this.initial_recipients.push(InitialRecipient {
                                                label,
                                                kem_public_key_b64: key,
                                                role: if this.rcpt_is_ci {
                                                    RecipientRole::Ci
                                                } else {
                                                    RecipientRole::Member
                                                },
                                            });
                                            this.rcpt_label.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                            this.rcpt_key.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                            this.notice = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            .when(plaintext_count > 0 || has_local_secrets, |col| {
                col.child(
                    section_card(tr!("workspaces.migrate_secrets_card"), cx)
                        .when(self.vaults_locked, |c| {
                            c.child(
                                h_flex()
                                    .p_2()
                                    .gap_2()
                                    .justify_between()
                                    .items_center()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(cx.theme().warning)
                                    .child(div().flex_1().text_xs().child(tr!("workspaces.vault_locked_banner")))
                                    .child(
                                        Button::new("ws-mig-unlock-vaults")
                                            .outline()
                                            .xsmall()
                                            .label(tr!("workspaces.unlock_vault_action"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let tid = this.target_id;
                                                let ent = cx.entity().downgrade();
                                                workspaces::unlock_target_vaults(tid, cx, move |res, cx| {
                                                    if let Some(v) = ent.upgrade() {
                                                        v.update(cx, |view, cx| match res {
                                                            Ok(()) => {
                                                                view.vaults_locked = false;
                                                                view.notice = None;
                                                                cx.notify();
                                                            }
                                                            Err(e) => {
                                                                view.notice = Some((true, e.into()));
                                                                cx.notify();
                                                            }
                                                        });
                                                    }
                                                });
                                            })),
                                    ),
                            )
                        })
                        .when(plaintext_count > 0, |c| {
                            c.child(div().text_xs().text_color(muted).child(tr!(
                                "workspaces.migrate_plaintext_found",
                                count = plaintext_count
                            )))
                        })
                        .when(self.encryption_mode.strips_shared_secrets(), |c| {
                            c.child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child({
                                        let b = Button::new("ws-mig-sec-local")
                                            .small()
                                            .label(tr!("workspaces.migrate_secret_keep_local"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.secret_choice = SecretChoice::KeepLocalOnly;
                                                cx.notify();
                                            }));
                                        if self.secret_choice == SecretChoice::KeepLocalOnly {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    })
                                    .when(self.encryption_mode.supports_team_secrets(), |r| {
                                        r.child({
                                            let b = Button::new("ws-mig-sec-promote")
                                                .small()
                                                .label(tr!("workspaces.migrate_secret_promote_team"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.secret_choice = SecretChoice::PromoteToTeam;
                                                    cx.notify();
                                                }));
                                            if self.secret_choice == SecretChoice::PromoteToTeam {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        })
                                    }),
                            )
                            .when(
                                self.secret_choice == SecretChoice::PromoteToTeam
                                    && self.encryption_mode.supports_team_secrets(),
                                |card| {
                                    card.child(form_row(
                                        tr!("workspaces.field_allowed_hosts"),
                                        Input::new(&self.allowed_hosts).small(),
                                        cx,
                                    ))
                                    .when(has_local_secrets, |card2| {
                                        card2.child(
                                            Checkbox::new("ws-mig-include-local-sec")
                                                .checked(self.include_existing_local_secrets)
                                                .label(tr!("workspaces.migrate_include_local_secrets"))
                                                .on_click(cx.listener(|this, v, _, cx| {
                                                    this.include_existing_local_secrets = *v;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                },
                            )
                        })
                        .when(!self.encryption_mode.strips_shared_secrets(), |c| {
                            c.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(tr!("workspaces.migrate_secret_keep_plaintext")),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn render_step3(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if let Some(ref rep) = self.report {
            let reveal_path = rep.target_shared_root.clone();
            return v_flex()
                .gap_3()
                .child(Alert::success(
                    "ws-mig-done",
                    tr!(
                        "workspaces.migrate_success_banner",
                        files = rep.files_written
                    ),
                ))
                .child(
                    section_card(tr!("workspaces.migrate_result_card"), cx)
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(rep.target_shared_root.display().to_string()),
                        )
                        .when_some(rep.git_branch.clone(), |c, b| {
                            c.child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(Tag::info().xsmall().child(format!("Git: {b}")))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("workspaces.migrate_git_ready_hint")),
                                    ),
                            )
                        })
                        .when(rep.migrated_to_local_secrets > 0, |c| {
                            c.child(div().text_xs().text_color(muted).child(tr!(
                                "workspaces.migrate_result_local_secrets",
                                count = rep.migrated_to_local_secrets
                            )))
                        })
                        .when(rep.promoted_to_team_secrets > 0, |c| {
                            c.child(div().text_xs().text_color(muted).child(tr!(
                                "workspaces.migrate_result_team_secrets",
                                count = rep.promoted_to_team_secrets
                            )))
                        })
                        .child(
                            h_flex().pt_1().justify_end().child(
                                Button::new("ws-mig-reveal-target")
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

        let Some(ref pf) = self.preflight else {
            return div().into_any_element();
        };
        let leaks = &pf.leak_findings;
        let secret_summary = match self.secret_choice {
            SecretChoice::KeepLocalOnly => tr!("workspaces.migrate_secret_keep_local"),
            SecretChoice::PromoteToTeam => tr!("workspaces.migrate_secret_promote_team"),
            SecretChoice::KeepPlaintext => tr!("workspaces.migrate_secret_keep_plaintext"),
        };

        v_flex()
            .gap_3()
            .child(
                section_card(tr!("workspaces.migrate_summary_card"), cx)
                    .child(form_row(
                        tr!("workspaces.migrate_source_label"),
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(pf.source_shared_root.display().to_string()),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.migrate_target_label"),
                        div()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .truncate()
                            .child(pf.target_shared_root.display().to_string()),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.wizard_encryption_section"),
                        div()
                            .text_xs()
                            .child(encryption_mode_label(self.encryption_mode)),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.migrate_secrets_card"),
                        div().text_xs().child(secret_summary),
                        cx,
                    ))
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "workspaces.inspect_stats",
                        requests = pf.request_count,
                        envs = pf.environment_count,
                        folders = pf.folder_count
                    )))
                    .when(pf.is_legacy_layout, |c| {
                        c.child(
                            Tag::info()
                                .xsmall()
                                .child(tr!("workspaces.migrate_legacy_split_note")),
                        )
                    }),
            )
            .child(if leaks.is_empty() {
                Alert::success("ws-mig-leak-ok", tr!("workspaces.leak_guard_clean"))
                    .into_any_element()
            } else {
                let count = leaks.len();
                section_card(tr!("workspaces.leak_guard_title"), cx)
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(tr!("workspaces.leak_guard_hint", count = count)),
                    )
                    .children(leaks.iter().take(12).map(|item| {
                        div().text_xs().text_color(muted).child(format!(
                            "• {} — {} ({})",
                            item.entity_label, item.finding.location, item.finding.preview
                        ))
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }
}

impl Render for MigrateWorkspaceDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.step {
            MigrateStep::Target => self.render_step1(cx),
            MigrateStep::Encryption => self.render_step2(cx),
            MigrateStep::Review => self.render_step3(cx),
        };
        let done = self.report.is_some();

        v_flex()
            .id("workspace-migrate-modal")
            .role(Role::Group)
            .aria_label(tr!("workspaces.migrate_title"))
            .h(px(MIGRATE_DIALOG_HEIGHT))
            .gap_3()
            .child(self.render_stepper(cx))
            .when_some(self.notice.clone(), |col, (is_err, msg)| {
                col.child(if is_err {
                    Alert::error("ws-mig-notice-err", msg)
                } else {
                    Alert::info("ws-mig-notice-ok", msg)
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
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .when(!done && self.step != MigrateStep::Target, |r| {
                                r.child(
                                    Button::new("ws-mig-back")
                                        .outline()
                                        .small()
                                        .icon(Icon::new(IconName::ArrowLeft).size_3p5())
                                        .label(tr!("workspaces.migrate_back"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.notice = None;
                                            this.step = match this.step {
                                                MigrateStep::Target => MigrateStep::Target,
                                                MigrateStep::Encryption => MigrateStep::Target,
                                                MigrateStep::Review => MigrateStep::Encryption,
                                            };
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .when(!done, |r| {
                                r.child(
                                    Button::new("ws-mig-cancel")
                                        .outline()
                                        .small()
                                        .label(tr!("common.cancel"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .when(self.step != MigrateStep::Review, |r2| {
                                    r2.child(
                                        Button::new("ws-mig-next")
                                            .primary()
                                            .small()
                                            .icon(Icon::new(IconName::ArrowRight).size_3p5())
                                            .label(tr!("workspaces.migrate_next"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let res = match this.step {
                                                    MigrateStep::Target => this.validate_step1(),
                                                    MigrateStep::Encryption => {
                                                        this.validate_step2(cx)
                                                    }
                                                    MigrateStep::Review => Ok(()),
                                                };
                                                match res {
                                                    Ok(()) => {
                                                        this.notice = None;
                                                        this.step = match this.step {
                                                            MigrateStep::Target => {
                                                                MigrateStep::Encryption
                                                            }
                                                            MigrateStep::Encryption => {
                                                                MigrateStep::Review
                                                            }
                                                            MigrateStep::Review => {
                                                                MigrateStep::Review
                                                            }
                                                        };
                                                    }
                                                    Err(msg) => {
                                                        this.notice = Some((true, msg));
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(
                                    self.step == MigrateStep::Review,
                                    |r2| {
                                        r2.child(
                                            Button::new("ws-mig-submit")
                                                .primary()
                                                .small()
                                                .disabled(self.migrate_busy)
                                                .label(if self.migrate_busy {
                                                    tr!("workspaces.migrate_running")
                                                } else {
                                                    tr!("workspaces.migrate_confirm")
                                                })
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit_migration(window, cx);
                                                })),
                                        )
                                    },
                                )
                            })
                            .when(done, |r| {
                                r.child(
                                    Button::new("ws-mig-close")
                                        .primary()
                                        .small()
                                        .label(tr!("common.done"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                            }),
                    ),
            )
    }
}
