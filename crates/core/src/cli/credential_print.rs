use std::sync::Arc;

use pixy_ai::{
    auth::{
        resolve::AuthResolutionOverrides,
        types::{AuthOperationOptions, AuthType, CredentialInfo},
    },
    types::Model,
};

use crate::{
    cli::{
        args::Args,
        auth_command::{
            AuthCommandError, AuthCommandKind, get_auth_credential, validate_auth_command_args,
        },
    },
    core::{
        model_resolver::{
            ModelReferenceRequest, ModelReferenceResult, ResolveCliModelOptions, ThinkingSuffix,
            resolve_cli_model, resolve_model_reference,
        },
        model_runtime::ModelRuntime,
    },
};

const DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS: u64 = 30 * 60_000;

fn resolve_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub async fn resolve_credential_for_print(
    parsed: &Args,
    runtime: &ModelRuntime,
    kind: AuthCommandKind,
    min_expiry_ms: Option<u64>,
) -> Result<String, AuthCommandError> {
    resolve(parsed, runtime, kind, min_expiry_ms)
        .await
        .map_err(AuthCommandError)
}

async fn resolve(
    parsed: &Args,
    runtime: &ModelRuntime,
    kind: AuthCommandKind,
    min_expiry_ms: Option<u64>,
) -> Result<String, String> {
    let requested = validate_auth_command_args(parsed, kind).map_err(|error| error.0)?;
    let credential_types: Vec<CredentialInfo> = runtime
        .list_credentials(AuthOperationOptions::default())
        .await
        .map_err(resolve_error)?;
    let type_of = |id: &str| {
        credential_types
            .iter()
            .find(|info| info.provider_id == id)
            .map(|info| info.auth_type)
    };
    let mut providers: Vec<(String, Option<Arc<Model>>)> = Vec::new();
    if let Some(cli_provider) = &requested.provider {
        let provider = runtime.get_provider(cli_provider).ok_or_else(|| {
            format!(
                "Unknown provider \"{cli_provider}\". Use --list-models to see available providers."
            )
        })?;
        match &requested.model {
            Some(cli_model) => {
                let resolved = resolve_cli_model(
                    runtime,
                    ResolveCliModelOptions {
                        cli_provider: Some(&provider.id),
                        cli_model: Some(cli_model),
                        ..Default::default()
                    },
                )
                .map_err(resolve_error)?
                .ok_or("Unable to resolve the requested provider/model")?;
                providers.push((provider.id.clone(), Some(resolved.model.model.clone())));
            }
            None => providers.push((provider.id.clone(), None)),
        }
    } else {
        let cli_model = requested.model.clone().unwrap_or_default();
        let models = runtime.get_models(None);
        for provider in runtime.get_providers() {
            if type_of(&provider.id).is_none() && !runtime.has_configured_auth(&provider.id) {
                continue;
            }
            let resolved = resolve_model_reference(
                ModelReferenceRequest {
                    text: &cli_model,
                    provider: Some(&provider.id),
                    thinking_suffix: ThinkingSuffix::Strict,
                    fuzzy: true,
                },
                &models,
                |_| true,
            );
            if let ModelReferenceResult::Resolved { model, .. } = resolved {
                providers.push((provider.id.clone(), Some(model.model.clone())));
            }
        }
        if providers.is_empty() {
            return Err(format!(
                "Model \"{cli_model}\" not found. Use --list-models to see available models."
            ));
        }
    }
    let mut credentials: Vec<(String, String)> = Vec::new();
    for (id, model) in &providers {
        let kind_type = type_of(id);
        if kind == AuthCommandKind::ApiKey && kind_type == Some(AuthType::OAuth) {
            continue;
        }
        if kind == AuthCommandKind::BearerToken && kind_type != Some(AuthType::OAuth) {
            continue;
        }
        let overrides = AuthResolutionOverrides {
            min_oauth_validity_ms: (kind == AuthCommandKind::BearerToken)
                .then_some(min_expiry_ms.unwrap_or(DEFAULT_BEARER_TOKEN_MIN_EXPIRY_MS)),
            ..Default::default()
        };
        let auth = match model {
            Some(model) => runtime.get_model_auth(model, overrides).await,
            None => runtime.get_auth(id, overrides).await,
        }
        .map_err(resolve_error)?;
        if let Some(value) = get_auth_credential(auth.as_ref()) {
            credentials.push((id.clone(), value));
        }
    }
    if credentials.len() == 1 {
        return Ok(credentials.remove(0).1);
    }
    if credentials.is_empty() {
        let first = providers.first().map(|(id, _)| id.as_str());
        let kind_type = first.and_then(type_of);
        if requested.provider.is_some() {
            if kind == AuthCommandKind::ApiKey && kind_type == Some(AuthType::OAuth) {
                return Err(format!(
                    "Provider \"{}\" is configured with OAuth, not an API key",
                    first.unwrap_or_default()
                ));
            }
            if kind == AuthCommandKind::BearerToken && kind_type != Some(AuthType::OAuth) {
                return Err(format!(
                    "Provider \"{}\" is not configured with an OAuth bearer token",
                    first.unwrap_or_default()
                ));
            }
        }
        return Err(format!(
            "No usable {} is configured",
            if kind == AuthCommandKind::ApiKey {
                "API key"
            } else {
                "OAuth bearer token"
            }
        ));
    }
    Err(format!(
        "Multiple configured providers matched ({}). Specify --provider.",
        credentials
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}
