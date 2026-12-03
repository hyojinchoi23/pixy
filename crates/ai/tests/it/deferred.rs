use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::{FutureExt, future::BoxFuture};
use pixy_ai::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, ModelAuth, ProviderAuth,
    },
    models::{
        ApiStreamOptions, CreateModelsOptions, CreateProviderOptions, LazyApiCapabilities,
        ModelsRequestTransforms, ProviderApis, ProviderStreams, create_models, create_provider,
        lazy_api,
    },
    providers::faux::{
        FauxDeferredOptions, FauxResponseStep, RegisterFauxProviderOptions, faux_assistant_message,
        faux_provider,
    },
    types::{
        AnyModel, DeferredCancelOptions, DeferredFetchOptions, DeferredHandle, DeferredRequest,
        Model, ProviderEnv, ProviderHeaders, SimpleStreamOptions, StopReason, StreamError,
        TranscriptContext,
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::support::models::{api_model, chat_context, done_stream};

fn handle_for(model: &Model) -> DeferredHandle {
    DeferredHandle {
        provider: model.provider.clone(),
        model_id: model.id.clone(),
        api: model.api.clone(),
        id: "response-1".into(),
        expires_at: None,
        poll_after_ms: None,
        data: None,
    }
}

struct Plain;

impl ProviderStreams for Plain {
    fn stream(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        _: ApiStreamOptions,
    ) -> Result<pixy_ai::types::AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        _: SimpleStreamOptions,
    ) -> Result<pixy_ai::types::AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        _: DeferredHandle,
        _: DeferredFetchOptions,
    ) -> Option<Result<pixy_ai::types::AssistantMessageEventStream, StreamError>> {
        Some(Ok(done_stream(&model, "ok")))
    }
}

#[tokio::test]
async fn lazily_exposes_only_declared_deferred_capabilities() {
    let loads = Arc::new(AtomicUsize::new(0));
    let counter = loads.clone();
    let api = lazy_api(
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(Arc::new(Plain) as Arc<dyn ProviderStreams>) }.boxed()
        }),
        LazyApiCapabilities {
            fetch_deferred: true,
            cancel_deferred: false,
        },
    );
    let model = api_model("api-a", "test", "model-a");
    let handle = handle_for(&model);

    assert_eq!(loads.load(Ordering::SeqCst), 0);
    assert!(
        api.cancel_deferred(model.clone(), handle.clone(), Default::default())
            .is_none()
    );
    let stream = api
        .fetch_deferred(model, handle, Default::default())
        .expect("declared")
        .expect("stream");
    let result = stream.result().await.expect("result");
    assert_eq!(result.read(|message| message.stop_reason), StopReason::Stop);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

struct Resolving;

impl ApiKeyAuth for Resolving {
    fn name(&self) -> &str {
        "Test"
    }

    fn resolve<'a>(
        &'a self,
        _: &'a dyn AuthContext,
        _: Option<&'a ApiKeyCredential>,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some("provider-key".into()),
                    base_url: Some("https://resolved.test/v1".into()),
                    headers: ProviderHeaders::from([
                        (
                            "Authorization".to_owned(),
                            Some("Bearer provider".to_owned()),
                        ),
                        ("X-Shared".to_owned(), Some("provider".to_owned())),
                    ]),
                },
                env: Some(ProviderEnv::from([
                    ("PROVIDER_ONLY".to_owned(), "provider".to_owned()),
                    ("SHARED".to_owned(), "provider".to_owned()),
                ])),
                source: None,
            }))
        })
    }
}

#[derive(Default)]
struct Captured {
    fetched_model: Option<Arc<Model>>,
    fetched: Option<DeferredFetchOptions>,
    cancelled: Option<DeferredCancelOptions>,
}

struct Capturing(Arc<Mutex<Captured>>);

impl ProviderStreams for Capturing {
    fn stream(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        _: ApiStreamOptions,
    ) -> Result<pixy_ai::types::AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        _: TranscriptContext,
        _: SimpleStreamOptions,
    ) -> Result<pixy_ai::types::AssistantMessageEventStream, StreamError> {
        Ok(done_stream(&model, "ok"))
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        _: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> Option<Result<pixy_ai::types::AssistantMessageEventStream, StreamError>> {
        let mut captured = self.0.lock().expect("captured");
        captured.fetched_model = Some(model.clone());
        captured.fetched = Some(options);
        Some(Ok(done_stream(&model, "ok")))
    }

    fn cancel_deferred(
        &self,
        _: Arc<Model>,
        _: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        self.0.lock().expect("captured").cancelled = Some(options);
        Some(Box::pin(async { Ok(()) }))
    }
}

fn lowercase(headers: &ProviderHeaders) -> BTreeMap<String, Option<String>> {
    headers
        .iter()
        .map(|(name, value)| (name.to_lowercase(), value.clone()))
        .collect()
}

fn env_map(env: &ProviderEnv) -> BTreeMap<String, String> {
    env.iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

#[tokio::test]
async fn applies_resolved_request_options_to_deferred_fetch_and_cancellation() {
    let captured = Arc::new(Mutex::new(Captured::default()));
    let model = api_model("api-a", "deferred-provider", "model-a");
    let mut options = CreateProviderOptions::new(
        "deferred-provider",
        ProviderAuth {
            api_key: Some(Arc::new(Resolving)),
            oauth: None,
        },
    );
    options.models = vec![AnyModel::Chat(model.clone())];
    options.api = Some(ProviderApis::Single(Arc::new(Capturing(captured.clone()))));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(create_provider(options).expect("provider"));
    let models = Arc::new(models);
    let handle = handle_for(&model);

    let mut fetch = DeferredFetchOptions {
        wait: Some(50),
        ..Default::default()
    };
    fetch.stream.timeout_ms = Some(100);
    fetch.stream.api_key = Some("request-key".into());
    fetch.stream.headers = ProviderHeaders::from([
        ("X-Request".to_owned(), Some("request".to_owned())),
        ("x-shared".to_owned(), Some("request".to_owned())),
    ]);
    fetch.stream.env = ProviderEnv::from([
        ("REQUEST_ONLY".to_owned(), "request".to_owned()),
        ("SHARED".to_owned(), "request".to_owned()),
    ]);
    let transform = |name: &'static str| ModelsRequestTransforms {
        transform_headers: Some(Arc::new(move |mut headers: ProviderHeaders| {
            headers.insert(name.to_owned(), Some("yes".to_owned()));
            async move { headers }.boxed()
        })),
    };
    models
        .fetch_deferred(
            model.clone(),
            handle.clone(),
            fetch,
            transform("X-Transformed"),
        )
        .await
        .expect("fetch");
    let cancel = DeferredCancelOptions {
        timeout_ms: Some(200),
        ..Default::default()
    };
    models
        .cancel_deferred(model.clone(), handle, cancel, transform("X-Cancel"))
        .await
        .expect("cancel");

    let captured = captured.lock().expect("captured");
    assert_eq!(
        captured.fetched_model.as_ref().expect("model").base_url,
        "https://resolved.test/v1"
    );
    let fetched = captured.fetched.as_ref().expect("fetched");
    assert_eq!(fetched.wait, Some(50));
    assert_eq!(fetched.stream.timeout_ms, Some(100));
    assert_eq!(fetched.stream.api_key.as_deref(), Some("request-key"));
    let headers = lowercase(&fetched.stream.headers);
    for (name, value) in [
        ("authorization", "Bearer provider"),
        ("x-request", "request"),
        ("x-shared", "request"),
        ("x-transformed", "yes"),
    ] {
        assert_eq!(headers.get(name), Some(&Some(value.to_owned())), "{name}");
    }
    assert_eq!(
        env_map(&fetched.stream.env),
        BTreeMap::from([
            ("PROVIDER_ONLY".to_owned(), "provider".to_owned()),
            ("REQUEST_ONLY".to_owned(), "request".to_owned()),
            ("SHARED".to_owned(), "request".to_owned()),
        ])
    );
    let cancelled = captured.cancelled.as_ref().expect("cancelled");
    assert_eq!(cancelled.timeout_ms, Some(200));
    assert_eq!(cancelled.api_key.as_deref(), Some("provider-key"));
    let headers = lowercase(&cancelled.headers);
    for (name, value) in [
        ("authorization", "Bearer provider"),
        ("x-shared", "provider"),
        ("x-cancel", "yes"),
    ] {
        assert_eq!(headers.get(name), Some(&Some(value.to_owned())), "{name}");
    }
    assert_eq!(
        env_map(&cancelled.env),
        BTreeMap::from([
            ("PROVIDER_ONLY".to_owned(), "provider".to_owned()),
            ("SHARED".to_owned(), "provider".to_owned()),
        ])
    );
}

fn deferred_options(window: bool) -> SimpleStreamOptions {
    let mut options = SimpleStreamOptions::default();
    options.stream.deferred = Some(if window {
        serde_json::from_value(json!({"window": "1h"})).expect("window")
    } else {
        DeferredRequest::Flag(true)
    });
    options
}

#[tokio::test]
async fn faux_submits_polls_and_redeems_deferred_responses() {
    let faux = faux_provider(RegisterFauxProviderOptions {
        deferred: Some(FauxDeferredOptions {
            pending_fetches: 1,
            poll_after_ms: Some(25),
        }),
        ..Default::default()
    });
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(faux.provider.clone());
    let models = Arc::new(models);
    faux.set_responses(vec![
        faux_assistant_message("ready", Default::default()).into(),
    ]);
    let model = faux.get_model(None).expect("model");

    let mut submission = models.stream_simple(
        model.clone(),
        chat_context(),
        deferred_options(true),
        ModelsRequestTransforms::default(),
    );
    let mut types = Vec::new();
    while let Some(event) = futures::StreamExt::next(&mut submission).await {
        types.push(
            serde_json::to_value(&event).expect("event")["type"]
                .as_str()
                .expect("type")
                .to_owned(),
        );
    }
    let deferred = submission.result().await.expect("result");
    assert_eq!(types, ["start", "done"]);
    let (stop, content_len, handle) = deferred.read(|message| {
        (
            message.stop_reason,
            message.content.len(),
            message.deferred(),
        )
    });
    assert_eq!((stop, content_len), (StopReason::Deferred, 0));
    let handle = handle.expect("deferred handle");
    assert_eq!(handle.provider, model.provider);
    assert_eq!(handle.model_id, model.id);
    assert_eq!(handle.api, model.api);
    assert!(!handle.id.is_empty());
    assert_eq!(handle.poll_after_ms, Some(25));

    let pending = models
        .fetch_deferred(
            model.clone(),
            handle.clone(),
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("pending");
    let (stop, again) = pending.read(|message| (message.stop_reason, message.deferred()));
    assert_eq!(stop, StopReason::Deferred);
    assert_eq!(again, Some(handle.clone()));

    let ready = models
        .fetch_deferred(
            model,
            handle,
            DeferredFetchOptions {
                wait: Some(0),
                ..Default::default()
            },
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("ready");
    ready.read(|message| {
        assert_eq!(message.stop_reason, StopReason::Stop);
        assert_eq!(
            serde_json::to_value(&message.content).expect("content"),
            json!([{"type": "text", "text": "ready"}])
        );
        assert!(message.usage.total_tokens > 0);
    });
    let state = faux.state();
    assert_eq!((state.call_count, state.deferred_fetch_count), (1, 2));
}

#[tokio::test]
async fn faux_records_cancellation_and_returns_deferred_fetch_failures_in_band() {
    let faux = faux_provider(RegisterFauxProviderOptions::default());
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(faux.provider.clone());
    let models = Arc::new(models);
    faux.set_responses(vec![
        FauxResponseStep::Factory(Arc::new(|_| {
            async { Err(StreamError::new("deferred failed")) }.boxed()
        })),
        faux_assistant_message("cancelled", Default::default()).into(),
    ]);
    let model = faux.get_model(None).expect("model");

    let failed_submission = models
        .complete_simple(
            model.clone(),
            chat_context(),
            deferred_options(false),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("submission");
    let handle = failed_submission
        .read(|message| message.deferred())
        .expect("handle");
    let failed = models
        .fetch_deferred(
            model.clone(),
            handle,
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("failed");
    failed.read(|message| {
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.error_message.as_deref(), Some("deferred failed"));
    });

    let second = models
        .complete_simple(
            model.clone(),
            chat_context(),
            deferred_options(false),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("submission");
    let handle = second.read(|message| message.deferred()).expect("handle");
    models
        .cancel_deferred(
            model.clone(),
            handle.clone(),
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("cancel");
    assert_eq!(faux.state().cancelled_deferred, vec![handle.clone()]);
    let cancelled = models
        .fetch_deferred(
            model,
            handle,
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("cancelled");
    cancelled.read(|message| {
        assert_eq!(message.stop_reason, StopReason::Error);
        assert!(
            message
                .error_message
                .as_deref()
                .is_some_and(|text| text.contains("was cancelled"))
        );
    });
}

#[test]
fn deferred_requests_parse_like_the_original_option() {
    assert!(
        serde_json::from_value::<DeferredRequest>(json!(true))
            .expect("flag")
            .is_requested()
    );
    assert!(
        !serde_json::from_value::<DeferredRequest>(json!(false))
            .expect("flag")
            .is_requested()
    );
    assert!(
        serde_json::from_value::<DeferredRequest>(json!({"window": "24h"}))
            .expect("window")
            .is_requested()
    );
}
