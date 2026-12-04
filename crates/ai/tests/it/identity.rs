use pixy_ai::utils::identity::product_attribution;
use pixy_identity::{
    APP_VERSION, PROVIDER_ATTRIBUTION_CATEGORY, PROVIDER_ATTRIBUTION_NAME,
    PROVIDER_ATTRIBUTION_URL, PROVIDER_USER_AGENT_SHORT, PROVIDER_USER_AGENT_VERSION_PREFIX,
};
use serde_json::json;

use crate::completions_support::{completions_model, hello, ok_script, run_stream};

#[tokio::test]
async fn sends_the_product_user_agent_and_preserves_override_priority() {
    let default_model = completions_model(json!({}));
    let model_override = completions_model(json!({"headers": {"User-Agent": "model-agent"}}));
    let default = format!(
        "{PROVIDER_USER_AGENT_VERSION_PREFIX}{APP_VERSION} ({}; rust; {})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let custom = json!({"userAgent": {"custom": "identity-agent"}});
    for (model, options, expected) in [
        (&default_model, json!({}), default.as_str()),
        (
            &default_model,
            json!({"identity": {"userAgent": "short"}}),
            PROVIDER_USER_AGENT_SHORT,
        ),
        (
            &default_model,
            json!({"identity": custom}),
            "identity-agent",
        ),
        (&model_override, json!({"identity": custom}), "model-agent"),
        (
            &model_override,
            json!({"identity": custom, "headers": {"User-Agent": "caller-agent"}}),
            "caller-agent",
        ),
    ] {
        let outcome = run_stream(model, hello(), options, ok_script()).await;
        assert_eq!(outcome.header("user-agent"), Some(expected));
    }
}

#[tokio::test]
async fn applies_the_identity_below_model_and_request_headers() {
    let mut model = completions_model(json!({
        "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1",
    }));
    let attribution = product_attribution();
    let identity = json!({
        "attribution": {"name": attribution.name, "url": attribution.url, "categories": attribution.categories},
        "userAgent": "short",
    });
    let default = run_stream(&model, hello(), json!({"identity": identity}), ok_script()).await;
    assert_eq!(
        default.header("x-openrouter-title"),
        Some(PROVIDER_ATTRIBUTION_NAME)
    );
    assert_eq!(
        default.header("http-referer"),
        Some(PROVIDER_ATTRIBUTION_URL)
    );
    assert_eq!(
        default.header("x-openrouter-categories"),
        Some(PROVIDER_ATTRIBUTION_CATEGORY)
    );

    model
        .headers
        .insert("X-OpenRouter-Title".into(), Some("model-title".into()));
    let outcome = run_stream(
        &model,
        hello(),
        json!({
            "identity": identity,
            "headers": {"HTTP-Referer": null},
        }),
        ok_script(),
    )
    .await;

    assert_eq!(
        outcome.header("user-agent"),
        Some(PROVIDER_USER_AGENT_SHORT)
    );
    assert_eq!(outcome.header("x-openrouter-title"), Some("model-title"));
    assert_eq!(outcome.header("http-referer"), None);
}

#[tokio::test]
async fn keeps_impersonating_model_headers_over_the_identity_user_agent() {
    let model = completions_model(json!({
        "provider": "github-copilot",
        "baseUrl": "https://api.githubcopilot.com",
        "headers": {"User-Agent": "GitHubCopilotChat/0.35.0"},
    }));
    let outcome = run_stream(
        &model,
        hello(),
        json!({"identity": {"userAgent": {"custom": "acme"}}}),
        ok_script(),
    )
    .await;

    assert_eq!(
        outcome.header("user-agent"),
        Some("GitHubCopilotChat/0.35.0")
    );
}

mod models_wrapper {
    use std::sync::Arc;

    use pixy_ai::{
        auth::types::ProviderAuth,
        models::{
            ApiStreamOptions, CreateModelsOptions, CreateProviderOptions, ModelsRequestTransforms,
            ProviderApis, ProviderStreams, create_models, create_provider,
        },
        types::{
            AnyModel, AssistantMessageEventStream, SimpleStreamOptions, StreamError,
            TranscriptContext,
        },
        utils::identity::{ClientIdentity, SharedModelsError, with_client_identity},
    };
    use serde_json::json;

    use crate::{
        completions_support::{completions_model, ok_script},
        provider_support::Script,
        support::models::{AmbientAuth, chat_context},
    };

    struct Completions;

    impl ProviderStreams for Completions {
        fn stream(
            &self,
            model: Arc<pixy_ai::types::Model>,
            context: TranscriptContext,
            options: ApiStreamOptions,
        ) -> Result<AssistantMessageEventStream, StreamError> {
            pixy_ai::api::openai_completions::stream_simple(
                model,
                context,
                SimpleStreamOptions {
                    stream: options.stream,
                    ..Default::default()
                },
            )
        }

        fn stream_simple(
            &self,
            model: Arc<pixy_ai::types::Model>,
            context: TranscriptContext,
            options: SimpleStreamOptions,
        ) -> Result<AssistantMessageEventStream, StreamError> {
            pixy_ai::api::openai_completions::stream_simple(model, context, options)
        }
    }

    fn identity(value: serde_json::Value) -> ClientIdentity {
        serde_json::from_value(value).expect("identity")
    }

    fn attribution(name: &str) -> serde_json::Value {
        json!({"name": name, "url": "https://acme.example"})
    }

    async fn send(
        script: Arc<Script>,
        run: impl AsyncFnOnce(SimpleStreamOptions),
    ) -> pixy_ai::utils::http::HttpRequest {
        let mut options = SimpleStreamOptions::default();
        options.stream.fetch = Some(script.clone());
        options.stream.api_key = Some("key".into());
        run(options).await;
        script.requests().remove(0)
    }

    #[tokio::test]
    async fn merges_request_identity_over_the_models_and_wrapper_identities() {
        let model = Arc::new(completions_model(json!({
            "provider": "openrouter",
            "baseUrl": "https://openrouter.ai/api/v1",
        })));
        let build_provider = || {
            let mut provider = CreateProviderOptions::new(
                "openrouter",
                ProviderAuth {
                    api_key: Some(Arc::new(AmbientAuth)),
                    oauth: None,
                },
            );
            provider.models = vec![AnyModel::Chat(model.clone())];
            provider.api = Some(ProviderApis::Single(Arc::new(Completions)));
            create_provider(provider).expect("provider")
        };
        let mut models = create_models(CreateModelsOptions {
            identity: Some(identity(
                json!({"attribution": attribution("models"), "userAgent": "short"}),
            )),
            ..Default::default()
        });
        models.set_provider(build_provider());
        let models = Arc::new(models);

        let direct = send(ok_script(), async |options| {
            models
                .complete_simple(
                    model.clone(),
                    chat_context(),
                    options,
                    ModelsRequestTransforms::default(),
                )
                .await
                .expect("result");
        })
        .await;
        assert_eq!(
            direct.headers.get("user-agent").map(String::as_str),
            Some(pixy_identity::PROVIDER_USER_AGENT_SHORT)
        );
        assert_eq!(
            direct.headers.get("x-openrouter-title").map(String::as_str),
            Some("models")
        );

        let wrapped = with_client_identity(
            models.clone(),
            identity(json!({"attribution": attribution("wrapper")})),
        );
        let through_wrapper = send(ok_script(), async |options| {
            wrapped
                .complete_simple(
                    model.clone(),
                    chat_context(),
                    options,
                    ModelsRequestTransforms::default(),
                )
                .await
                .expect("result");
        })
        .await;
        assert_eq!(
            through_wrapper
                .headers
                .get("user-agent")
                .map(String::as_str),
            Some(pixy_identity::PROVIDER_USER_AGENT_SHORT)
        );
        assert_eq!(
            through_wrapper
                .headers
                .get("x-openrouter-title")
                .map(String::as_str),
            Some("wrapper")
        );
        assert!(Arc::ptr_eq(
            &wrapped
                .get_model("openrouter", "test-model")
                .expect("model"),
            &model
        ));

        let mut shared = with_client_identity(models.clone(), identity(json!({})));
        assert_eq!(shared.delete_provider("openrouter"), Err(SharedModelsError));
        assert!(models.get_provider("openrouter").is_some());
        drop(shared);
        drop(models);

        let mut wrapped = wrapped;
        assert_eq!(wrapped.delete_provider("openrouter"), Ok(()));
        assert!(wrapped.get_provider("openrouter").is_none());
        assert_eq!(wrapped.set_provider(build_provider()), Ok(()));
        assert!(wrapped.get_provider("openrouter").is_some());
        assert_eq!(wrapped.clear_providers(), Ok(()));
        assert!(wrapped.get_provider("openrouter").is_none());
        assert_eq!(wrapped.set_provider(build_provider()), Ok(()));

        let from_request = send(ok_script(), async |mut options| {
            options.stream.identity = identity(json!({"attribution": null}));
            wrapped
                .complete_simple(
                    model.clone(),
                    chat_context(),
                    options,
                    ModelsRequestTransforms::default(),
                )
                .await
                .expect("result");
        })
        .await;
        assert!(!from_request.headers.contains_key("x-openrouter-title"));
        assert_eq!(
            from_request.headers.get("user-agent").map(String::as_str),
            Some(pixy_identity::PROVIDER_USER_AGENT_SHORT)
        );
    }
}
