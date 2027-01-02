//! 设置 → 请求 →「客户端证书」：mTLS 证书表的查看、新增与删除。
//!
//! 表本身就在全局设置里（[`settings::update`] 写盘 + 重建 client）；这里只是新增表单的
//! 临时状态。新增时当场读一遍证书校验——读不出来就不加，免得到发送时才发现。

use std::path::PathBuf;
use std::rc::Rc;

use getcat_core::client_cert::load_identity_pem;
use getcat_core::model::{ClientCert, ClientCertKind};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    tab::TabBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{Locale, tr};
use crate::state::settings;

/// 文件选择对应的槽位。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Cert,
    Key,
    Pkcs12,
}

type ReadCertsFn = Rc<dyn Fn(&App) -> Vec<ClientCert>>;
type ChangeCertsFn = Rc<dyn Fn(Vec<ClientCert>, &mut App)>;

pub struct ClientCertsEditor {
    id_prefix: &'static str,
    host: Entity<InputState>,
    password: Entity<InputState>,
    pkcs12: bool,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    p12: Option<PathBuf>,
    error: Option<SharedString>,
    read_current: ReadCertsFn,
    on_change: ChangeCertsFn,
    _subscriptions: Vec<Subscription>,
}

impl ClientCertsEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with(
            "client-cert",
            |cx| settings::current(cx).request.client_certs.clone(),
            |certs, cx| settings::update(cx, |s| s.request.client_certs = certs),
            window,
            cx,
        )
    }

    pub fn new_with(
        id_prefix: &'static str,
        read_current: impl Fn(&App) -> Vec<ClientCert> + 'static,
        on_change: impl Fn(Vec<ClientCert>, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("settings.client_cert_host_placeholder"))
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("settings.client_cert_password"))
                .masked(true)
        });
        let subs = vec![cx.observe_global_in::<Locale>(window, |this, window, cx| {
            this.host.update(cx, |s, cx| {
                s.set_placeholder(tr!("settings.client_cert_host_placeholder"), window, cx)
            });
            this.password.update(cx, |s, cx| {
                s.set_placeholder(tr!("settings.client_cert_password"), window, cx)
            });
        })];
        Self {
            id_prefix,
            host,
            password,
            pkcs12: false,
            cert: None,
            key: None,
            p12: None,
            error: None,
            read_current: Rc::new(read_current),
            on_change: Rc::new(on_change),
            _subscriptions: subs,
        }
    }

    fn choose(&mut self, slot: Slot, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("common.choose")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.pop() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.set_path(slot, path);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_path(&mut self, slot: Slot, path: PathBuf) {
        match slot {
            Slot::Cert => self.cert = Some(path),
            Slot::Key => self.key = Some(path),
            Slot::Pkcs12 => self.p12 = Some(path),
        }
        self.error = None;
    }

    /// 校验并加入设置。主机为空、文件没选或读不出来时给出错误、不加入。
    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.read(cx).value().trim().to_string();
        if host.is_empty() {
            self.error = Some(tr!("settings.client_cert_error_host"));
            cx.notify();
            return;
        }
        let kind = if self.pkcs12 {
            ClientCertKind::Pkcs12 {
                path: self.p12.clone().unwrap_or_default(),
                password: self.password.read(cx).value().to_string(),
            }
        } else {
            ClientCertKind::Pem {
                cert: self.cert.clone().unwrap_or_default(),
                key: self.key.clone().unwrap_or_default(),
            }
        };
        let cert = ClientCert { host, kind };
        let check = load_identity_pem(&cert).and_then(|pem| reqwest_identity_check(&pem));
        if let Err(err) = check {
            self.error = Some(tr!("settings.client_cert_error_load", error = err));
            cx.notify();
            return;
        }
        let mut certs = (self.read_current)(cx);
        certs.push(cert);
        (self.on_change)(certs, cx);
        self.host.update(cx, |s, cx| s.set_value("", window, cx));
        self.password
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.cert = None;
        self.key = None;
        self.p12 = None;
        self.error = None;
        cx.notify();
    }

    pub fn remove(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut certs = (self.read_current)(cx);
        if index < certs.len() {
            certs.remove(index);
            (self.on_change)(certs, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn set_form(
        &mut self,
        host: &str,
        kind: ClientCertKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = host.to_string();
        self.host.update(cx, |s, cx| s.set_value(host, window, cx));
        match kind {
            ClientCertKind::Pem { cert, key } => {
                self.pkcs12 = false;
                self.set_path(Slot::Cert, cert);
                self.set_path(Slot::Key, key);
            }
            ClientCertKind::Pkcs12 { path, password } => {
                self.pkcs12 = true;
                self.set_path(Slot::Pkcs12, path);
                self.password
                    .update(cx, |s, cx| s.set_value(password, window, cx));
            }
        }
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    fn file_button(
        &self,
        id: (&'static str, usize),
        slot: Slot,
        label: SharedString,
        current: Option<&PathBuf>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name: SharedString = current
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned().into())
            .unwrap_or_else(|| tr!("settings.client_cert_no_file"));
        h_flex()
            .gap_2()
            .items_center()
            .child(
                Button::new(id)
                    .outline()
                    .small()
                    .label(label.clone())
                    .accessibility_label(label)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose(slot, window, cx)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(name),
            )
    }
}

/// 与发送时同一道检查：reqwest 能不能把它当身份用（私钥格式不支持等）。
fn reqwest_identity_check(pem: &[u8]) -> Result<(), String> {
    getcat_core::http::check_identity_pem(pem)
}

fn describe(cert: &ClientCert) -> String {
    let file = |p: &PathBuf| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    match &cert.kind {
        ClientCertKind::Pem { cert, key } => format!("PEM · {} + {}", file(cert), file(key)),
        ClientCertKind::Pkcs12 { path, .. } => format!("PKCS#12 · {}", file(path)),
    }
}

impl Render for ClientCertsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let certs = (self.read_current)(cx);
        let prefix = self.id_prefix;
        let mut list = v_flex().gap_1();
        for (ix, cert) in certs.iter().enumerate() {
            let host = cert.host.clone();
            list = list.child(
                h_flex()
                    .id((prefix, 1000 + ix))
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(host.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(describe(cert)),
                    )
                    .child(
                        Button::new((prefix, 2000 + ix))
                            .ghost()
                            .xsmall()
                            .label(tr!("cookies.delete"))
                            .accessibility_label(tr!(
                                "settings.client_cert_remove_aria",
                                host = host
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
                    ),
            );
        }
        v_flex()
            .id((prefix, 0usize))
            .w_full()
            .gap_3()
            .when(certs.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("settings.client_cert_empty")),
                )
            })
            .child(list)
            .child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.host)
                                        .small()
                                        .aria_label(tr!("settings.client_cert_host")),
                                ),
                            )
                            .child(
                                TabBar::new((prefix, 10usize))
                                    .segmented()
                                    .small()
                                    .selected_index(usize::from(self.pkcs12))
                                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                        this.pkcs12 = *ix == 1;
                                        this.error = None;
                                        cx.notify();
                                    }))
                                    .child("PEM")
                                    .child("PKCS#12"),
                            ),
                    )
                    .map(|el| {
                        if self.pkcs12 {
                            el.child(self.file_button(
                                (prefix, 11usize),
                                Slot::Pkcs12,
                                tr!("settings.client_cert_choose_p12"),
                                self.p12.as_ref(),
                                cx,
                            ))
                            .child(
                                Input::new(&self.password)
                                    .small()
                                    .aria_label(tr!("settings.client_cert_password")),
                            )
                        } else {
                            el.child(self.file_button(
                                (prefix, 12usize),
                                Slot::Cert,
                                tr!("settings.client_cert_choose_cert"),
                                self.cert.as_ref(),
                                cx,
                            ))
                            .child(self.file_button(
                                (prefix, 13usize),
                                Slot::Key,
                                tr!("settings.client_cert_choose_key"),
                                self.key.as_ref(),
                                cx,
                            ))
                        }
                    })
                    .when_some(self.error.clone(), |el, error| {
                        el.child(div().text_xs().text_color(cx.theme().danger).child(error))
                    })
                    .child(
                        h_flex().justify_end().child(
                            Button::new((prefix, 14usize))
                                .primary()
                                .small()
                                .label(tr!("settings.client_cert_add"))
                                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                        ),
                    ),
            )
    }
}
