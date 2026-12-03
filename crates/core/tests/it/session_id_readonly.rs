use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::future::BoxFuture;
use pixy_core::{
    cli::args::parse_args,
    core::{
        output_guard::OutputGuard,
        session_environment::SessionEnvironment,
        session_manager::{
            DefaultSessionStorage, NewSessionOptions, SessionInfo, SessionListProgress,
            SessionListScope, SessionManager, SessionResult, SessionSource, SessionStorage,
            SessionStorageFactory,
        },
    },
    main::{
        console::Console,
        session_select::{SessionRequest, create_session_manager},
    },
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::{
    management_commands::run,
    runtime_support::MemorySink,
    summary_support::{assistant_message, user_message},
};

fn temp_dir() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

fn environment(cwd: &Path, home: &Path) -> SessionEnvironment {
    fs::create_dir_all(cwd).unwrap();
    SessionEnvironment::new(cwd, home, |_| None)
}

fn persist_session(session: &mut dyn SessionStorage, content: &str) {
    session.append_message(user_message(content)).unwrap();
    session
        .append_message(assistant_message("persisted"))
        .unwrap();
}

fn create_session(environment: &SessionEnvironment, session_dir: &Path, id: &str) -> PathBuf {
    let mut session = DefaultSessionStorage
        .open_session(
            environment,
            SessionSource::Create {
                directory: Some(session_dir),
                options: NewSessionOptions {
                    id: Some(id.to_owned()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    persist_session(session.as_mut(), id);
    session.get_session_file().unwrap().to_owned()
}

fn has_session_with_id(root: &Path, session_id: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return has_session_with_id(&path, session_id);
        }
        if path
            .extension()
            .is_none_or(|extension| extension != "jsonl")
        {
            return false;
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text.lines().next()?).ok())
            .is_some_and(|header| header["type"] == "session" && header["id"] == session_id)
    })
}

struct Request {
    sink: Arc<MemorySink>,
    console: Console,
}

impl Request {
    fn new(environment: &SessionEnvironment) -> Self {
        let sink = Arc::new(MemorySink::default());
        let console = Console::new(OutputGuard::new(sink.clone()), environment);
        Self { sink, console }
    }

    async fn open(
        &self,
        arguments: &[&str],
        environment: &SessionEnvironment,
        session_dir: &Path,
    ) -> Result<Box<dyn SessionStorage>, i32> {
        let parsed = parse_args(arguments);
        create_session_manager(SessionRequest {
            parsed: &parsed,
            environment,
            session_dir: Some(session_dir),
            console: &self.console,
            read_line: Box::new(|| Box::pin(async { None })),
        })
        .await
        .map(|(manager, _)| manager)
    }
}

#[tokio::test]
async fn does_not_persist_a_custom_id_for_metadata_commands() {
    let (_dir, root) = temp_dir();
    let result = run(&root, &["--session-id", "read-only-help", "--help"]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(!has_session_with_id(
        &root.join("agent").join("sessions"),
        "read-only-help"
    ));
}

#[tokio::test]
async fn creates_missing_ids_and_reopens_existing_ids_in_process() {
    let (_dir, root) = temp_dir();
    let environment = environment(&root.join("project"), &root);
    let session_dir = root.join("sessions");
    let request = Request::new(&environment);

    let read_only = request
        .open(
            &["--session-id", "read-only", "--help"],
            &environment,
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(read_only.get_session_id(), "read-only");
    assert!(read_only.get_session_file().is_none());

    let mut created = request
        .open(
            &["--session-id", "persisted-id"],
            &environment,
            &session_dir,
        )
        .await
        .unwrap();
    persist_session(created.as_mut(), "persist me");
    assert!(
        request.sink.stderr().contains("creating a new session"),
        "{}",
        request.sink.stderr()
    );

    let quiet = Request::new(&environment);
    let reopened = quiet
        .open(
            &["--session-id", "persisted-id"],
            &environment,
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(reopened.get_session_file(), created.get_session_file());
    assert_eq!(quiet.sink.stderr(), "");
}

struct NoListing {
    listed: Arc<AtomicUsize>,
}

impl SessionStorageFactory for NoListing {
    fn open_session(
        &self,
        environment: &SessionEnvironment,
        source: SessionSource<'_>,
    ) -> SessionResult<Box<dyn SessionStorage>> {
        DefaultSessionStorage.open_session(environment, source)
    }

    fn find_by_id(
        &self,
        environment: &SessionEnvironment,
        id: &str,
        directory: Option<&Path>,
    ) -> SessionResult<Option<PathBuf>> {
        DefaultSessionStorage.find_by_id(environment, id, directory)
    }

    fn list<'a>(
        &'a self,
        _environment: &'a SessionEnvironment,
        _directory: Option<&'a Path>,
        _scope: SessionListScope,
        _progress: Option<&'a mut SessionListProgress<'a>>,
        _signal: Option<&'a CancellationToken>,
    ) -> BoxFuture<'a, SessionResult<Vec<SessionInfo>>> {
        self.listed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn looks_up_exact_ids_without_building_full_session_listings() {
    let (_dir, root) = temp_dir();
    let project = root.join("project");
    let session_dir = root.join("sessions");
    let plain = environment(&project, &root);
    create_session(&plain, &session_dir, "unrelated-id");
    let listed = Arc::new(AtomicUsize::new(0));
    let environment = plain.with_session_storage(NoListing {
        listed: listed.clone(),
    });

    let created = Request::new(&environment)
        .open(&["--session-id", "fresh-id"], &environment, &session_dir)
        .await
        .unwrap();

    assert_eq!(created.get_session_id(), "fresh-id");
    assert_eq!(listed.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn reopens_an_exact_id_from_a_renamed_session_file() {
    let (_dir, root) = temp_dir();
    let environment = environment(&root.join("project"), &root);
    let session_dir = root.join("sessions");
    let original = create_session(&environment, &session_dir, "renamed-id");
    let renamed = session_dir.join("imported-session.jsonl");
    fs::rename(&original, &renamed).unwrap();

    let reopened = Request::new(&environment)
        .open(&["--session-id", "renamed-id"], &environment, &session_dir)
        .await
        .unwrap();

    assert_eq!(reopened.get_session_file(), Some(renamed.as_path()));
}

#[test]
fn filters_exact_ids_by_cwd_in_a_custom_session_directory() {
    let (_dir, root) = temp_dir();
    let project_a = environment(&root.join("project-a"), &root);
    let project_b = environment(&root.join("project-b"), &root);
    let session_dir = root.join("sessions");
    let foreign = create_session(&project_b, &session_dir, "foreign-id");

    assert_eq!(
        SessionManager::find_by_id(&project_a, "foreign-id", Some(&session_dir)).unwrap(),
        None
    );
    assert_eq!(
        SessionManager::find_by_id(&project_b, "foreign-id", Some(&session_dir)).unwrap(),
        Some(foreign)
    );
}

#[tokio::test]
async fn rejects_an_existing_fork_target_in_process() {
    let (_dir, root) = temp_dir();
    let environment = environment(&root.join("project"), &root);
    let session_dir = root.join("sessions");
    create_session(&environment, &session_dir, "source-id");
    create_session(&environment, &session_dir, "existing-id");

    let result = Request::new(&environment)
        .open(
            &["--fork", "source-id", "--session-id", "existing-id"],
            &environment,
            &session_dir,
        )
        .await;

    assert_eq!(result.err(), Some(1));
}
