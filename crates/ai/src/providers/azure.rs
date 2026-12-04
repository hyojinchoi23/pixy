use std::sync::Arc;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::Value;

use crate::{
    api::azure_openai_config::{
        AzureEndpointOptions, resolve_azure_base_url, resolve_deployment_name,
    },
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{
        ApiStreamOptions, CreateProviderOptions, Provider, ProviderApis, ProviderStreams,
        lazy_stream,
    },
    models_generated::provider_catalog,
    providers::{
        api_streams::{azure_openai_responses_api, openai_completions_api},
        builtin,
    },
    types::{
        AssistantMessageEventStream, Model, SimpleStreamOptions, StreamError, StreamHooks,
        StreamOptions, TranscriptContext,
    },
    utils::http::HttpResponseInfo,
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["AZURE_OPENAI_API_KEY"];

struct DeploymentHooks {
    deployment: String,
    inner: Option<Arc<dyn StreamHooks>>,
}

impl StreamHooks for DeploymentHooks {
    fn on_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            if let Some(object) = payload.as_object_mut() {
                object.insert("model".into(), Value::String(self.deployment.clone()));
            }
            match &self.inner {
                Some(inner) => inner.on_payload(payload, model).await,
                None => Ok(()),
            }
        })
    }

    fn on_response<'a>(
        &'a self,
        response: &'a HttpResponseInfo,
        model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        match &self.inner {
            Some(inner) => inner.on_response(response, model),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        model: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        match &self.inner {
            Some(inner) => inner.on_provider_stream_event(event, model),
            None => Box::pin(async { Ok(()) }),
        }
    }
}

struct AzureStreams {
    inner: Arc<dyn ProviderStreams>,
}

fn resolve_request(
    model: &Arc<Model>,
    endpoint: &AzureEndpointOptions,
    stream: &mut StreamOptions,
) -> Result<Arc<Model>, StreamError> {
    let base_url = resolve_azure_base_url(&model.base_url, endpoint, &stream.env)?;
    let resolved = Arc::new(Model {
        base_url,
        ..(**model).clone()
    });
    let deployment = resolve_deployment_name(&model.id, endpoint, &stream.env);
    if deployment != model.id {
        stream.hooks = Some(Arc::new(DeploymentHooks {
            deployment,
            inner: stream.hooks.take(),
        }));
    }
    Ok(resolved)
}

impl ProviderStreams for AzureStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        mut options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let inner = self.inner.clone();
        let signal = options.stream.signal.clone();
        let setup_model = model.clone();
        Ok(lazy_stream(
            model,
            async move {
                let endpoint: AzureEndpointOptions =
                    serde_json::from_value(Value::Object(options.api.clone()))
                        .map_err(|error| StreamError::new(error.to_string()))?;
                let resolved = resolve_request(&setup_model, &endpoint, &mut options.stream)?;
                inner.stream(resolved, context, options)
            },
            None,
            signal,
        ))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        mut options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let inner = self.inner.clone();
        let signal = options.stream.signal.clone();
        let setup_model = model.clone();
        Ok(lazy_stream(
            model,
            async move {
                let resolved = resolve_request(
                    &setup_model,
                    &AzureEndpointOptions::default(),
                    &mut options.stream,
                )?;
                inner.stream_simple(resolved, context, options)
            },
            None,
            signal,
        ))
    }
}

pub fn azure_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "azure",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Azure OpenAI API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Azure".into());
    options.models = provider_catalog("azure")
        .map(|catalog| catalog.chat())
        .unwrap_or_default();
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        (
            "azure-openai-responses".to_owned(),
            azure_openai_responses_api(),
        ),
        (
            "openai-completions".to_owned(),
            Arc::new(AzureStreams {
                inner: openai_completions_api(),
            }) as Arc<dyn ProviderStreams>,
        ),
    ])));
    builtin(options)
}
