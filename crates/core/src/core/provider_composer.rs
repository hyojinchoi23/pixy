use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_ai::{
    auth::{
        helpers::env_api_key_auth,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind,
            AuthFuture, AuthInteraction, AuthResult, AuthResultValue, AuthType, Credential,
            OAuthAuth, OAuthCredential, ProviderAuth,
        },
    },
    models::{ProviderClassifier, ProviderImages},
    types::{
        AnyModel, AssistantMessageEventStream, JsonObject, Model, ProviderEnv, ProviderHeaders,
        SimpleStreamOptions, StreamError, TranscriptContext,
    },
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::utils::abort::check_signal;

use super::{
    model_config::{ConfiguredHeaders, ConfiguredModel, ModelsJsonModel, ModelsJsonProvider},
    resolve_config_value::{ConfigValues, config_value_env_var_names, is_command_config_value},
};

pub type ProviderStream = dyn Fn(
        Arc<Model>,
        TranscriptContext,
        SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>
    + Send
    + Sync;

#[derive(Clone)]
pub struct ProviderRefreshContext {
    pub allow_network: bool,
    pub force: bool,
    pub signal: tokio_util::sync::CancellationToken,
}

pub type ProviderRefreshModels = dyn Fn(
        ProviderRefreshContext,
    ) -> futures::future::BoxFuture<'static, pixy_ai::auth::types::AuthResultValue<()>>
    + Send
    + Sync;

pub type ProviderFetchDeferred = dyn Fn(
        Arc<Model>,
        pixy_ai::types::DeferredHandle,
        pixy_ai::types::DeferredFetchOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>
    + Send
    + Sync;

pub type ProviderCancelDeferred = dyn Fn(
        Arc<Model>,
        pixy_ai::types::DeferredHandle,
        pixy_ai::types::DeferredCancelOptions,
    ) -> futures::future::BoxFuture<'static, Result<(), StreamError>>
    + Send
    + Sync;

#[derive(Clone, Default)]
pub struct RefreshModelsRequest {
    pub provider: String,
    pub store: Option<Arc<dyn crate::core::models_store::ModelsStore>>,
    pub credential: Option<Credential>,
    pub allow_network: bool,
    pub signal: Option<CancellationToken>,
    pub base_url: Option<String>,
}

pub type RefreshModelsHook = Arc<
    dyn Fn(RefreshModelsRequest) -> BoxFuture<'static, Result<Vec<ModelsJsonModel>, String>>
        + Send
        + Sync,
>;

pub type ModifyModelsHook =
    Arc<dyn Fn(Vec<Value>, &OAuthCredential) -> Result<Vec<Value>, String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ProviderConfigInput {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api: Option<String>,
    pub headers: Option<ConfiguredHeaders>,
    pub auth_header: Option<bool>,
    pub models: Option<Vec<ModelsJsonModel>>,
    pub oauth: Option<Arc<dyn OAuthAuth>>,
    pub stream_simple: Option<Arc<ProviderStream>>,
    pub other_models: Option<Vec<AnyModel>>,
    pub classifier: Option<Arc<dyn ProviderClassifier>>,
    pub images: Option<Arc<dyn ProviderImages>>,
    pub refresh_models: Option<RefreshModelsHook>,
    pub modify_models: Option<ModifyModelsHook>,
}

impl ProviderConfigInput {
    pub(crate) fn overlay(self, old: Self) -> Self {
        Self {
            name: self.name.or(old.name),
            base_url: self.base_url.or(old.base_url),
            api_key: self.api_key.or(old.api_key),
            api: self.api.or(old.api),
            headers: self.headers.or(old.headers),
            auth_header: self.auth_header.or(old.auth_header),
            models: self.models.or(old.models),
            oauth: self.oauth.or(old.oauth),
            stream_simple: self.stream_simple.or(old.stream_simple),
            other_models: self.other_models.or(old.other_models),
            classifier: self.classifier.or(old.classifier),
            images: self.images.or(old.images),
            refresh_models: self.refresh_models.or(old.refresh_models),
            modify_models: self.modify_models.or(old.modify_models),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthSource {
    Stored,
    Runtime,
    Environment,
    Fallback,
    ModelsJsonKey,
    ModelsJsonCommand,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AuthStatus {
    pub configured: bool,
    pub source: Option<AuthSource>,
    pub label: Option<String>,
}

#[derive(Clone)]
pub struct ModelProvider {
    pub id: String,
    pub name: String,
    pub base_url: Option<String>,
    pub models: Vec<Arc<ConfiguredModel>>,
    pub auth: ProviderAuth,
    pub(crate) api: Option<String>,
    pub(crate) stream_simple: Option<Arc<ProviderStream>>,
    pub(crate) raw_key: Option<String>,
    pub(crate) extension_key: bool,
    pub(crate) headers: ConfiguredHeaders,
    pub(crate) model_headers: IndexMap<String, ConfiguredHeaders>,
    pub(crate) auth_header: bool,
    pub other_models: Vec<AnyModel>,
    pub classifier: Option<Arc<dyn ProviderClassifier>>,
    pub images: Option<Arc<dyn ProviderImages>>,
    pub fetch_deferred: Option<Arc<ProviderFetchDeferred>>,
    pub cancel_deferred: Option<Arc<ProviderCancelDeferred>>,
    pub refresh_models: Option<Arc<ProviderRefreshModels>>,
    pub available_models: Option<Arc<ProviderAvailableModels>>,
}

/// Model ids a credential makes available, keyed by model type; `None` keeps every model.
pub type ProviderAvailableModels = dyn Fn(
        Option<&pixy_ai::auth::types::Credential>,
    ) -> Option<std::collections::HashSet<(pixy_ai::types::ModelType, String)>>
    + Send
    + Sync;

impl ModelProvider {
    pub fn new(id: &str, name: &str, auth: ProviderAuth) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            base_url: None,
            models: Vec::new(),
            auth,
            api: None,
            stream_simple: None,
            raw_key: None,
            extension_key: false,
            headers: IndexMap::new(),
            model_headers: IndexMap::new(),
            auth_header: false,
            other_models: Vec::new(),
            classifier: None,
            images: None,
            fetch_deferred: None,
            cancel_deferred: None,
            refresh_models: None,
            available_models: None,
        }
    }

    pub fn with_refresh_models(mut self, refresh: Arc<ProviderRefreshModels>) -> Self {
        self.refresh_models = Some(refresh);
        self
    }

    pub fn with_deferred(
        mut self,
        fetch: Arc<ProviderFetchDeferred>,
        cancel: Arc<ProviderCancelDeferred>,
    ) -> Self {
        self.fetch_deferred = Some(fetch);
        self.cancel_deferred = Some(cancel);
        self
    }

    pub fn with_other_models(mut self, models: Vec<AnyModel>) -> Self {
        self.other_models = models
            .into_iter()
            .filter(|model| !matches!(model, AnyModel::Chat(_)))
            .collect();
        self
    }

    pub fn with_classifier(mut self, classifier: Arc<dyn ProviderClassifier>) -> Self {
        self.classifier = Some(classifier);
        self
    }

    pub fn with_images(mut self, images: Arc<dyn ProviderImages>) -> Self {
        self.images = Some(images);
        self
    }

    pub fn with_api(mut self, api: &str) -> Self {
        self.api = Some(api.to_owned());
        self
    }

    pub fn with_stream(mut self, stream: Arc<ProviderStream>) -> Self {
        self.stream_simple = Some(stream);
        self
    }
}

#[derive(Clone)]
pub(super) struct RequestConfigValues {
    pub values: Arc<ConfigValues>,
    pub cwd: PathBuf,
}

impl RequestConfigValues {
    pub async fn headers(
        &self,
        headers: &ConfiguredHeaders,
        owner: &str,
        env: Option<&ProviderEnv>,
    ) -> AuthResultValue<ProviderHeaders> {
        let mut resolved = ProviderHeaders::new();
        for (name, config) in headers {
            let value = self
                .values
                .resolve_uncached(config, env, &self.cwd)
                .await
                .ok_or_else(|| {
                    AuthError::new(
                        AuthErrorKind::Auth,
                        format!("Failed to resolve header \"{name}\" for {owner}"),
                    )
                })?;
            resolved.insert(name.clone(), Some(value));
        }
        Ok(resolved)
    }
}

pub(crate) fn merge_headers(base: &mut ProviderHeaders, overrides: ProviderHeaders) {
    for (name, value) in overrides {
        base.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        base.insert(name, value);
    }
}

pub(super) fn compose_model_provider(
    mut provider: ModelProvider,
    config: Option<&ModelsJsonProvider>,
    extension: Option<&ProviderConfigInput>,
    values: &RequestConfigValues,
) -> Result<ModelProvider, String> {
    if let Some(config) = config {
        apply_models_json(&mut provider, config)?;
    }
    if let Some(extension) = extension {
        apply_extension(&mut provider, extension)?;
    }
    if let Some(config) = config {
        for model in &mut provider.models {
            if let Some(fields) = config.model_overrides.get(&model.id) {
                let mut fields = fields.values.clone();
                fields.remove("baseUrl");
                *model = overlay_model(model, &fields)?;
            }
        }
    }
    if config.is_some() || extension.is_some() {
        provider.name = extension
            .and_then(|entry| entry.name.as_ref())
            .or_else(|| config.and_then(|entry| entry.name.as_ref()))
            .cloned()
            .unwrap_or_else(|| {
                if provider.name == provider.id {
                    extension
                        .and_then(|entry| entry.oauth.as_ref())
                        .map(|oauth| oauth.name().to_owned())
                        .unwrap_or(provider.name)
                } else {
                    provider.name
                }
            });
        if provider.auth.api_key.is_some()
            || provider.raw_key.is_some()
            || provider.auth.oauth.is_none()
        {
            let inherited = provider.auth.api_key.take();
            provider.auth.api_key = Some(Arc::new(ConfiguredApiKey {
                inherited: inherited.unwrap_or_else(|| Arc::new(env_api_key_auth("API key", &[]))),
                raw_key: provider.raw_key.clone(),
                provider: provider.id.clone(),
                config: values.clone(),
            }));
        }
    }
    Ok(provider)
}

fn apply_models_json(
    provider: &mut ModelProvider,
    config: &ModelsJsonProvider,
) -> Result<(), String> {
    if config.oauth.is_some() && config.base_url.is_none() {
        return Err(format!(
            "Provider {}: \"baseUrl\" is required when \"oauth\" is set.",
            provider.id
        ));
    }
    if config.models.is_empty()
        && config.base_url.is_none()
        && config.headers.is_none()
        && config.compat.is_none()
        && config.model_overrides.is_empty()
        && config.api_key.is_none()
        && config.oauth.is_none()
        && config.auth_header.is_none()
    {
        return Err(format!(
            "Provider {}: must specify \"baseUrl\", \"headers\", \"compat\", \"modelOverrides\", or \"models\".",
            provider.id
        ));
    }
    provider.base_url = config.base_url.clone().or(provider.base_url.take());
    provider.raw_key.clone_from(&config.api_key);
    provider.auth_header = config.auth_header.unwrap_or_default();
    provider.headers = config.headers.clone().unwrap_or_default();
    let defaults = ModelDefaults {
        api: config.api.as_deref(),
        base_url: config.base_url.as_deref(),
    };
    let mut fields = JsonObject::new();
    if let Some(base_url) = defaults.base_url.filter(|_| config.oauth.is_none()) {
        fields.insert("baseUrl".into(), json!(base_url));
    }
    let provider_compat = if let Some(compat) = &config.compat {
        let compat = Value::Object(compat.clone());
        fields.insert("compat".into(), compat.clone());
        Some(compat)
    } else {
        None
    };
    if !fields.is_empty() {
        for model in &mut provider.models {
            *model = overlay_model(model, &fields)?;
        }
    }
    let other_base_url = config
        .base_url
        .as_deref()
        .filter(|_| config.oauth.is_none());
    provider.other_models = provider
        .other_models
        .iter()
        .map(|model| {
            let mut model = match other_base_url {
                Some(base_url) => model.with_base_url(base_url),
                None => model.clone(),
            };
            if let (AnyModel::Classifier(classifier), Some(compat)) = (&model, &config.compat) {
                let mut merged = (**classifier).clone();
                merged
                    .compat
                    .get_or_insert_with(Default::default)
                    .extend(compat.clone());
                model = AnyModel::Classifier(Arc::new(merged));
            }
            model
        })
        .collect();
    for definition in &config.models {
        let model = model_from_definition(
            provider,
            definition,
            &defaults,
            provider_compat.as_ref(),
            false,
        )?;
        if let Some(existing) = provider
            .models
            .iter_mut()
            .find(|entry| entry.id == definition.id)
        {
            *existing = model;
        } else {
            provider.models.push(model);
        }
        if let Some(headers) = &definition.fields.headers {
            provider
                .model_headers
                .insert(definition.id.clone(), headers.clone());
        }
    }
    for (id, fields) in &config.model_overrides {
        if let Some(headers) = &fields.headers {
            let mut merged = headers.clone();
            if let Some(definition_headers) = provider.model_headers.shift_remove(id) {
                merged.extend(definition_headers);
            }
            provider.model_headers.insert(id.clone(), merged);
        }
    }
    Ok(())
}

fn apply_extension(
    provider: &mut ModelProvider,
    extension: &ProviderConfigInput,
) -> Result<(), String> {
    if extension.stream_simple.is_some() && extension.api.is_none() {
        return Err(format!(
            "Provider {}: \"api\" is required when registering streamSimple.",
            provider.id
        ));
    }
    if let Some(key) = &extension.api_key {
        provider.raw_key = Some(key.clone());
        provider.extension_key = true;
    }
    if let Some(base_url) = &extension.base_url {
        provider.base_url = Some(base_url.clone());
    }
    if let Some(headers) = &extension.headers {
        provider.headers.extend(headers.clone());
    }
    if let Some(auth_header) = extension.auth_header {
        provider.auth_header = auth_header;
    }
    if let Some(oauth) = &extension.oauth {
        provider.auth.oauth = Some(oauth.clone());
    }
    provider.api.clone_from(&extension.api);
    provider.stream_simple.clone_from(&extension.stream_simple);
    if let Some(models) = &extension.other_models {
        provider.other_models = models
            .iter()
            .filter(|model| !matches!(model, AnyModel::Chat(_)))
            .map(|model| model.with_provider(&provider.id))
            .collect();
    }
    if let Some(classifier) = &extension.classifier {
        provider.classifier = Some(classifier.clone());
    }
    if let Some(images) = &extension.images {
        provider.images = Some(images.clone());
    }
    if let Some(definitions) = &extension.models {
        let defaults = ModelDefaults {
            api: extension.api.as_deref(),
            base_url: extension.base_url.as_deref(),
        };
        provider.models = definitions
            .iter()
            .map(|definition| {
                definition.fields.validate(false)?;
                model_from_definition(provider, definition, &defaults, None, true)
            })
            .collect::<Result<Vec<_>, _>>()?;
        for definition in definitions {
            if let Some(headers) = &definition.fields.headers {
                provider
                    .model_headers
                    .entry(definition.id.clone())
                    .or_default()
                    .extend(headers.clone());
            }
        }
    } else if let Some(base_url) = &extension.base_url {
        for model in &mut provider.models {
            let model = Arc::make_mut(model);
            Arc::make_mut(&mut model.model)
                .base_url
                .clone_from(base_url);
        }
    }
    Ok(())
}

struct ModelDefaults<'a> {
    api: Option<&'a str>,
    base_url: Option<&'a str>,
}

fn model_from_definition(
    provider: &ModelProvider,
    definition: &ModelsJsonModel,
    defaults: &ModelDefaults<'_>,
    compat: Option<&Value>,
    extension: bool,
) -> Result<Arc<ConfiguredModel>, String> {
    let api = definition.api.as_deref().or(defaults.api);
    let template = provider
        .models
        .iter()
        .find(|entry| entry.id == definition.id)
        .or_else(|| api.and_then(|api| provider.models.iter().find(|entry| entry.api == api)))
        .or_else(|| {
            provider
                .models
                .iter()
                .find(|entry| entry.api == "openai-completions")
        })
        .or_else(|| provider.models.first());
    let api = api
        .or_else(|| template.map(|entry| entry.api.as_str()))
        .ok_or_else(|| {
            let instruction = if extension {
                "Set it at model level or provider level."
            } else {
                "Set at provider or model level."
            };
            format!(
                "Provider {}, model {}: no \"api\" specified. {instruction}",
                provider.id, definition.id
            )
        })?;
    let base_url = definition
        .base_url
        .as_deref()
        .or(defaults.base_url)
        .or_else(|| template.map(|entry| entry.base_url.as_str()))
        .ok_or_else(|| {
            format!(
                "Provider {}: \"baseUrl\" is required when defining custom models.",
                provider.id
            )
        })?;
    let mut model = json!({
        "id": definition.id, "name": definition.id, "api": api, "provider": provider.id,
        "baseUrl": base_url, "reasoning": false, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 16384
    });
    if let Some(compat) = compat {
        model["compat"] = compat.clone();
    }
    apply_model_fields(&mut model, &definition.fields.values);
    if !extension {
        model = reorder_keys(model, MODELS_JSON_KEY_ORDER);
    }
    deserialize_model(model)
}

const MODELS_JSON_KEY_ORDER: &[&str] = &[
    "id",
    "name",
    "api",
    "provider",
    "baseUrl",
    "reasoning",
    "thinkingLevelMap",
    "input",
    "inputLimits",
    "cost",
    "promptCache",
    "contextWindow",
    "maxTokens",
    "samplingParams",
    "samplingParamsByThinkingLevel",
    "headers",
    "compat",
];

fn reorder_keys(value: Value, order: &[&str]) -> Value {
    let Value::Object(mut object) = value else {
        return value;
    };
    let mut ordered = JsonObject::new();
    for key in order {
        if let Some(entry) = object.shift_remove(*key) {
            ordered.insert((*key).to_owned(), entry);
        }
    }
    ordered.append(&mut object);
    Value::Object(ordered)
}

fn overlay_model(
    model: &ConfiguredModel,
    fields: &JsonObject,
) -> Result<Arc<ConfiguredModel>, String> {
    let mut data = serde_json::to_value(model).map_err(|error| error.to_string())?;
    apply_model_fields(&mut data, fields);
    deserialize_model(data)
}

fn deserialize_model(mut model: Value) -> Result<Arc<ConfiguredModel>, String> {
    for name in ["contextWindow", "maxTokens"] {
        if let Some(amount) = model[name].as_f64() {
            model[name] = json!(amount as i64);
        }
    }
    for name in ["thinkingLevelMap", "samplingParamsByThinkingLevel"] {
        if let Some(levels) = model.get_mut(name).and_then(Value::as_object_mut) {
            levels.retain(|level, _| {
                matches!(
                    level.as_str(),
                    "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                )
            });
        }
    }
    serde_json::from_value(model)
        .map(Arc::new)
        .map_err(|error| error.to_string())
}

fn apply_model_fields(model: &mut Value, fields: &JsonObject) {
    for (name, value) in fields {
        let nested: &[&str] = match name.as_str() {
            "cost" | "promptCache" | "thinkingLevelMap" | "samplingParams" => &[],
            "inputLimits" => &["images"],
            "compat" => &[
                "openRouterRouting",
                "vercelGatewayRouting",
                "chatTemplateKwargs",
                "chatTemplateArgs",
            ],
            "samplingParamsByThinkingLevel" => {
                &["off", "minimal", "low", "medium", "high", "xhigh", "max"]
            }
            "baseUrl" | "name" | "reasoning" | "input" | "contextWindow" | "maxTokens" => {
                model[name] = value.clone();
                continue;
            }
            _ => continue,
        };
        merge_model_object(&mut model[name], value, |key| {
            if !nested.contains(&key) {
                return None;
            }
            Some(if key == "images" {
                &["resize"][..]
            } else {
                &[][..]
            })
        });
    }
}

fn merge_model_object<'a>(
    base: &mut Value,
    overlay: &Value,
    merge_nested: impl Fn(&str) -> Option<&'a [&'a str]>,
) {
    if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) {
        for (key, value) in overlay {
            if let Some(nested) = merge_nested(key) {
                let entry = base.entry(key.clone()).or_insert(Value::Null);
                if let (Some(existing), Some(additions)) =
                    (entry.as_object_mut(), value.as_object())
                {
                    for (field, value) in additions {
                        if nested.contains(&field.as_str())
                            && let (Some(existing), Some(additions)) = (
                                existing.get_mut(field).and_then(Value::as_object_mut),
                                value.as_object(),
                            )
                        {
                            existing.extend(additions.clone());
                        } else {
                            existing.insert(field.clone(), value.clone());
                        }
                    }
                } else {
                    *entry = value.clone();
                }
            } else {
                base.insert(key.clone(), value.clone());
            }
        }
    } else {
        *base = overlay.clone();
    }
}

struct ConfiguredApiKey {
    inherited: Arc<dyn ApiKeyAuth>,
    raw_key: Option<String>,
    provider: String,
    config: RequestConfigValues,
}

impl ApiKeyAuth for ConfiguredApiKey {
    fn name(&self) -> &str {
        self.inherited.name()
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        if self.inherited.has_login() {
            return self.inherited.login(interaction, signal);
        }
        Box::pin(async move {
            env_api_key_auth("API key", &[])
                .login(interaction, signal)
                .await
        })
    }

    fn check<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthCheck>> {
        Box::pin(async move {
            check_signal(Some(signal))?;
            if credential.is_none()
                && let Some(raw) = &self.raw_key
            {
                return Ok(config_value_env_var_names(raw)
                    .iter()
                    .all(|name| ctx.env(name).is_some())
                    .then(|| AuthCheck {
                        source: Some("configured API key".into()),
                        auth_type: AuthType::ApiKey,
                    }));
            }
            self.inherited.check(ctx, credential, signal).await
        })
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            check_signal(Some(signal))?;
            let key = if let (None, Some(raw)) = (credential, self.raw_key.as_deref()) {
                let request_env = config_value_env_var_names(raw)
                    .into_iter()
                    .filter_map(|name| ctx.env(&name).map(|value| (name, value)))
                    .collect();
                let key = self
                    .config
                    .values
                    .resolve_uncached(raw, Some(&request_env), &self.config.cwd)
                    .await
                    .ok_or_else(|| {
                        AuthError::new(
                            AuthErrorKind::Auth,
                            format!(
                                "Failed to resolve API key for provider \"{}\"",
                                self.provider
                            ),
                        )
                    })?;
                Some(ApiKeyCredential {
                    key: Some(key),
                    env: None,
                })
            } else {
                None
            };
            let mut result = self
                .inherited
                .resolve(ctx, credential.or(key.as_ref()), signal)
                .await?;
            if key.is_some()
                && let Some(result) = &mut result
            {
                result.source = Some("configured API key".into());
            }
            Ok(result)
        })
    }
}

pub(crate) fn configured_request_auth_status(
    provider: &ModelProvider,
    context: &dyn AuthContext,
) -> Option<AuthStatus> {
    let value = provider.raw_key.as_deref()?;
    let names = config_value_env_var_names(value);
    if names.iter().any(|name| context.env(name).is_none()) {
        return Some(AuthStatus::default());
    }
    let (source, label) = if !names.is_empty() {
        (AuthSource::Environment, Some(names.join(", ")))
    } else if is_command_config_value(value) {
        (AuthSource::ModelsJsonCommand, None)
    } else if provider.extension_key {
        (AuthSource::Fallback, None)
    } else {
        (AuthSource::ModelsJsonKey, None)
    };
    Some(AuthStatus {
        configured: true,
        source: Some(source),
        label,
    })
}
