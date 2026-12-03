use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture,
        AuthInfoLink, AuthInteraction, AuthPrompt, AuthPromptOption, AuthResult, ModelAuth,
        ProviderAuth, check_cancelled,
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::google_vertex_api, builtin},
    types::ProviderEnv,
};

const VERTEX_ADC_PATH: &str = "~/.config/gcloud/application_default_credentials.json";

struct VertexAuth;

fn option(id: &str, label: &str) -> AuthPromptOption {
    AuthPromptOption {
        id: id.into(),
        label: label.into(),
        description: None,
    }
}

async fn text(
    interaction: &dyn AuthInteraction,
    signal: &CancellationToken,
    message: &str,
) -> Result<String, AuthError> {
    interaction
        .prompt(
            AuthPrompt::Text {
                message: message.into(),
                placeholder: None,
            },
            signal.clone(),
        )
        .await
}

impl ApiKeyAuth for VertexAuth {
    fn name(&self) -> &str {
        "Google Cloud credentials"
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
                        message: "Select Google Vertex AI authentication method:".into(),
                        options: vec![
                            option("api-key", "Google Cloud API key"),
                            option("adc", "Application Default Credentials"),
                            option("service-account", "Service account credentials file"),
                        ],
                    },
                    signal.clone(),
                )
                .await?;
            check_cancelled(signal)?;
            if method == "api-key" {
                let key = interaction
                    .prompt(
                        AuthPrompt::Secret {
                            message: "Enter Google Cloud API key".into(),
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
            if method != "adc" && method != "service-account" {
                return Err(AuthError::new(
                    AuthErrorKind::Auth,
                    format!("Unknown Google Vertex AI auth method: {method}"),
                ));
            }
            interaction.notify(AuthEvent::Info {
                message: if method == "adc" {
                    "Run `gcloud auth application-default login`, then provide the project and location."
                } else {
                    "Provide a service account credentials file, project, and location."
                }
                .into(),
                links: vec![AuthInfoLink {
                    url: "https://cloud.google.com/docs/authentication/provide-credentials-adc"
                        .into(),
                    label: Some("Application Default Credentials".into()),
                }],
            });
            let project = text(interaction, signal, "Enter Google Cloud project ID").await?;
            let location = text(interaction, signal, "Enter Google Cloud location").await?;
            let credentials_path = if method == "service-account" {
                Some(
                    text(
                        interaction,
                        signal,
                        "Enter service account credentials file path",
                    )
                    .await?,
                )
            } else {
                None
            };
            let mut env = ProviderEnv::from([
                ("GOOGLE_CLOUD_PROJECT".into(), project),
                ("GOOGLE_CLOUD_LOCATION".into(), location),
            ]);
            if let Some(path) = credentials_path.filter(|path| !path.is_empty()) {
                env.insert("GOOGLE_APPLICATION_CREDENTIALS".into(), path);
            }
            Ok(ApiKeyCredential {
                key: None,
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
            let env = |name: &str| {
                check_cancelled(signal)?;
                let value = ctx.env(name);
                check_cancelled(signal)?;
                Ok::<_, AuthError>(value)
            };
            let stored_env = |name: &str| {
                credential
                    .and_then(|credential| credential.env.as_ref())
                    .and_then(|env| env.get(name))
                    .cloned()
            };
            let stored_key = credential.and_then(|credential| credential.key.clone());
            let key = match &stored_key {
                Some(key) => Some(key.clone()),
                None => env("GOOGLE_CLOUD_API_KEY")?,
            };
            if let Some(key) = key.filter(|key| !key.is_empty()) {
                let source = if stored_key.is_some_and(|key| !key.is_empty()) {
                    "stored credential"
                } else {
                    "GOOGLE_CLOUD_API_KEY"
                };
                return Ok(Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(key),
                        ..Default::default()
                    },
                    env: None,
                    source: Some(source.into()),
                }));
            }
            let adc_path = match stored_env("GOOGLE_APPLICATION_CREDENTIALS") {
                Some(path) => Some(path),
                None => env("GOOGLE_APPLICATION_CREDENTIALS")?,
            };
            check_cancelled(signal)?;
            let has_credentials = ctx.file_exists(adc_path.as_deref().unwrap_or(VERTEX_ADC_PATH));
            check_cancelled(signal)?;
            let project = match stored_env("GOOGLE_CLOUD_PROJECT") {
                Some(project) => Some(project),
                None => match env("GOOGLE_CLOUD_PROJECT")? {
                    Some(project) => Some(project),
                    None => env("GCLOUD_PROJECT")?,
                },
            };
            let location = match stored_env("GOOGLE_CLOUD_LOCATION") {
                Some(location) => Some(location),
                None => env("GOOGLE_CLOUD_LOCATION")?,
            };
            if has_credentials
                && project.is_some_and(|project| !project.is_empty())
                && location.is_some_and(|location| !location.is_empty())
            {
                return Ok(Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth::default(),
                    env: credential.and_then(|credential| credential.env.clone()),
                    source: Some(
                        if credential.is_some() {
                            "stored credential"
                        } else {
                            "gcloud application default credentials"
                        }
                        .into(),
                    ),
                }));
            }
            Ok(None)
        })
    }
}

pub fn google_vertex_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "google-vertex",
        ProviderAuth {
            api_key: Some(Arc::new(VertexAuth)),
            oauth: None,
        },
    );
    options.name = Some("Google Vertex AI".into());
    options.models = provider_catalog("google-vertex")
        .map(|catalog| catalog.chat())
        .unwrap_or_default();
    options.api = Some(ProviderApis::Single(google_vertex_api()));
    builtin(options)
}
