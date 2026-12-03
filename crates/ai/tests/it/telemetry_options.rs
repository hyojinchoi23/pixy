use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pixy_ai::{
    auth::types::ProviderAuth,
    images::generate_images,
    images_api_registry::{ImagesApiProvider, ImagesApiRegistry},
    models::{
        ApiStreamOptions, CreateModelsOptions, CreateProviderOptions, ModelsRequestTransforms,
        Provider, ProviderApis, ProviderImages, ProviderStreams, create_models, create_provider,
    },
    types::{
        AnyModel, AssistantImages, AssistantMessageEventStream, ClassifierOptions,
        DeferredCancelOptions, DeferredFetchOptions, DeferredHandle, ImageModel, ImagesContext,
        ImagesOptions, Model, SimpleStreamOptions, StreamError, StreamOptions, TranscriptContext,
    },
    utils::transcript::normalize_context,
};
use pixy_telemetry::{NOOP_TELEMETRY_CONTEXT, SpanHandle, TelemetryHandle};
use serde_json::json;

use crate::support::models::{AmbientAuth, done_stream, model_from};

type Seen = Arc<Mutex<Vec<Option<SpanHandle>>>>;

fn span() -> SpanHandle {
    TelemetryHandle::Static(&NOOP_TELEMETRY_CONTEXT)
}

fn same(seen: &Seen, expected: &SpanHandle) -> usize {
    let seen = seen.lock().expect("seen");
    assert!(seen.iter().all(|value| match value {
        Some(TelemetryHandle::Static(found)) => match expected {
            TelemetryHandle::Static(want) => std::ptr::addr_eq(*found, *want),
            TelemetryHandle::Shared(_) => false,
        },
        _ => false,
    }));
    seen.len()
}

fn model() -> Arc<Model> {
    model_from(json!({
        "id": "model", "name": "Model", "api": "telemetry-test", "provider": "telemetry-provider",
        "baseUrl": "https://example.test", "reasoning": false, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1000, "maxTokens": 100,
    }))
}

fn image_model() -> Arc<ImageModel> {
    Arc::new(
        serde_json::from_value(json!({
            "type": "image", "id": "image-model", "name": "Image Model",
            "api": "telemetry-test-images", "provider": "telemetry-image-provider",
            "baseUrl": "https://example.test", "input": ["text"], "output": ["image"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        }))
        .expect("image model"),
    )
}

struct Observing {
    seen: Seen,
}

impl ProviderStreams for Observing {
    fn stream(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.seen
            .lock()
            .expect("seen")
            .push(options.stream.telemetry);
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.seen
            .lock()
            .expect("seen")
            .push(options.stream.telemetry);
        Ok(done_stream(&model, "ok"))
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        _: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        self.seen
            .lock()
            .expect("seen")
            .push(options.stream.telemetry);
        Some(Ok(done_stream(&model, "ok")))
    }

    fn cancel_deferred(
        &self,
        _: Arc<Model>,
        _: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        self.seen.lock().expect("seen").push(options.telemetry);
        Some(Box::pin(async { Ok(()) }))
    }
}

struct ObservingImages {
    seen: Seen,
}

impl ProviderImages for ObservingImages {
    fn generate_images(
        &self,
        model: Arc<ImageModel>,
        _: ImagesContext,
        options: ImagesOptions,
    ) -> BoxFuture<'static, AssistantImages> {
        self.seen
            .lock()
            .expect("seen")
            .push(options.stream.telemetry);
        Box::pin(async move {
            serde_json::from_value(json!({
                "api": model.api, "provider": model.provider, "model": model.id,
                "output": [], "stopReason": "stop", "timestamp": 0,
            }))
            .expect("images")
        })
    }
}

fn handle() -> DeferredHandle {
    DeferredHandle {
        provider: "telemetry-provider".into(),
        model_id: "model".into(),
        api: "telemetry-test".into(),
        id: "response".into(),
        expires_at: None,
        poll_after_ms: None,
        data: None,
    }
}

#[test]
fn is_inherited_by_every_request_option_surface_and_simple_stream_conversion() {
    let telemetry = span();
    let stream = StreamOptions {
        telemetry: Some(telemetry.clone()),
        ..Default::default()
    };
    assert!(stream.telemetry.is_some());
    assert!(
        SimpleStreamOptions {
            stream: stream.clone(),
            ..Default::default()
        }
        .stream
        .telemetry
        .is_some()
    );
    assert!(
        ApiStreamOptions {
            stream: stream.clone(),
            ..Default::default()
        }
        .stream
        .telemetry
        .is_some()
    );
    assert!(
        DeferredFetchOptions {
            stream: stream.clone(),
            wait: None
        }
        .stream
        .telemetry
        .is_some()
    );
    assert!(
        ImagesOptions {
            stream: stream.clone(),
            ..Default::default()
        }
        .stream
        .telemetry
        .is_some()
    );
    assert!(
        ClassifierOptions {
            stream: stream.clone(),
            ..Default::default()
        }
        .stream
        .telemetry
        .is_some()
    );
    let cloned = SimpleStreamOptions {
        stream,
        ..Default::default()
    }
    .clone();
    assert!(cloned.stream.telemetry.is_some());
}

#[tokio::test]
async fn survives_provider_and_models_stream_deferred_dispatch() {
    let seen: Seen = Arc::default();
    let telemetry = span();
    let mut options = CreateProviderOptions::new(
        "telemetry-provider",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    options.models = vec![AnyModel::Chat(model())];
    options.api = Some(ProviderApis::Single(Arc::new(Observing {
        seen: seen.clone(),
    })));
    let provider = create_provider(options).expect("provider");
    let context =
        || normalize_context(serde_json::from_value(json!({"messages": []})).expect("context"));
    let stream = || StreamOptions {
        telemetry: Some(telemetry.clone()),
        ..Default::default()
    };

    provider
        .stream(
            model(),
            context(),
            ApiStreamOptions {
                stream: stream(),
                ..Default::default()
            },
        )
        .expect("stream")
        .result()
        .await
        .expect("result");
    provider
        .stream_simple(
            model(),
            context(),
            SimpleStreamOptions {
                stream: stream(),
                ..Default::default()
            },
        )
        .expect("stream")
        .result()
        .await
        .expect("result");
    provider
        .fetch_deferred(
            model(),
            handle(),
            DeferredFetchOptions {
                stream: stream(),
                wait: None,
            },
        )
        .expect("deferred")
        .expect("stream")
        .result()
        .await
        .expect("result");
    provider
        .cancel_deferred(model(), handle(), stream())
        .expect("cancel")
        .await
        .expect("cancelled");

    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider);
    let models = Arc::new(models);
    let request = || serde_json::from_value(json!({"messages": []})).expect("context");
    models
        .stream(
            model(),
            request(),
            ApiStreamOptions {
                stream: stream(),
                ..Default::default()
            },
            ModelsRequestTransforms::default(),
        )
        .result()
        .await
        .expect("result");
    models
        .stream_simple(
            model(),
            request(),
            SimpleStreamOptions {
                stream: stream(),
                ..Default::default()
            },
            ModelsRequestTransforms::default(),
        )
        .result()
        .await
        .expect("result");
    models
        .fetch_deferred(
            model(),
            handle(),
            DeferredFetchOptions {
                stream: stream(),
                wait: None,
            },
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("result");
    models
        .cancel_deferred(
            model(),
            handle(),
            stream(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("cancelled");

    assert_eq!(same(&seen, &telemetry), 8);
}

#[tokio::test]
async fn survives_direct_and_models_image_dispatch() {
    let seen: Seen = Arc::default();
    let telemetry = span();
    let mut registry = ImagesApiRegistry::default();
    registry.register(
        ImagesApiProvider {
            api: "telemetry-test-images".into(),
            images: Arc::new(ObservingImages { seen: seen.clone() }),
        },
        None,
    );
    let context = || ImagesContext {
        input: vec![
            serde_json::from_value(json!({"type": "text", "text": "circle"})).expect("input"),
        ],
    };
    let options = || ImagesOptions {
        stream: StreamOptions {
            telemetry: Some(telemetry.clone()),
            ..Default::default()
        },
        ..Default::default()
    };
    generate_images(&registry, image_model(), context(), options())
        .await
        .expect("images");

    let mut provider_options = CreateProviderOptions::new(
        "telemetry-image-provider",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    provider_options.models = vec![AnyModel::Image(image_model())];
    provider_options.images = Some(indexmap::IndexMap::from([(
        "telemetry-test-images".to_owned(),
        Arc::new(ObservingImages { seen: seen.clone() }) as Arc<dyn ProviderImages>,
    )]));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(provider_options).expect("provider"));
    models
        .generate_images(image_model(), context(), options())
        .await;

    assert_eq!(same(&seen, &telemetry), 2);
}
