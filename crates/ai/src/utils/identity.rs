use pixy_identity::{
    PROVIDER_ATTRIBUTION_CATEGORY, PROVIDER_ATTRIBUTION_NAME, PROVIDER_ATTRIBUTION_URL,
    PROVIDER_USER_AGENT_SHORT, PROVIDER_USER_AGENT_VERSION_PREFIX,
};
use serde::Deserialize;

use crate::types::{Model, ProviderHeaders};

use super::{openrouter_cost::is_openrouter_target, version::PIXY_AI_VERSION};

#[derive(Clone, Debug, Default)]
pub struct ClientIdentity {
    pub user_agent: Option<UserAgentMode>,
    pub attribution: Option<ClientAttribution>,
    pub attribution_disabled: bool,
    pub version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientIdentityInput {
    user_agent: Option<UserAgentMode>,
    #[serde(default, deserialize_with = "present_or_null")]
    attribution: Option<Option<ClientAttribution>>,
    version: Option<String>,
}

fn present_or_null<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<ClientAttribution>>, D::Error> {
    Option::<ClientAttribution>::deserialize(deserializer).map(Some)
}

impl<'de> Deserialize<'de> for ClientIdentity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = ClientIdentityInput::deserialize(deserializer)?;
        Ok(Self {
            user_agent: input.user_agent,
            attribution_disabled: matches!(input.attribution, Some(None)),
            attribution: input.attribution.flatten(),
            version: input.version,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum UserAgentMode {
    Named(UserAgentName),
    Custom { custom: String },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserAgentName {
    Short,
    Detailed,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClientAttribution {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub categories: Vec<String>,
}

pub const PRODUCT_ATTRIBUTION: (&str, &str, &[&str]) = (
    PROVIDER_ATTRIBUTION_NAME,
    PROVIDER_ATTRIBUTION_URL,
    &[PROVIDER_ATTRIBUTION_CATEGORY],
);

pub fn product_attribution() -> ClientAttribution {
    let (name, url, categories) = PRODUCT_ATTRIBUTION;
    ClientAttribution {
        name: name.into(),
        url: url.into(),
        categories: categories
            .iter()
            .map(|category| (*category).into())
            .collect(),
    }
}

pub(crate) enum UserAgentStyle {
    PlatformDetails,
    VersionOnly,
}

/// The compact User-Agent for a versioned Pixy client.
pub fn versioned_product_user_agent(version: &str) -> String {
    format!("{PROVIDER_USER_AGENT_VERSION_PREFIX}{version}")
}

pub(crate) fn product_user_agent(identity: &ClientIdentity, style: UserAgentStyle) -> String {
    match &identity.user_agent {
        Some(UserAgentMode::Named(UserAgentName::Short)) => PROVIDER_USER_AGENT_SHORT.into(),
        Some(UserAgentMode::Custom { custom }) => custom.clone(),
        _ => {
            let version = identity.version.as_deref().unwrap_or(PIXY_AI_VERSION);
            match style {
                UserAgentStyle::PlatformDetails => format!(
                    "{PROVIDER_USER_AGENT_VERSION_PREFIX}{version} ({}; rust; {})",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
                UserAgentStyle::VersionOnly => versioned_product_user_agent(version),
            }
        }
    }
}

pub(crate) fn get_identity_headers(model: &Model, identity: &ClientIdentity) -> ProviderHeaders {
    get_identity_headers_for(&model.provider, &model.base_url, identity)
}

pub(crate) fn get_identity_headers_for(
    provider: &str,
    base_url: &str,
    identity: &ClientIdentity,
) -> ProviderHeaders {
    let agent = product_user_agent(identity, UserAgentStyle::PlatformDetails);
    let mut headers = ProviderHeaders::from([("user-agent".into(), Some(agent))]);
    if let Some(attribution) = &identity.attribution {
        let url = reqwest::Url::parse(base_url).ok();
        let host = url.as_ref().and_then(reqwest::Url::host_str);
        if is_openrouter_target(provider, base_url) {
            headers.insert("http-referer".into(), Some(attribution.url.clone()));
            headers.insert("x-openrouter-title".into(), Some(attribution.name.clone()));
            if !attribution.categories.is_empty() {
                headers.insert(
                    "x-openrouter-categories".into(),
                    Some(attribution.categories.join(",")),
                );
            }
        } else if provider == "nvidia" || host == Some("integrate.api.nvidia.com") {
            let mut chars = attribution.name.chars();
            let name = chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().to_string() + chars.as_str()
            });
            headers.insert("x-billing-invoke-origin".into(), Some(name));
        } else if matches!(provider, "opencode" | "opencode-go") || host == Some("opencode.ai") {
            headers.insert("x-opencode-client".into(), Some(attribution.name.clone()));
        }
    }
    headers
}

pub fn merge_client_identity(base: &ClientIdentity, overrides: &ClientIdentity) -> ClientIdentity {
    ClientIdentity {
        user_agent: overrides
            .user_agent
            .clone()
            .or_else(|| base.user_agent.clone()),
        attribution: if overrides.attribution_disabled {
            None
        } else {
            overrides
                .attribution
                .clone()
                .or_else(|| base.attribution.clone())
        },
        attribution_disabled: overrides.attribution_disabled
            || (overrides.attribution.is_none() && base.attribution_disabled),
        version: overrides.version.clone().or_else(|| base.version.clone()),
    }
}

pub fn get_open_code_session_headers(model: &Model, session_id: Option<&str>) -> ProviderHeaders {
    get_open_code_session_headers_for(&model.provider, &model.base_url, session_id)
}

pub fn get_open_code_session_headers_for(
    provider: &str,
    base_url: &str,
    session_id: Option<&str>,
) -> ProviderHeaders {
    let mut headers = ProviderHeaders::new();
    let Some(session_id) = session_id.filter(|id| !id.is_empty()) else {
        return headers;
    };
    let host = reqwest::Url::parse(base_url).ok();
    let is_opencode = matches!(provider, "opencode" | "opencode-go")
        || host.as_ref().and_then(reqwest::Url::host_str) == Some("opencode.ai");
    if is_opencode {
        headers.insert("x-opencode-session".into(), Some(session_id.into()));
    }
    headers
}

pub struct ClientIdentityModels {
    models: std::sync::Arc<crate::models::Models>,
    identity: ClientIdentity,
}

pub fn with_client_identity(
    models: std::sync::Arc<crate::models::Models>,
    identity: ClientIdentity,
) -> ClientIdentityModels {
    ClientIdentityModels { models, identity }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SharedModelsError;

impl std::fmt::Display for SharedModelsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .write_str("the wrapped Models is shared and cannot be changed through this wrapper")
    }
}

impl std::error::Error for SharedModelsError {}

impl std::ops::Deref for ClientIdentityModels {
    type Target = crate::models::Models;

    fn deref(&self) -> &Self::Target {
        &self.models
    }
}

impl ClientIdentityModels {
    fn models_mut(&mut self) -> Result<&mut crate::models::Models, SharedModelsError> {
        std::sync::Arc::get_mut(&mut self.models).ok_or(SharedModelsError)
    }

    pub fn set_provider(
        &mut self,
        provider: std::sync::Arc<dyn crate::models::Provider>,
    ) -> Result<(), SharedModelsError> {
        self.models_mut()?.set_provider(provider);
        Ok(())
    }

    pub fn set_provider_auth(
        &mut self,
        provider_id: impl Into<String>,
        auth: crate::auth::types::ProviderAuth,
    ) -> Result<(), SharedModelsError> {
        self.models_mut()?.set_provider_auth(provider_id, auth);
        Ok(())
    }

    pub fn delete_provider(&mut self, id: &str) -> Result<(), SharedModelsError> {
        self.models_mut()?.delete_provider(id);
        Ok(())
    }

    pub fn clear_providers(&mut self) -> Result<(), SharedModelsError> {
        self.models_mut()?.clear_providers();
        Ok(())
    }

    fn merged(&self, request: &ClientIdentity) -> ClientIdentity {
        merge_client_identity(&self.identity, request)
    }

    pub fn stream(
        &self,
        model: std::sync::Arc<Model>,
        context: crate::types::Context,
        mut options: crate::models::ApiStreamOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::types::AssistantMessageEventStream {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models.stream(model, context, options, transforms)
    }

    pub async fn complete(
        &self,
        model: std::sync::Arc<Model>,
        context: crate::types::Context,
        mut options: crate::models::ApiStreamOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> Result<crate::types::SharedAssistantMessage, crate::types::StreamError> {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .complete(model, context, options, transforms)
            .await
    }

    pub fn stream_simple(
        &self,
        model: std::sync::Arc<Model>,
        context: crate::types::Context,
        mut options: crate::types::SimpleStreamOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::types::AssistantMessageEventStream {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .stream_simple(model, context, options, transforms)
    }

    pub async fn complete_simple(
        &self,
        model: std::sync::Arc<Model>,
        context: crate::types::Context,
        mut options: crate::types::SimpleStreamOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> Result<crate::types::SharedAssistantMessage, crate::types::StreamError> {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .complete_simple(model, context, options, transforms)
            .await
    }

    pub fn stream_deferred(
        &self,
        model: std::sync::Arc<Model>,
        handle: crate::types::DeferredHandle,
        mut options: crate::types::DeferredFetchOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::types::AssistantMessageEventStream {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .stream_deferred(model, handle, options, transforms)
    }

    pub async fn fetch_deferred(
        &self,
        model: std::sync::Arc<Model>,
        handle: crate::types::DeferredHandle,
        mut options: crate::types::DeferredFetchOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> Result<crate::types::SharedAssistantMessage, crate::types::StreamError> {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .fetch_deferred(model, handle, options, transforms)
            .await
    }

    pub async fn cancel_deferred(
        &self,
        model: std::sync::Arc<Model>,
        handle: crate::types::DeferredHandle,
        mut options: crate::types::DeferredCancelOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::auth::types::AuthResultValue<()> {
        options.identity = self.merged(&options.identity);
        self.models
            .cancel_deferred(model, handle, options, transforms)
            .await
    }

    pub async fn generate_images_with(
        &self,
        model: std::sync::Arc<crate::types::ImageModel>,
        context: crate::types::ImagesContext,
        mut options: crate::types::ImagesOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::types::AssistantImages {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .generate_images_with(model, context, options, transforms)
            .await
    }

    pub async fn classify_with(
        &self,
        model: std::sync::Arc<crate::types::ClassifierModel>,
        context: crate::types::ClassifierContext,
        mut options: crate::types::ClassifierOptions,
        transforms: crate::models::ModelsRequestTransforms,
    ) -> crate::types::ClassifierResult {
        options.stream.identity = self.merged(&options.stream.identity);
        self.models
            .classify_with(model, context, options, transforms)
            .await
    }
}
