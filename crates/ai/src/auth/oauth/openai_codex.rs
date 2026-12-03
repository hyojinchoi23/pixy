use std::{process::Stdio, sync::Arc, time::Duration};

use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use bytes::Bytes;
use futures::StreamExt;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::form_urlencoded;

use crate::{
    env_api_keys::provider_env_value,
    types::ProviderEnv,
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpRequest, ReqwestFetch},
    },
};

use super::{
    callback_server::{
        CallbackOrManual, OAuthCallbackServerOptions, start_oauth_callback_server,
        wait_for_callback_or_manual_input,
    },
    http::{describe_body, describe_error_body},
    pkce::generate_pkce,
    trusted_url::trusted_http_url,
};
use crate::auth::{
    helpers::cancelable,
    types::{
        AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        AuthPromptOption, AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
        check_cancelled,
    },
};

const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
const DEVICE_USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const DEVICE_VERIFICATION_URI: &str = "https://auth.openai.com/codex/device";
const DEVICE_REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
const DEVICE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const SCOPE: &str = "openid profile email offline_access";
const NAME: &str = "OpenAI (ChatGPT Plus/Pro)";

pub trait BrowserOpener: Send + Sync {
    fn open(&self, url: &Url);
}

impl<F: Fn(&Url) + Send + Sync> BrowserOpener for F {
    fn open(&self, url: &Url) {
        self(url);
    }
}

pub struct SystemBrowser;

impl BrowserOpener for SystemBrowser {
    fn open(&self, url: &Url) {
        let mut command = if cfg!(target_os = "macos") {
            tokio::process::Command::new("open")
        } else if cfg!(windows) {
            let mut command = tokio::process::Command::new("rundll32");
            command.arg("url.dll,FileProtocolHandler");
            command
        } else {
            tokio::process::Command::new("xdg-open")
        };
        if !cfg!(windows) {
            command.current_dir("/");
        }
        let _ = command
            .arg(url.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub struct OpenAICodexOAuth {
    context: Arc<dyn AuthContext>,
    fetch: Arc<dyn Fetch>,
    browser: Arc<dyn BrowserOpener>,
}

impl OpenAICodexOAuth {
    pub fn new(
        context: Arc<dyn AuthContext>,
        fetch: Arc<dyn Fetch>,
        browser: Arc<dyn BrowserOpener>,
    ) -> Self {
        Self {
            context,
            fetch,
            browser,
        }
    }

    pub fn system(context: Arc<dyn AuthContext>) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(context, Arc::new(fetch), Arc::new(SystemBrowser)))
    }

    async fn login_browser(
        &self,
        interaction: &dyn AuthInteraction,
        options: LoginOptions<'_>,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let pkce = generate_pkce();
        let state = hex::encode(rand::random::<[u8; 16]>());
        let mut url = trusted_http_url(AUTHORIZE_URL)
            .ok_or_else(|| AuthError::oauth("Invalid OpenAI Codex authorization URL"))?;
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("scope", SCOPE),
            ("code_challenge", &pkce.challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", options.agent_name.unwrap_or("pi")),
        ]);

        let host = provider_env_value(
            &*self.context,
            &ProviderEnv::new(),
            "PI_OAUTH_CALLBACK_HOST",
        )
        .unwrap_or_else(|| "127.0.0.1".into());
        let callback = start_oauth_callback_server(
            OAuthCallbackServerOptions {
                provider_name: "OpenAI".into(),
                host,
                port: 1455,
                path: "/auth/callback".into(),
                redirect_host: None,
                state: Some(state.clone()),
                signal: signal.clone(),
                timeout: None,
            },
            |code| async move { Ok(code) },
        )
        .await
        .ok();
        check_cancelled(signal)?;

        interaction.notify(AuthEvent::AuthUrl {
            url: url.to_string(),
            instructions: Some("A browser window should open. Complete login to finish.".into()),
        });
        self.browser.open(&url);

        let result = wait_for_callback_or_manual_input(
            interaction,
            callback.as_ref(),
            "Complete login in your browser, or paste the authorization code / redirect URL here:",
            REDIRECT_URI,
            signal,
        )
        .await?;
        let code = match result {
            CallbackOrManual::Callback(code) => code,
            CallbackOrManual::Manual(input) => {
                let (code, pasted_state) = parse_authorization_input(&input);
                if pasted_state.is_some_and(|value| !value.is_empty() && value != state) {
                    return Err(AuthError::oauth("State mismatch"));
                }
                code.unwrap_or_default()
            }
        };
        if code.is_empty() {
            return Err(AuthError::oauth("Missing authorization code"));
        }
        self.exchange_code(&code, &pkce.verifier, REDIRECT_URI, signal)
            .await
    }

    async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let response = self
            .post_form(
                TOKEN_URL,
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", CLIENT_ID),
                    ("code", code),
                    ("code_verifier", verifier),
                    ("redirect_uri", redirect_uri),
                ],
                signal,
            )
            .await?;
        read_token_response(response, "exchange")
    }

    async fn login_device(
        &self,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let response = self
            .post_json(
                DEVICE_USER_CODE_URL,
                json!({ "client_id": CLIENT_ID }),
                signal,
            )
            .await?;
        if response.status == 404 {
            return Err(AuthError::oauth(
                "OpenAI Codex device code login is not enabled for this server. Use browser login or verify the server URL.",
            ));
        }
        if !response.ok() {
            return Err(response.failure("OpenAI Codex device code request failed with status"));
        }
        let raw = response.json()?;
        let interval = raw["interval"]
            .as_f64()
            .or_else(|| raw["interval"].as_str().and_then(parse_interval))
            .filter(|value| value.is_finite() && *value >= 0.0);
        let (Some(id), Some(user_code), Some(interval)) = (
            nonempty_string(&raw["device_auth_id"]),
            nonempty_string(&raw["user_code"]),
            interval,
        ) else {
            return Err(AuthError::oauth(format!(
                "Invalid OpenAI Codex device code response: {}",
                describe_body(&response.body)
            )));
        };
        interaction.notify(AuthEvent::DeviceCode {
            user_code: user_code.into(),
            verification_uri: DEVICE_VERIFICATION_URI.into(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: Some(interval),
            expires_in_seconds: Some(DEVICE_TIMEOUT.as_secs()),
        });
        let deadline = Instant::now() + DEVICE_TIMEOUT;
        let mut delay = Duration::from_millis((interval * 1000.0).floor().max(1000.0) as u64);
        let mut slowed = false;
        while Instant::now() < deadline {
            let response = self
                .post_json(
                    DEVICE_TOKEN_URL,
                    json!({
                        "device_auth_id": id, "user_code": user_code,
                    }),
                    signal,
                )
                .await?;
            if response.ok() {
                let raw = response.json()?;
                let (Some(code), Some(verifier)) = (
                    nonempty_string(&raw["authorization_code"]),
                    nonempty_string(&raw["code_verifier"]),
                ) else {
                    return Err(AuthError::oauth(format!(
                        "Invalid OpenAI Codex device auth token response: {}",
                        describe_body(&response.body)
                    )));
                };
                return self
                    .exchange_code(code, verifier, DEVICE_REDIRECT_URI, signal)
                    .await;
            }
            if !matches!(response.status, 403 | 404) {
                let raw = response.json().unwrap_or(Value::Null);
                let error = &raw["error"];
                match error.as_str().or_else(|| error["code"].as_str()) {
                    Some("deviceauth_authorization_pending") => {}
                    Some("slow_down") => {
                        slowed = true;
                        delay = delay.saturating_add(Duration::from_secs(5));
                    }
                    _ => {
                        return Err(response.failure("OpenAI Codex device auth failed with status"));
                    }
                }
            }
            let delay = delay.min(deadline.saturating_duration_since(Instant::now()));
            if delay.is_zero() {
                break;
            }
            cancelable(signal, async {
                tokio::time::sleep(delay).await;
                Ok(())
            })
            .await?;
        }
        let message = if slowed {
            "Device flow timed out after one or more slow_down responses. This is often caused by clock drift in WSL or VM environments. Please sync or restart the VM clock and try again."
        } else {
            "Device flow timed out"
        };
        Err(AuthError::oauth(message))
    }

    async fn post_form(
        &self,
        url: &str,
        parameters: &[(&str, &str)],
        signal: &CancellationToken,
    ) -> AuthResultValue<TokenResponse> {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(parameters.iter().copied())
            .finish();
        self.post(
            url,
            "application/x-www-form-urlencoded",
            Value::Null,
            Some(body.into()),
            signal,
        )
        .await
    }

    async fn post_json(
        &self,
        url: &str,
        body: Value,
        signal: &CancellationToken,
    ) -> AuthResultValue<TokenResponse> {
        self.post(url, "application/json", body, None, signal).await
    }

    async fn post(
        &self,
        url: &str,
        content_type: &str,
        body: Value,
        body_bytes: Option<Bytes>,
        signal: &CancellationToken,
    ) -> AuthResultValue<TokenResponse> {
        let request = HttpRequest {
            method: "POST".into(),
            url: url.into(),
            headers: [("content-type".into(), content_type.into())].into(),
            body,
            body_bytes,
        };
        cancelable(signal, async {
            let mut response = self.fetch.fetch(&request).await.map_err(|error| {
                AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
            })?;
            let status = response.info.status;
            let mut body = Vec::new();
            if let Some(stream) = &mut response.body {
                while let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(chunk) => body.extend_from_slice(&chunk),
                        Err(error) if (200..300).contains(&status) => {
                            return Err(AuthError::with_cause(
                                AuthErrorKind::OAuth,
                                error.message.clone(),
                                error,
                            ));
                        }
                        Err(_) => {
                            body.clear();
                            break;
                        }
                    }
                }
            }
            Ok(TokenResponse {
                status,
                body: String::from_utf8_lossy(&body).into_owned(),
            })
        })
        .await
    }
}

impl OAuthAuth for OpenAICodexOAuth {
    fn name(&self) -> &str {
        NAME
    }
    fn is_subscription(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            check_cancelled(signal)?;
            let selection = cancelable(
                signal,
                interaction.prompt(
                    AuthPrompt::Select {
                        message: "Select OpenAI Codex login method:".into(),
                        options: [
                            ("browser", "Browser login (default)"),
                            ("device_code", "Device code login (headless)"),
                        ]
                        .into_iter()
                        .map(|(id, label)| AuthPromptOption {
                            id: id.into(),
                            label: label.into(),
                            description: None,
                        })
                        .collect(),
                    },
                    signal.clone(),
                ),
            )
            .await?;
            match selection.as_str() {
                "browser" => self.login_browser(interaction, options, signal).await,
                "device_code" => self.login_device(interaction, signal).await,
                method => Err(AuthError::oauth(format!(
                    "Unknown OpenAI Codex login method: {method}"
                ))),
            }
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let response = self
                .post_form(
                    TOKEN_URL,
                    &[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", &credential.refresh),
                        ("client_id", CLIENT_ID),
                    ],
                    signal,
                )
                .await
                .map_err(|error| {
                    AuthError::with_cause(
                        error.kind,
                        format!("OpenAI Codex token refresh error: {error}"),
                        error,
                    )
                })?;
            read_token_response(response, "refresh")
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}

struct TokenResponse {
    status: u16,
    body: String,
}

impl TokenResponse {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn json(&self) -> AuthResultValue<Value> {
        serde_json::from_str(&self.body)
            .map_err(|error| AuthError::with_cause(AuthErrorKind::OAuth, error.to_string(), error))
    }

    fn failure(&self, prefix: &str) -> AuthError {
        let mut message = format!("{prefix} {}", self.status);
        if !self.body.is_empty() {
            message.push_str(": ");
            message.push_str(&describe_error_body(&self.body));
        }
        AuthError::oauth(message)
    }
}

fn read_token_response(
    response: TokenResponse,
    operation: &str,
) -> AuthResultValue<OAuthCredential> {
    if !response.ok() {
        let body = if response.body.is_empty() {
            StatusCode::from_u16(response.status)
                .ok()
                .and_then(|status| status.canonical_reason())
                .unwrap_or_default()
        } else {
            &describe_error_body(&response.body)
        };
        return Err(AuthError::oauth(format!(
            "OpenAI Codex token {operation} failed ({}): {body}",
            response.status,
        )));
    }
    let raw = response.json()?;
    let (Some(access), Some(refresh), Some(expires_in)) = (
        nonempty_string(&raw["access_token"]),
        nonempty_string(&raw["refresh_token"]),
        raw["expires_in"].as_f64(),
    ) else {
        return Err(AuthError::oauth(format!(
            "OpenAI Codex token {operation} response missing fields; {}",
            describe_body(&response.body)
        )));
    };
    let account = extract_account_id(access)
        .ok_or_else(|| AuthError::oauth("Failed to extract accountId from token"))?;
    Ok(OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: now_ms() as f64 + expires_in * 1000.0,
        extra: [("accountId".into(), Value::String(account))]
            .into_iter()
            .collect(),
    })
}

fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn parse_interval(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0.0);
    }
    let radix = match value.get(..2) {
        Some("0x" | "0X") => 16,
        Some("0b" | "0B") => 2,
        Some("0o" | "0O") => 8,
        _ => return value.parse().ok(),
    };
    u64::from_str_radix(&value[2..], radix)
        .ok()
        .map(|number| number as f64)
}

fn parse_authorization_input(input: &str) -> (Option<String>, Option<String>) {
    let value = input.trim();
    fn parameters<'a>(
        params: impl Iterator<Item = (std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)>,
    ) -> (Option<String>, Option<String>) {
        let mut code = None;
        let mut state = None;
        for (key, value) in params {
            match key.as_ref() {
                "code" if code.is_none() => code = Some(value.into_owned()),
                "state" if state.is_none() => state = Some(value.into_owned()),
                _ => {}
            }
        }
        (code, state)
    }
    if let Ok(url) = Url::parse(value) {
        return parameters(url.query_pairs());
    }
    if value.contains('#') {
        let mut parts = value.split('#');
        return (
            parts.next().map(str::to_owned),
            parts.next().map(str::to_owned),
        );
    }
    if value.contains("code=") {
        return parameters(form_urlencoded::parse(
            value.strip_prefix('?').unwrap_or(value).as_bytes(),
        ));
    }
    ((!value.is_empty()).then(|| value.into()), None)
}

pub fn extract_account_id(token: &str) -> Option<String> {
    const DECODER: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let mut parts = token.split('.');
    let [_, payload, _] = [parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some() {
        return None;
    }
    let encoded: String = payload
        .chars()
        .filter(|character| !matches!(character, '\t' | '\n' | '\x0c' | '\r' | ' '))
        .collect();
    let bytes = DECODER.decode(encoded).ok()?;
    let text: String = bytes.into_iter().map(char::from).collect();
    let payload: Value = serde_json::from_str(&text).ok()?;
    nonempty_string(&payload["https://api.openai.com/auth"]["chatgpt_account_id"])
        .map(str::to_owned)
}
