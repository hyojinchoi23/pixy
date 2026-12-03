use std::sync::Arc;

use futures::future::BoxFuture;

use crate::{
    models::{ApiStreamOptions, ProviderClassifier, ProviderStreams},
    types::{
        AssistantMessageEventStream, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierResult, Model, ProviderEnv, SimpleStreamOptions, StreamError, TranscriptContext,
    },
};

const CLOUDFLARE_ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";
const CLOUDFLARE_GATEWAY_ID: &str = "CLOUDFLARE_GATEWAY_ID";

fn resolve_base_url(base_url: &str, env: &ProviderEnv) -> String {
    let placeholder = |name: &str| format!("{{{name}}}");
    let value = |name: &str| env.get(name).cloned().unwrap_or_else(|| placeholder(name));
    base_url
        .replace(
            &placeholder(CLOUDFLARE_ACCOUNT_ID),
            &value(CLOUDFLARE_ACCOUNT_ID),
        )
        .replace(
            &placeholder(CLOUDFLARE_GATEWAY_ID),
            &value(CLOUDFLARE_GATEWAY_ID),
        )
}

pub fn resolve_cloudflare_model(model: Arc<Model>, env: &ProviderEnv) -> Arc<Model> {
    let base_url = resolve_base_url(&model.base_url, env);
    if base_url == model.base_url {
        return model;
    }
    let mut resolved = (*model).clone();
    resolved.base_url = base_url;
    Arc::new(resolved)
}

struct CloudflareStreams(Arc<dyn ProviderStreams>);

impl ProviderStreams for CloudflareStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let model = resolve_cloudflare_model(model, &options.stream.env);
        self.0.stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let model = resolve_cloudflare_model(model, &options.stream.env);
        self.0.stream_simple(model, context, options)
    }
}

pub fn cloudflare_streams(streams: Arc<dyn ProviderStreams>) -> Arc<dyn ProviderStreams> {
    Arc::new(CloudflareStreams(streams))
}

pub fn resolve_cloudflare_classifier_model(
    model: Arc<ClassifierModel>,
    env: &ProviderEnv,
) -> Arc<ClassifierModel> {
    let base_url = resolve_base_url(&model.base_url, env);
    if base_url == model.base_url {
        return model;
    }
    let mut resolved = (*model).clone();
    resolved.base_url = base_url;
    Arc::new(resolved)
}

struct CloudflareClassifier(Arc<dyn ProviderClassifier>);

impl ProviderClassifier for CloudflareClassifier {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let model = resolve_cloudflare_classifier_model(model, &options.stream.env);
        self.0.classify(model, context, options)
    }
}

pub fn cloudflare_classifier(
    classifier: Arc<dyn ProviderClassifier>,
) -> Arc<dyn ProviderClassifier> {
    Arc::new(CloudflareClassifier(classifier))
}
