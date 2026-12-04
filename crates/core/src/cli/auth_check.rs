use std::sync::Arc;

use pixy_ai::auth::types::{AuthOperationOptions, AuthType, Credential, CredentialStore};
use serde_json::{Map, Value};

use crate::{
    cli::{
        args::Args,
        auth_command::{
            AuthCommandError, AuthCommandKind, get_auth_credential, validate_auth_command_args,
        },
    },
    core::{
        model_resolver::{ResolveCliModelOptions, resolve_cli_model},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime},
        models_store::InMemoryCodingAgentModelsStore,
        session_environment::SessionEnvironment,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthCheckStatus {
    Ready,
    NotReady,
    Invalid,
}

impl AuthCheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NotReady => "not_ready",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthCheckResult {
    pub status: AuthCheckStatus,
    pub provider: String,
    pub reason: Option<&'static str>,
    pub auth_type: Option<&'static str>,
}

impl AuthCheckResult {
    pub fn not_ready(provider: &str, reason: &'static str) -> Self {
        Self {
            status: AuthCheckStatus::NotReady,
            provider: provider.to_owned(),
            reason: Some(reason),
            auth_type: None,
        }
    }

    pub fn invalid(provider: &str) -> Self {
        Self {
            status: AuthCheckStatus::Invalid,
            provider: provider.to_owned(),
            reason: Some("invalid_state"),
            auth_type: None,
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self.status {
            AuthCheckStatus::Ready => 0,
            AuthCheckStatus::NotReady => 1,
            AuthCheckStatus::Invalid => 2,
        }
    }

    pub fn to_json(&self, credential: Option<&str>) -> String {
        let mut map = Map::new();
        map.insert("status".into(), Value::String(self.status.as_str().into()));
        map.insert("provider".into(), Value::String(self.provider.clone()));
        if let Some(reason) = self.reason {
            map.insert("reason".into(), Value::String(reason.into()));
        }
        if let Some(auth_type) = self.auth_type {
            map.insert("authType".into(), Value::String(auth_type.into()));
        }
        if let Some(credential) = credential {
            map.insert("credentials".into(), Value::String(credential.into()));
        }
        Value::Object(map).to_string()
    }
}

pub async fn check_provider_auth(
    args: &Args,
    runtime: &ModelRuntime,
    refresh: bool,
) -> Result<AuthCheckResult, AuthCommandError> {
    let requested = validate_auth_command_args(args, AuthCommandKind::Check)?;
    let mut provider = requested.provider.clone();
    if let Some(cli_model) = &requested.model {
        let resolved = resolve_cli_model(
            runtime,
            ResolveCliModelOptions {
                cli_provider: requested.provider.as_deref(),
                cli_model: Some(cli_model),
                ..Default::default()
            },
        )
        .map_err(|error| AuthCommandError(error.to_string()))?
        .ok_or_else(|| AuthCommandError(format!("Unable to resolve model \"{cli_model}\"")))?;
        provider = Some(resolved.model.provider.clone());
    }
    let provider = provider.ok_or("Unable to resolve an auth provider")?;
    if runtime.get_error().is_some() {
        return Ok(AuthCheckResult::invalid(&provider));
    }
    if runtime.get_provider(&provider).is_none() {
        return Ok(AuthCheckResult::not_ready(&provider, "provider_not_found"));
    }
    let Ok(check) = runtime
        .check_auth(&provider, AuthOperationOptions::default())
        .await
    else {
        return Ok(AuthCheckResult::invalid(&provider));
    };
    let Some(check) = check else {
        return Ok(AuthCheckResult::not_ready(
            &provider,
            "credentials_not_configured",
        ));
    };
    if refresh {
        match runtime.get_auth(&provider, Default::default()).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Ok(AuthCheckResult::not_ready(
                    &provider,
                    "credentials_not_configured",
                ));
            }
            Err(_) => return Ok(AuthCheckResult::invalid(&provider)),
        }
    }
    Ok(AuthCheckResult {
        status: AuthCheckStatus::Ready,
        provider,
        reason: None,
        auth_type: Some(match check.auth_type {
            AuthType::ApiKey => "api_key",
            AuthType::OAuth => "oauth",
        }),
    })
}

pub async fn get_provider_credential(
    provider: &str,
    runtime: &ModelRuntime,
    store: &Arc<dyn CredentialStore>,
    refresh: bool,
) -> Option<String> {
    let credential = store
        .read(provider, AuthOperationOptions::default())
        .await
        .ok()
        .flatten();
    if !refresh && let Some(Credential::OAuth(oauth)) = &credential {
        return Some(oauth.access.clone());
    }
    let auth = runtime.get_auth(provider, Default::default()).await.ok()?;
    get_auth_credential(auth.as_ref())
}

pub async fn create_auth_check_model_runtime(
    environment: &SessionEnvironment,
    credentials: Arc<dyn CredentialStore>,
) -> Result<ModelRuntime, String> {
    ModelRuntime::create(
        environment,
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            allow_model_network: false,
            skip_initial_refresh: true,
            ..Default::default()
        },
    )
    .await
    .map_err(|error| error.to_string())
}
