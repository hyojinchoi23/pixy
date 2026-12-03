use std::{path::Path, sync::Arc};

use pixy_core::core::{
    bash_executor::{BashExecutorOptions, BashResult, execute_bash_with_operations},
    messages::bash_execution_to_text,
    tools::bash::{BashExecError, ExecOutcome, create_local_bash_operations},
};
use regex::Regex;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::bash_support::{FaultyFileSystem, Sandbox, environment, numbers, printing, scripted};

fn message_text(command: &str, result: &BashResult) -> String {
    bash_execution_to_text(&json!({
        "role": "bashExecution",
        "command": command,
        "output": result.output,
        "exitCode": result.exit_code,
        "cancelled": result.cancelled,
        "truncated": result.truncated,
        "fullOutputPath": result.full_output_path,
        "fullOutputError": result.full_output_error,
        "timestamp": 0,
    }))
}

async fn reports_discarded_chunks(cancelled: bool) {
    let sandbox = Sandbox::new();
    let pad =
        |text: &str, width: usize, fill: &str| format!("{text}{}", fill.repeat(width - text.len()));
    let first = pad("error: missing build dependency\n", 64 * 1024, "x");
    let last = pad("remaining build output\n", 44 * 1024, "y");
    let controller = CancellationToken::new();
    let token = controller.clone();
    let (first_chunk, last_chunk) = (first.clone(), last.clone());
    let operations = scripted(Box::new(move |options| {
        (options.on_data)(first_chunk.as_bytes());
        (options.on_data)(last_chunk.as_bytes());
        if cancelled {
            token.cancel();
            return Err(BashExecError::Aborted);
        }
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let result = execute_bash_with_operations(
        &sandbox.environment(),
        "cat build.log",
        &sandbox.cwd,
        &*operations,
        BashExecutorOptions {
            signal: Some(controller),
            ..BashExecutorOptions::default()
        },
    )
    .await
    .unwrap();
    let path = result.full_output_path.clone().expect("full output path");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{first}{last}")
    );
    assert_eq!(result.cancelled, cancelled);
    assert_eq!(result.output, last);
    assert!(result.truncated);
    assert!(
        message_text("cat build.log", &result)
            .contains(&format!("[Output truncated. Full output: {path}]"))
    );
}

#[tokio::test]
async fn reports_discarded_chunks_when_cancelled_false() {
    reports_discarded_chunks(false).await;
}

#[tokio::test]
async fn reports_discarded_chunks_when_cancelled_true() {
    reports_discarded_chunks(true).await;
}

#[tokio::test]
async fn does_not_mark_short_output_as_truncated() {
    let sandbox = Sandbox::new();
    let operations = printing("done\n".into(), 0);
    let result = execute_bash_with_operations(
        &sandbox.environment(),
        "echo done",
        &sandbox.cwd,
        &*operations,
        BashExecutorOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.output, "done\n");
    assert!(!result.truncated);
    assert_eq!(result.full_output_path, None);
}

#[tokio::test]
async fn should_preserve_execute_bash_sanitization_when_using_local_bash_operations() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None);
    let result = execute_bash_with_operations(
        &sandbox.environment(),
        "printf '\\033[31mred\\033[0m\\r\\n'",
        &sandbox.cwd,
        &operations,
        BashExecutorOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(result.output, "red\n");
}

#[tokio::test]
async fn execute_bash_should_persist_full_output_when_truncation_happens_by_line_count_only() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None);
    let result = execute_bash_with_operations(
        &sandbox.environment(),
        "seq 3000",
        &sandbox.cwd,
        &operations,
        BashExecutorOptions::default(),
    )
    .await
    .unwrap();
    assert!(result.truncated);
    let path = result.full_output_path.expect("full output path");
    let full_output = std::fs::read_to_string(path).unwrap();
    assert!(full_output.contains("1\n2\n3"));
    assert!(full_output.contains("2998\n2999\n3000"));
}

async fn keeps_the_tail_when_the_temp_file_fails(failure: &str) {
    let sandbox = Sandbox::new();
    let operations = printing(numbers(3000), 0);
    let faulty = Arc::new(FaultyFileSystem::new());
    let (environment, options, code) = if failure == "open" {
        let missing = sandbox.temp.path().join("missing");
        (
            environment(&sandbox.cwd, &missing),
            BashExecutorOptions::default(),
            "ENOENT",
        )
    } else {
        (
            sandbox.environment(),
            BashExecutorOptions {
                output_file_system: Some(faulty.clone()),
                ..BashExecutorOptions::default()
            },
            "ENOSPC",
        )
    };
    let result = execute_bash_with_operations(
        &environment,
        "seq 3000",
        &sandbox.cwd,
        &*operations,
        options,
    )
    .await
    .unwrap();
    assert!(result.truncated);
    assert_eq!(result.full_output_path, None);
    assert!(result.full_output_error.as_deref().unwrap().contains(code));
    assert!(
        Regex::new(r"\n2999\n3000\n?$")
            .unwrap()
            .is_match(&result.output)
    );
    for path in faulty.created.lock().unwrap().iter() {
        assert!(!path.exists());
    }
    let text = message_text("seq 3000", &result);
    assert!(
        Regex::new(&format!(
            r"\[Output truncated\. Could not save the full output: .*{code}.*\]$"
        ))
        .unwrap()
        .is_match(&text),
        "{text}"
    );
}

#[tokio::test]
async fn keeps_the_output_tail_when_the_temp_file_open_fails() {
    keeps_the_tail_when_the_temp_file_fails("open").await;
}

#[tokio::test]
async fn keeps_the_output_tail_when_the_temp_file_write_fails() {
    keeps_the_tail_when_the_temp_file_fails("write").await;
}

#[tokio::test]
async fn reports_no_failure_for_output_that_is_not_truncated() {
    let sandbox = Sandbox::new();
    let missing = sandbox.temp.path().join("missing");
    let colored = format!("{}done\n", "\x1b[31m\x1b[0m".repeat(7000));
    let operations = printing(colored, 0);
    let result = execute_bash_with_operations(
        &environment(&sandbox.cwd, &missing),
        "build",
        Path::new(&sandbox.cwd),
        &*operations,
        BashExecutorOptions::default(),
    )
    .await
    .unwrap();
    assert!(!result.truncated);
    assert_eq!(result.full_output_error, None);
}

#[tokio::test]
async fn decides_the_result_when_the_command_ends_not_after_the_file_is_closed() {
    let sandbox = Sandbox::new();
    let controller = CancellationToken::new();
    let token = controller.clone();
    let long = numbers(300_000);
    let long_output = long.clone();
    let operations = scripted(Box::new(move |options| {
        (options.on_data)(long_output.as_bytes());
        let late = options.on_data.clone();
        let abort = token.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            abort.cancel();
            late(b"late output\n");
        });
        Ok(ExecOutcome { exit_code: Some(7) })
    }));
    let result = execute_bash_with_operations(
        &sandbox.environment(),
        "seq 300000",
        &sandbox.cwd,
        &*operations,
        BashExecutorOptions {
            signal: Some(controller),
            ..BashExecutorOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.exit_code, Some(7));
    assert!(!result.cancelled);
    assert!(result.truncated);
    assert!(!result.output.contains("late output"));
    assert_eq!(
        std::fs::read_to_string(result.full_output_path.unwrap()).unwrap(),
        long
    );
}

#[test]
fn still_says_the_output_is_truncated_without_a_file() {
    let text = bash_execution_to_text(&json!({
        "role": "bashExecution",
        "command": "x",
        "output": "tail",
        "exitCode": 0,
        "cancelled": false,
        "truncated": true,
        "timestamp": 0,
    }));
    assert!(text.ends_with("[Output truncated]"), "{text}");
}
