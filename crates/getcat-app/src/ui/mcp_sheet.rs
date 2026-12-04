//! 「MCP」抽屉：服务器地址、协议版本与请求头，连接后的列表 / 表单 / 结果由 [`McpSession`] 负责。

use getcat_core::mcp::{McpTarget, McpVersion, SESSION_VERSION, STATELESS_VERSION};
use getcat_core::vars;
use gpui_kit::component::{
    ActiveTheme, Selectable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::*;

use crate::i18n::tr;
use crate::state::mcp::{McpPhase, McpSession};
use crate::state::variables;
use crate::ui::kv_table::{KvPlaceholder, KvTable};

pub const MCP_SHEET_WIDTH: f32 = 640.;

pub struct McpSheet {
    pub url: Entity<InputState>,
    pub headers: Entity<KvTable>,
    pub version: McpVersion,
    pub session: Entity<McpSession>,
}

impl McpSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:8765/mcp"));
        let headers = cx.new(|cx| KvTable::new(KvPlaceholder::Header, window, cx));
        let session = cx.new(|cx| McpSession::new(window, cx));
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        Self {
            url,
            headers,
            version: McpVersion::Stateless2026,
            session,
        }
    }

    pub fn set_version(&mut self, version: McpVersion, cx: &mut Context<Self>) {
        self.version = version;
        cx.notify();
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        // URL 与请求头的 {{var}} 按全局变量 + 当前环境展开
        let sets = variables::variables(cx);
        let ctx = sets.context(&[]);
        let mut resolver = vars::Resolver::new(&ctx);
        let mut url = self.url.read(cx).value().to_string();
        resolver.resolve_in(&mut url);
        let headers: Vec<(String, String)> = self
            .headers
            .read(cx)
            .values(cx)
            .into_iter()
            .filter(|h| h.enabled && !h.key.trim().is_empty())
            .map(|h| {
                let mut v = h.value;
                resolver.resolve_in(&mut v);
                (h.key.trim().to_string(), v)
            })
            .collect();
        let target = McpTarget {
            url,
            headers,
            version: self.version,
        };
        self.session.update(cx, |s, cx| s.connect(target, cx));
    }
}

impl Render for McpSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let connecting = matches!(self.session.read(cx).phase, McpPhase::Connecting);
        let version_button = |id: &'static str, v: McpVersion, label: SharedString| {
            Button::new(id)
                .small()
                .outline()
                .label(label.clone())
                .accessibility_label(label)
                .selected(self.version == v)
                .on_click(cx.listener(move |this, _, _, cx| this.set_version(v, cx)))
        };
        v_flex()
            .id("mcp-sheet")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.url)
                                .small()
                                .aria_label(tr!("mcp.url_aria")),
                        ),
                    )
                    .child(
                        Button::new("mcp-connect")
                            .primary()
                            .small()
                            .label(tr!("mcp.connect"))
                            .accessibility_label(tr!("mcp.connect"))
                            .loading(connecting)
                            .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_xs().text_color(muted).child(tr!("mcp.version")))
                    .child(version_button(
                        "mcp-version-stateless",
                        McpVersion::Stateless2026,
                        tr!("mcp.version_stateless", version = STATELESS_VERSION),
                    ))
                    .child(version_button(
                        "mcp-version-session",
                        McpVersion::Session2025,
                        tr!("mcp.version_session", version = SESSION_VERSION),
                    )),
            )
            .child(div().text_xs().text_color(muted).child(tr!("mcp.headers")))
            .child(self.headers.clone())
            .child(self.session.clone())
    }
}
