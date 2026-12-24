//! 鉴权编辑器：继承 / 无 / Bearer / Basic / Digest / API Key / AWS SigV4 / OAuth 2.0 的模式切换与字段。
//!
//! 请求 Tab 与文件夹设置面板共用。两处唯一的差别——「继承」模式下显示什么、手写请求头是否
//! 会顶掉鉴权头——由持有者在构造时以闭包注入，编辑器本身不认识 Tab 或文件夹。

use getcat_core::auth::oauth2::OAuth2Config;
use getcat_core::model::{
    ApiKeyLocation, AuthConfig, JwtAlgorithm, OAuth2Grant, RequestDraft, TabEnvironment, now_ms,
    utc_minute_label,
};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::TabBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement,
    IntoElement, ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, Window, div, px,
};

use crate::bridge;
use crate::i18n::{Locale, tr};
use crate::state::request_tab::AuthMode;
use crate::state::{oauth, variables};
use crate::ui::section_label;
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

struct BasicInputs {
    username: Entity<InputState>,
    password: Entity<InputState>,
}

struct ApiKeyInputs {
    key: Entity<InputState>,
    value: Entity<InputState>,
}

struct AwsSigV4Inputs {
    access_key: Entity<InputState>,
    secret_key: Entity<InputState>,
    session_token: Entity<InputState>,
    region: Entity<InputState>,
    service: Entity<InputState>,
}

struct OAuth2Inputs {
    token_url: Entity<InputState>,
    auth_url: Entity<InputState>,
    client_id: Entity<InputState>,
    client_secret: Entity<InputState>,
    scope: Entity<InputState>,
    redirect_port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    device_auth_url: Entity<InputState>,
    audience: Entity<InputState>,
}

struct JwtBearerInputs {
    secret: Entity<InputState>,
    private_key: Entity<EditorState>,
    payload: Entity<EditorState>,
    header_prefix: Entity<InputState>,
}

pub struct AuthEditor {
    pub mode: AuthMode,
    pub bearer: Option<Entity<InputState>>,
    basic: Option<BasicInputs>,
    apikey: Option<ApiKeyInputs>,
    pub apikey_location: ApiKeyLocation,
    aws: Option<AwsSigV4Inputs>,
    pub oauth_grant: OAuth2Grant,
    pub oauth_client_auth_in_body: bool,
    pub oauth_use_id_token: bool,
    oauth2: Option<OAuth2Inputs>,
    pub jwt_algorithm: JwtAlgorithm,
    pub jwt_secret_base64: bool,
    jwt: Option<JwtBearerInputs>,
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
        let subs = vec![
            // Placeholders live inside InputState; refresh only materialized inputs on locale switch.
            cx.observe_global_in::<Locale>(window, Self::refresh_placeholders),
        ];

        Self {
            mode: AuthMode::Inherit,
            bearer: None,
            basic: None,
            apikey: None,
            apikey_location: ApiKeyLocation::Header,
            aws: None,
            oauth_grant: OAuth2Grant::ClientCredentials,
            oauth_client_auth_in_body: false,
            oauth_use_id_token: false,
            oauth2: None,
            jwt_algorithm: JwtAlgorithm::Hs256,
            jwt_secret_base64: false,
            jwt: None,
            reveal_secret: false,
            environment: TabEnvironment::Inherit,
            inherit_note: Box::new(|_| tr!("request.auth_inherit_none")),
            header_written: Box::new(|_, _| false),
            oauth_task: None,
            oauth_message: None,
            _subscriptions: subs,
        }
    }

    fn new_input(
        &mut self,
        placeholder: SharedString,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let masked = secret && !self.reveal_secret;
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx).placeholder(placeholder);
            if masked { state.masked(true) } else { state }
        });
        self._subscriptions.push(cx.subscribe_in(
            &input,
            window,
            |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(AuthEditorEvent::Changed);
                }
            },
        ));
        input
    }

    pub fn ensure_bearer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> &Entity<InputState> {
        if self.bearer.is_none() {
            let bearer = self.new_input(tr!("request.auth_token_placeholder"), true, window, cx);
            self.bearer = Some(bearer);
        }
        self.bearer.as_ref().expect("initialized above")
    }

    fn ensure_basic(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &BasicInputs {
        if self.basic.is_none() {
            let username =
                self.new_input(tr!("request.auth_username_placeholder"), false, window, cx);
            let password =
                self.new_input(tr!("request.auth_password_placeholder"), true, window, cx);
            self.basic = Some(BasicInputs { username, password });
        }
        self.basic.as_ref().expect("initialized above")
    }

    fn ensure_apikey(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &ApiKeyInputs {
        if self.apikey.is_none() {
            let key = self.new_input(tr!("request.auth_key_placeholder"), false, window, cx);
            let value = self.new_input(tr!("request.auth_value_placeholder"), true, window, cx);
            self.apikey = Some(ApiKeyInputs { key, value });
        }
        self.apikey.as_ref().expect("initialized above")
    }

    fn ensure_aws(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &AwsSigV4Inputs {
        if self.aws.is_none() {
            let access_key =
                self.new_input(tr!("request.aws_access_key_placeholder"), false, window, cx);
            let secret_key =
                self.new_input(tr!("request.aws_secret_key_placeholder"), true, window, cx);
            let session_token = self.new_input(
                tr!("request.aws_session_token_placeholder"),
                true,
                window,
                cx,
            );
            let region = self.new_input(tr!("request.aws_region_placeholder"), false, window, cx);
            let service = self.new_input(tr!("request.aws_service_placeholder"), false, window, cx);
            self.aws = Some(AwsSigV4Inputs {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            });
        }
        self.aws.as_ref().expect("initialized above")
    }

    fn ensure_oauth2(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &OAuth2Inputs {
        if self.oauth2.is_none() {
            let token_url = self.new_input(
                tr!("request.oauth_token_url_placeholder"),
                false,
                window,
                cx,
            );
            let auth_url =
                self.new_input(tr!("request.oauth_auth_url_placeholder"), false, window, cx);
            let client_id = self.new_input(
                tr!("request.oauth_client_id_placeholder"),
                false,
                window,
                cx,
            );
            let client_secret = self.new_input(
                tr!("request.oauth_client_secret_placeholder"),
                true,
                window,
                cx,
            );
            let scope = self.new_input(tr!("request.oauth_scope_placeholder"), false, window, cx);
            let redirect_port = self.new_input(
                tr!("request.oauth_redirect_port_placeholder"),
                false,
                window,
                cx,
            );
            let username = self.new_input(
                tr!("docs_auth_ui.oauth_username_placeholder"),
                false,
                window,
                cx,
            );
            let password = self.new_input(
                tr!("docs_auth_ui.oauth_password_placeholder"),
                true,
                window,
                cx,
            );
            let device_auth_url = self.new_input(
                tr!("docs_auth_ui.oauth_device_auth_url_placeholder"),
                false,
                window,
                cx,
            );
            let audience = self.new_input(
                tr!("docs_auth_ui.oauth_audience_placeholder"),
                false,
                window,
                cx,
            );
            self.oauth2 = Some(OAuth2Inputs {
                token_url,
                auth_url,
                client_id,
                client_secret,
                scope,
                redirect_port,
                username,
                password,
                device_auth_url,
                audience,
            });
        }
        self.oauth2.as_ref().expect("initialized above")
    }

    fn ensure_jwt(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &JwtBearerInputs {
        if self.jwt.is_none() {
            let secret =
                self.new_input(tr!("docs_auth_ui.jwt_secret_placeholder"), true, window, cx);
            let private_key = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("text")
                    .line_number(true)
                    .soft_wrap(true)
                    .placeholder(tr!("docs_auth_ui.jwt_secret_asymmetric_hint"))
            });
            self._subscriptions.push(cx.subscribe_in(
                &private_key,
                window,
                |_, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.emit(AuthEditorEvent::Changed);
                    }
                },
            ));
            let header_prefix = self.new_input(
                tr!("docs_auth_ui.jwt_header_prefix_placeholder"),
                false,
                window,
                cx,
            );
            header_prefix.update(cx, |s, cx| s.set_value("Bearer", window, cx));
            let payload = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("json")
                    .line_number(true)
                    .soft_wrap(true)
            });
            self._subscriptions.push(cx.subscribe_in(
                &payload,
                window,
                |_, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.emit(AuthEditorEvent::Changed);
                    }
                },
            ));
            self.jwt = Some(JwtBearerInputs {
                secret,
                private_key,
                payload,
                header_prefix,
            });
        }
        self.jwt.as_ref().expect("initialized above")
    }

    fn refresh_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut update = |input: &Entity<InputState>, key: &'static str| {
            input.update(cx, |s, cx| s.set_placeholder(tr!(key), window, cx));
        };
        if let Some(bearer) = &self.bearer {
            update(bearer, "request.auth_token_placeholder");
        }
        if let Some(basic) = &self.basic {
            update(&basic.username, "request.auth_username_placeholder");
            update(&basic.password, "request.auth_password_placeholder");
        }
        if let Some(apikey) = &self.apikey {
            update(&apikey.key, "request.auth_key_placeholder");
            update(&apikey.value, "request.auth_value_placeholder");
        }
        if let Some(aws) = &self.aws {
            update(&aws.access_key, "request.aws_access_key_placeholder");
            update(&aws.secret_key, "request.aws_secret_key_placeholder");
            update(&aws.session_token, "request.aws_session_token_placeholder");
            update(&aws.region, "request.aws_region_placeholder");
            update(&aws.service, "request.aws_service_placeholder");
        }
        if let Some(oauth) = &self.oauth2 {
            update(&oauth.token_url, "request.oauth_token_url_placeholder");
            update(&oauth.auth_url, "request.oauth_auth_url_placeholder");
            update(&oauth.client_id, "request.oauth_client_id_placeholder");
            update(
                &oauth.client_secret,
                "request.oauth_client_secret_placeholder",
            );
            update(&oauth.scope, "request.oauth_scope_placeholder");
            update(
                &oauth.redirect_port,
                "request.oauth_redirect_port_placeholder",
            );
            update(&oauth.username, "docs_auth_ui.oauth_username_placeholder");
            update(&oauth.password, "docs_auth_ui.oauth_password_placeholder");
            update(
                &oauth.device_auth_url,
                "docs_auth_ui.oauth_device_auth_url_placeholder",
            );
            update(&oauth.audience, "docs_auth_ui.oauth_audience_placeholder");
        }
        if let Some(jwt) = &self.jwt {
            update(&jwt.secret, "docs_auth_ui.jwt_secret_placeholder");
            update(
                &jwt.header_prefix,
                "docs_auth_ui.jwt_header_prefix_placeholder",
            );
            jwt.private_key.update(cx, |s, cx| {
                s.set_placeholder(tr!("docs_auth_ui.jwt_secret_asymmetric_hint"), window, cx)
            });
        }
    }

    /// Number of materialized `InputState` / `EditorState` entities currently owned by this editor.
    #[cfg(test)]
    pub fn materialized_input_count(&self) -> usize {
        usize::from(self.bearer.is_some())
            + usize::from(self.basic.is_some()) * 2
            + usize::from(self.apikey.is_some()) * 2
            + usize::from(self.aws.is_some()) * 5
            + usize::from(self.oauth2.is_some()) * 10
            + usize::from(self.jwt.is_some()) * 4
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
                token: self.bearer.as_ref().map(value).unwrap_or_default(),
            },
            AuthMode::Basic => AuthConfig::Basic {
                username: self
                    .basic
                    .as_ref()
                    .map(|b| value(&b.username))
                    .unwrap_or_default(),
                password: self
                    .basic
                    .as_ref()
                    .map(|b| value(&b.password))
                    .unwrap_or_default(),
            },
            AuthMode::Digest => AuthConfig::Digest {
                username: self
                    .basic
                    .as_ref()
                    .map(|b| value(&b.username))
                    .unwrap_or_default(),
                password: self
                    .basic
                    .as_ref()
                    .map(|b| value(&b.password))
                    .unwrap_or_default(),
            },
            AuthMode::ApiKey => AuthConfig::ApiKey {
                key: self
                    .apikey
                    .as_ref()
                    .map(|a| value(&a.key))
                    .unwrap_or_default(),
                value: self
                    .apikey
                    .as_ref()
                    .map(|a| value(&a.value))
                    .unwrap_or_default(),
                location: self.apikey_location,
            },
            AuthMode::AwsSigV4 => AuthConfig::AwsSigV4 {
                access_key: self
                    .aws
                    .as_ref()
                    .map(|a| value(&a.access_key))
                    .unwrap_or_default(),
                secret_key: self
                    .aws
                    .as_ref()
                    .map(|a| value(&a.secret_key))
                    .unwrap_or_default(),
                session_token: self
                    .aws
                    .as_ref()
                    .map(|a| value(&a.session_token))
                    .unwrap_or_default(),
                region: self
                    .aws
                    .as_ref()
                    .map(|a| value(&a.region))
                    .unwrap_or_default(),
                service: self
                    .aws
                    .as_ref()
                    .map(|a| value(&a.service))
                    .unwrap_or_default(),
            },
            AuthMode::OAuth2 => AuthConfig::OAuth2 {
                grant: self.oauth_grant,
                token_url: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.token_url))
                    .unwrap_or_default(),
                auth_url: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.auth_url))
                    .unwrap_or_default(),
                client_id: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.client_id))
                    .unwrap_or_default(),
                client_secret: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.client_secret))
                    .unwrap_or_default(),
                scope: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.scope))
                    .unwrap_or_default(),
                // 端口填错（非数字 / 越界）按随机处理，界面上有提示
                redirect_port: self
                    .oauth2
                    .as_ref()
                    .and_then(|o| value(&o.redirect_port).trim().parse().ok())
                    .unwrap_or(0),
                username: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.username))
                    .unwrap_or_default(),
                password: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.password))
                    .unwrap_or_default(),
                device_auth_url: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.device_auth_url))
                    .unwrap_or_default(),
                audience: self
                    .oauth2
                    .as_ref()
                    .map(|o| value(&o.audience))
                    .unwrap_or_default(),
                client_auth_in_body: self.oauth_client_auth_in_body,
                use_id_token: self.oauth_use_id_token,
            },
            AuthMode::JwtBearer => AuthConfig::JwtBearer {
                algorithm: self.jwt_algorithm,
                secret: self
                    .jwt
                    .as_ref()
                    .map(|j| {
                        if self.jwt_algorithm.is_asymmetric() {
                            j.private_key.read(cx).text().to_string()
                        } else {
                            value(&j.secret)
                        }
                    })
                    .unwrap_or_default(),
                secret_base64: self.jwt_secret_base64,
                payload: self
                    .jwt
                    .as_ref()
                    .map(|j| j.payload.read(cx).text().to_string())
                    .unwrap_or_default(),
                header_prefix: self
                    .jwt
                    .as_ref()
                    .map(|j| value(&j.header_prefix))
                    .unwrap_or_else(|| "Bearer".to_string()),
            },
        }
    }

    /// 载入配置；不发 Changed（是程序设置，不是用户编辑）。
    pub fn set_config(&mut self, auth: &AuthConfig, window: &mut Window, cx: &mut Context<Self>) {
        match auth {
            AuthConfig::Inherit => self.mode = AuthMode::Inherit,
            AuthConfig::None => self.mode = AuthMode::None,
            AuthConfig::Bearer { token } => {
                self.mode = AuthMode::Bearer;
                let bearer = self.ensure_bearer(window, cx).clone();
                bearer.update(cx, |s, cx| s.set_value(token.clone(), window, cx));
            }
            AuthConfig::Basic { username, password } => {
                self.mode = AuthMode::Basic;
                let inputs = self.ensure_basic(window, cx);
                inputs
                    .username
                    .update(cx, |s, cx| s.set_value(username.clone(), window, cx));
                inputs
                    .password
                    .update(cx, |s, cx| s.set_value(password.clone(), window, cx));
            }
            AuthConfig::Digest { username, password } => {
                self.mode = AuthMode::Digest;
                let inputs = self.ensure_basic(window, cx);
                inputs
                    .username
                    .update(cx, |s, cx| s.set_value(username.clone(), window, cx));
                inputs
                    .password
                    .update(cx, |s, cx| s.set_value(password.clone(), window, cx));
            }
            AuthConfig::ApiKey {
                key,
                value,
                location,
            } => {
                self.mode = AuthMode::ApiKey;
                self.apikey_location = *location;
                let inputs = self.ensure_apikey(window, cx);
                inputs
                    .key
                    .update(cx, |s, cx| s.set_value(key.clone(), window, cx));
                inputs
                    .value
                    .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
            }
            AuthConfig::AwsSigV4 {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            } => {
                self.mode = AuthMode::AwsSigV4;
                let inputs = self.ensure_aws(window, cx);
                inputs
                    .access_key
                    .update(cx, |s, cx| s.set_value(access_key.clone(), window, cx));
                inputs
                    .secret_key
                    .update(cx, |s, cx| s.set_value(secret_key.clone(), window, cx));
                inputs
                    .session_token
                    .update(cx, |s, cx| s.set_value(session_token.clone(), window, cx));
                inputs
                    .region
                    .update(cx, |s, cx| s.set_value(region.clone(), window, cx));
                inputs
                    .service
                    .update(cx, |s, cx| s.set_value(service.clone(), window, cx));
            }
            AuthConfig::OAuth2 {
                grant,
                token_url,
                auth_url,
                client_id,
                client_secret,
                scope,
                redirect_port,
                username,
                password,
                device_auth_url,
                audience,
                client_auth_in_body,
                use_id_token,
            } => {
                self.mode = AuthMode::OAuth2;
                self.oauth_grant = *grant;
                self.oauth_client_auth_in_body = *client_auth_in_body;
                self.oauth_use_id_token = *use_id_token;
                let port = if *redirect_port == 0 {
                    String::new()
                } else {
                    redirect_port.to_string()
                };
                let inputs = self.ensure_oauth2(window, cx);
                inputs
                    .token_url
                    .update(cx, |s, cx| s.set_value(token_url.clone(), window, cx));
                inputs
                    .auth_url
                    .update(cx, |s, cx| s.set_value(auth_url.clone(), window, cx));
                inputs
                    .client_id
                    .update(cx, |s, cx| s.set_value(client_id.clone(), window, cx));
                inputs
                    .client_secret
                    .update(cx, |s, cx| s.set_value(client_secret.clone(), window, cx));
                inputs
                    .scope
                    .update(cx, |s, cx| s.set_value(scope.clone(), window, cx));
                inputs
                    .redirect_port
                    .update(cx, |s, cx| s.set_value(port, window, cx));
                inputs
                    .username
                    .update(cx, |s, cx| s.set_value(username.clone(), window, cx));
                inputs
                    .password
                    .update(cx, |s, cx| s.set_value(password.clone(), window, cx));
                inputs
                    .device_auth_url
                    .update(cx, |s, cx| s.set_value(device_auth_url.clone(), window, cx));
                inputs
                    .audience
                    .update(cx, |s, cx| s.set_value(audience.clone(), window, cx));
            }
            AuthConfig::JwtBearer {
                algorithm,
                secret,
                secret_base64,
                payload,
                header_prefix,
            } => {
                self.mode = AuthMode::JwtBearer;
                self.jwt_algorithm = *algorithm;
                self.jwt_secret_base64 = *secret_base64;
                let inputs = self.ensure_jwt(window, cx);
                if algorithm.is_asymmetric() {
                    inputs
                        .private_key
                        .update(cx, |e, cx| e.set_value(secret.clone(), window, cx));
                } else {
                    inputs
                        .secret
                        .update(cx, |s, cx| s.set_value(secret.clone(), window, cx));
                }
                inputs
                    .payload
                    .update(cx, |e, cx| e.set_value(payload.clone(), window, cx));
                inputs
                    .header_prefix
                    .update(cx, |s, cx| s.set_value(header_prefix.clone(), window, cx));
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
        if let Some(bearer) = &self.bearer {
            bearer.update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        if let Some(basic) = &self.basic {
            basic
                .password
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        if let Some(apikey) = &self.apikey {
            apikey
                .value
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        if let Some(aws) = &self.aws {
            aws.secret_key
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
            aws.session_token
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        if let Some(oauth) = &self.oauth2 {
            oauth
                .client_secret
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
            oauth
                .password
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
        }
        if let Some(jwt) = &self.jwt {
            jwt.secret
                .update(cx, |s, cx| s.set_masked(masked, window, cx));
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
            | AuthMode::OAuth2
            | AuthMode::JwtBearer => Some("Authorization".to_string()),
            AuthMode::ApiKey => {
                let key = self
                    .apikey
                    .as_ref()
                    .map(|a| a.key.read(cx).value().trim().to_string())
                    .unwrap_or_default();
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
            AuthMode::JwtBearer => tr!("request.auth_jwt_bearer"),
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
                OAuth2Grant::ClientCredentials | OAuth2Grant::Password => {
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
                OAuth2Grant::DeviceCode => {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let job = Tokio::spawn_result(cx, async move {
                        Ok(oauth2_flow::authorize_device(&client, &config, &store, tx).await)
                    });
                    if let Ok(device) = rx.await {
                        let url = device
                            .verification_uri_complete
                            .unwrap_or(device.verification_uri);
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

    fn oauth_grant_label(grant: OAuth2Grant) -> SharedString {
        match grant {
            OAuth2Grant::ClientCredentials => tr!("request.oauth_grant_client_credentials"),
            OAuth2Grant::AuthorizationCode => tr!("request.oauth_grant_authorization_code"),
            OAuth2Grant::Password => tr!("docs_auth_ui.oauth_grant_password"),
            OAuth2Grant::DeviceCode => tr!("docs_auth_ui.oauth_grant_device_code"),
        }
    }

    fn render_oauth2(&self, inputs: &OAuth2Inputs, cx: &mut Context<Self>) -> impl IntoElement {
        const ALL_GRANTS: [OAuth2Grant; 4] = [
            OAuth2Grant::ClientCredentials,
            OAuth2Grant::AuthorizationCode,
            OAuth2Grant::Password,
            OAuth2Grant::DeviceCode,
        ];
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
        let grant = self.oauth_grant;
        let is_code = grant == OAuth2Grant::AuthorizationCode;
        let is_password = grant == OAuth2Grant::Password;
        let is_device = grant == OAuth2Grant::DeviceCode;
        let grant_label = Self::oauth_grant_label(grant);
        let me = cx.entity().downgrade();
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
                            Button::new("auth-oauth-grant")
                                .outline()
                                .small()
                                .label(grant_label.clone())
                                .dropdown_caret(true)
                                .accessibility_label(tr!(
                                    "docs_auth_ui.oauth_grant_aria",
                                    grant = grant_label
                                ))
                                .dropdown_menu(move |mut menu, _, _| {
                                    for candidate in ALL_GRANTS {
                                        let me = me.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(Self::oauth_grant_label(candidate))
                                                .checked(candidate == grant)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(me) = me.upgrade() {
                                                        me.update(cx, |this, cx| {
                                                            this.set_oauth_grant(candidate, cx)
                                                        });
                                                    }
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        ),
                    ),
            )
            .when(is_code, |el| {
                el.child(field(
                    tr!("request.oauth_auth_url"),
                    Input::new(&inputs.auth_url),
                    cx,
                ))
            })
            .when(is_device, |el| {
                el.child(field(
                    tr!("docs_auth_ui.oauth_device_auth_url"),
                    Input::new(&inputs.device_auth_url),
                    cx,
                ))
            })
            .child(field(
                tr!("request.oauth_token_url"),
                Input::new(&inputs.token_url),
                cx,
            ))
            .when(is_password, |el| {
                el.child(
                    h_flex()
                        .gap_3()
                        .child(field(
                            tr!("docs_auth_ui.oauth_username"),
                            Input::new(&inputs.username),
                            cx,
                        ))
                        .child(field(
                            tr!("docs_auth_ui.oauth_password"),
                            Input::new(&inputs.password).suffix(
                                Button::new("auth-reveal-oauth-password")
                                    .ghost()
                                    .xsmall()
                                    .icon(if reveal {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    })
                                    .accessibility_label(secret_label.clone())
                                    .tooltip(secret_label.clone())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_secret(window, cx)
                                    })),
                            ),
                            cx,
                        )),
                )
            })
            .child(
                h_flex()
                    .gap_3()
                    .child(field(
                        tr!("request.oauth_client_id"),
                        Input::new(&inputs.client_id),
                        cx,
                    ))
                    .child(field(
                        tr!("request.oauth_client_secret"),
                        Input::new(&inputs.client_secret).suffix(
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
                        Input::new(&inputs.scope),
                        cx,
                    ))
                    .when(is_code, |el| {
                        el.child(div().w(px(140.)).child(field(
                            tr!("request.oauth_redirect_port"),
                            Input::new(&inputs.redirect_port),
                            cx,
                        )))
                    }),
            )
            .child(field(
                tr!("docs_auth_ui.oauth_audience"),
                Input::new(&inputs.audience),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        Checkbox::new("auth-oauth-client-auth-in-body")
                            .small()
                            .checked(self.oauth_client_auth_in_body)
                            .label(tr!("docs_auth_ui.oauth_client_auth_in_body"))
                            .accessibility_label(tr!("docs_auth_ui.oauth_client_auth_in_body"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.oauth_client_auth_in_body = *checked;
                                cx.emit(AuthEditorEvent::Changed);
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("auth-oauth-use-id-token")
                            .small()
                            .checked(self.oauth_use_id_token)
                            .label(tr!("docs_auth_ui.oauth_use_id_token"))
                            .accessibility_label(tr!("docs_auth_ui.oauth_use_id_token"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.oauth_use_id_token = *checked;
                                cx.emit(AuthEditorEvent::Changed);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .id("oauth-token-status")
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().text_xs().text_color(muted).child(status))
                    .children(self.render_oauth_actions(token.is_some(), cx)),
            )
            .when(self.oauth_busy() && (is_code || is_device), |el| {
                el.child(div().text_xs().text_color(muted).child(if is_device {
                    tr!("docs_auth_ui.oauth_waiting_device")
                } else {
                    tr!("request.oauth_waiting_browser")
                }))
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

    fn render_jwt(&self, inputs: &JwtBearerInputs, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let reveal = self.reveal_secret;
        let secret_label = if reveal {
            tr!("request.auth_hide_secret")
        } else {
            tr!("request.auth_show_secret")
        };
        let current_alg = self.jwt_algorithm;
        let alg_str: SharedString = current_alg.as_str().into();
        let me = cx.entity().downgrade();

        v_flex()
            .gap_3()
            .max_w(px(560.))
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(section_label(tr!("docs_auth_ui.jwt_algorithm"), cx))
                            .child(
                                Button::new("auth-jwt-algorithm")
                                    .outline()
                                    .small()
                                    .label(alg_str.clone())
                                    .dropdown_caret(true)
                                    .accessibility_label(tr!(
                                        "docs_auth_ui.jwt_algorithm_aria",
                                        algorithm = alg_str
                                    ))
                                    .dropdown_menu(move |mut menu, _, _| {
                                        for alg in JwtAlgorithm::ALL {
                                            let me = me.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(alg.as_str())
                                                    .checked(alg == current_alg)
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(me) = me.upgrade() {
                                                            me.update(cx, |this, cx| {
                                                                if this.jwt_algorithm != alg {
                                                                    this.jwt_algorithm = alg;
                                                                    cx.emit(
                                                                        AuthEditorEvent::Changed,
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            });
                                                        }
                                                    }),
                                            );
                                        }
                                        menu
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1p5()
                            .child(section_label(tr!("docs_auth_ui.jwt_header_prefix"), cx))
                            .child(
                                Input::new(&inputs.header_prefix)
                                    .small()
                                    .aria_label(tr!("docs_auth_ui.jwt_header_prefix")),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("docs_auth_ui.jwt_secret"), cx))
                    .child(if current_alg.is_asymmetric() {
                        div()
                            .h(px(110.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&inputs.private_key)
                                    .aria_label(tr!("docs_auth_ui.jwt_secret"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            )
                            .into_any_element()
                    } else {
                        Input::new(&inputs.secret)
                            .small()
                            .aria_label(tr!("docs_auth_ui.jwt_secret"))
                            .suffix(
                                Button::new("auth-reveal-jwt-secret")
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
                            )
                            .into_any_element()
                    })
                    .when(current_alg.is_asymmetric(), |v| {
                        v.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("docs_auth_ui.jwt_secret_asymmetric_hint")),
                        )
                    }),
            )
            .child(
                Checkbox::new("auth-jwt-secret-base64")
                    .small()
                    .checked(self.jwt_secret_base64)
                    .label(tr!("docs_auth_ui.jwt_secret_base64"))
                    .accessibility_label(tr!("docs_auth_ui.jwt_secret_base64"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.jwt_secret_base64 = *checked;
                        cx.emit(AuthEditorEvent::Changed);
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(section_label(tr!("docs_auth_ui.jwt_payload"), cx))
                    .child(
                        div()
                            .h(px(130.))
                            .rounded(cx.theme().radius)
                            .border_1()
                            .border_color(cx.theme().border)
                            .overflow_hidden()
                            .child(
                                Editor::new(&inputs.payload)
                                    .aria_label(tr!("docs_auth_ui.jwt_payload_aria"))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(cx.theme().mono_font_size)
                                    .size_full(),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("docs_auth_ui.jwt_payload_hint")),
                    ),
            )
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

impl Render for AuthEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        match mode {
            AuthMode::Inherit | AuthMode::None => {}
            AuthMode::Bearer => {
                self.ensure_bearer(window, cx);
            }
            AuthMode::Basic | AuthMode::Digest => {
                self.ensure_basic(window, cx);
            }
            AuthMode::ApiKey => {
                self.ensure_apikey(window, cx);
            }
            AuthMode::AwsSigV4 => {
                self.ensure_aws(window, cx);
            }
            AuthMode::OAuth2 => {
                self.ensure_oauth2(window, cx);
            }
            AuthMode::JwtBearer => {
                self.ensure_jwt(window, cx);
            }
        }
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
                AuthMode::Bearer => {
                    let bearer = self.bearer.as_ref().expect("materialized above");
                    v_flex()
                        .max_w(px(560.))
                        .child(field(
                            tr!("request.auth_token_label"),
                            Input::new(bearer).suffix(secret_toggle("auth-reveal-bearer", cx)),
                            cx,
                        ))
                        .into_any_element()
                }
                AuthMode::Basic | AuthMode::Digest => {
                    let inputs = self.basic.as_ref().expect("materialized above");
                    v_flex()
                        .gap_3()
                        .max_w(px(560.))
                        .child(field(
                            tr!("request.auth_username_label"),
                            Input::new(&inputs.username),
                            cx,
                        ))
                        .child(field(
                            tr!("request.auth_password_label"),
                            Input::new(&inputs.password)
                                .suffix(secret_toggle("auth-reveal-password", cx)),
                            cx,
                        ))
                        .into_any_element()
                }
                AuthMode::ApiKey => {
                    let inputs = self.apikey.as_ref().expect("materialized above");
                    v_flex()
                        .gap_3()
                        .max_w(px(560.))
                        .child(field(
                            tr!("request.auth_key_label"),
                            Input::new(&inputs.key),
                            cx,
                        ))
                        .child(field(
                            tr!("request.auth_value_label"),
                            Input::new(&inputs.value)
                                .suffix(secret_toggle("auth-reveal-apikey", cx)),
                            cx,
                        ))
                        .child(
                            v_flex()
                                .gap_1p5()
                                .child(section_label(tr!("request.auth_add_to_label"), cx))
                                .child(
                                    h_flex().child(
                                        div()
                                            .id("auth-apikey-location-group")
                                            .role(Role::Group)
                                            .aria_label(tr!("docs_auth_ui.apikey_location_aria"))
                                            .child(
                                                TabBar::new("auth-apikey-location")
                                                    .segmented()
                                                    .small()
                                                    .selected_index(self.apikey_location.index())
                                                    .on_click(cx.listener(
                                                        |this, ix: &usize, _, cx| {
                                                            let next =
                                                                ApiKeyLocation::from_index(*ix);
                                                            if this.apikey_location != next {
                                                                this.apikey_location = next;
                                                                cx.emit(AuthEditorEvent::Changed);
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .child(tr!("request.auth_location_header"))
                                                    .child(tr!("request.auth_location_query"))
                                                    .child(tr!("request.auth_location_cookie")),
                                            ),
                                    ),
                                )
                                .when(self.apikey_location == ApiKeyLocation::Cookie, |v| {
                                    v.child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(tr!("docs_auth_ui.apikey_cookie_hint")),
                                    )
                                }),
                        )
                        .into_any_element()
                }
                AuthMode::OAuth2 => {
                    let inputs = self.oauth2.as_ref().expect("materialized above");
                    self.render_oauth2(inputs, cx).into_any_element()
                }
                AuthMode::JwtBearer => {
                    let inputs = self.jwt.as_ref().expect("materialized above");
                    self.render_jwt(inputs, cx).into_any_element()
                }
                AuthMode::AwsSigV4 => {
                    let inputs = self.aws.as_ref().expect("materialized above");
                    v_flex()
                        .gap_3()
                        .max_w(px(560.))
                        .child(field(
                            tr!("request.aws_access_key"),
                            Input::new(&inputs.access_key),
                            cx,
                        ))
                        .child(field(
                            tr!("request.aws_secret_key"),
                            Input::new(&inputs.secret_key)
                                .suffix(secret_toggle("auth-reveal-aws-secret", cx)),
                            cx,
                        ))
                        .child(
                            h_flex()
                                .gap_3()
                                .child(div().flex_1().child(field(
                                    tr!("request.aws_region"),
                                    Input::new(&inputs.region),
                                    cx,
                                )))
                                .child(div().flex_1().child(field(
                                    tr!("request.aws_service"),
                                    Input::new(&inputs.service),
                                    cx,
                                ))),
                        )
                        .child(field(
                            tr!("request.aws_session_token"),
                            Input::new(&inputs.session_token)
                                .suffix(secret_toggle("auth-reveal-aws-token", cx)),
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(tr!("request.aws_sigv4_hint")),
                        )
                        .into_any_element()
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::model::LanguagePref;
    use gpui_kit::{EmptyView, TestAppContext, point, size};

    #[gpui_kit::test]
    fn lazy_inputs_materialize_only_for_active_modes_and_round_trip(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let (_, visual_cx) = cx.add_window_view(|_, _| EmptyView);
        let auth = visual_cx.update(|window, cx| cx.new(|cx| AuthEditor::new(window, cx)));

        // Fresh Inherit editor allocates zero InputState entities.
        visual_cx.read(|app| {
            let a = auth.read(app);
            assert_eq!(a.materialized_input_count(), 0);
            assert_eq!(a.config(app), AuthConfig::Inherit);
        });

        // Inherit / None keep all lazy inputs unmaterialized.
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&AuthConfig::None, window, cx);
                assert_eq!(a.materialized_input_count(), 0);
                assert_eq!(a.config(cx), AuthConfig::None);
            });
        });

        // Bearer materializes only its single token input.
        let bearer = AuthConfig::Bearer {
            token: "tok-123".into(),
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&bearer, window, cx);
                assert_eq!(a.materialized_input_count(), 1);
                assert_eq!(a.config(cx), bearer);
                assert!(
                    a.bearer
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
            });
        });

        // Basic materializes only basic (2 inputs -> total 3).
        let basic = AuthConfig::Basic {
            username: "alice".into(),
            password: "secret".into(),
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&basic, window, cx);
                assert_eq!(a.materialized_input_count(), 3);
                assert_eq!(a.config(cx), basic);
                assert!(
                    a.basic
                        .as_ref()
                        .unwrap()
                        .password
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
                // Revealing secrets applies to already-materialized AND future lazy inputs.
                a.toggle_secret(window, cx);
                assert!(
                    !a.basic
                        .as_ref()
                        .unwrap()
                        .password
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
            });
        });

        // ApiKey materializes its 2 inputs with reveal_secret=true already respected.
        let apikey = AuthConfig::ApiKey {
            key: "X-API-Key".into(),
            value: "k123".into(),
            location: ApiKeyLocation::Header,
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&apikey, window, cx);
                assert_eq!(a.materialized_input_count(), 5);
                assert_eq!(a.config(cx), apikey);
                assert_eq!(a.target_header(cx).as_deref(), Some("X-API-Key"));
                assert!(
                    !a.apikey
                        .as_ref()
                        .unwrap()
                        .value
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
            });
        });

        // AWS SigV4 and OAuth2 round-trip accurately when materialized.
        let aws = AuthConfig::AwsSigV4 {
            access_key: "AKIA".into(),
            secret_key: "SEC".into(),
            session_token: "TOK".into(),
            region: "us-east-1".into(),
            service: "s3".into(),
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&aws, window, cx);
                assert_eq!(a.materialized_input_count(), 10);
                assert_eq!(a.config(cx), aws);
            });
        });

        let oauth = AuthConfig::OAuth2 {
            grant: OAuth2Grant::AuthorizationCode,
            token_url: "https://auth.example/token".into(),
            auth_url: "https://auth.example/authorize".into(),
            client_id: "cid".into(),
            client_secret: "csec".into(),
            scope: "read".into(),
            redirect_port: 8787,
            username: String::new(),
            password: String::new(),
            device_auth_url: String::new(),
            audience: String::new(),
            client_auth_in_body: false,
            use_id_token: false,
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&oauth, window, cx);
                assert_eq!(a.materialized_input_count(), 20);
                assert_eq!(a.config(cx), oauth);
            });
        });
    }

    #[gpui_kit::test]
    fn switching_mode_and_rendering_materializes_inputs_on_demand(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let (_, visual_cx) = cx.add_window_view(|_, _| EmptyView);
        let auth = visual_cx.update(|window, cx| cx.new(|cx| AuthEditor::new(window, cx)));

        visual_cx.update(|_, cx| {
            auth.update(cx, |a, cx| {
                a.set_mode(AuthMode::AwsSigV4, cx);
                // Before render, inputs are not materialized yet, but config() still works.
                assert_eq!(a.materialized_input_count(), 0);
                assert_eq!(
                    a.config(cx),
                    AuthConfig::AwsSigV4 {
                        access_key: String::new(),
                        secret_key: String::new(),
                        session_token: String::new(),
                        region: String::new(),
                        service: String::new(),
                    }
                );
            });
        });

        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });

        visual_cx.read(|app| {
            assert_eq!(auth.read(app).materialized_input_count(), 5);
        });
    }

    #[gpui_kit::test]
    fn locale_switch_refreshes_materialized_placeholders_without_materializing_lazy_modes(
        cx: &mut TestAppContext,
    ) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::i18n::apply(LanguagePref::English, cx);
        });
        let (_, visual_cx) = cx.add_window_view(|_, _| EmptyView);
        let auth = visual_cx.update(|window, cx| cx.new(|cx| AuthEditor::new(window, cx)));

        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(
                    &AuthConfig::Basic {
                        username: String::new(),
                        password: String::new(),
                    },
                    window,
                    cx,
                );
            });
        });
        visual_cx.read(|app| {
            let a = auth.read(app);
            assert_eq!(a.materialized_input_count(), 2);
            assert_eq!(
                a.basic
                    .as_ref()
                    .unwrap()
                    .username
                    .read(app)
                    .presentation()
                    .placeholder()
                    .as_ref(),
                tr!("request.auth_username_placeholder").as_ref()
            );
        });

        visual_cx.update(|_, cx| crate::i18n::apply(LanguagePref::Chinese, cx));
        visual_cx.run_until_parked();
        visual_cx.read(|app| {
            let a = auth.read(app);
            // Switching locale must not materialize unused modes.
            assert_eq!(a.materialized_input_count(), 2);
            assert_eq!(
                a.basic
                    .as_ref()
                    .unwrap()
                    .username
                    .read(app)
                    .presentation()
                    .placeholder()
                    .as_ref(),
                tr!("request.auth_username_placeholder").as_ref()
            );
        });
        visual_cx.update(|_, cx| crate::i18n::apply(LanguagePref::English, cx));
    }

    #[gpui_kit::test]
    fn jwt_oauth2_extended_and_cookie_apikey_round_trip(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(|cx| {
            crate::i18n::init();
            gpui_kit::init(cx);
            crate::theme::install(cx);
        });
        let (_, visual_cx) = cx.add_window_view(|_, _| EmptyView);
        let auth = visual_cx.update(|window, cx| cx.new(|cx| AuthEditor::new(window, cx)));

        // JWT Bearer (HS256 symmetric) round-trip + secret masking + render.
        let jwt_hs = AuthConfig::JwtBearer {
            algorithm: JwtAlgorithm::Hs256,
            secret: "c3VwZXItc2VjcmV0".into(),
            secret_base64: true,
            payload: r#"{"sub":"user-42","role":"admin"}"#.into(),
            header_prefix: "JWT".into(),
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&jwt_hs, window, cx);
                assert_eq!(a.mode, AuthMode::JwtBearer);
                assert_eq!(a.config(cx), jwt_hs);
                assert_eq!(a.target_header(cx).as_deref(), Some("Authorization"));
                assert!(
                    a.jwt
                        .as_ref()
                        .unwrap()
                        .secret
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
                a.toggle_secret(window, cx);
                assert!(
                    !a.jwt
                        .as_ref()
                        .unwrap()
                        .secret
                        .read(cx)
                        .presentation()
                        .is_masked()
                );
            });
        });
        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });

        // JWT Bearer (RS256 asymmetric) preserves multiline PEM newlines verbatim.
        let jwt_rs = AuthConfig::JwtBearer {
            algorithm: JwtAlgorithm::Rs256,
            secret: "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----".into(),
            secret_base64: false,
            payload: r#"{"sub":"svc-1"}"#.into(),
            header_prefix: "Bearer".into(),
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&jwt_rs, window, cx);
                assert_eq!(a.mode, AuthMode::JwtBearer);
                assert_eq!(a.config(cx), jwt_rs);
            });
        });
        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });

        // OAuth2 Password grant with audience + client_auth_in_body + use_id_token.
        let oauth_password = AuthConfig::OAuth2 {
            grant: OAuth2Grant::Password,
            token_url: "https://auth.example/oauth/token".into(),
            auth_url: String::new(),
            client_id: "client-1".into(),
            client_secret: "secret-1".into(),
            scope: "openid profile".into(),
            redirect_port: 0,
            username: "alice@example.com".into(),
            password: "hunter2".into(),
            device_auth_url: String::new(),
            audience: "https://api.example.com".into(),
            client_auth_in_body: true,
            use_id_token: true,
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&oauth_password, window, cx);
                assert_eq!(a.oauth_grant, OAuth2Grant::Password);
                assert_eq!(a.config(cx), oauth_password);
            });
        });
        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });

        // OAuth2 Device Code grant.
        let oauth_device = AuthConfig::OAuth2 {
            grant: OAuth2Grant::DeviceCode,
            token_url: "https://auth.example/oauth/token".into(),
            auth_url: String::new(),
            client_id: "cli-client".into(),
            client_secret: String::new(),
            scope: "read:all".into(),
            redirect_port: 0,
            username: String::new(),
            password: String::new(),
            device_auth_url: "https://auth.example/oauth/device/code".into(),
            audience: "https://api.example.com".into(),
            client_auth_in_body: false,
            use_id_token: false,
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&oauth_device, window, cx);
                assert_eq!(a.oauth_grant, OAuth2Grant::DeviceCode);
                assert_eq!(a.config(cx), oauth_device);
            });
        });
        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });

        // API Key in Cookie location.
        let cookie_key = AuthConfig::ApiKey {
            key: "session_token".into(),
            value: "xyz789".into(),
            location: ApiKeyLocation::Cookie,
        };
        visual_cx.update(|window, cx| {
            auth.update(cx, |a, cx| {
                a.set_config(&cookie_key, window, cx);
                assert_eq!(a.apikey_location, ApiKeyLocation::Cookie);
                assert_eq!(a.config(cx), cookie_key);
                assert_eq!(a.target_header(cx), None);
            });
        });
        visual_cx.draw(point(px(0.), px(0.)), size(px(640.), px(480.)), |_, _| {
            auth.clone().into_any_element()
        });
    }
}
