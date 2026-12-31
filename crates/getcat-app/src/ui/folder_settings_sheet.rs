//! 「文件夹设置」抽屉：编辑文件夹的继承配置（base URL、鉴权、请求头、前后置操作）。
//!
//! 与变量抽屉同一条约束：正文是独立实体，`Sheet` builder 里只 `.child(entity.clone())`；
//! 写入直接走全局文件夹树（[`collections::update`]），宿主只负责开关抽屉。
//! 每次编辑把整份配置写回——树的写入经 Store 写入线程合并，不会每个按键落一次盘。

use getcat_core::folders::FolderConfig;
use getcat_core::model::{ScriptSlot, Ulid};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    scroll::Scrollbar,
    tab::{Tab, TabBar},
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::collections::{self, CollectionsHandle};
use crate::state::request_tab::{ScriptPhase, inherited_auth_note};
use crate::ui::auth_editor::{AuthEditor, AuthEditorEvent};
use crate::ui::kv_table::{KvPlaceholder, KvTable, KvTableEvent};
use crate::ui::ops_table::{OpsMode, OpsTable, OpsTableEvent};
use crate::ui::{section_label, snippets_dropdown_button};

/// 抽屉宽度：请求头表与操作表要和请求编辑器里差不多宽才好用。
pub const FOLDER_SETTINGS_SHEET_WIDTH: f32 = 720.;

pub struct FolderSettingsSheet {
    folder: Option<Ulid>,
    pub base_url: Entity<InputState>,
    pub auth: Entity<AuthEditor>,
    pub headers: Entity<KvTable>,
    pub pre_ops: Entity<OpsTable>,
    pub post_ops: Entity<OpsTable>,
    pub pre_script_enabled: bool,
    pub post_script_enabled: bool,
    pub pre_script_editor: Entity<EditorState>,
    pub post_script_editor: Entity<EditorState>,
    pub docs_editor: Entity<EditorState>,
    pub docs_preview: bool,
    docs_preview_view: Option<Entity<TextViewState>>,
    docs_preview_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl FolderSettingsSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let me = cx.entity().downgrade();
        let me_for_headers = me.clone();
        let base_url = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("folder_settings.base_url_placeholder"))
        });
        // 文件夹自己的「继承」说明看的是上一层；手写头检查看本抽屉的请求头表
        let auth = cx.new(|cx| {
            AuthEditor::new(window, cx)
                .inherit_note(move |cx| {
                    let parent = me.upgrade().and_then(|s| {
                        let id = s.read(cx).folder?;
                        collections::collections(cx).get(id)?.parent
                    });
                    inherited_auth_note(parent, cx)
                })
                .header_written(move |name, cx| {
                    me_for_headers.upgrade().is_some_and(|s| {
                        s.read(cx)
                            .headers
                            .read(cx)
                            .has_enabled_key_ignore_ascii_case(name, cx)
                    })
                })
        });
        let headers = cx.new(|cx| KvTable::new(KvPlaceholder::Header, window, cx));
        let pre_ops = cx.new(|cx| OpsTable::new(OpsMode::Pre, window, cx));
        let post_ops = cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx));
        let pre_script_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("javascript")
                .line_number(true)
                .soft_wrap(true)
        });
        let post_script_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("javascript")
                .line_number(true)
                .soft_wrap(true)
        });
        let docs_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("markdown")
                .line_number(true)
                .soft_wrap(true)
                .placeholder(tr!("docs_auth_ui.folder_docs_placeholder"))
        });
        let subs = vec![
            cx.subscribe_in(&base_url, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.write_back(cx);
                }
            }),
            cx.subscribe_in(&auth, window, |this, _, _: &AuthEditorEvent, _, cx| {
                this.write_back(cx)
            }),
            cx.subscribe_in(&headers, window, |this, _, _: &KvTableEvent, _, cx| {
                this.write_back(cx)
            }),
            cx.subscribe_in(&pre_ops, window, |this, _, _: &OpsTableEvent, _, cx| {
                this.write_back(cx)
            }),
            cx.subscribe_in(&post_ops, window, |this, _, _: &OpsTableEvent, _, cx| {
                this.write_back(cx)
            }),
            cx.subscribe_in(
                &pre_script_editor,
                window,
                |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.write_back(cx);
                    }
                },
            ),
            cx.subscribe_in(
                &post_script_editor,
                window,
                |this, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.write_back(cx);
                    }
                },
            ),
            cx.subscribe_in(&docs_editor, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    if this.docs_preview {
                        this.refresh_docs_preview(cx);
                    }
                    this.write_back(cx);
                }
            }),
            // 文件夹被删 / 改名：标题与「已不存在」提示跟上（配置本身只有这里会改，不必回填）
            cx.observe_global_in::<CollectionsHandle>(window, |_, _, cx| cx.notify()),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.base_url.update(cx, |s, cx| {
                    s.set_placeholder(tr!("folder_settings.base_url_placeholder"), window, cx)
                });
                this.docs_editor.update(cx, |s, cx| {
                    s.set_placeholder(tr!("docs_auth_ui.folder_docs_placeholder"), window, cx)
                });
            }),
        ];
        Self {
            folder: None,
            base_url,
            auth,
            headers,
            pre_ops,
            post_ops,
            pre_script_enabled: true,
            post_script_enabled: true,
            pre_script_editor,
            post_script_editor,
            docs_editor,
            docs_preview: false,
            docs_preview_view: None,
            docs_preview_scroll: ScrollHandle::new(),
            _subscriptions: subs,
        }
    }

    pub fn folder(&self) -> Option<Ulid> {
        self.folder
    }

    /// 切到某个文件夹：从全局树读出它的配置填进各编辑器。
    pub fn load(&mut self, folder: Ulid, window: &mut Window, cx: &mut Context<Self>) {
        self.folder = Some(folder);
        let config = collections::collections(cx)
            .get(folder)
            .map(|f| f.config.clone())
            .unwrap_or_default();
        self.base_url
            .update(cx, |s, cx| s.set_value(config.base_url.clone(), window, cx));
        self.auth
            .update(cx, |a, cx| a.set_config(&config.auth, window, cx));
        self.headers
            .update(cx, |t, cx| t.set_values(&config.headers, window, cx));
        self.pre_ops
            .update(cx, |t, cx| t.set_pre_ops(&config.pre_ops, window, cx));
        self.post_ops
            .update(cx, |t, cx| t.set_post_ops(&config.post_ops, window, cx));
        self.pre_script_enabled = config.pre_script.enabled;
        self.post_script_enabled = config.post_script.enabled;
        self.pre_script_editor.update(cx, |e, cx| {
            e.set_value(config.pre_script.code.clone(), window, cx)
        });
        self.post_script_editor.update(cx, |e, cx| {
            e.set_value(config.post_script.code.clone(), window, cx)
        });
        self.docs_editor.update(cx, |e, cx| {
            e.set_value(config.description.clone(), window, cx)
        });
        if self.docs_preview || self.docs_preview_view.is_some() {
            self.refresh_docs_preview(cx);
        }
        cx.notify();
    }

    /// Switches the Folder Docs section between raw Markdown editing and rendered preview.
    pub fn set_docs_preview(&mut self, preview: bool, cx: &mut Context<Self>) {
        if self.docs_preview != preview || (preview && self.docs_preview_view.is_none()) {
            self.docs_preview = preview;
            if preview {
                self.refresh_docs_preview(cx);
            }
            cx.notify();
        }
    }

    fn refresh_docs_preview(&mut self, cx: &mut Context<Self>) {
        let text = self.docs_editor.read(cx).text().to_string();
        let preview_text = crate::ui::result_viewer::strip_markdown_bom_str(&text);
        if let Some(tv) = &self.docs_preview_view {
            tv.update(cx, |s, cx| s.set_text(preview_text, cx));
        } else {
            self.docs_preview_view =
                Some(cx.new(|cx| TextViewState::markdown(preview_text, cx).selectable(true)));
        }
    }

    /// Programmatically updates folder Markdown documentation and persists to the folder tree.
    #[cfg(test)]
    pub fn set_description(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.docs_editor
            .update(cx, |e, cx| e.set_value(text, window, cx));
        if self.docs_preview || self.docs_preview_view.is_some() {
            self.refresh_docs_preview(cx);
        }
        self.write_back(cx);
    }

    /// 编辑器里的当前配置。
    pub fn config(&self, cx: &App) -> FolderConfig {
        FolderConfig {
            base_url: self.base_url.read(cx).value().trim().to_string(),
            auth: self.auth.read(cx).config(cx),
            headers: self.headers.read(cx).values(cx),
            pre_ops: self.pre_ops.read(cx).pre_ops(cx),
            post_ops: self.post_ops.read(cx).post_ops(cx),
            pre_script: ScriptSlot {
                enabled: self.pre_script_enabled,
                code: self.pre_script_editor.read(cx).text().to_string(),
            },
            post_script: ScriptSlot {
                enabled: self.post_script_enabled,
                code: self.post_script_editor.read(cx).text().to_string(),
            },
            description: self.docs_editor.read(cx).text().to_string(),
        }
    }

    /// 整份写回全局树；文件夹已不存在或没有变化时什么都不做（`update` 自己比对）。
    fn write_back(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.folder else {
            return;
        };
        let config = self.config(cx);
        collections::update(cx, |c| {
            if let Some(f) = c.get_mut(id) {
                f.config = config;
            }
        });
        cx.notify();
    }

    /// Appends a built-in JS snippet to the specified folder script editor and persists the folder.
    pub fn insert_script_snippet(
        &mut self,
        phase: ScriptPhase,
        snippet: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match phase {
            ScriptPhase::Pre => crate::script_snippets::insert_into_editor(
                &self.pre_script_editor,
                &mut self.pre_script_enabled,
                snippet,
                window,
                cx,
            ),
            ScriptPhase::Post => crate::script_snippets::insert_into_editor(
                &self.post_script_editor,
                &mut self.post_script_enabled,
                snippet,
                window,
                cx,
            ),
        }
        self.write_back(cx);
    }

    fn render_snippets_button(
        &self,
        id: &'static str,
        phase: ScriptPhase,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        snippets_dropdown_button(
            id,
            phase,
            move |this: &mut FolderSettingsSheet, code, window, cx| {
                this.insert_script_snippet(phase, code, window, cx);
            },
            cx,
        )
    }
}

impl Render for FolderSettingsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let tree = collections::collections(cx);
        let Some(path) = self
            .folder
            .filter(|id| tree.get(*id).is_some())
            .map(|id| tree.path_label(id))
        else {
            return div()
                .id("folder-settings-missing")
                .p_3()
                .text_sm()
                .text_color(muted)
                .child(tr!("folder_settings.missing"))
                .into_any_element();
        };
        v_flex()
            .id("folder-settings")
            .size_full()
            .gap_4()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(path),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("folder_settings.description")),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("folder_settings.base_url"), cx))
                    .child(
                        Input::new(&self.base_url)
                            .small()
                            .aria_label(tr!("folder_settings.base_url")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("folder_settings.base_url_hint")),
                    ),
            )
            .child({
                let docs_empty = self
                    .docs_editor
                    .read(cx)
                    .text()
                    .chars()
                    .all(char::is_whitespace);
                if self.docs_preview && self.docs_preview_view.is_none() {
                    self.refresh_docs_preview(cx);
                }
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(section_label(tr!("docs_auth_ui.folder_docs_title"), cx))
                            .child(
                                div()
                                    .id("folder-docs-mode-group")
                                    .role(Role::Group)
                                    .aria_label(tr!("docs_auth_ui.docs_mode_aria"))
                                    .child(
                                        TabBar::new("folder-docs-mode")
                                            .segmented()
                                            .xsmall()
                                            .selected_index(usize::from(self.docs_preview))
                                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                                this.set_docs_preview(*ix == 1, cx);
                                            }))
                                            .child(Tab::new().label(tr!("docs_auth_ui.docs_edit")))
                                            .child(
                                                Tab::new().label(tr!("docs_auth_ui.docs_preview")),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.folder_docs_hint")),
                    )
                    .child(if self.docs_preview {
                        div()
                            .id("folder-docs-preview-frame")
                            .relative()
                            .h(px(160.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .child(
                                div()
                                    .id("folder-docs-preview")
                                    .size_full()
                                    .min_w_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.docs_preview_scroll)
                                    .p_2p5()
                                    .role(Role::Group)
                                    .aria_label(tr!("docs_auth_ui.folder_docs_preview_aria"))
                                    .text_sm()
                                    .when(docs_empty, |d| {
                                        d.text_color(muted).child(tr!("docs_auth_ui.docs_empty"))
                                    })
                                    .when(!docs_empty, |d| {
                                        if let Some(tv) = &self.docs_preview_view {
                                            d.child(
                                                TextView::new(tv)
                                                    .selectable(true)
                                                    .markdown_extensions(
                                                    crate::ui::result_viewer::markdown_extensions(),
                                                ),
                                            )
                                        } else {
                                            d
                                        }
                                    }),
                            )
                            .child(Scrollbar::vertical(&self.docs_preview_scroll))
                            .into_any_element()
                    } else {
                        div()
                            .h(px(160.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&self.docs_editor)
                                    .aria_label(tr!("docs_auth_ui.folder_docs_editor_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            )
                            .into_any_element()
                    })
            })
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("request.section_auth"), cx))
                    .child(self.auth.clone()),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("folder_settings.headers"), cx))
                    .child(self.headers.clone()),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("ops.pre_title"), cx))
                    .child(self.pre_ops.clone())
                    .child(section_label(tr!("ops.post_title"), cx))
                    .child(self.post_ops.clone()),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(section_label(tr!("scripts.folder_pre_title"), cx))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(self.render_snippets_button(
                                        "folder-pre-script-snippets",
                                        ScriptPhase::Pre,
                                        cx,
                                    ))
                                    .child(
                                        Checkbox::new("folder-pre-script-enabled")
                                            .checked(self.pre_script_enabled)
                                            .label(tr!("scripts.enabled"))
                                            .on_click(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.pre_script_enabled = *checked;
                                                    this.write_back(cx);
                                                },
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(140.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&self.pre_script_editor)
                                    .aria_label(tr!("scripts.pre_editor_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(section_label(tr!("scripts.folder_post_title"), cx))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(self.render_snippets_button(
                                        "folder-post-script-snippets",
                                        ScriptPhase::Post,
                                        cx,
                                    ))
                                    .child(
                                        Checkbox::new("folder-post-script-enabled")
                                            .checked(self.post_script_enabled)
                                            .label(tr!("scripts.enabled"))
                                            .on_click(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.post_script_enabled = *checked;
                                                    this.write_back(cx);
                                                },
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(140.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&self.post_script_editor)
                                    .aria_label(tr!("scripts.post_editor_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            ),
                    ),
            )
            .child(h_flex().h_2())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::FolderSettingsSheet;
    use crate::state::collections;
    use getcat_core::folders::{Collections, Folder};
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::{IntoElement as _, TestAppContext, point, px, size};

    #[gpui_kit::test]
    fn folder_docs_description_persists_and_toggles_preview(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
            collections::install(cx, Some(Collections::default()), false);
        });
        let folder_id = cx.update(|cx| {
            let folder = Folder::new("API v1", None);
            let id = folder.id;
            collections::update(cx, |tree| {
                tree.folders.push(folder);
            });
            id
        });

        let (sheet, visual_cx) = cx.add_window_view(FolderSettingsSheet::new);
        visual_cx.update(|window, cx| {
            sheet.update(cx, |s, cx| {
                s.load(folder_id, window, cx);
                s.set_description("# API v1\n\nPrimary endpoints.", window, cx);
                assert_eq!(s.config(cx).description, "# API v1\n\nPrimary endpoints.");
            });
        });

        visual_cx.read(|app| {
            let saved = &collections::collections(app).get(folder_id).unwrap().config;
            assert_eq!(saved.description, "# API v1\n\nPrimary endpoints.");
        });

        for preview in [false, true] {
            visual_cx.update(|_, cx| {
                sheet.update(cx, |s, cx| s.set_docs_preview(preview, cx));
            });
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                visual_cx.update(|_, cx| Theme::change(mode, None, cx));
                visual_cx.draw(point(px(0.), px(0.)), size(px(720.), px(640.)), |_, _| {
                    sheet.clone().into_any_element()
                });
            }
        }
    }
}
