use std::{io, sync::Arc};

use pixy_core::{
    core::{output_guard::OutputGuard, session_environment::SessionEnvironment},
    main::{
        DELETED_CWD_MESSAGE,
        entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
        startup_cwd,
    },
    utils::shell::DetachedChildTracker,
};
use tempfile::TempDir;

use crate::runtime_support::{FakeProcess, MemorySink};

#[tokio::test]
async fn prints_an_actionable_error_and_exits_1_instead_of_throwing() {
    assert!(
        startup_cwd(Err(io::Error::from(io::ErrorKind::NotFound)))
            .unwrap()
            .is_none()
    );

    let dir = TempDir::new().unwrap();
    let deleted = dir.path().join("deleted");
    let agent = dir.path().join("agent");
    let environment = SessionEnvironment::new(&deleted, dir.path(), move |name| {
        (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
    });
    let sink = Arc::new(MemorySink::default());
    let outcome = run_entry(
        EntryRequest {
            argv: vec!["--no-extensions".into(), "--version".into()],
            environment,
            package_dir: dir.path().join("package"),
        },
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin: Box::new(|| Box::pin(async { None })),
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(|| Box::new(tokio::io::empty())),
        },
    )
    .await;

    let EntryOutcome::Exit(code) = outcome else {
        panic!("handed to the original");
    };
    assert_eq!(code, 1);
    assert!(
        sink.stderr().contains(DELETED_CWD_MESSAGE),
        "{}",
        sink.stderr()
    );
}

#[test]
fn rethrows_unrelated_cwd_errors() {
    let error = startup_cwd(Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "EACCES",
    )))
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(error.to_string(), "EACCES");
}
