use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    auth::types::{
        ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthResult, ModelAuth, ProviderAuth,
    },
    types::StreamError,
};
use pixy_core::core::{
    agent_session::{ExtensionBindings, PromptOptions},
    extensions::{CommandOptions, ExtensionAPI, SessionStartEvent},
    model_config::ConfiguredModel,
    provider_composer::{ModelProvider, ProviderConfigInput},
};
use tokio_util::sync::CancellationToken;

use crate::session_support::{Factory, Harness, HarnessOptions, create_harness, factory};

struct TestKey;

impl ApiKeyAuth for TestKey {
    fn name(&self) -> &str {
        "Test API key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some("test-key".to_owned()),
                    ..Default::default()
                },
                env: None,
                source: Some("test".to_owned()),
            }))
        })
    }
}

fn base_url_override(base_url: &'static str) -> ProviderConfigInput {
    ProviderConfigInput {
        base_url: Some(base_url.to_owned()),
        ..Default::default()
    }
}

fn native_provider(harness: &Harness, base_url: &str) -> ModelProvider {
    let mut model = (*harness.model()).clone();
    model.base_url = base_url.to_owned();
    let provider_id = model.provider.clone();
    let mut provider = ModelProvider::new(
        &provider_id,
        "Native Faux",
        ProviderAuth {
            api_key: Some(Arc::new(TestKey)),
            oauth: None,
        },
    );
    provider.base_url = Some(base_url.to_owned());
    provider.models = vec![Arc::new(ConfiguredModel {
        model: Arc::new(model),
        input_limits: None,
        prompt_cache: None,
        wire_order: None,
    })];
    provider
}

async fn capture_prompt_base_url(harness: &Harness) -> Option<String> {
    let seen = Arc::new(Mutex::new(None::<String>));
    let sink = seen.clone();
    harness
        .session
        .agent()
        .set_stream_fn(Arc::new(move |model, _context, _options| {
            *sink.lock() = Some(model.base_url.clone());
            Box::pin(async { Err(StreamError::new("stop")) })
        }));
    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();
    seen.lock().clone()
}

fn session_base_url(harness: &Harness) -> Option<String> {
    harness.session.model().map(|model| model.base_url.clone())
}

fn registering_at_top_level(base_url: &'static str, provider: &'static str) -> Factory {
    factory(move |api: ExtensionAPI| api.register_provider(provider, base_url_override(base_url)))
}

#[tokio::test]
async fn applies_top_level_register_provider_overrides_to_the_active_model() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![registering_at_top_level(
            "http://localhost:8080/top-level",
            "faux",
        )],
        ..Default::default()
    })
    .await;

    assert_eq!(
        session_base_url(&harness).as_deref(),
        Some("http://localhost:8080/top-level")
    );
    assert_eq!(
        capture_prompt_base_url(&harness).await.as_deref(),
        Some("http://localhost:8080/top-level")
    );
}

#[tokio::test]
async fn applies_session_start_register_provider_overrides_to_the_active_model() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            let handle = api.clone();
            api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
                handle.register_provider(
                    "faux",
                    base_url_override("http://localhost:8080/session-start"),
                )?;
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;

    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;

    assert_eq!(
        session_base_url(&harness).as_deref(),
        Some("http://localhost:8080/session-start")
    );
    assert_eq!(
        capture_prompt_base_url(&harness).await.as_deref(),
        Some("http://localhost:8080/session-start")
    );
}

#[tokio::test]
async fn registers_native_providers_during_extension_loading() {
    let probe = create_harness(HarnessOptions::default()).await;
    let provider = native_provider(&probe, "http://localhost:8080/native-top-level");
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            api.register_native_provider(provider.clone())
        })],
        ..Default::default()
    })
    .await;

    assert_eq!(
        session_base_url(&harness).as_deref(),
        Some("http://localhost:8080/native-top-level")
    );
    assert_eq!(
        capture_prompt_base_url(&harness).await.as_deref(),
        Some("http://localhost:8080/native-top-level")
    );
}

#[tokio::test]
async fn applies_command_time_register_provider_overrides_without_reload() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            let handle = api.clone();
            api.register_command(
                "use-proxy",
                CommandOptions {
                    description: Some("Use proxy".into()),
                    get_argument_completions: None,
                    handler: Arc::new(move |(_args, _ctx)| {
                        let handle = handle.clone();
                        Box::pin(async move {
                            handle.register_provider(
                                "faux",
                                base_url_override("http://localhost:8080/command"),
                            )
                        })
                    }),
                },
            )
        })],
        ..Default::default()
    })
    .await;

    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness
        .session
        .prompt("/use-proxy", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(
        session_base_url(&harness).as_deref(),
        Some("http://localhost:8080/command")
    );
    assert_eq!(
        capture_prompt_base_url(&harness).await.as_deref(),
        Some("http://localhost:8080/command")
    );
}

#[tokio::test]
async fn registers_native_providers_at_command_time() {
    let probe = create_harness(HarnessOptions::default()).await;
    let provider = native_provider(&probe, "http://localhost:8080/native-command");
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let handle = api.clone();
            let provider = provider.clone();
            api.register_command(
                "use-native",
                CommandOptions {
                    description: Some("Use native provider".into()),
                    get_argument_completions: None,
                    handler: Arc::new(move |(_args, _ctx)| {
                        let handle = handle.clone();
                        let provider = provider.clone();
                        Box::pin(async move { handle.register_native_provider(provider) })
                    }),
                },
            )
        })],
        ..Default::default()
    })
    .await;

    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness
        .session
        .prompt("/use-native", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(
        session_base_url(&harness).as_deref(),
        Some("http://localhost:8080/native-command")
    );
    assert_eq!(
        capture_prompt_base_url(&harness).await.as_deref(),
        Some("http://localhost:8080/native-command")
    );
}
