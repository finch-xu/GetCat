//! 鉴权编辑器：继承 / 无 / Bearer / Basic / Digest / API Key / AWS SigV4 / OAuth 2.0 的模式切换与字段。
//!
//! 请求 Tab 与文件夹设置面板共用。两处唯一的差别——「继承」模式下显示什么、手写请求头是否
//! 会顶掉鉴权头——由持有者在构造时以闭包注入，编辑器本身不认识 Tab 或文件夹。

use getcat_core::auth::oauth2::OAuth2Config;
use getcat_core::model::{
    ApiKeyLocation, AuthConfig, OAuth2Grant, RequestDraft, TabEnvironment, now_ms, utc_minute_label,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::TabBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::bridge;
use crate::i18n::{Locale, tr};
use crate::state::request_tab::AuthMode;
use crate::state::{oauth, variables};
use crate::ui::text::oauth_error_text;
use getcat_core::auth::oauth2_flow;
use getcat_core::model::HttpVersionPref;
use gpui_tokio::Tokio;

/// 模式、字段或 API Key 位置被用户改动。
pub enum AuthEditorEvent {
    Changed,
}

type InheritNote = Box<dyn Fn(&App) -> SharedString>;
type HeaderWritten = Box<dyn Fn(&str, &App) -> bool>;

pub struct AuthEditor {
    pub mode: AuthMode,
    pub bearer: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub apikey_key: Entity<InputState>,
    pub apikey_value: Entity<InputState>,
    pub apikey_location: ApiKeyLocation,
    pub aws_access_key: Entity<InputState>,
    pub aws_secret_key: Entity<InputState>,
    pub aws_session_token: Entity<InputState>,
    pub aws_region: Entity<InputState>,
    pub aws_service: Entity<InputState>,
    pub oauth_grant: OAuth2Grant,
    pub oauth_token_url: Entity<InputState>,
    pub oauth_auth_url: Entity<InputState>,
    pub oauth_client_id: Entity<InputState>,
    pub oauth_client_secret: Entity<InputState>,
    pub oauth_scope: Entity<InputState>,
    pub oauth_redirect_port: Entity<InputState>,
    /// 敏感字段（Token / Password / API Key Value）是否明文显示。
    pub reveal_secret: bool,
    /// Environment override of the owning tab (always `Inherit` for the folder settings panel);
    /// OAuth 2.0 settings expand `{{var}}` against it.
    environment: TabEnvironment,
    inherit_note: InheritNote,
    header_written: HeaderWritten,
    /// 「获取新令牌」进行中（授权码模式在等浏览器回调）。drop 即取消。
    oauth_task: Option<Task<()>>,
    /// 上一次获取令牌的结果（成功提示或错误说明）。
    pub oauth_message: Option<(bool, SharedString)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AuthEditorEvent> for AuthEditor {}

impl AuthEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let masked = |placeholder: SharedString, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(true)
            })
        };
        let plain = |placeholder: SharedString, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let bearer = masked(tr!("request.auth_token_placeholder"), window, cx);
        let username = plain(tr!("request.auth_username_placeholder"), window, cx);
        let password = masked(tr!("request.auth_password_placeholder"), window, cx);
        let apikey_key = plain(tr!("request.auth_key_placeholder"), window, cx);
        let apikey_value = masked(tr!("request.auth_value_placeholder"), window, cx);
        let aws_access_key = plain(tr!("request.aws_access_key_placeholder"), window, cx);
        let aws_secret_key = masked(tr!("request.aws_secret_key_placeholder"), window, cx);
        let aws_session_token = masked(tr!("request.aws_session_token_placeholder"), window, cx);
        let aws_region = plain(tr!("request.aws_region_placeholder"), window, cx);
        let aws_service = plain(tr!("request.aws_service_placeholder"), window, cx);
        let oauth_token_url = plain(tr!("request.oauth_token_url_placeholder"), window, cx);
        let oauth_auth_url = plain(tr!("request.oauth_auth_url_placeholder"), window, cx);
        let oauth_client_id = plain(tr!("request.oauth_client_id_placeholder"), window, cx);
        let oauth_client_secret =
            masked(tr!("request.oauth_client_secret_placeholder"), window, cx);
        let oauth_scope = plain(tr!("request.oauth_scope_placeholder"), window, cx);
        let oauth_redirect_port = plain(tr!("request.oauth_redirect_port_placeholder"), window, cx);

        let mut subs = Vec::new();
        for input in [
            &bearer,
            &username,
            &password,
            &apikey_key,
            &apikey_value,
            &aws_access_key,
            &aws_secret_key,
            &aws_session_token,
            &aws_region,
            &aws_service,
            &oauth_token_url,
            &oauth_auth_url,
            &oauth_client_id,
            &oauth_client_secret,
            &oauth_scope,
            &oauth_redirect_port,
        ] {
            subs.push(
                cx.subscribe_in(input, window, |_, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.emit(AuthEditorEvent::Changed);
                    }
                }),
            );
        }
        // 占位符驻留在 InputState 里，切换界面语言时要自己刷新
        subs.push(cx.observe_global_in::<Locale>(window, |this, window, cx| {
            for (input, key) in [
                (&this.bearer, "request.auth_token_placeholder"),
                (&this.username, "request.auth_username_placeholder"),
                (&this.password, "request.auth_password_placeholder"),
                (&this.apikey_key, "request.auth_key_placeholder"),
                (&this.apikey_value, "request.auth_value_placeholder"),
                (&this.aws_access_key, "request.aws_access_key_placeholder"),
                (&this.aws_secret_key, "request.aws_secret_key_placeholder"),
                (
                    &this.aws_session_token,
                    "request.aws_session_token_placeholder",
                ),
                (&this.aws_region, "request.aws_region_placeholder"),
                (&this.aws_service, "request.aws_service_placeholder"),
                (&this.oauth_token_url, "request.oauth_token_url_placeholder"),
                (&this.oauth_auth_url, "request.oauth_auth_url_placeholder"),
                (&this.oauth_client_id, "request.oauth_client_id_placeholder"),
                (
                    &this.oauth_client_secret,
                    "request.oauth_client_secret_placeholder",
                ),
                (&this.oauth_scope, "request.oauth_scope_placeholder"),
                (
                    &this.oauth_redirect_port,
                    "request.oauth_redirect_port_placeholder",
                ),
            ] {
                input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
            }
        }));

        Self {
            mode: AuthMode::Inherit,
            bearer,
            username,
            password,
            apikey_key,
            apikey_value,
            apikey_location: ApiKeyLocation::Header,
            aws_access_key,
            aws_secret_key,
            aws_session_token,
            aws_region,
            aws_service,
            oauth_grant: OAuth2Grant::ClientCredentials,
            oauth_token_url,
            oauth_auth_url,
            oauth_client_id,
            oauth_client_secret,
            oauth_scope,
            oauth_redirect_port,
            reveal_secret: false,
            environment: TabEnvironment::Inherit,
            inherit_note: Box::new(|_| tr!("request.auth_inherit_none")),
            header_written: Box::new(|_, _| false),
            oauth_task: None,
            oauth_message: None,
            _subscriptions: subs,
        }
    }

    /// 「继承」模式下的说明文字（来源文件夹、生效的鉴权类型）。
    ///
    /// 注入的闭包通常经弱引用回读持有者实体：只能在持有者**没被 update 借用**时调用
    /// （编辑器自己的 render 满足这一点），在 `owner.update(..)` 里调会二次借用 panic。
    pub fn inherit_note(mut self, f: impl Fn(&App) -> SharedString + 'static) -> Self {
        self.inherit_note = Box::new(f);
        self
    }

    /// 持有者的请求头里是否已手写了某个（启用的）头：是的话鉴权不会注入同名头，要给出提示。
    /// 借用约束同 [`Self::inherit_note`]。
    pub fn header_written(mut self, f: impl Fn(&str, &App) -> bool + 'static) -> Self {
        self.header_written = Box::new(f);
        self
    }

    pub fn config(&self, cx: &App) -> AuthConfig {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        match self.mode {
            AuthMode::Inherit => AuthConfig::Inherit,
            AuthMode::None => AuthConfig::None,
            AuthMode::Bearer => AuthConfig::Bearer {
                token: value(&self.bearer),
            },
            AuthMode::Basic => AuthConfig::Basic {
                username: value(&self.username),
                password: value(&self.password),
            },
            AuthMode::Digest => AuthConfig::Digest {
                username: value(&self.username),
                password: value(&self.password),
            },
            AuthMode::ApiKey => AuthConfig::ApiKey {
                key: value(&self.apikey_key),
                value: value(&self.apikey_value),
                location: self.apikey_location,
            },
            AuthMode::AwsSigV4 => AuthConfig::AwsSigV4 {
                access_key: value(&self.aws_access_key),
                secret_key: value(&self.aws_secret_key),
                session_token: value(&self.aws_session_token),
                region: value(&self.aws_region),
                service: value(&self.aws_service),
            },
            AuthMode::OAuth2 => AuthConfig::OAuth2 {
                grant: self.oauth_grant,
                token_url: value(&self.oauth_token_url),
                auth_url: value(&self.oauth_auth_url),
                client_id: value(&self.oauth_client_id),
                client_secret: value(&self.oauth_client_secret),
                scope: value(&self.oauth_scope),
                // 端口填错（非数字 / 越界）按随机处理，界面上有提示
                redirect_port: value(&self.oauth_redirect_port).trim().parse().unwrap_or(0),
            },
        }
    }

    /// 载入配置；不发 Changed（是程序设置，不是用户编辑）。
    pub fn set_config(&mut self, auth: &AuthConfig, window: &mut Window, cx: &mut Context<Self>) {
        let mut set = |input: &Entity<InputState>, v: &str| {
            input.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
        };
        match auth {
            AuthConfig::Inherit => self.mode = AuthMode::Inherit,
            AuthConfig::None => self.mode = AuthMode::None,
            AuthConfig::Bearer { token } => {
                self.mode = AuthMode::Bearer;
                set(&self.bearer, token);
            }
            AuthConfig::Basic { username, password } => {
                self.mode = AuthMode::Basic;
                set(&self.username, username);
                set(&self.password, password);
            }
            AuthConfig::Digest { username, password } => {
                self.mode = AuthMode::Digest;
                set(&self.username, username);
                set(&self.password, password);
            }
            AuthConfig::ApiKey {
                key,
                value,
                location,
            } => {
                self.mode = AuthMode::ApiKey;
                set(&self.apikey_key, key);
                set(&self.apikey_value, value);
                self.apikey_location = *location;
            }
            AuthConfig::AwsSigV4 {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            } => {
                self.mode = AuthMode::AwsSigV4;
                set(&self.aws_access_key, access_key);
                set(&self.aws_secret_key, secret_key);
                set(&self.aws_session_token, session_token);
                set(&self.aws_region, region);
                set(&self.aws_service, service);
            }
            AuthConfig::OAuth2 {
                grant,
                token_url,
                auth_url,
                client_id,
                client_secret,
                scope,
                redirect_port,
            } => {
                self.mode = AuthMode::OAuth2;
                self.oauth_grant = *grant;
                set(&self.oauth_token_url, token_url);
                set(&self.oauth_auth_url, auth_url);
                set(&self.oauth_client_id, client_id);
                set(&self.oauth_client_secret, client_secret);
                set(&self.oauth_scope, scope);
                let port = if *redirect_port == 0 {
                    String::new()
                } else {
                    redirect_port.to_string()
                };
                set(&self.oauth_redirect_port, &port);
            }
        }
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: AuthMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.emit(AuthEditorEvent::Changed);
            cx.notify();
        }
    }

    pub fn toggle_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_secret = !self.reveal_secret;
        let masked = !self.reveal_secret;
        for field in [
            &self.bearer,
            &self.password,
            &self.apikey_value,
            &self.aws_secret_key,
            &self.aws_session_token,
            &self.oauth_client_secret,
        ] {
            field.update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        cx.notify();
    }

    /// 当前鉴权会注入的请求头名（Authorization 或 API Key 的 Header 名）；不注入头时为 None。
    pub fn target_header(&self, cx: &App) -> Option<String> {
        match self.mode {
            AuthMode::Inherit | AuthMode::None => None,
            AuthMode::Bearer
            | AuthMode::Basic
            | AuthMode::Digest
            | AuthMode::AwsSigV4
            | AuthMode::OAuth2 => Some("Authorization".to_string()),
            AuthMode::ApiKey => {
                let key = self.apikey_key.read(cx).value().trim().to_string();
                (self.apikey_location == ApiKeyLocation::Header && !key.is_empty()).then_some(key)
            }
        }
    }

    /// 若手写的请求头已有与鉴权同名的头，返回该头名（鉴权按「不覆盖手写头」不会生效）。
    pub fn overridden_header(&self, cx: &App) -> Option<String> {
        self.target_header(cx)
            .filter(|target| (self.header_written)(target, cx))
    }

    /// 模式是否提供了具体鉴权（Tab 标签上的计数用）。
    pub fn is_configured(&self) -> bool {
        !matches!(self.mode, AuthMode::Inherit | AuthMode::None)
    }
}

impl AuthMode {
    pub fn label(self) -> SharedString {
        match self {
            AuthMode::Inherit => tr!("request.auth_inherit"),
            AuthMode::None => tr!("request.auth_none"),
            AuthMode::Bearer => tr!("request.auth_bearer"),
            AuthMode::Basic => tr!("request.auth_basic"),
            AuthMode::Digest => tr!("request.auth_digest"),
            AuthMode::ApiKey => tr!("request.auth_api_key"),
            AuthMode::AwsSigV4 => tr!("request.auth_aws_sigv4"),
            AuthMode::OAuth2 => tr!("request.auth_oauth2"),
        }
    }
}

impl AuthEditor {
    /// Follows the owning tab's environment override.
    pub fn set_environment(&mut self, environment: TabEnvironment) {
        self.environment = environment;
    }

    /// 当前 OAuth 2.0 配置，按全局变量 + 当前环境展开（令牌状态与「获取令牌」用；文件夹变量
    /// 在这里拿不到，与实际发送时展开结果可能不同——指纹不同只会表现为「没有缓存的令牌」）。
    pub fn oauth_config(&self, cx: &App) -> Option<OAuth2Config> {
        if self.mode != AuthMode::OAuth2 {
            return None;
        }
        let draft = RequestDraft {
            auth: self.config(cx),
            ..RequestDraft::default()
        };
        let env_id = self.environment.resolve(variables::variables(cx));
        let resolved = variables::resolve_for_env(cx, &[], env_id, draft).draft;
        OAuth2Config::from_auth(&resolved.auth)
    }

    pub fn set_oauth_grant(&mut self, grant: OAuth2Grant, cx: &mut Context<Self>) {
        if self.oauth_grant != grant {
            self.oauth_grant = grant;
            cx.emit(AuthEditorEvent::Changed);
            cx.notify();
        }
    }

    pub fn oauth_busy(&self) -> bool {
        self.oauth_task.is_some()
    }

    /// 「获取新令牌」：客户端凭证直接取；授权码模式起回环监听、用系统浏览器打开授权页、
    /// 等回调换令牌。再点一次（进行中）即取消。
    pub fn get_oauth_token(&mut self, cx: &mut Context<Self>) {
        if self.oauth_task.take().is_some() {
            self.oauth_message = None;
            cx.notify();
            return;
        }
        let (Some(config), Some(store)) = (self.oauth_config(cx), oauth::tokens(cx)) else {
            self.oauth_message = Some((false, tr!("request.oauth_config_incomplete")));
            cx.notify();
            return;
        };
        let client = cx
            .global::<bridge::HttpClient>()
            .0
            .default_clients()
            .get(HttpVersionPref::Auto)
            .clone();
        self.oauth_message = None;
        self.oauth_task = Some(cx.spawn(async move |this, cx| {
            let result = match config.grant {
                OAuth2Grant::ClientCredentials => {
                    Tokio::spawn_result(cx, async move {
                        Ok(oauth2_flow::fetch_now(&client, &config, &store).await)
                    })
                    .await
                }
                OAuth2Grant::AuthorizationCode => {
                    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
                    let job = Tokio::spawn_result(cx, async move {
                        Ok(oauth2_flow::authorize(
                            &client,
                            &config,
                            &store,
                            tx,
                            oauth2_flow::AUTHORIZE_TIMEOUT,
                        )
                        .await)
                    });
                    if let Ok(url) = rx.await {
                        cx.update(|cx| cx.open_url(&url));
                    }
                    job.await
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.oauth_task = None;
                this.oauth_message = Some(match result {
                    Ok(Ok(_)) => (true, tr!("request.oauth_token_obtained")),
                    Ok(Err(err)) => (false, oauth_error_text(&err)),
                    Err(err) => (false, err.to_string().into()),
                });
                oauth::persist_if_changed(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn clear_oauth_token(&mut self, cx: &mut Context<Self>) {
        if let Some(config) = self.oauth_config(cx) {
            oauth::clear(cx, &config);
        }
        cx.notify();
    }

    fn render_oauth2(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let field = |label: SharedString, input: Input, cx: &App| {
            v_flex()
                .flex_1()
                .gap_1p5()
                .child(section_label(label.clone(), cx))
                .child(input.small().aria_label(label))
        };
        let reveal = self.reveal_secret;
        let secret_label = if reveal {
            tr!("request.auth_hide_secret")
        } else {
            tr!("request.auth_show_secret")
        };
        let code = self.oauth_grant == OAuth2Grant::AuthorizationCode;
        let config = self.oauth_config(cx);
        let token = config.as_ref().and_then(|c| oauth::cached(cx, c));
        let status = match &token {
            None => tr!("request.oauth_no_token"),
            Some(t) => match t.expires_at_ms {
                Some(_) if !t.is_valid_at(now_ms()) => {
                    if t.refresh_token.is_some() {
                        tr!("request.oauth_token_expired_refreshable")
                    } else {
                        tr!("request.oauth_token_expired")
                    }
                }
                Some(at) => tr!(
                    "request.oauth_token_valid_until",
                    time = utc_minute_label(at).unwrap_or_default()
                ),
                None => tr!("request.oauth_token_cached"),
            },
        };
        v_flex()
            .gap_3()
            .max_w(px(560.))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("request.oauth_grant"), cx))
                    .child(
                        h_flex().child(
                            TabBar::new("auth-oauth-grant")
                                .segmented()
                                .small()
                                .selected_index(usize::from(code))
                                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                    let grant = if *ix == 1 {
                                        OAuth2Grant::AuthorizationCode
                                    } else {
                                        OAuth2Grant::ClientCredentials
                                    };
                                    this.set_oauth_grant(grant, cx);
                                }))
                                .child(tr!("request.oauth_grant_client_credentials"))
                                .child(tr!("request.oauth_grant_authorization_code")),
                        ),
                    ),
            )
            .when(code, |el| {
                el.child(field(
                    tr!("request.oauth_auth_url"),
                    Input::new(&self.oauth_auth_url),
                    cx,
                ))
            })
            .child(field(
                tr!("request.oauth_token_url"),
                Input::new(&self.oauth_token_url),
                cx,
            ))
            .child(
                h_flex()
                    .gap_3()
                    .child(field(
                        tr!("request.oauth_client_id"),
                        Input::new(&self.oauth_client_id),
                        cx,
                    ))
                    .child(field(
                        tr!("request.oauth_client_secret"),
                        Input::new(&self.oauth_client_secret).suffix(
                            Button::new("auth-reveal-oauth-secret")
                                .ghost()
                                .xsmall()
                                .icon(if reveal {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                })
                                .accessibility_label(secret_label.clone())
                                .tooltip(secret_label)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_secret(window, cx)
                                })),
                        ),
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(field(
                        tr!("request.oauth_scope"),
                        Input::new(&self.oauth_scope),
                        cx,
                    ))
                    .when(code, |el| {
                        el.child(div().w(px(140.)).child(field(
                            tr!("request.oauth_redirect_port"),
                            Input::new(&self.oauth_redirect_port),
                            cx,
                        )))
                    }),
            )
            .child(
                h_flex()
                    .id("oauth-token-status")
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_xs().text_color(muted).child(status))
                    .children(self.render_oauth_actions(token.is_some(), cx)),
            )
            .when(self.oauth_busy() && code, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr!("request.oauth_waiting_browser")),
                )
            })
            .when_some(self.oauth_message.clone(), |el, (ok, message)| {
                el.child(
                    div()
                        .id("oauth-message")
                        .text_xs()
                        .text_color(if ok {
                            cx.theme().success
                        } else {
                            cx.theme().danger
                        })
                        .child(message),
                )
            })
    }

    /// 令牌状态行右侧的按钮。
    fn render_oauth_actions(&self, has_token: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let busy = self.oauth_busy();
        let waiting_browser = busy && self.oauth_grant == OAuth2Grant::AuthorizationCode;
        vec![
            Button::new("oauth-get-token")
                .outline()
                .small()
                .label(if busy {
                    tr!("request.oauth_cancel")
                } else {
                    tr!("request.oauth_get_token")
                })
                .when(waiting_browser, |b| {
                    b.tooltip(tr!("request.oauth_waiting_browser"))
                })
                .on_click(cx.listener(|this, _, _, cx| this.get_oauth_token(cx)))
                .into_any_element(),
            Button::new("oauth-clear-token")
                .ghost()
                .small()
                .label(tr!("request.oauth_clear_token"))
                .disabled(!has_token)
                .on_click(cx.listener(|this, _, _, cx| this.clear_oauth_token(cx)))
                .into_any_element(),
        ]
    }

    /// 模式选择：下拉菜单。类型多了（Digest、签名、OAuth）分段控件放不下。
    /// builder 是 `Fn`、每帧可能在本实体 render 内求值，只握弱引用。
    fn render_mode_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let current = self.mode;
        let label = current.label();
        Button::new("auth-mode")
            .outline()
            .small()
            .label(label.clone())
            .dropdown_caret(true)
            .accessibility_label(tr!("request.auth_mode_aria", mode = label))
            .dropdown_menu(move |mut menu, _, _| {
                for mode in AuthMode::ALL {
                    let me = me.clone();
                    menu = menu.item(
                        PopupMenuItem::new(mode.label())
                            .checked(mode == current)
                            .on_click(move |_, _, cx| {
                                if let Some(me) = me.upgrade() {
                                    me.update(cx, |this, cx| this.set_mode(mode, cx));
                                }
                            }),
                    );
                }
                menu
            })
    }
}

fn section_label(text: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

impl Render for AuthEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let reveal = self.reveal_secret;
        let overridden = self.overridden_header(cx);
        let muted = cx.theme().muted_foreground;
        let secret_toggle = |id: &'static str, cx: &mut Context<Self>| {
            let label = if reveal {
                tr!("request.auth_hide_secret")
            } else {
                tr!("request.auth_show_secret")
            };
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(if reveal {
                    IconName::EyeOff
                } else {
                    IconName::Eye
                })
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_secret(window, cx)))
        };
        let field = |label: SharedString, input: Input, cx: &App| {
            v_flex()
                .gap_1p5()
                .child(section_label(label.clone(), cx))
                .child(input.small().aria_label(label))
        };

        v_flex()
            .gap_3()
            .child(h_flex().child(self.render_mode_picker(cx)))
            .when_some(overridden, |v, header| {
                v.child(
                    Alert::warning(
                        "auth-overridden",
                        tr!("request.auth_overridden_hint", header = header),
                    )
                    .xsmall(),
                )
            })
            .child(match mode {
                AuthMode::Inherit => div()
                    .id("auth-inherited")
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child((self.inherit_note)(cx))
                    .into_any_element(),
                AuthMode::None => div()
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child(tr!("request.auth_none_desc"))
                    .into_any_element(),
                AuthMode::Bearer => v_flex()
                    .max_w(px(560.))
                    .child(field(
                        tr!("request.auth_token_label"),
                        Input::new(&self.bearer).suffix(secret_toggle("auth-reveal-bearer", cx)),
                        cx,
                    ))
                    .into_any_element(),
                AuthMode::Basic | AuthMode::Digest => v_flex()
                    .gap_3()
                    .max_w(px(560.))
                    .child(field(
                        tr!("request.auth_username_label"),
                        Input::new(&self.username),
                        cx,
                    ))
                    .child(field(
                        tr!("request.auth_password_label"),
                        Input::new(&self.password)
                            .suffix(secret_toggle("auth-reveal-password", cx)),
                        cx,
                    ))
                    .into_any_element(),
                AuthMode::ApiKey => v_flex()
                    .gap_3()
                    .max_w(px(560.))
                    .child(field(
                        tr!("request.auth_key_label"),
                        Input::new(&self.apikey_key),
                        cx,
                    ))
                    .child(field(
                        tr!("request.auth_value_label"),
                        Input::new(&self.apikey_value)
                            .suffix(secret_toggle("auth-reveal-apikey", cx)),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("request.auth_add_to_label"), cx))
                            .child(
                                h_flex().child(
                                    TabBar::new("auth-apikey-location")
                                        .segmented()
                                        .small()
                                        .selected_index(self.apikey_location.index())
                                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                            let next = ApiKeyLocation::from_index(*ix);
                                            if this.apikey_location != next {
                                                this.apikey_location = next;
                                                cx.emit(AuthEditorEvent::Changed);
                                                cx.notify();
                                            }
                                        }))
                                        .child(tr!("request.auth_location_header"))
                                        .child(tr!("request.auth_location_query")),
                                ),
                            ),
                    )
                    .into_any_element(),
                AuthMode::OAuth2 => self.render_oauth2(cx).into_any_element(),
                AuthMode::AwsSigV4 => v_flex()
                    .gap_3()
                    .max_w(px(560.))
                    .child(field(
                        tr!("request.aws_access_key"),
                        Input::new(&self.aws_access_key),
                        cx,
                    ))
                    .child(field(
                        tr!("request.aws_secret_key"),
                        Input::new(&self.aws_secret_key)
                            .suffix(secret_toggle("auth-reveal-aws-secret", cx)),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_3()
                            .child(div().flex_1().child(field(
                                tr!("request.aws_region"),
                                Input::new(&self.aws_region),
                                cx,
                            )))
                            .child(div().flex_1().child(field(
                                tr!("request.aws_service"),
                                Input::new(&self.aws_service),
                                cx,
                            ))),
                    )
                    .child(field(
                        tr!("request.aws_session_token"),
                        Input::new(&self.aws_session_token)
                            .suffix(secret_toggle("auth-reveal-aws-token", cx)),
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("request.aws_sigv4_hint")),
                    )
                    .into_any_element(),
            })
    }
}
