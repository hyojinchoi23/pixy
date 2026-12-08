use std::{path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_core::core::{extensions::*, session_environment::SessionEnvironment};

#[path = "extensions_runner/ask.rs"]
mod ask;
#[path = "extensions_runner/binding.rs"]
mod binding;
#[path = "extensions_runner/dispatch.rs"]
mod dispatch;
#[path = "extensions_runner/registration.rs"]
mod registration;

fn runner() -> ExtensionRunner {
    ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None))
}

fn errors(runner: &ExtensionRunner) -> Arc<Mutex<Vec<ExtensionError>>> {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let captured = errors.clone();
    runner.on_error(move |error| captured.lock().push(error.clone()));
    errors
}

#[tokio::test]
async fn session_start_and_shutdown_follow_binding_and_load_order() {
    let runner = runner();
    let order = Arc::new(Mutex::new(Vec::new()));
    for name in ["first", "second"] {
        runner
            .register_extension(name, |api| {
                let order_for_start = order.clone();
                api.on::<SessionStartEvent>(move |event, ctx| {
                    let order = order_for_start.clone();
                    Box::pin(async move {
                        assert_eq!(event.reason, SessionStartReason::Startup);
                        assert_eq!(ctx.scoped_models()?.len(), 0);
                        assert_eq!(
                            ctx.thinking_level()?,
                            Some(pixy_ai::types::ThinkingLevel::Off)
                        );
                        tokio::task::yield_now().await;
                        order.lock().push((name, "start"));
                        Ok(None)
                    })
                })?;
                let order = order.clone();
                api.on_sync::<SessionShutdownEvent>(move |event, ctx| {
                    assert_eq!(event.reason, SessionShutdownReason::Reload);
                    assert_eq!(ctx.cwd()?, PathBuf::from("/work"));
                    order.lock().push((name, "shutdown"));
                    Ok(None)
                })?;
                Ok(())
            })
            .unwrap();
    }

    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                get_thinking_level: Some(Arc::new(|| pixy_ai::types::ThinkingLevel::Off)),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    runner
        .emit(SessionStartEvent {
            reason: SessionStartReason::Startup,
            previous_session_file: None,
        })
        .await;
    assert!(
        emit_session_shutdown_event(
            &runner,
            SessionShutdownEvent {
                reason: SessionShutdownReason::Reload,
                target_session_file: None,
            }
        )
        .await
    );
    let old = runner.create_context();
    runner.invalidate(None);
    assert!(
        old.cwd()
            .unwrap_err()
            .contains("stale after session replacement or reload")
    );
    assert_eq!(
        *order.lock(),
        [
            ("first", "start"),
            ("second", "start"),
            ("first", "shutdown"),
            ("second", "shutdown")
        ]
    );
}

#[tokio::test]
async fn two_sessions_keep_runtime_registrations_handlers_and_bindings_isolated() {
    let first = runner();
    let second = ExtensionRunner::new(SessionEnvironment::new("/other", "/home", |_| None));
    let noticed = Arc::new(Mutex::new(Vec::new()));
    let api = {
        let mut retained = None;
        first
            .register_extension("plugin", |api| {
                api.register_flag(
                    "flag",
                    FlagType::Boolean,
                    None,
                    Some(FlagValue::Boolean(true)),
                )?;
                let noticed = noticed.clone();
                api.on_sync::<AgentStartEvent>(move |_, ctx| {
                    noticed.lock().push(ctx.cwd()?);
                    Ok(None)
                })?;
                retained = Some(api);
                Ok(())
            })
            .unwrap();
        retained.unwrap()
    };
    second
        .register_extension("plugin", |api| {
            api.register_flag(
                "flag",
                FlagType::Boolean,
                None,
                Some(FlagValue::Boolean(false)),
            )
        })
        .unwrap();
    second
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                is_project_trusted: Some(Arc::new(|| false)),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();

    first.emit(AgentStartEvent).await;
    second.emit(AgentStartEvent).await;
    assert_eq!(*noticed.lock(), [PathBuf::from("/work")]);
    assert_eq!(
        api.get_flag("flag").unwrap(),
        Some(FlagValue::Boolean(true))
    );
    assert_eq!(
        second.get_flag_values().get("flag"),
        Some(&FlagValue::Boolean(false))
    );
    assert!(first.create_context().is_project_trusted().unwrap());
    assert!(!second.create_context().is_project_trusted().unwrap());
    drop(first);
    assert!(api.get_flag("flag").is_err());
    assert_eq!(
        second.create_context().cwd().unwrap(),
        PathBuf::from("/other")
    );
}
