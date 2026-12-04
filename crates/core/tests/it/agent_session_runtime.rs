use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message, faux_tool_call},
    types::{StopReason, ThinkingLevel, Tool},
};
use pixy_core::core::{
    agent_session::ExtensionBindings,
    agent_session_runtime::{
        AgentSessionRuntimeError, ForkResult, RuntimeSwitchSessionOptions,
        SessionImportFileNotFoundError,
    },
    agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
    extensions::{
        ExtensionToolContext, ForkOptions, ForkPosition, MessageEndEvent, MessageEndEventResult,
        SessionBeforeForkEvent, SessionBeforeForkResult, SessionBeforeSwitchEvent,
        SessionBeforeSwitchResult, SessionShutdownEvent, SessionShutdownReason, SessionStartEvent,
        SessionStartReason, SessionSwitchReason, ToolDefinition,
    },
    messages::AgentMessage,
    session_manager::{NewSessionOptions, SessionManager, SessionStorage, share_session},
};
use serde_json::json;
use tokio::sync::Notify;

use crate::{
    runtime_support::{RuntimeSetup, create_runtime_fixture},
    session_support::{Factory, factory, message_text, role_of, text_result},
};

#[derive(Clone, Debug, PartialEq)]
enum Recorded {
    BeforeSwitch {
        reason: SessionSwitchReason,
        target: Option<PathBuf>,
    },
    BeforeFork {
        entry_id: String,
        position: ForkPosition,
    },
    Shutdown {
        reason: SessionShutdownReason,
        target: Option<PathBuf>,
    },
    Start {
        reason: SessionStartReason,
        previous: Option<PathBuf>,
    },
}

type Events = Arc<Mutex<Vec<Recorded>>>;

fn take(events: &Events) -> Vec<Recorded> {
    std::mem::take(&mut *events.lock())
}

fn before_switch_recorder(
    events: Events,
    cancel: Arc<Mutex<Option<SessionSwitchReason>>>,
) -> Factory {
    factory(move |api| {
        let events = events.clone();
        let cancel = cancel.clone();
        api.on_sync::<SessionBeforeSwitchEvent>(move |event, _ctx| {
            events.lock().push(Recorded::BeforeSwitch {
                reason: event.reason,
                target: event.target_session_file.clone(),
            });
            Ok((*cancel.lock() == Some(event.reason))
                .then_some(SessionBeforeSwitchResult { cancel: Some(true) }))
        })?;
        Ok(())
    })
}

fn before_fork_recorder(events: Events, cancel_next: Arc<AtomicBool>) -> Factory {
    factory(move |api| {
        let events = events.clone();
        let cancel_next = cancel_next.clone();
        api.on_sync::<SessionBeforeForkEvent>(move |event, _ctx| {
            events.lock().push(Recorded::BeforeFork {
                entry_id: event.entry_id.clone(),
                position: event.position,
            });
            Ok(cancel_next
                .swap(false, Ordering::SeqCst)
                .then(|| SessionBeforeForkResult {
                    cancel: Some(true),
                    ..Default::default()
                }))
        })?;
        Ok(())
    })
}

fn lifecycle_recorder(events: Events) -> Factory {
    factory(move |api| {
        let shutdown_events = events.clone();
        api.on_sync::<SessionShutdownEvent>(move |event, _ctx| {
            shutdown_events.lock().push(Recorded::Shutdown {
                reason: event.reason,
                target: event.target_session_file.clone(),
            });
            Ok(None)
        })?;
        let start_events = events.clone();
        api.on_sync::<SessionStartEvent>(move |event, _ctx| {
            start_events.lock().push(Recorded::Start {
                reason: event.reason,
                previous: event.previous_session_file.clone(),
            });
            Ok(None)
        })?;
        Ok(())
    })
}

fn setup_with(factories: Vec<Factory>) -> RuntimeSetup {
    RuntimeSetup {
        extension_factories: factories,
        ..Default::default()
    }
}

async fn bind(runtime: &pixy_core::core::agent_session_runtime::AgentSessionRuntime) {
    runtime
        .session()
        .bind_extensions(ExtensionBindings::default())
        .await;
}

fn user_message(text: &str) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "user",
        "content": [{"type": "text", "text": text}],
        "timestamp": 0,
    }))
}

fn transcript(
    runtime: &pixy_core::core::agent_session_runtime::AgentSessionRuntime,
) -> Vec<(String, Option<String>)> {
    runtime
        .session()
        .messages()
        .iter()
        .map(|message| {
            let role = role_of(message);
            let text = (role == "user").then(|| message_text(message));
            (role, text)
        })
        .collect()
}

fn entry_roles(manager: &dyn SessionStorage) -> Vec<String> {
    manager
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"]["role"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn persists_message_end_replacements_to_the_session_manager() {
    let replace = factory(|api| {
        api.on_sync::<MessageEndEvent>(|event, _ctx| {
            if event.message["role"] != "assistant" {
                return Ok(None);
            }
            let mut message = (*event.message).clone();
            message["usage"]["cost"]["total"] = json!(0.123);
            Ok(Some(MessageEndEventResult {
                message: Some(AgentMessage::new(message)),
            }))
        })?;
        Ok(())
    });
    let fixture = create_runtime_fixture(setup_with(vec![replace])).await;
    bind(&fixture.runtime).await;

    fixture
        .runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();

    let session = fixture.runtime.session();
    let in_state = session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(in_state["usage"]["cost"]["total"], json!(0.123));
    let persisted = session
        .session_manager()
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"].clone())
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(persisted["usage"]["cost"]["total"], json!(0.123));
}

#[tokio::test]
async fn settles_the_active_response_before_session_replacement() {
    let started = Arc::new(Notify::new());
    let block = {
        let started = started.clone();
        factory(move |api| {
            let started = started.clone();
            api.register_tool(ToolDefinition::new(
                Tool {
                    name: "block".into(),
                    description: "Blocks until aborted".into(),
                    parameters: json!({"type": "object", "properties": {}}),
                    constrained_sampling: None,
                },
                "Block",
                Arc::new(
                    move |(execution, _ctx): (ToolExecution, ExtensionToolContext)| {
                        let started = started.clone();
                        Box::pin(async move {
                            started.notify_one();
                            if let Some(signal) = execution.signal {
                                signal.cancelled().await;
                            }
                            Ok(text_result("tool aborted"))
                        })
                    },
                ),
            ))
        })
    };
    let fixture = create_runtime_fixture(setup_with(vec![block])).await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;

    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    let first_session_file = runtime.session().session_file().unwrap();
    runtime.new_session(None).await.unwrap();
    bind(&runtime).await;

    fixture.faux.set_responses(vec![
        faux_assistant_message(
            faux_tool_call("block", json!({}), None),
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);
    let outgoing = runtime.session();
    let outgoing_file = outgoing.session_file().unwrap();
    let prompt = tokio::spawn({
        let outgoing = outgoing.clone();
        async move {
            outgoing
                .prompt("start blocking tool", Default::default())
                .await
        }
    });
    started.notified().await;

    let switched = runtime
        .switch_session(&first_session_file, Default::default())
        .await
        .unwrap();
    prompt.await.unwrap().unwrap();

    assert!(!switched.cancelled);
    assert_eq!(runtime.session().session_file(), Some(first_session_file));
    let outgoing_manager =
        SessionManager::open(&fixture.environment, &outgoing_file, None, None).unwrap();
    assert_eq!(
        entry_roles(&outgoing_manager),
        ["system", "user", "assistant", "toolResult", "assistant"]
    );
}

#[tokio::test]
async fn keeps_a_custom_session_directory_across_resume_new_session_and_fork() {
    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("project");
    let session_dir = cwd.join("custom-sessions");
    let fixture = create_runtime_fixture(RuntimeSetup {
        cwd: Some(cwd),
        session_dir: Some(session_dir.clone()),
        ..Default::default()
    })
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    let first_session_file = runtime.session().session_file().unwrap();
    runtime.new_session(None).await.unwrap();

    runtime
        .switch_session(&first_session_file, Default::default())
        .await
        .unwrap();
    assert_eq!(
        runtime
            .session()
            .session_manager()
            .lock()
            .get_custom_session_dir(),
        Some(session_dir.as_path())
    );

    runtime.new_session(None).await.unwrap();
    assert_eq!(
        runtime.session().session_file().unwrap().parent(),
        Some(session_dir.as_path())
    );

    runtime
        .switch_session(&first_session_file, Default::default())
        .await
        .unwrap();
    let leaf = runtime
        .session()
        .session_manager()
        .lock()
        .get_leaf_id()
        .unwrap()
        .to_owned();
    runtime
        .fork(
            &leaf,
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        runtime.session().session_file().unwrap().parent(),
        Some(session_dir.as_path())
    );
}

#[tokio::test]
async fn clones_a_session_continued_in_another_cwd_into_that_cwd() {
    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("project");
    let session_dir = cwd.join("custom-sessions");
    let fixture = create_runtime_fixture(RuntimeSetup {
        cwd: Some(cwd.clone()),
        session_dir: Some(session_dir.clone()),
        ..Default::default()
    })
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    let removed_cwd = cwd.join("removed");
    fs::create_dir_all(&removed_cwd).unwrap();
    let mut original = SessionManager::create(
        &fixture.environment.clone().with_cwd(&removed_cwd),
        Some(&session_dir),
        NewSessionOptions::default(),
    )
    .unwrap();
    original.append_message(user_message("hello")).unwrap();
    original
        .append_message(AgentMessage::new(json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "hi"}],
            "api": "faux", "provider": "faux", "model": "faux-1",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop",
            "timestamp": 1,
        })))
        .unwrap();
    let original_file = original.get_session_file().unwrap().to_owned();
    fs::remove_dir_all(&removed_cwd).unwrap();

    runtime
        .switch_session(
            &original_file,
            RuntimeSwitchSessionOptions {
                cwd_override: Some(cwd.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let leaf = runtime
        .session()
        .session_manager()
        .lock()
        .get_leaf_id()
        .unwrap()
        .to_owned();
    runtime
        .fork(
            &leaf,
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap();

    let expected = cwd.canonicalize().unwrap();
    assert_eq!(runtime.cwd().canonicalize().unwrap(), expected);
    let header_cwd = runtime
        .session()
        .session_manager()
        .lock()
        .get_header()
        .unwrap()["cwd"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(PathBuf::from(header_cwd).canonicalize().unwrap(), expected);
}

fn orphan_header(id: &str, cwd: &Path) -> String {
    format!(
        "{}\n",
        json!({
            "type": "session",
            "version": 3,
            "id": id,
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": cwd,
        })
    )
}

#[tokio::test]
async fn leaves_no_copy_behind_when_an_import_fails_on_a_missing_session_cwd() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    let session_dir = runtime
        .session()
        .session_manager()
        .lock()
        .get_session_dir()
        .to_owned();
    let import_dir = fixture.root.join("import");
    fs::create_dir_all(&import_dir).unwrap();
    let import_path = import_dir.join("orphan.jsonl");
    fs::write(
        &import_path,
        orphan_header("orphan", &fixture.root.join("renamed-away")),
    )
    .unwrap();

    let error = runtime
        .import_from_jsonl(&import_path, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AgentSessionRuntimeError::MissingSessionCwd(_)
    ));
    assert!(!session_dir.join("orphan.jsonl").exists());

    runtime
        .import_from_jsonl(&import_path, Some(&fixture.root))
        .await
        .unwrap();
    assert_eq!(
        runtime.session().session_file(),
        Some(session_dir.join("orphan.jsonl"))
    );
    assert!(!session_dir.join("orphan-1.jsonl").exists());
}

#[tokio::test]
async fn preserves_an_existing_session_when_importing_a_file_with_the_same_name() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    let session_dir = runtime
        .session()
        .session_manager()
        .lock()
        .get_session_dir()
        .to_owned();
    let import_dir = fixture.root.join("import");
    let stored_path = session_dir.join("collision.jsonl");
    let import_path = import_dir.join("collision.jsonl");
    let stored = orphan_header("stored", &fixture.root);
    let imported = orphan_header("imported", &fixture.root);
    fs::create_dir_all(&session_dir).unwrap();
    fs::create_dir_all(&import_dir).unwrap();
    fs::write(&stored_path, &stored).unwrap();
    fs::write(&import_path, &imported).unwrap();

    runtime.import_from_jsonl(&import_path, None).await.unwrap();

    assert_eq!(fs::read_to_string(&stored_path).unwrap(), stored);
    let session_file = runtime.session().session_file().unwrap();
    assert_ne!(session_file, stored_path);
    assert!(
        fs::read_to_string(&session_file)
            .unwrap()
            .contains("\"id\":\"imported\"")
    );
}

#[tokio::test]
async fn reports_a_missing_import_file() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    let missing = fixture.root.join("nowhere.jsonl");

    let error = fixture
        .runtime
        .import_from_jsonl(&missing, None)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AgentSessionRuntimeError::ImportFileNotFound(SessionImportFileNotFoundError { .. })
    ));
    assert_eq!(
        error.to_string(),
        format!("File not found: {}", missing.display())
    );
}

#[tokio::test]
async fn emits_session_before_switch_and_session_start_for_new_and_resume_flows() {
    let events: Events = Arc::default();
    let cancel = Arc::new(Mutex::new(None));
    let fixture = create_runtime_fixture(setup_with(vec![
        before_switch_recorder(events.clone(), cancel),
        lifecycle_recorder(events.clone()),
    ]))
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;

    assert_eq!(
        take(&events),
        [Recorded::Start {
            reason: SessionStartReason::Startup,
            previous: None
        }]
    );

    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    let original_file = runtime.session().session_file();
    let original_id = runtime.session().session_id();

    let result = runtime.new_session(None).await.unwrap();
    assert!(!result.cancelled);
    bind(&runtime).await;
    assert_ne!(runtime.session().session_id(), original_id);
    assert!(runtime.session().messages().is_empty());
    let second_file = runtime.session().session_file();
    assert_eq!(
        take(&events),
        [
            Recorded::BeforeSwitch {
                reason: SessionSwitchReason::New,
                target: None
            },
            Recorded::Shutdown {
                reason: SessionShutdownReason::New,
                target: second_file.clone()
            },
            Recorded::Start {
                reason: SessionStartReason::New,
                previous: original_file.clone()
            },
        ]
    );

    let result = runtime
        .switch_session(original_file.as_ref().unwrap(), Default::default())
        .await
        .unwrap();
    assert!(!result.cancelled);
    bind(&runtime).await;
    assert_eq!(
        take(&events),
        [
            Recorded::BeforeSwitch {
                reason: SessionSwitchReason::Resume,
                target: original_file.clone()
            },
            Recorded::Shutdown {
                reason: SessionShutdownReason::Resume,
                target: original_file
            },
            Recorded::Start {
                reason: SessionStartReason::Resume,
                previous: second_file
            },
        ]
    );
}

#[tokio::test]
async fn honors_session_before_switch_cancellation() {
    let events: Events = Arc::default();
    let cancel = Arc::new(Mutex::new(Some(SessionSwitchReason::New)));
    let fixture = create_runtime_fixture(setup_with(vec![
        before_switch_recorder(events.clone(), cancel.clone()),
        lifecycle_recorder(events.clone()),
    ]))
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    take(&events);

    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    let original_file = runtime.session().session_file();

    let result = runtime.new_session(None).await.unwrap();
    assert!(result.cancelled);
    assert_eq!(runtime.session().session_file(), original_file);
    assert_eq!(
        take(&events),
        [Recorded::BeforeSwitch {
            reason: SessionSwitchReason::New,
            target: None
        }]
    );

    let other_root = tempfile::TempDir::new().unwrap();
    let mut other = SessionManager::create(
        &fixture.environment.clone().with_cwd(other_root.path()),
        None,
        NewSessionOptions::default(),
    )
    .unwrap();
    other.append_message(user_message("other")).unwrap();
    let other_file = other.get_session_file().unwrap().to_owned();
    *cancel.lock() = Some(SessionSwitchReason::Resume);
    let result = runtime
        .switch_session(&other_file, Default::default())
        .await
        .unwrap();
    assert!(result.cancelled);
    assert_eq!(runtime.session().session_file(), original_file);
}

#[tokio::test]
async fn emits_session_start_after_reload_when_extensions_were_bound_without_bindings() {
    let events: Events = Arc::default();
    let fixture =
        create_runtime_fixture(setup_with(vec![lifecycle_recorder(events.clone())])).await;
    bind(&fixture.runtime).await;
    take(&events);

    fixture
        .runtime
        .session()
        .reload(Default::default())
        .await
        .unwrap();

    assert_eq!(
        take(&events),
        [
            Recorded::Shutdown {
                reason: SessionShutdownReason::Reload,
                target: None
            },
            Recorded::Start {
                reason: SessionStartReason::Reload,
                previous: None
            },
        ]
    );
}

#[tokio::test]
async fn emits_session_before_fork_and_session_start_and_honors_cancellation() {
    let events: Events = Arc::default();
    let cancel_next = Arc::new(AtomicBool::new(false));
    let fixture = create_runtime_fixture(setup_with(vec![
        before_fork_recorder(events.clone(), cancel_next.clone()),
        lifecycle_recorder(events.clone()),
    ]))
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    take(&events);

    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    let (entry_id, _) = runtime.session().get_user_messages_for_forking().remove(0);
    let previous_session_file = runtime.session().session_file();

    let result = runtime.fork(&entry_id, None).await.unwrap();
    assert_eq!(
        result,
        ForkResult {
            cancelled: false,
            selected_text: Some("hello".into())
        }
    );
    bind(&runtime).await;
    let forked_file = runtime.session().session_file();
    assert_eq!(
        take(&events),
        [
            Recorded::BeforeFork {
                entry_id: entry_id.clone(),
                position: ForkPosition::Before
            },
            Recorded::Shutdown {
                reason: SessionShutdownReason::Fork,
                target: forked_file.clone()
            },
            Recorded::Start {
                reason: SessionStartReason::Fork,
                previous: previous_session_file
            },
        ]
    );
    let name = forked_file
        .unwrap()
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.ends_with(&format!("_{}", runtime.session().session_id())));

    cancel_next.store(true, Ordering::SeqCst);
    let cancelled = runtime.fork(&entry_id, None).await.unwrap();
    assert_eq!(
        cancelled,
        ForkResult {
            cancelled: true,
            selected_text: None
        }
    );
    assert_eq!(
        take(&events),
        [Recorded::BeforeFork {
            entry_id: entry_id.clone(),
            position: ForkPosition::Before
        }]
    );

    cancel_next.store(true, Ordering::SeqCst);
    let cancelled = runtime
        .fork(
            "missing-entry",
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        cancelled,
        ForkResult {
            cancelled: true,
            selected_text: None
        }
    );
    assert_eq!(
        take(&events),
        [Recorded::BeforeFork {
            entry_id: "missing-entry".into(),
            position: ForkPosition::At
        }]
    );
}

#[tokio::test]
async fn runs_before_session_invalidate_after_session_shutdown_and_before_rebind_session() {
    let phases = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let recorder = {
        let phases = phases.clone();
        factory(move |api| {
            let phases = phases.clone();
            api.on_sync::<SessionShutdownEvent>(move |_event, _ctx| {
                phases.lock().push("session_shutdown");
                Ok(None)
            })?;
            Ok(())
        })
    };
    let fixture = create_runtime_fixture(setup_with(vec![recorder])).await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    let old_session = runtime.session();
    runtime.set_before_session_invalidate(Some(Arc::new({
        let phases = phases.clone();
        let old_session = old_session.clone();
        move || {
            phases.lock().push("beforeSessionInvalidate");
            let cwd = old_session.extension_runner().create_context().cwd();
            assert_eq!(
                cwd.unwrap(),
                old_session.session_manager().lock().get_cwd().to_owned()
            );
        }
    })));
    runtime.set_rebind_session(Some(Arc::new({
        let phases = phases.clone();
        move |_session| {
            let phases = phases.clone();
            Box::pin(async move { phases.lock().push("rebindSession") })
        }
    })));

    runtime.new_session(None).await.unwrap();

    assert_eq!(
        *phases.lock(),
        [
            "session_shutdown",
            "beforeSessionInvalidate",
            "rebindSession"
        ]
    );
    assert_eq!(
        old_session.extension_runner().create_context().cwd(),
        Err("This extension ctx is stale after session replacement or reload. Do not use a captured pixy or command ctx after ctx.newSession(), ctx.fork(), ctx.switchSession(), or ctx.reload(). For newSession, fork, and switchSession, move post-replacement work into withSession and use the ctx passed to withSession. For reload, do not use the old ctx after await ctx.reload().".to_owned())
    );
    runtime.set_before_session_invalidate(None);
    runtime.set_rebind_session(None);
}

#[tokio::test]
async fn reports_why_an_unflushed_session_cannot_be_forked() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    let runtime = fixture.runtime.clone();
    let session = runtime.session();
    let session_file = session.session_file().unwrap();
    let leaf = session
        .session_manager()
        .lock()
        .get_leaf_id()
        .unwrap()
        .to_owned();
    assert!(!session_file.exists());

    let error = runtime
        .fork(
            &leaf,
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "This session has not been saved yet. Send a message before cloning or forking it."
    );
}

#[tokio::test]
async fn duplicates_the_current_active_branch_when_forking_at_the_current_position() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    runtime
        .session()
        .prompt("again", Default::default())
        .await
        .unwrap();
    let before = transcript(&runtime);
    let previous_session_file = runtime.session().session_file();
    let leaf = runtime
        .session()
        .session_manager()
        .lock()
        .get_leaf_id()
        .unwrap()
        .to_owned();

    let result = runtime
        .fork(
            &leaf,
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap();

    assert_eq!(
        result,
        ForkResult {
            cancelled: false,
            selected_text: None
        }
    );
    assert_ne!(runtime.session().session_file(), previous_session_file);
    assert_eq!(transcript(&runtime), before);
}

#[tokio::test]
async fn duplicates_the_current_active_branch_in_memory_when_forking_at_the_current_position() {
    let fixture = create_runtime_fixture(RuntimeSetup {
        in_memory: true,
        ..Default::default()
    })
    .await;
    let runtime = fixture.runtime.clone();
    bind(&runtime).await;
    runtime
        .session()
        .prompt("hello", Default::default())
        .await
        .unwrap();
    runtime
        .session()
        .prompt("again", Default::default())
        .await
        .unwrap();
    let before = transcript(&runtime);
    let leaf = runtime
        .session()
        .session_manager()
        .lock()
        .get_leaf_id()
        .unwrap()
        .to_owned();
    assert_eq!(runtime.session().session_file(), None);

    let result = runtime
        .fork(
            &leaf,
            Some(ForkOptions {
                position: Some(ForkPosition::At),
                with_session: None,
            }),
        )
        .await
        .unwrap();

    assert_eq!(
        result,
        ForkResult {
            cancelled: false,
            selected_text: None
        }
    );
    assert_eq!(runtime.session().session_file(), None);
    assert_eq!(transcript(&runtime), before);
}

#[tokio::test]
async fn throws_when_forking_with_an_invalid_entry_id() {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;

    let error = fixture
        .runtime
        .fork("missing-entry", None)
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "Invalid entry ID for forking");
}

#[tokio::test]
async fn updates_the_runtime_session_cwd_on_cross_cwd_session_replacement() {
    let first = create_runtime_fixture(RuntimeSetup::default()).await;
    let second = create_runtime_fixture(RuntimeSetup::default()).await;
    second
        .runtime
        .session()
        .prompt("other", Default::default())
        .await
        .unwrap();
    let other_session_file = second.runtime.session().session_file().unwrap();

    first
        .runtime
        .switch_session(&other_session_file, Default::default())
        .await
        .unwrap();

    let expected = second.cwd.canonicalize().unwrap();
    let session_cwd = first
        .runtime
        .session()
        .session_manager()
        .lock()
        .get_cwd()
        .to_owned();
    assert_eq!(session_cwd.canonicalize().unwrap(), expected);
    assert_eq!(first.runtime.cwd().canonicalize().unwrap(), expected);
}

#[tokio::test]
async fn restores_model_and_thinking_state_from_the_destination_session() {
    let first = create_runtime_fixture(RuntimeSetup {
        bootstrap_model: false,
        ..Default::default()
    })
    .await;
    let second = create_runtime_fixture(RuntimeSetup::default()).await;
    let session = second.runtime.session();
    session
        .set_model(second.faux.get_model(Some("faux-2")).unwrap())
        .await
        .unwrap();
    session.set_thinking_level(ThinkingLevel::Off);
    session.prompt("hello", Default::default()).await.unwrap();
    let target_session_file = session.session_file().unwrap();

    first
        .runtime
        .switch_session(&target_session_file, Default::default())
        .await
        .unwrap();

    let restored = first.runtime.session();
    assert_eq!(restored.model().unwrap().id, "faux-2");
    assert_eq!(restored.thinking_level(), ThinkingLevel::Off);
}

#[tokio::test]
async fn returns_each_diagnostic_once_at_startup_and_after_replacements() {
    let settings_warning = AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Warning,
        message: "settings warning".into(),
    };
    let extension_error = AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Error,
        message: "extension failed".into(),
    };
    let next = Arc::new(Mutex::new(vec![settings_warning.clone()]));
    let fixture = create_runtime_fixture(RuntimeSetup {
        diagnostics: Some(next.clone()),
        ..Default::default()
    })
    .await;
    let runtime = fixture.runtime.clone();

    assert_eq!(
        runtime.take_unreported_diagnostics(),
        std::slice::from_ref(&settings_warning)
    );
    assert_eq!(runtime.take_unreported_diagnostics(), []);

    *next.lock() = vec![settings_warning, extension_error.clone()];
    runtime.new_session(None).await.unwrap();
    assert_eq!(runtime.take_unreported_diagnostics(), [extension_error]);
    assert_eq!(runtime.take_unreported_diagnostics(), []);

    runtime.new_session(None).await.unwrap();
    assert_eq!(runtime.take_unreported_diagnostics(), []);
}

#[tokio::test]
async fn runtime_instances_do_not_share_session_state() {
    let first = create_runtime_fixture(RuntimeSetup::default()).await;
    let second = create_runtime_fixture(RuntimeSetup::default()).await;
    first
        .runtime
        .session()
        .prompt("only first", Default::default())
        .await
        .unwrap();

    assert!(second.runtime.session().messages().is_empty());
    assert_ne!(
        first.runtime.session().session_id(),
        second.runtime.session().session_id()
    );
}

#[tokio::test]
async fn keeps_the_current_session_serving_requests_when_a_switch_cannot_create_the_new_runtime() {
    use pixy_ai::providers::faux::{RegisterFauxProviderOptions, faux_provider};
    use pixy_core::core::agent_session_runtime::{
        CreateAgentSessionRuntimeOptions, create_agent_session_runtime,
    };

    let target = create_runtime_fixture(RuntimeSetup::default()).await;
    target
        .runtime
        .session()
        .prompt("other", Default::default())
        .await
        .unwrap();
    let target_file = target.runtime.session().session_file().unwrap();

    let root = tempfile::TempDir::new().unwrap();
    let cwd = root.path().join("project");
    fs::create_dir_all(&cwd).unwrap();
    let environment = crate::runtime_support::environment(root.path()).with_cwd(&cwd);
    let faux = Arc::new(faux_provider(RegisterFauxProviderOptions::default()));
    faux.set_responses(vec![crate::runtime_support::text_step("still here")]);
    let events: Events = Arc::default();
    let inner = crate::runtime_support::runtime_factory(
        environment.clone(),
        faux.clone(),
        vec![lifecycle_recorder(events.clone())],
        true,
        false,
        None,
    );
    let fail_next = Arc::new(AtomicBool::new(false));
    let factory: pixy_core::core::agent_session_runtime::CreateAgentSessionRuntimeFactory = {
        let fail_next = fail_next.clone();
        Arc::new(move |options| {
            if fail_next.swap(false, Ordering::SeqCst) {
                return Box::pin(async { Err("runtime creation failed".into()) });
            }
            inner(options)
        })
    };
    let session_manager =
        SessionManager::create(&environment, None, NewSessionOptions::default()).unwrap();
    let runtime = create_agent_session_runtime(
        environment.clone(),
        factory,
        CreateAgentSessionRuntimeOptions {
            cwd: cwd.clone(),
            agent_dir: root.path().join("agent"),
            session_manager: share_session(session_manager),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await
    .unwrap();
    let original_id = runtime.session().session_id();

    fail_next.store(true, Ordering::SeqCst);
    let error = runtime
        .switch_session(&target_file, Default::default())
        .await
        .unwrap_err();

    assert!(error.to_string().contains("runtime creation failed"));
    assert_eq!(runtime.session().session_id(), original_id);
    assert_eq!(take(&events), []);
    runtime
        .session()
        .prompt("after failed switch", Default::default())
        .await
        .unwrap();
    let roles = entry_roles(&**runtime.session().session_manager().lock());
    assert_eq!(&roles[roles.len() - 2..], ["user", "assistant"]);
}

#[tokio::test]
async fn js_new_session_setup_sees_only_the_new_session_and_with_session_runs_in_it() {
    use pixy_core::core::extensions::{
        ExtensionCommandContextActions, NewSessionOptions as ExtensionNewSession, SessionChange,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh.ts");
    std::fs::write(
        &path,
        r#"
        export default function (pixy) {
            pixy.registerCommand("fresh", { handler: async (_args, ctx) => {
                await ctx.newSession({
                    setup: async (manager) => {
                        manager.appendCustomEntry("seed", { n: 1 });
                        manager.appendCustomEntry("count", { n: manager.getEntries().filter((entry) => entry.type === "message").length });
                    },
                    withSession: async (next) => {
                        next.sendMessage({ customType: "from-with-session", content: "hi", display: false });
                    },
                });
            } });
        }"#,
    )
    .unwrap();
    let environment =
        pixy_core::core::session_environment::SessionEnvironment::new("/work", "/home", |_| None);
    let fixture = create_runtime_fixture(setup_with(vec![
        pixy_core::core::extensions::extension_factory(path, environment),
    ]))
    .await;
    let runtime = fixture.runtime.clone();
    let for_actions = runtime.clone();
    runtime
        .session()
        .bind_extensions(ExtensionBindings {
            command_context_actions: Some(ExtensionCommandContextActions {
                new_session: Some(Arc::new(move |options: Option<ExtensionNewSession>| {
                    let runtime = for_actions.clone();
                    Box::pin(async move {
                        runtime
                            .new_session(options)
                            .await
                            .map(|change| SessionChange {
                                cancelled: change.cancelled,
                            })
                            .map_err(|error| error.to_string())
                    })
                })),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    runtime
        .session()
        .session_manager()
        .lock()
        .append_message(user_message("old conversation"))
        .unwrap();
    let old_runner = runtime.session().extension_runner();
    let command = old_runner.get_command("fresh").unwrap();
    (command.command.options.handler)((String::new(), old_runner.create_command_context()))
        .await
        .unwrap();
    let session = runtime.session();
    let manager = session.session_manager();
    let entries = manager.lock().get_entries();
    let custom: Vec<(String, serde_json::Value)> = entries
        .iter()
        .filter(|entry| entry["type"] == "custom")
        .map(|entry| {
            (
                entry["customType"].as_str().unwrap().to_owned(),
                entry["data"].clone(),
            )
        })
        .collect();
    assert!(
        entries
            .iter()
            .any(|entry| entry["type"] == "custom_message"
                && entry["customType"] == "from-with-session"),
        "{entries:?}"
    );
    assert_eq!(
        custom,
        [
            ("seed".to_owned(), json!({ "n": 1 })),
            ("count".to_owned(), json!({ "n": 0 })),
        ]
    );
}
