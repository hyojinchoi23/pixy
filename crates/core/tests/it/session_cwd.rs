use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use futures::FutureExt;
use pixy_core::core::{
    agent_session_runtime::{
        AgentSessionRuntimeError, CreateAgentSessionRuntimeFactory,
        CreateAgentSessionRuntimeOptions, create_agent_session_runtime,
    },
    session_cwd::{SessionCwdIssue, get_missing_session_cwd_issue},
    session_environment::SessionEnvironment,
    session_manager::{SessionManager, SessionStorage, share_session},
};
use serde_json::json;
use tempfile::TempDir;

struct Layout {
    _dir: TempDir,
    fallback: PathBuf,
    missing: PathBuf,
    session_file: PathBuf,
}

fn layout() -> Layout {
    let dir = TempDir::new().expect("dir");
    let fallback = dir.path().join("fallback");
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&fallback).expect("fallback");
    fs::create_dir_all(&sessions).expect("sessions");
    let missing = fallback.join("does-not-exist");
    let session_file = sessions.join("session.jsonl");
    fs::write(
        &session_file,
        format!(
            "{}\n",
            json!({
                "type": "session", "version": 3, "id": "session-id",
                "timestamp": "2026-01-01T00:00:00.000Z", "cwd": missing,
            })
        ),
    )
    .expect("session file");
    Layout {
        _dir: dir,
        fallback,
        missing,
        session_file,
    }
}

fn environment(cwd: &Path) -> SessionEnvironment {
    SessionEnvironment::new(cwd, cwd, |_| None)
}

#[test]
fn detects_missing_session_cwd_from_persisted_sessions() {
    let layout = layout();
    let environment = environment(&layout.fallback);
    let session =
        SessionManager::open(&environment, &layout.session_file, None, None).expect("open");
    let issue = get_missing_session_cwd_issue(&session, &environment);
    assert_eq!(
        issue,
        Some(SessionCwdIssue {
            session_file: session.get_session_file().map(Path::to_path_buf),
            session_cwd: layout.missing.clone(),
            fallback_cwd: layout.fallback.clone(),
        })
    );
}

#[test]
fn supports_overriding_the_effective_cwd_when_opening_a_session() {
    let layout = layout();
    let environment = environment(&layout.fallback);
    let session = SessionManager::open(
        &environment,
        &layout.session_file,
        None,
        Some(&layout.fallback),
    )
    .expect("open");
    assert_eq!(session.get_cwd(), layout.fallback.as_path());
    assert!(get_missing_session_cwd_issue(&session, &environment).is_none());
}

#[tokio::test]
async fn throws_a_controlled_error_before_runtime_creation_when_the_stored_cwd_is_missing() {
    let layout = layout();
    let environment = environment(&layout.fallback);
    let session =
        SessionManager::open(&environment, &layout.session_file, None, None).expect("open");
    let called = Arc::new(AtomicBool::new(false));
    let flag = called.clone();
    let factory: CreateAgentSessionRuntimeFactory = Arc::new(move |_options| {
        flag.store(true, Ordering::SeqCst);
        async { Err("should not be called".into()) }.boxed()
    });
    let result = create_agent_session_runtime(
        environment,
        factory,
        CreateAgentSessionRuntimeOptions {
            cwd: layout.fallback.clone(),
            agent_dir: layout.fallback.clone(),
            session_manager: share_session(session),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await;
    assert!(matches!(
        result,
        Err(AgentSessionRuntimeError::MissingSessionCwd(_))
    ));
    assert!(!called.load(Ordering::SeqCst));
}
