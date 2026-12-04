use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthError, AuthFuture, AuthInteraction,
        AuthPrompt, AuthResult, AuthResultValue, ModelAuth, check_cancelled,
    },
    types::{ProviderEnv, ProviderHeaders},
};

const CLOUDFLARE_API_KEY: &str = "CLOUDFLARE_API_KEY";
const CLOUDFLARE_ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";
const CLOUDFLARE_GATEWAY_ID: &str = "CLOUDFLARE_GATEWAY_ID";

pub(super) const API_KEY_ENV_VARS: &[&str] = &[CLOUDFLARE_API_KEY];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloudflareAuthKind {
    WorkersAi,
    AiGateway,
}

fn resolve_value(
    name: &str,
    ctx: &dyn AuthContext,
    credential: Option<&ApiKeyCredential>,
    signal: &CancellationToken,
) -> AuthResultValue<Option<String>> {
    let from_credential = credential.and_then(|credential| {
        if name == CLOUDFLARE_API_KEY {
            credential.key.clone()
        } else {
            credential
                .env
                .as_ref()
                .and_then(|env| env.get(name))
                .cloned()
        }
    });
    if from_credential.is_some() {
        return Ok(from_credential);
    }
    check_cancelled(signal)?;
    let value = ctx.env(name);
    check_cancelled(signal)?;
    Ok(value)
}

struct ResolvedCloudflare {
    api_key: String,
    env: ProviderEnv,
    source: String,
}

fn resolve_cloudflare_env(
    kind: CloudflareAuthKind,
    ctx: &dyn AuthContext,
    credential: Option<&ApiKeyCredential>,
    signal: &CancellationToken,
) -> AuthResultValue<Option<ResolvedCloudflare>> {
    let api_key = resolve_value(CLOUDFLARE_API_KEY, ctx, credential, signal)?;
    let account_id = resolve_value(CLOUDFLARE_ACCOUNT_ID, ctx, credential, signal)?;
    let gateway_id = if kind == CloudflareAuthKind::AiGateway {
        resolve_value(CLOUDFLARE_GATEWAY_ID, ctx, credential, signal)?
    } else {
        None
    };
    let present = |value: &Option<String>| value.as_ref().is_some_and(|value| !value.is_empty());
    if !present(&api_key)
        || !present(&account_id)
        || (kind == CloudflareAuthKind::AiGateway && !present(&gateway_id))
    {
        return Ok(None);
    }
    let mut env = ProviderEnv::new();
    env.extend(account_id.map(|id| (CLOUDFLARE_ACCOUNT_ID.to_owned(), id)));
    if let Some(gateway_id) = gateway_id.filter(|id| !id.is_empty()) {
        env.insert(CLOUDFLARE_GATEWAY_ID.into(), gateway_id);
    }
    Ok(api_key.map(|api_key| ResolvedCloudflare {
        api_key,
        env,
        source: if credential.is_some() {
            "stored credential".into()
        } else {
            CLOUDFLARE_API_KEY.into()
        },
    }))
}

async fn prompt(
    interaction: &dyn AuthInteraction,
    signal: &CancellationToken,
    prompt: AuthPrompt,
) -> AuthResultValue<String> {
    interaction.prompt(prompt, signal.clone()).await
}

fn text(message: &str) -> AuthPrompt {
    AuthPrompt::Text {
        message: message.into(),
        placeholder: None,
    }
}

struct CloudflareAuth(CloudflareAuthKind);

impl ApiKeyAuth for CloudflareAuth {
    fn name(&self) -> &str {
        "Cloudflare API key"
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
            let key = prompt(
                interaction,
                signal,
                AuthPrompt::Secret {
                    message: "Enter Cloudflare API key".into(),
                    placeholder: None,
                },
            )
            .await?;
            let account_id =
                prompt(interaction, signal, text("Enter Cloudflare account ID")).await?;
            let mut env = ProviderEnv::from([(CLOUDFLARE_ACCOUNT_ID.to_owned(), account_id)]);
            if self.0 == CloudflareAuthKind::AiGateway {
                let gateway_id =
                    prompt(interaction, signal, text("Enter Cloudflare AI Gateway ID")).await?;
                env.insert(CLOUDFLARE_GATEWAY_ID.into(), gateway_id);
            }
            Ok(ApiKeyCredential {
                key: Some(key),
                env: Some(env),
            })
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let Some(resolved) = resolve_cloudflare_env(self.0, ctx, credential, signal)
                .map_err(|error: AuthError| error)?
            else {
                return Ok(None);
            };
            let auth = match self.0 {
                CloudflareAuthKind::WorkersAi => ModelAuth {
                    api_key: Some(resolved.api_key),
                    ..Default::default()
                },
                CloudflareAuthKind::AiGateway => ModelAuth {
                    headers: ProviderHeaders::from([
                        (
                            "cf-aig-authorization".to_owned(),
                            Some(format!("Bearer {}", resolved.api_key)),
                        ),
                        ("Authorization".to_owned(), None),
                        ("x-api-key".to_owned(), None),
                    ]),
                    ..Default::default()
                },
            };
            Ok(Some(AuthResult {
                session_env: None,
                auth,
                env: Some(resolved.env),
                source: Some(resolved.source),
            }))
        })
    }
}

pub fn cloudflare_workers_ai_auth() -> impl ApiKeyAuth {
    CloudflareAuth(CloudflareAuthKind::WorkersAi)
}

pub fn cloudflare_ai_gateway_auth() -> impl ApiKeyAuth {
    CloudflareAuth(CloudflareAuthKind::AiGateway)
}
