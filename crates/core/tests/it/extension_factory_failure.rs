use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_core::core::{
    extensions::*, provider_composer::ProviderConfigInput, session_environment::SessionEnvironment,
};
use serde_json::Value;
use tokio::sync::Notify;

fn runner() -> ExtensionRunner {
    ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None))
}

fn provider_config() -> ProviderConfigInput {
    ProviderConfigInput {
        base_url: Some("https://provider.test/v1".to_owned()),
        api_key: Some("provider-test-key".to_owned()),
        ..Default::default()
    }
}

#[derive(Default)]
struct Providers {
    registered: Mutex<Vec<String>>,
    unregistered: Mutex<Vec<String>>,
}

async fn bind_providers(runner: &ExtensionRunner) -> Arc<Providers> {
    let providers = Arc::new(Providers::default());
    let (register, unregister) = (providers.clone(), providers.clone());
    runner
        .bind_core(CoreBindings {
            providers: ProviderActions {
                register_provider: Some(Arc::new(move |name, _| {
                    register.registered.lock().push(name.to_owned());
                    Ok(())
                })),
                unregister_provider: Some(Arc::new(move |name| {
                    unregister.unregistered.lock().push(name.to_owned());
                    Ok(())
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    providers
}

#[tokio::test]
async fn discards_runtime_changes_and_disables_the_failed_api() {
    let runner = runner();
    let working = Arc::new(Mutex::new(None::<ExtensionAPI>));
    let slot = working.clone();
    runner
        .register_extension("<working>", move |api| {
            api.register_provider("working-provider", provider_config())?;
            *slot.lock() = Some(api);
            Ok(())
        })
        .unwrap();

    let captured = Arc::new(Mutex::new(None::<ExtensionAPI>));
    let event_calls = Arc::new(AtomicUsize::new(0));
    let flag_during_load = Arc::new(Mutex::new(None::<Option<FlagValue>>));
    let error = runner
        .register_extension("<failing>", {
            let (captured, event_calls, flag_during_load) = (
                captured.clone(),
                event_calls.clone(),
                flag_during_load.clone(),
            );
            move |api| {
                *captured.lock() = Some(api.clone());
                let calls = event_calls.clone();
                api.on_event("factory-failure", move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok(()) }.boxed()
                })?;
                api.register_flag(
                    "failed-flag",
                    FlagType::Boolean,
                    None,
                    Some(FlagValue::Boolean(true)),
                )?;
                *flag_during_load.lock() = Some(api.get_flag("failed-flag")?);
                api.unregister_provider("working-provider")?;
                api.register_provider("failed-provider", provider_config())?;
                Err("factory failed".to_owned())
            }
        })
        .unwrap_err();
    assert!(error.contains("factory failed"), "{error}");

    let emitter = working.lock().clone().unwrap();
    emitter
        .emit_event("factory-failure", Value::Null)
        .await
        .unwrap();
    assert_eq!(
        flag_during_load.lock().clone(),
        Some(Some(FlagValue::Boolean(true)))
    );
    assert!(!runner.get_flag_values().contains_key("failed-flag"));
    let providers = bind_providers(&runner).await;
    assert_eq!(*providers.registered.lock(), ["working-provider"]);
    assert!(providers.unregistered.lock().is_empty());
    assert_eq!(event_calls.load(Ordering::SeqCst), 0);
    let late = captured
        .lock()
        .clone()
        .unwrap()
        .register_flag(
            "late-flag",
            FlagType::Boolean,
            None,
            Some(FlagValue::Boolean(true)),
        )
        .unwrap_err();
    assert_eq!(
        late,
        "Extension \"<failing>\" failed to load and its API is no longer active."
    );
}

#[tokio::test]
async fn does_not_discard_a_concurrently_loaded_factorys_provider() {
    let runner = runner();
    let release = Arc::new(Notify::new());
    let failing = runner.register_extension_async("<failing>", {
        let release = release.clone();
        move |api| async move {
            api.register_provider("failed-provider", provider_config())?;
            release.notified().await;
            Err("factory failed".to_owned())
        }
    });
    let working = async {
        runner
            .register_extension("<working>", |api| {
                api.register_provider("working-provider", provider_config())
            })
            .unwrap();
        release.notify_one();
    };
    let (failed, ()) = tokio::join!(failing, working);
    assert!(failed.unwrap_err().contains("factory failed"));
    let providers = bind_providers(&runner).await;
    assert_eq!(*providers.registered.lock(), ["working-provider"]);
}
