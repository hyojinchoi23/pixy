use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_core::core::{
    agent_session::ExtensionBindings,
    extensions::{ExtensionAPI, ExtensionError},
};
use serde_json::Value;

use crate::session_support::{HarnessOptions, create_harness, factory};

#[derive(Clone, Default)]
struct Emitter(Arc<Mutex<Option<ExtensionAPI>>>);

impl Emitter {
    fn factory(&self) -> crate::session_support::Factory {
        let slot = self.0.clone();
        factory(move |api| {
            *slot.lock() = Some(api);
            Ok(())
        })
    }

    async fn emit(&self, channel: &str) -> Result<(), String> {
        let api = self.0.lock().clone().unwrap();
        api.emit_event(channel, Value::Null).await
    }
}

#[tokio::test]
async fn reports_a_throwing_handler_to_the_extension_error_listener_instead_of_stderr() {
    let emitter = Emitter::default();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![
            factory(|api| {
                api.on_event("test:boom", |_| {
                    async { Err("handler failed".to_owned()) }.boxed()
                })?;
                Ok(())
            }),
            emitter.factory(),
        ],
        ..Default::default()
    })
    .await;
    let errors = Arc::new(Mutex::new(Vec::<ExtensionError>::new()));
    let sink = errors.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            on_error: Some(Arc::new(move |error| sink.lock().push(error.clone()))),
            ..Default::default()
        })
        .await;

    emitter.emit("test:boom").await.unwrap();

    let errors = errors.lock();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].extension_path.to_string_lossy(), "<inline:1>");
    assert_eq!(errors[0].event, "events:test:boom");
    assert_eq!(errors[0].error, "handler failed");
}

#[tokio::test]
async fn drops_an_error_from_a_handler_that_fails_after_its_session_was_disposed() {
    let emitter = Emitter::default();
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![
            factory({
                let release = release.clone();
                move |api| {
                    let release = release.clone();
                    api.on_event("test:late", move |_| {
                        let release = release.clone();
                        async move {
                            release.notified().await;
                            Err("late failure".to_owned())
                        }
                        .boxed()
                    })?;
                    Ok(())
                }
            }),
            emitter.factory(),
        ],
        ..Default::default()
    })
    .await;
    let errors = Arc::new(Mutex::new(Vec::<ExtensionError>::new()));
    let sink = errors.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            on_error: Some(Arc::new(move |error| sink.lock().push(error.clone()))),
            ..Default::default()
        })
        .await;

    let emitting = {
        let emitter = emitter.clone();
        tokio::spawn(async move { emitter.emit("test:late").await })
    };
    tokio::task::yield_now().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    harness.session.dispose();
    release.notify_one();
    let _ = emitting.await.unwrap();

    assert!(errors.lock().is_empty(), "{:?}", errors.lock());
}

#[tokio::test]
async fn removes_extension_owned_event_bus_listeners_on_reload_and_dispose() {
    let emitter = Emitter::default();
    let extension_calls = Arc::new(AtomicUsize::new(0));
    let first_api = Arc::new(Mutex::new(None::<ExtensionAPI>));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![
            factory({
                let (calls, first) = (extension_calls.clone(), first_api.clone());
                move |api| {
                    first.lock().get_or_insert_with(|| api.clone());
                    let calls = calls.clone();
                    api.on_event("reload:test", move |_| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async { Ok(()) }.boxed()
                    })?;
                    Ok(())
                }
            }),
            emitter.factory(),
        ],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings {
            shutdown_handler: Some(Arc::new(|| {})),
            ..Default::default()
        })
        .await;

    let emit = || async {
        let before = extension_calls.load(Ordering::SeqCst);
        emitter.emit("reload:test").await.unwrap();
        tokio::task::yield_now().await;
        extension_calls.load(Ordering::SeqCst) - before
    };

    assert_eq!(emit().await, 1);
    harness.session.reload(Default::default()).await.unwrap();
    let stale = first_api
        .lock()
        .clone()
        .unwrap()
        .get_commands()
        .unwrap_err();
    assert!(
        stale.contains("stale after session replacement or reload"),
        "{stale}"
    );
    assert_eq!(emit().await, 1);
    harness.session.reload(Default::default()).await.unwrap();
    assert_eq!(emit().await, 1);

    harness.session.dispose();
    let disposed = emitter.emit("reload:test").await;
    assert!(disposed.is_err());
    assert_eq!(extension_calls.load(Ordering::SeqCst), 3);
}
