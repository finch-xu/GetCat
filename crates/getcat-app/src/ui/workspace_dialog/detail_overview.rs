//! Workspace Detail subpage ①: Overview & Storage (metadata editing, storage path, Git
//! `.gitignore` status, Move to External Folder, Relink Folder, read-only mount, safe deletion).

use std::path::Path;

use getcat_core::workspace::{WORKSPACE_COLORS, WorkspaceStorage};
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Input,
    switch::Switch,
    tag::Tag,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Role, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
};

use crate::i18n::tr;
use crate::state::workspaces::{self, WorkspaceDetailInfo};

use super::{
    PendingDelete, WorkspacesDialogView, form_row, open_delete_confirm_dialog, parse_hex_color,
    section_card,
};

impl WorkspacesDialogView {
    fn move_target_workspace(
        &mut self,
        target_id: getcat_core::model::Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                let res = workspaces::move_workspace_to_external(target_id, &path, ws, window, cx);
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

    fn relink_target_workspace(
        &mut self,
        target_id: getcat_core::model::Ulid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                let res = workspaces::relink_workspace(target_id, &path, ws, window, cx);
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

    pub(super) fn render_detail_overview(
        &self,
        info: &WorkspaceDetailInfo,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snap = &info.snapshot;
        let entry = &snap.entry;
        let target_id = entry.local_state_id;
        let ws_id_str = entry.workspace_id.to_string();
        let ws_id_copy = ws_id_str.clone();
        let shared_path = snap.shared_root.display().to_string();
        let reveal_path = shared_path.clone();
        let is_default = entry.is_default_workspace();
        let is_external = entry.is_external();
        let read_only = entry.read_only;
        let muted = cx.theme().muted_foreground;

        let storage_label: SharedString = match &entry.storage {
            WorkspaceStorage::LegacyRoot => tr!("workspaces.storage_legacy"),
            WorkspaceStorage::Managed => tr!("workspaces.storage_managed"),
            WorkspaceStorage::External { .. } => tr!("workspaces.storage_external"),
        };

        let pending_delete = PendingDelete {
            id: target_id,
            name: entry.name.clone(),
            path: shared_path.clone(),
            is_external,
            has_remote_sync: entry.has_remote_sync(),
            can_permanently_delete_files: entry.can_permanently_delete_files(),
            delete_files: false,
        };
        let delete_label: SharedString = if entry.can_permanently_delete_files() {
            tr!("common.delete")
        } else {
            tr!("workspaces.remove_from_list")
        };

        let color_row =
            h_flex()
                .gap_2()
                .items_center()
                .children(WORKSPACE_COLORS.iter().enumerate().map(|(ix, hex)| {
                    let is_sel = ix == self.detail_color % WORKSPACE_COLORS.len();
                    div()
                        .id(("ws-det-color", ix))
                        .role(Role::Button)
                        .aria_label(format!("Color {hex}"))
                        .size_5()
                        .rounded_full()
                        .cursor_pointer()
                        .bg(parse_hex_color(hex))
                        .when(is_sel, |d| d.border_2().border_color(cx.theme().foreground))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.detail_color = ix;
                            cx.notify();
                        }))
                }));

        v_flex()
            .gap_3()
            // 1. Basic Information
            .child(
                section_card(tr!("workspaces.wizard_basic_info"), cx)
                    .child(form_row(
                        tr!("workspaces.field_name"),
                        Input::new(&self.detail_name).small(),
                        cx,
                    ))
                    .child(form_row(
                        tr!("workspaces.field_description"),
                        Input::new(&self.detail_desc).small(),
                        cx,
                    ))
                    .child(form_row(tr!("workspaces.field_color"), color_row, cx))
                    .child(form_row(
                        tr!("workspaces.field_workspace_id"),
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(ws_id_str),
                            )
                            .child(
                                Button::new("ws-det-copy-id")
                                    .ghost()
                                    .xsmall()
                                    .label(tr!("common.copy"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            ws_id_copy.clone(),
                                        ));
                                        this.set_notice(false, tr!("workspaces.copied_notice"), cx);
                                    })),
                            ),
                        cx,
                    ))
                    .child(div().text_xs().text_color(muted).child(tr!(
                        "workspaces.inspect_stats",
                        requests = snap.request_count,
                        envs = snap.environment_count,
                        folders = snap.folder_count
                    )))
                    .child(
                        h_flex().pt_1().justify_end().child(
                            Button::new("ws-det-save-overview")
                                .primary()
                                .small()
                                .label(tr!("common.save"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let name = this.detail_name.read(cx).value().to_string();
                                    let desc = this.detail_desc.read(cx).value().to_string();
                                    let color = Some(
                                        WORKSPACE_COLORS
                                            [this.detail_color % WORKSPACE_COLORS.len()]
                                        .to_string(),
                                    );
                                    match workspaces::update_workspace_overview(
                                        target_id, &name, &desc, color, cx,
                                    ) {
                                        Ok(()) => this.set_notice(false, tr!("common.done"), cx),
                                        Err(e) => this.set_notice(true, e.to_string(), cx),
                                    }
                                })),
                        ),
                    ),
            )
            // 2. Storage & Directory Maintenance
            .child(
                section_card(tr!("workspaces.detail_storage_card"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(Tag::secondary().xsmall().child(storage_label))
                            .when_some(snap.git_branch.clone(), |r, b| {
                                r.child(Tag::info().xsmall().child(format!("Git: {b}")))
                            })
                            .when(!snap.dir_exists, |r| {
                                r.child(
                                    Tag::danger()
                                        .xsmall()
                                        .child(tr!("workspaces.dir_missing_badge")),
                                )
                            })
                            .when(snap.dir_exists && !snap.writable, |r| {
                                r.child(
                                    Tag::warning()
                                        .xsmall()
                                        .child(tr!("workspaces.perm_readonly_disk")),
                                )
                            }),
                    )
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
                                    .text_color(muted)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(shared_path),
                            )
                            .child(
                                Button::new("ws-det-reveal")
                                    .outline()
                                    .xsmall()
                                    .disabled(!snap.dir_exists)
                                    .label(if cfg!(target_os = "macos") {
                                        tr!("settings.reveal_finder")
                                    } else {
                                        tr!("settings.reveal_folder")
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.reveal_path(Path::new(&reveal_path));
                                    }),
                            ),
                    )
                    .when(snap.is_git_repo && !snap.has_gitignore, |card| {
                        card.child(
                            h_flex()
                                .p_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().warning)
                                .child(
                                    div()
                                        .text_xs()
                                        .child(tr!("workspaces.gitignore_missing_hint")),
                                )
                                .child(
                                    Button::new("ws-det-fix-gitignore")
                                        .outline()
                                        .xsmall()
                                        .label(tr!("workspaces.gitignore_fix_action"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            match workspaces::ensure_workspace_gitignore(
                                                target_id, cx,
                                            ) {
                                                Ok(()) => {
                                                    this.set_notice(false, tr!("common.done"), cx)
                                                }
                                                Err(e) => this.set_notice(true, e.to_string(), cx),
                                            }
                                        })),
                                ),
                        )
                    })
                    .child(
                        h_flex()
                            .pt_1()
                            .gap_2()
                            .flex_wrap()
                            .when(!is_external, |r| {
                                r.child(
                                    Button::new("ws-det-move")
                                        .outline()
                                        .small()
                                        .label(tr!("workspaces.move_to_folder"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.move_target_workspace(target_id, window, cx)
                                        })),
                                )
                            })
                            .when(is_external, |r| {
                                r.child(
                                    Button::new("ws-det-relink")
                                        .outline()
                                        .small()
                                        .label(tr!("workspaces.relink_folder"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.relink_target_workspace(target_id, window, cx)
                                        })),
                                )
                            }),
                    ),
            )
            // 3. Access Protection (Read-only toggle)
            .child(
                section_card(tr!("workspaces.detail_access_card"), cx).child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(tr!("workspaces.readonly_toggle_title")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(tr!("workspaces.readonly_toggle_desc")),
                                ),
                        )
                        .child(
                            Switch::new("ws-det-readonly")
                                .small()
                                .accessibility_label(tr!("workspaces.readonly_toggle_title"))
                                .checked(read_only)
                                .on_click(move |checked, _, cx| {
                                    workspaces::set_read_only(target_id, *checked, cx);
                                }),
                        ),
                ),
            )
            // 4. Danger Zone (Hidden / protected for Default workspace)
            .when(!is_default, |col| {
                col.child(
                    section_card(tr!("workspaces.danger_zone_title"), cx).child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(
                                if entry.can_permanently_delete_files() {
                                    tr!("workspaces.danger_managed_desc")
                                } else {
                                    tr!("workspaces.danger_external_desc")
                                },
                            ))
                            .child(
                                Button::new("ws-det-delete")
                                    .danger()
                                    .small()
                                    .label(delete_label)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        open_delete_confirm_dialog(
                                            pending_delete.clone(),
                                            cx.entity().downgrade(),
                                            this.host.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
                )
            })
            .into_any_element()
    }
}
