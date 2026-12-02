//! 「文件夹设置」抽屉：编辑文件夹的继承配置（base URL、鉴权、请求头、前后置操作）。
//!
//! 与变量抽屉同一条约束：正文是独立实体，`Sheet` builder 里只 `.child(entity.clone())`；
//! 写入直接走全局文件夹树（[`collections::update`]），宿主只负责开关抽屉。
//! 每次编辑把整份配置写回——树的写入经 Store 写入线程合并，不会每个按键落一次盘。

use getcat_core::folders::FolderConfig;
use getcat_core::model::Ulid;
use gpui_kit::component::{
    ActiveTheme, Sizable, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::collections::{self, CollectionsHandle};
use crate::state::request_tab::inherited_auth_note;
use crate::ui::auth_editor::{AuthEditor, AuthEditorEvent};
use crate::ui::kv_table::{KvPlaceholder, KvTable, KvTableEvent};
use crate::ui::ops_table::{OpsMode, OpsTable, OpsTableEvent};

/// 抽屉宽度：请求头表与操作表要和请求编辑器里差不多宽才好用。
pub const FOLDER_SETTINGS_SHEET_WIDTH: f32 = 720.;

pub struct FolderSettingsSheet {
    folder: Option<Ulid>,
    pub base_url: Entity<InputState>,
    pub auth: Entity<AuthEditor>,
    pub headers: Entity<KvTable>,
    pub pre_ops: Entity<OpsTable>,
    pub post_ops: Entity<OpsTable>,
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
                            .values(cx)
                            .iter()
                            .any(|h| h.enabled && h.key.trim().eq_ignore_ascii_case(name))
                    })
                })
        });
        let headers = cx.new(|cx| KvTable::new(KvPlaceholder::Header, window, cx));
        let pre_ops = cx.new(|cx| OpsTable::new(OpsMode::Pre, window, cx));
        let post_ops = cx.new(|cx| OpsTable::new(OpsMode::Post, window, cx));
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
            // 文件夹被删 / 改名：标题与「已不存在」提示跟上（配置本身只有这里会改，不必回填）
            cx.observe_global_in::<CollectionsHandle>(window, |_, _, cx| cx.notify()),
            cx.observe_global_in::<Locale>(window, |this, window, cx| {
                this.base_url.update(cx, |s, cx| {
                    s.set_placeholder(tr!("folder_settings.base_url_placeholder"), window, cx)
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
        cx.notify();
    }

    /// 编辑器里的当前配置。
    pub fn config(&self, cx: &App) -> FolderConfig {
        FolderConfig {
            base_url: self.base_url.read(cx).value().trim().to_string(),
            auth: self.auth.read(cx).config(cx),
            headers: self.headers.read(cx).values(cx),
            pre_ops: self.pre_ops.read(cx).pre_ops(cx),
            post_ops: self.post_ops.read(cx).post_ops(cx),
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
}

fn section_label(text: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text)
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
            .child(h_flex().h_2())
            .into_any_element()
    }
}
