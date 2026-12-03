pub mod anthropic;
pub mod callback_server;
pub mod device_code;
pub mod github_copilot;
mod http;
pub mod kimi_coding;
pub mod load;
pub mod meta;
pub mod openai_chatgpt;
pub mod openai_codex;
pub mod openrouter;
pub mod pkce;
pub mod radius;
pub mod trusted_url;
pub mod xai;

pub(crate) fn system_fetch(
    context: &dyn crate::auth::types::AuthContext,
) -> crate::auth::types::AuthResultValue<crate::utils::http::ReqwestFetch> {
    use crate::{
        auth::types::{AuthError, AuthErrorKind},
        utils::http::ReqwestFetch,
    };

    context
        .http_config()
        .and_then(|config| ReqwestFetch::with_config_without_redirects(&config))
        .map_err(|error| AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error))
}
