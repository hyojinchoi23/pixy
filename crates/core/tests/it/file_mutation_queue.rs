use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use pixy_core::core::tools::{
    EditToolOptions, ToolName, ToolsOptions, WriteToolOptions, create_tool_definition,
    edit::{EditOperations, LocalEditOperations},
    file_mutation_queue::FileMutationQueue,
    path_utils::FileFuture,
    write::{LocalWriteOperations, WriteOperations},
};
use serde_json::json;
use tempfile::TempDir;
use tokio::{sync::Notify, time::sleep};
use tokio_util::sync::CancellationToken;

use crate::tool_support::{ToolHarness, run_tool};

async fn delay(millis: u64) {
    sleep(Duration::from_millis(millis)).await;
}

async fn resolves_within(notify: &Notify, millis: u64) -> bool {
    tokio::time::timeout(Duration::from_millis(millis), notify.notified())
        .await
        .is_ok()
}

#[tokio::test]
async fn serializes_operations_for_the_same_file() {
    let queue = FileMutationQueue::new();
    let order = Arc::new(Mutex::new(Vec::new()));
    let path = PathBuf::from("/tmp/file-mutation-queue-same");

    let first = queue.run(&path, {
        let order = order.clone();
        async move {
            order.lock().push("first:start");
            delay(30).await;
            order.lock().push("first:end");
        }
    });
    let second = queue.run(&path, {
        let order = order.clone();
        async move {
            order.lock().push("second:start");
            order.lock().push("second:end");
        }
    });
    let (first, second) = tokio::join!(first, second);
    first.unwrap();
    second.unwrap();

    assert_eq!(
        *order.lock(),
        ["first:start", "first:end", "second:start", "second:end"]
    );
}

#[tokio::test]
async fn allows_different_files_to_proceed_in_parallel() {
    let queue = FileMutationQueue::new();
    let order = Arc::new(Mutex::new(Vec::new()));

    let run = |name: &'static str, path: &'static str| {
        let order = order.clone();
        let queue = queue.clone();
        async move {
            queue
                .run(&PathBuf::from(path), async {
                    order.lock().push(format!("{name}:start"));
                    delay(30).await;
                    order.lock().push(format!("{name}:end"));
                })
                .await
                .unwrap();
        }
    };
    tokio::join!(
        run("a", "/tmp/file-mutation-queue-a"),
        run("b", "/tmp/file-mutation-queue-b")
    );

    let order = order.lock();
    let index = |label: &str| order.iter().position(|entry| entry == label).unwrap();
    assert!(index("a:start") < index("a:end"));
    assert!(index("b:start") < index("b:end"));
    assert!(index("b:start") < index("a:end"));
}

#[cfg(unix)]
#[tokio::test]
async fn uses_the_same_queue_for_symlink_aliases() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target.txt");
    let alias = dir.path().join("alias.txt");
    std::fs::write(&target, "hello\n").unwrap();
    std::os::unix::fs::symlink(&target, &alias).unwrap();

    let queue = FileMutationQueue::new();
    let order = Arc::new(Mutex::new(Vec::new()));
    let first = queue.run(&target, {
        let order = order.clone();
        async move {
            order.lock().push("target:start");
            delay(30).await;
            order.lock().push("target:end");
        }
    });
    let second = queue.run(&alias, {
        let order = order.clone();
        async move {
            order.lock().push("alias:start");
            order.lock().push("alias:end");
        }
    });
    let (first, second) = tokio::join!(first, second);
    first.unwrap();
    second.unwrap();

    assert_eq!(
        *order.lock(),
        ["target:start", "target:end", "alias:start", "alias:end"]
    );
}

struct SlowEditOperations;

impl EditOperations for SlowEditOperations {
    fn read_file<'a>(&'a self, path: &'a std::path::Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let buffer = LocalEditOperations.read_file(path).await?;
            delay(30).await;
            Ok(buffer)
        })
    }

    fn write_file<'a>(&'a self, path: &'a std::path::Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            delay(30).await;
            LocalEditOperations.write_file(path, content).await
        })
    }

    fn access<'a>(&'a self, path: &'a std::path::Path) -> FileFuture<'a, ()> {
        LocalEditOperations.access(path)
    }
}

struct SlowWriteOperations;

impl WriteOperations for SlowWriteOperations {
    fn write_file<'a>(&'a self, path: &'a std::path::Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            delay(10).await;
            LocalWriteOperations.write_file(path, content).await
        })
    }

    fn mkdir<'a>(&'a self, _dir: &'a std::path::Path) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn preserves_both_parallel_edits_on_the_same_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("parallel-edit.txt");
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_tool_definition(
        ToolName::Edit,
        &ToolsOptions {
            edit: Some(EditToolOptions {
                operations: Some(Arc::new(SlowEditOperations)),
                file_mutation_queue: None,
            }),
            ..ToolsOptions::default()
        },
    ));
    let path = file.to_string_lossy().into_owned();

    let (first, second) = tokio::join!(
        run_tool(
            &tool,
            json!({"path": path, "edits": [{"oldText": "alpha", "newText": "ALPHA"}]}),
            None
        ),
        run_tool(
            &tool,
            json!({"path": path, "edits": [{"oldText": "beta", "newText": "BETA"}]}),
            None
        ),
    );
    first.unwrap();
    second.unwrap();

    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "ALPHA\nBETA\ngamma\n"
    );
}

#[tokio::test]
async fn shares_the_queue_between_edit_and_write() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("mixed.txt");
    std::fs::write(&file, "original\n").unwrap();
    let harness = ToolHarness::new(dir.path());
    let options = ToolsOptions {
        edit: Some(EditToolOptions {
            operations: Some(Arc::new(SlowEditOperations)),
            file_mutation_queue: None,
        }),
        write: Some(WriteToolOptions {
            operations: Some(Arc::new(SlowWriteOperations)),
            file_mutation_queue: None,
        }),
        ..ToolsOptions::default()
    };
    let edit = harness.tool(create_tool_definition(ToolName::Edit, &options));
    let write = harness.tool(create_tool_definition(ToolName::Write, &options));
    let path = file.to_string_lossy().into_owned();

    let edit_run = run_tool(
        &edit,
        json!({"path": path, "edits": [{"oldText": "original", "newText": "edited"}]}),
        None,
    );
    let write_run = async {
        delay(5).await;
        run_tool(
            &write,
            json!({"path": path, "content": "replacement\n"}),
            None,
        )
        .await
    };
    let (edited, written) = tokio::join!(edit_run, write_run);
    edited.unwrap();
    written.unwrap();

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "replacement\n");
}

struct GatedWrite {
    first_started: Notify,
    finish_first: Notify,
    second_started: Notify,
    first_settled: AtomicBool,
}

impl WriteOperations for GatedWrite {
    fn write_file<'a>(&'a self, path: &'a std::path::Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            if content == "first\n" {
                self.first_started.notify_one();
                self.finish_first.notified().await;
                LocalWriteOperations.write_file(path, content).await?;
                self.first_settled.store(true, Ordering::SeqCst);
                return Ok(());
            }
            if content == "second\n" {
                assert!(self.first_settled.load(Ordering::SeqCst));
                self.second_started.notify_one();
            }
            LocalWriteOperations.write_file(path, content).await
        })
    }

    fn mkdir<'a>(&'a self, _dir: &'a std::path::Path) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn keeps_the_write_queue_locked_while_an_aborted_write_is_still_in_flight() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("abort-write.txt");
    let operations = Arc::new(GatedWrite {
        first_started: Notify::new(),
        finish_first: Notify::new(),
        second_started: Notify::new(),
        first_settled: AtomicBool::new(false),
    });
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_tool_definition(
        ToolName::Write,
        &ToolsOptions {
            write: Some(WriteToolOptions {
                operations: Some(operations.clone()),
                file_mutation_queue: None,
            }),
            ..ToolsOptions::default()
        },
    ));
    let path = file.to_string_lossy().into_owned();

    let controller = CancellationToken::new();
    let first = tokio::spawn((tool.execute)(execution(
        json!({"path": path, "content": "first\n"}),
        Some(controller.clone()),
    )));
    operations.first_started.notified().await;
    controller.cancel();

    let second = tokio::spawn((tool.execute)(execution(
        json!({"path": path, "content": "second\n"}),
        None,
    )));
    assert!(!resolves_within(&operations.second_started, 20).await);

    operations.finish_first.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.unwrap_err().to_string(), "Operation aborted");
    second.await.unwrap().unwrap();

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "second\n");
}

struct GatedEdit {
    first_started: Notify,
    finish_first: Notify,
    second_started: Notify,
    first_settled: AtomicBool,
}

impl EditOperations for GatedEdit {
    fn read_file<'a>(&'a self, path: &'a std::path::Path) -> FileFuture<'a, Vec<u8>> {
        LocalEditOperations.read_file(path)
    }

    fn write_file<'a>(&'a self, path: &'a std::path::Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            if content == "ALPHA\nbeta\n" {
                self.first_started.notify_one();
                self.finish_first.notified().await;
                LocalEditOperations.write_file(path, content).await?;
                self.first_settled.store(true, Ordering::SeqCst);
                return Ok(());
            }
            if content == "ALPHA\nBETA\n" || content == "alpha\nBETA\n" {
                assert!(self.first_settled.load(Ordering::SeqCst));
                self.second_started.notify_one();
            }
            LocalEditOperations.write_file(path, content).await
        })
    }

    fn access<'a>(&'a self, path: &'a std::path::Path) -> FileFuture<'a, ()> {
        LocalEditOperations.access(path)
    }
}

#[tokio::test]
async fn keeps_the_edit_queue_locked_while_an_aborted_edit_write_is_still_in_flight() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("abort-edit.txt");
    std::fs::write(&file, "alpha\nbeta\n").unwrap();
    let operations = Arc::new(GatedEdit {
        first_started: Notify::new(),
        finish_first: Notify::new(),
        second_started: Notify::new(),
        first_settled: AtomicBool::new(false),
    });
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_tool_definition(
        ToolName::Edit,
        &ToolsOptions {
            edit: Some(EditToolOptions {
                operations: Some(operations.clone()),
                file_mutation_queue: None,
            }),
            ..ToolsOptions::default()
        },
    ));
    let path = file.to_string_lossy().into_owned();

    let controller = CancellationToken::new();
    let first = tokio::spawn((tool.execute)(execution(
        json!({"path": path, "edits": [{"oldText": "alpha", "newText": "ALPHA"}]}),
        Some(controller.clone()),
    )));
    operations.first_started.notified().await;
    controller.cancel();

    let second = tokio::spawn((tool.execute)(execution(
        json!({"path": path, "edits": [{"oldText": "beta", "newText": "BETA"}]}),
        None,
    )));
    assert!(!resolves_within(&operations.second_started, 20).await);

    operations.finish_first.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.unwrap_err().to_string(), "Operation aborted");
    second.await.unwrap().unwrap();

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "ALPHA\nBETA\n");
}

fn execution(
    args: serde_json::Value,
    signal: Option<CancellationToken>,
) -> pixy_agent::types::ToolExecution {
    pixy_agent::types::ToolExecution {
        tool_call_id: "test-call".to_owned(),
        args,
        signal,
        on_update: Arc::new(|_| {}),
    }
}
