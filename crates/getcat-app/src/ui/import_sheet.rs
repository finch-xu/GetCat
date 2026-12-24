//! 「导入集合」抽屉：选一个 Postman 集合 / OpenAPI / Swagger 文件，先看摘要与没能原样搬过来的
//! 东西，确认后整个落进侧栏（新的根文件夹）。
//!
//! 与 cURL 抽屉同一条约束：正文是独立实体，`Sheet` 的 builder 里不碰 `Workspace`。
//! 读文件与解析都在后台线程，几 MB 的规范也不卡界面。

use std::path::PathBuf;

use getcat_core::import::bundle::{ImportBundle, ImportError, ImportFormat, WarningKind};
use getcat_core::import::import_collection;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;

pub const IMPORT_SHEET_WIDTH: f32 = 560.;

/// File extensions recognized by collection import (Postman, OpenAPI/Swagger, Insomnia v4,
/// HAR 1.2, and Bruno `.bru`/JSON).
pub const SUPPORTED_IMPORT_EXTENSIONS: &[&str] = &["json", "yaml", "yml", "har", "bru"];

/// Returns `true` when `path` carries one of [`SUPPORTED_IMPORT_EXTENSIONS`] (case-insensitive).
#[cfg(test)]
pub fn is_supported_import_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SUPPORTED_IMPORT_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

enum Status {
    Idle,
    Loading,
    Ready {
        format: ImportFormat,
        bundle: ImportBundle,
    },
    Failed(SharedString),
}

pub struct ImportSheet {
    file: Option<PathBuf>,
    status: Status,
    /// 每次选文件加一；晚到的旧解析结果对不上就丢掉。
    generation: u64,
}

impl ImportSheet {
    pub fn new() -> Self {
        Self {
            file: None,
            status: Status::Idle,
            generation: 0,
        }
    }

    pub fn bundle(&self) -> Option<&ImportBundle> {
        match &self.status {
            Status::Ready { bundle, .. } => Some(bundle),
            _ => None,
        }
    }

    /// 导入时把结果交出去，抽屉回到初始状态。
    pub fn take_bundle(&mut self, cx: &mut Context<Self>) -> Option<ImportBundle> {
        let status = std::mem::replace(&mut self.status, Status::Idle);
        self.file = None;
        cx.notify();
        match status {
            Status::Ready { bundle, .. } => Some(bundle),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn error_text(&self) -> Option<SharedString> {
        match &self.status {
            Status::Failed(e) => Some(e.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn load_text_for_test(&mut self, text: &str, path: &str, cx: &mut Context<Self>) {
        self.file = Some(PathBuf::from(path));
        let result = import_collection(text, Some(path)).map_err(|e| error_text(&e));
        self.finish(result, cx);
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("docs_auth_ui.import_choose_prompt")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let Ok(generation) = this.update(cx, |this, cx| {
                this.generation += 1;
                this.file = Some(path.clone());
                this.status = Status::Loading;
                cx.notify();
                this.generation
            }) else {
                return;
            };
            let result = cx
                .background_spawn(async move {
                    let text = std::fs::read_to_string(&path).map_err(|e| {
                        tr!("tools.import_collection.error_read", error = e.to_string())
                    })?;
                    let spec = path.to_string_lossy().into_owned();
                    import_collection(&text, Some(&spec)).map_err(|e| error_text(&e))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.finish(result, cx);
                }
            });
        })
        .detach();
    }

    fn finish(
        &mut self,
        result: Result<(ImportFormat, ImportBundle), SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = match result {
            Ok((format, bundle)) => Status::Ready { format, bundle },
            Err(e) => Status::Failed(e),
        };
        cx.notify();
    }
}

impl Default for ImportSheet {
    fn default() -> Self {
        Self::new()
    }
}

fn error_text(error: &ImportError) -> SharedString {
    match error {
        ImportError::UnknownFormat => tr!("docs_auth_ui.import_error_unknown"),
        other => tr!(
            "tools.import_collection.error_parse",
            error = other.to_string()
        ),
    }
}

fn format_label(format: ImportFormat) -> SharedString {
    match format {
        ImportFormat::Postman => tr!("tools.import_collection.format_postman"),
        ImportFormat::OpenApi3 => tr!("tools.import_collection.format_openapi3"),
        ImportFormat::Swagger2 => tr!("tools.import_collection.format_swagger2"),
        ImportFormat::Insomnia => tr!("tools.import_collection.format_insomnia"),
        ImportFormat::Har => tr!("tools.import_collection.format_har"),
        ImportFormat::Bruno => tr!("tools.import_collection.format_bruno"),
    }
}

fn warning_label(location: &str, kind: &WarningKind) -> SharedString {
    match kind {
        WarningKind::ScriptSkipped => {
            tr!("tools.import_collection.warn_script", location = location)
        }
        WarningKind::UnsupportedAuth(d) => tr!(
            "tools.import_collection.warn_auth",
            location = location,
            detail = d
        ),
        WarningKind::UnsupportedBody(d) => tr!(
            "tools.import_collection.warn_body",
            location = location,
            detail = d
        ),
        WarningKind::Unsupported(d) => tr!(
            "tools.import_collection.warn_other",
            location = location,
            detail = d
        ),
    }
}

impl Render for ImportSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let muted = cx.theme().muted_foreground;
        let file_name: SharedString = self
            .file
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned().into())
            .unwrap_or_default();
        let loading = matches!(self.status, Status::Loading);
        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .px_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.import_hint")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.import_formats_label")),
                    )
                    .child(h_flex().gap_1().flex_wrap().children(
                        SUPPORTED_IMPORT_EXTENSIONS.iter().map(|ext| {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(11.))
                                .text_color(muted)
                                .child(format!(".{ext}"))
                        }),
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("import-collection-choose")
                            .outline()
                            .small()
                            .label(tr!("tools.import_collection.choose"))
                            .accessibility_label(tr!("tools.import_collection.choose"))
                            .disabled(loading)
                            .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(file_name),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.render_status(cx)))
    }
}

impl ImportSheet {
    fn render_status(&self, cx: &Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.status {
            Status::Idle => div().into_any_element(),
            Status::Loading => div()
                .px_1()
                .text_sm()
                .text_color(muted)
                .child(tr!("tools.import_collection.loading"))
                .into_any_element(),
            Status::Failed(error) => div()
                .px_1()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(error.clone())
                .into_any_element(),
            Status::Ready { format, bundle } => {
                let root: SharedString = bundle
                    .root()
                    .map(|f| f.name.clone())
                    .unwrap_or_default()
                    .into();
                v_flex()
                    .size_full()
                    .min_h_0()
                    .gap_2()
                    .child(
                        div()
                            .px_1()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(root),
                    )
                    .child(div().px_1().text_xs().text_color(muted).child(tr!(
                        "tools.import_collection.summary",
                        format = format_label(*format),
                        folders = bundle.folders.len().saturating_sub(1),
                        requests = bundle.requests.len()
                    )))
                    .when(!bundle.warnings.is_empty(), |v| {
                        v.child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .mt_1()
                                .gap_1()
                                .child(
                                    div()
                                        .px_1()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().warning)
                                        .child(tr!(
                                            "tools.import_collection.warnings",
                                            count = bundle.warnings.len()
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .id("import-collection-warnings")
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .gap_0p5()
                                        .children(bundle.warnings.iter().map(|w| {
                                            div()
                                                .px_1()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(warning_label(&w.location, &w.kind))
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
        }
    }
}

/// 抽屉底部的「导入」按钮（footer 回调不在 builder 的 `Fn` 里，可以 update 宿主）。
pub fn collection_import_button(
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex().w_full().justify_end().child(
        Button::new("collection-import")
            .primary()
            .small()
            .label(tr!("tools.import_collection.import"))
            .accessibility_label(tr!("tools.import_collection.import"))
            .disabled(!enabled)
            .on_click(on_click),
    )
}

#[cfg(test)]
mod tests {
    use super::{ImportSheet, is_supported_import_extension};
    use gpui_kit::TestAppContext;
    use std::path::Path;

    #[test]
    fn supported_extensions_cover_postman_openapi_insomnia_har_and_bruno() {
        for ext in ["json", "yaml", "yml", "har", "bru", "JSON", "BRU"] {
            let p = format!("collection.{ext}");
            assert!(is_supported_import_extension(Path::new(&p)), "expected {p}");
        }
        assert!(!is_supported_import_extension(Path::new("notes.txt")));
    }

    #[gpui_kit::test]
    fn bruno_file_imports_cleanly_in_sheet(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
        });
        let (sheet, visual_cx) = cx.add_window_view(|_, _| ImportSheet::new());
        let bru = "meta {\n  name: List Users\n  type: http\n}\n\nget {\n  url: https://api.example.com/users\n}\n";
        visual_cx.update(|_, cx| {
            sheet.update(cx, |s, cx| s.load_text_for_test(bru, "list-users.bru", cx));
        });
        visual_cx.read(|app| {
            let bundle = sheet.read(app).bundle().expect("bruno bundle");
            assert_eq!(bundle.requests.len(), 1);
            assert_eq!(bundle.requests[0].name, "List Users");
        });
    }
}
