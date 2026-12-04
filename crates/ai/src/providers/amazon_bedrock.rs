use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture,
        AuthInfoLink, AuthInteraction, AuthPrompt, AuthPromptOption, AuthResult, ModelAuth,
        ProviderAuth, check_cancelled,
    },
    env_api_keys::provider_env_value,
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::bedrock_converse_stream_api, builtin},
    types::ProviderEnv,
};

struct BedrockAuth;

const REGION_ENV: [&str; 2] = ["AWS_REGION", "AWS_DEFAULT_REGION"];

const AWS_BEARER_TOKEN_BEDROCK: &str = "AWS_BEARER_TOKEN_BEDROCK";
const AWS_PROFILE: &str = "AWS_PROFILE";
const AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
const AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";
const AWS_CONTAINER_CREDENTIALS_RELATIVE_URI: &str = "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI";
const AWS_CONTAINER_CREDENTIALS_FULL_URI: &str = "AWS_CONTAINER_CREDENTIALS_FULL_URI";
const AWS_WEB_IDENTITY_TOKEN_FILE: &str = "AWS_WEB_IDENTITY_TOKEN_FILE";

const AMBIENT_ENV: [&str; 26] = [
    AWS_BEARER_TOKEN_BEDROCK,
    AWS_PROFILE,
    AWS_ACCESS_KEY_ID,
    AWS_SECRET_ACCESS_KEY,
    "AWS_SESSION_TOKEN",
    AWS_CONTAINER_CREDENTIALS_RELATIVE_URI,
    AWS_CONTAINER_CREDENTIALS_FULL_URI,
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    AWS_WEB_IDENTITY_TOKEN_FILE,
    "AWS_ROLE_ARN",
    "AWS_ROLE_SESSION_NAME",
    "AWS_ENDPOINT_URL",
    "AWS_ENDPOINT_URL_STS",
    "AWS_ENDPOINT_URL_SSO",
    "AWS_ENDPOINT_URL_SSO_OIDC",
    "AWS_EC2_METADATA_DISABLED",
    "AWS_EC2_METADATA_SERVICE_ENDPOINT",
    "AWS_EC2_INSTANCE_PROFILE_NAME",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_BEDROCK_SKIP_AUTH",
    "HOME",
    "USERPROFILE",
];

pub(super) fn has_ambient_auth(ctx: &dyn AuthContext, env: &ProviderEnv) -> bool {
    let value = |name| provider_env_value(ctx, env, name);
    value(AWS_PROFILE).is_some()
        || (value(AWS_ACCESS_KEY_ID).is_some() && value(AWS_SECRET_ACCESS_KEY).is_some())
        || value(AWS_BEARER_TOKEN_BEDROCK).is_some()
        || value(AWS_CONTAINER_CREDENTIALS_RELATIVE_URI).is_some()
        || value(AWS_CONTAINER_CREDENTIALS_FULL_URI).is_some()
        || value(AWS_WEB_IDENTITY_TOKEN_FILE).is_some()
}

fn option(id: &str, label: &str) -> AuthPromptOption {
    AuthPromptOption {
        id: id.into(),
        label: label.into(),
        description: None,
    }
}

impl ApiKeyAuth for BedrockAuth {
    fn name(&self) -> &str {
        "AWS credentials or bearer token"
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
            check_cancelled(signal)?;
            let method = interaction
                .prompt(
                    AuthPrompt::Select {
                        message: "Select Amazon Bedrock authentication method:".into(),
                        options: vec![
                            option("bearer-token", "Bearer token"),
                            option("aws-profile", "AWS profile"),
                            option("credential-chain", "Existing AWS credential chain"),
                        ],
                    },
                    signal.clone(),
                )
                .await?;
            check_cancelled(signal)?;
            if method == "bearer-token" {
                let key = interaction
                    .prompt(
                        AuthPrompt::Secret {
                            message: "Enter Amazon Bedrock bearer token".into(),
                            placeholder: None,
                        },
                        signal.clone(),
                    )
                    .await?;
                return Ok(ApiKeyCredential {
                    key: Some(key),
                    env: None,
                });
            }
            interaction.notify(AuthEvent::Info {
                message: "Amazon Bedrock supports AWS profiles, IAM credentials, and role-based credentials."
                    .into(),
                links: vec![AuthInfoLink {
                    url: "https://docs.aws.amazon.com/sdkref/latest/guide/standardized-credentials.html"
                        .into(),
                    label: Some("AWS credential provider chain".into()),
                }],
            });
            if method == "aws-profile" {
                let profile = interaction
                    .prompt(
                        AuthPrompt::Text {
                            message: "Enter AWS profile name".into(),
                            placeholder: None,
                        },
                        signal.clone(),
                    )
                    .await?;
                return Ok(ApiKeyCredential {
                    key: None,
                    env: Some(ProviderEnv::from([(AWS_PROFILE.into(), profile)])),
                });
            }
            if method != "credential-chain" {
                return Err(AuthError::new(
                    AuthErrorKind::Auth,
                    format!("Unknown Amazon Bedrock auth method: {method}"),
                ));
            }
            interaction
                .prompt(
                    AuthPrompt::Text {
                        message: "Configure AWS credentials, then press Enter to continue".into(),
                        placeholder: None,
                    },
                    signal.clone(),
                )
                .await?;
            Ok(ApiKeyCredential {
                key: None,
                env: None,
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
            let env = |name: &str| {
                check_cancelled(signal)?;
                let value = ctx.env(name);
                check_cancelled(signal)?;
                Ok::<_, AuthError>(value)
            };
            let ambient = |source: &str, base: Option<&ProviderEnv>| {
                let mut session = ProviderEnv::new();
                for name in AMBIENT_ENV {
                    if let Some(value) = ctx.env(name).filter(|value| !value.is_empty()) {
                        session.insert(name.into(), value);
                    }
                }
                AuthResult {
                    auth: ModelAuth::default(),
                    env: base.filter(|base| !base.is_empty()).cloned(),
                    session_env: (!session.is_empty()).then_some(session),
                    source: Some(source.into()),
                }
            };
            if let Some(credential) = credential
                && let Some(key) = credential.key.as_ref().filter(|key| !key.is_empty())
            {
                let mut session = ProviderEnv::new();
                for name in REGION_ENV {
                    if let Some(value) = ctx.env(name).filter(|value| !value.is_empty()) {
                        session.insert(name.into(), value);
                    }
                }
                return Ok(Some(AuthResult {
                    auth: ModelAuth {
                        api_key: Some(key.clone()),
                        ..Default::default()
                    },
                    env: credential.env.clone(),
                    session_env: (!session.is_empty()).then_some(session),
                    source: Some("stored credential".into()),
                }));
            }
            if env(AWS_BEARER_TOKEN_BEDROCK)?.is_some() {
                return Ok(Some(ambient(AWS_BEARER_TOKEN_BEDROCK, None)));
            }
            let stored_profile = credential
                .and_then(|credential| credential.env.as_ref())
                .and_then(|env| env.get(AWS_PROFILE))
                .cloned();
            let profile = match &stored_profile {
                Some(profile) => Some(profile.clone()),
                None => env(AWS_PROFILE)?,
            };
            if profile.is_some_and(|profile| !profile.is_empty()) {
                let source = if stored_profile.is_some_and(|profile| !profile.is_empty()) {
                    "stored credential"
                } else {
                    AWS_PROFILE
                };
                return Ok(Some(ambient(
                    source,
                    credential.and_then(|credential| credential.env.as_ref()),
                )));
            }
            if env(AWS_ACCESS_KEY_ID)?.is_some() && env(AWS_SECRET_ACCESS_KEY)?.is_some() {
                return Ok(Some(ambient("AWS access keys", None)));
            }
            if env(AWS_CONTAINER_CREDENTIALS_RELATIVE_URI)?.is_some()
                || env(AWS_CONTAINER_CREDENTIALS_FULL_URI)?.is_some()
            {
                return Ok(Some(ambient("ECS task role", None)));
            }
            if env(AWS_WEB_IDENTITY_TOKEN_FILE)?.is_some() {
                return Ok(Some(ambient("web identity token", None)));
            }
            if (env("AWS_EC2_INSTANCE_PROFILE_NAME")?.is_some()
                || env("AWS_EC2_METADATA_SERVICE_ENDPOINT")?.is_some())
                && env("AWS_EC2_METADATA_DISABLED")?.as_deref() != Some("true")
            {
                return Ok(Some(ambient("EC2 instance metadata", None)));
            }
            Ok(None)
        })
    }
}

pub fn provider_auth() -> ProviderAuth {
    ProviderAuth {
        api_key: Some(Arc::new(BedrockAuth)),
        oauth: None,
    }
}

pub fn amazon_bedrock_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new("amazon-bedrock", provider_auth());
    options.name = Some("Amazon Bedrock".into());
    options.models = provider_catalog("amazon-bedrock")
        .map(|catalog| catalog.chat())
        .unwrap_or_default();
    options.api = Some(ProviderApis::Single(bedrock_converse_stream_api()));
    builtin(options)
}
