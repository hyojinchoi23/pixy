use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::anthropic::AnthropicOAuth,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthInteraction, AuthResult,
            ModelAuth, OAuthAuth, ProviderAuth, check_cancelled,
        },
    },
    env_api_keys::{
        ANTHROPIC_API_KEY_ENV, ANTHROPIC_AUTH_TOKEN_ENV, ANTHROPIC_FEDERATION_RULE_ID_ENV,
        ANTHROPIC_IDENTITY_TOKEN_FILE_ENV, ANTHROPIC_OAUTH_TOKEN_ENV,
        ANTHROPIC_ORGANIZATION_ID_ENV, ANTHROPIC_SERVICE_ACCOUNT_ID_ENV,
        ANTHROPIC_WORKSPACE_ID_ENV,
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::anthropic_messages_api, builtin},
    types::ProviderEnv,
};

pub(crate) const FEDERATION_REQUIRED: [&str; 3] = [
    ANTHROPIC_FEDERATION_RULE_ID_ENV,
    ANTHROPIC_ORGANIZATION_ID_ENV,
    ANTHROPIC_IDENTITY_TOKEN_FILE_ENV,
];

pub(super) const API_KEY_ENV_VARS: &[&str] = &[ANTHROPIC_OAUTH_TOKEN_ENV, ANTHROPIC_API_KEY_ENV];

pub fn anthropic_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "anthropic",
        ProviderAuth {
            api_key: provider_auth().api_key,
            oauth: Some(Arc::new(LazyOAuth::new(
                "Anthropic (Claude Pro/Max)",
                true,
                None,
                move || {
                    let context = auth_context.clone();
                    Box::pin(async move {
                        AnthropicOAuth::system(context)
                            .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
    );
    options.name = Some("Anthropic".into());
    options.base_url = Some("https://api.anthropic.com".into());
    options.models = provider_models("anthropic");
    options.api = Some(ProviderApis::Single(anthropic_messages_api()));
    builtin(options)
}

pub fn provider_auth() -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(AnthropicApiKeyAuth)),
        oauth: None,
    }
}

struct AnthropicApiKeyAuth;

impl ApiKeyAuth for AnthropicApiKeyAuth {
    fn name(&self) -> &str {
        "Anthropic API key"
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            env_api_key_auth(self.name(), &[])
                .login(interaction, signal)
                .await
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            check_cancelled(signal)?;
            let api_key = |api_key, env, source: &str| AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some(api_key),
                    ..Default::default()
                },
                env,
                source: Some(source.into()),
            };
            if let Some(credential) = credential
                && let Some(key) = credential.key.as_ref().filter(|key| !key.is_empty())
            {
                return Ok(Some(api_key(
                    key.clone(),
                    credential.env.clone(),
                    "stored credential",
                )));
            }
            let get = |name| {
                let value = ctx.env(name).filter(|value| !value.is_empty());
                check_cancelled(signal)?;
                Ok::<_, crate::auth::types::AuthError>(value)
            };
            if let Some(token) = get(ANTHROPIC_AUTH_TOKEN_ENV)? {
                let mut auth = ModelAuth::default();
                auth.headers
                    .insert("Authorization".into(), Some(format!("Bearer {token}")));
                return Ok(Some(AuthResult {
                    session_env: None,
                    auth,
                    env: None,
                    source: Some(ANTHROPIC_AUTH_TOKEN_ENV.into()),
                }));
            }
            for &name in API_KEY_ENV_VARS {
                if let Some(key) = get(name)? {
                    return Ok(Some(api_key(key, None, name)));
                }
            }
            let mut env = ProviderEnv::new();
            for name in FEDERATION_REQUIRED {
                let Some(value) = get(name)? else {
                    return Ok(None);
                };
                env.insert(name.into(), value);
            }
            for name in [ANTHROPIC_SERVICE_ACCOUNT_ID_ENV, ANTHROPIC_WORKSPACE_ID_ENV] {
                if let Some(value) = get(name)? {
                    env.insert(name.into(), value);
                }
            }
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth::default(),
                env: Some(env),
                source: Some("workload identity federation".into()),
            }))
        })
    }
}
