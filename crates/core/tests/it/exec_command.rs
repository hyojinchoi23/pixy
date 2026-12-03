#![cfg(unix)]

use std::time::Duration;

use pixy_core::core::{
    exec::{MAX_STRING_LENGTH, exec_command},
    extensions::{ExecOptions, ExecRequest, ExecResult},
    session_environment::SessionEnvironment,
};
use tokio_util::sync::CancellationToken;

fn environment(cwd: &std::path::Path) -> SessionEnvironment {
    SessionEnvironment::new(cwd, "/home", |name| {
        (name == "PATH").then(|| "/usr/bin:/bin".to_owned())
    })
}

async fn run(command: &str, args: &[&str], options: ExecOptions) -> Result<ExecResult, String> {
    let dir = tempfile::tempdir().unwrap();
    exec_command(
        &environment(dir.path()),
        ExecRequest {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            options,
        },
    )
    .await
}

async fn shell(script: &str, options: ExecOptions) -> ExecResult {
    run("sh", &["-c", script], options).await.unwrap()
}

fn capped(max_buffer: usize) -> ExecOptions {
    ExecOptions {
        max_buffer: Some(max_buffer),
        ..Default::default()
    }
}

#[tokio::test]
async fn reports_spawn_errors_in_stderr() {
    let result = run(
        "pixy-command-that-does-not-exist-11085",
        &[],
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.code, 1);
    assert!(!result.killed);
    assert!(!result.truncated);
    assert_eq!(result.stdout, "");
    assert!(result.stderr.contains("ENOENT"), "{}", result.stderr);
}

#[tokio::test]
async fn keeps_stderr_empty_when_a_command_exits_silently() {
    let result = shell("exit 1", Default::default()).await;
    assert_eq!(
        (result.stdout.as_str(), result.stderr.as_str(), result.code),
        ("", "", 1)
    );
    assert!(!result.killed && !result.truncated);
}

#[tokio::test]
async fn rejects_a_cap_above_the_string_limit_instead_of_attempting_execution() {
    let error = run(
        "pixy-command-that-does-not-exist-11360",
        &[],
        capped(MAX_STRING_LENGTH + 1),
    )
    .await
    .unwrap_err();
    assert!(
        error.starts_with("RangeError: maxBuffer must be"),
        "{error}"
    );
}

#[tokio::test]
async fn accepts_the_boundaries_of_the_cap() {
    for max_buffer in [0, MAX_STRING_LENGTH] {
        let result = shell(":", capped(max_buffer)).await;
        assert_eq!(
            (result.stdout.as_str(), result.stderr.as_str(), result.code),
            ("", "", 0)
        );
        assert!(!result.killed && !result.truncated);
    }
}

#[tokio::test]
async fn truncates_all_output_when_the_cap_is_zero() {
    let result = shell("printf x", capped(0)).await;
    assert_eq!((result.stdout.as_str(), result.stderr.as_str()), ("", ""));
    assert!(result.truncated && result.killed);
    assert_ne!(result.code, 0);
}

#[tokio::test]
async fn caps_combined_output_terminates_the_command_and_reports_truncation() {
    let result = shell(
        "printf '%0600d' 0 >&2; printf '%0600d' 0; while :; do printf '%01000d' 0; sleep 0.01; done",
        capped(1000),
    )
    .await;
    assert!(result.truncated && result.killed);
    assert_ne!(result.code, 0);
    assert_eq!(result.stdout.len() + result.stderr.len(), 1000);
}

async fn keeps_complete_characters(stream: &str, bytes: &str, max_buffer: usize, expected: &str) {
    let redirect = if stream == "stderr" { " >&2" } else { "" };
    let result = shell(&format!("printf '{bytes}'{redirect}"), capped(max_buffer)).await;
    let (kept, other) = if stream == "stderr" {
        (&result.stderr, &result.stdout)
    } else {
        (&result.stdout, &result.stderr)
    };
    assert_eq!(kept, expected);
    assert_eq!(other, "");
    assert!(result.truncated && result.killed);
    assert_ne!(result.code, 0);
    assert!(result.stdout.len() + result.stderr.len() <= max_buffer);
}

#[tokio::test]
async fn keeps_complete_utf8_characters_from_stdout_euro_capped_at_1_byte() {
    keeps_complete_characters("stdout", "\\342\\202\\254", 1, "").await;
}

#[tokio::test]
async fn keeps_complete_utf8_characters_from_stderr_euro_capped_at_1_byte() {
    keeps_complete_characters("stderr", "\\342\\202\\254", 1, "").await;
}

#[tokio::test]
async fn keeps_complete_utf8_characters_from_stdout_mixed_capped_at_5_bytes() {
    keeps_complete_characters(
        "stdout",
        "a\\342\\202\\254\\360\\237\\231\\202",
        5,
        "a\u{20ac}",
    )
    .await;
}

#[tokio::test]
async fn keeps_complete_utf8_characters_from_stderr_mixed_capped_at_5_bytes() {
    keeps_complete_characters(
        "stderr",
        "a\\342\\202\\254\\360\\237\\231\\202",
        5,
        "a\u{20ac}",
    )
    .await;
}

#[tokio::test]
async fn still_flushes_incomplete_utf8_at_normal_eof_when_output_was_not_truncated() {
    let result = shell("printf '\\342'; printf '\\360' >&2", Default::default()).await;
    assert_eq!(
        (result.stdout.as_str(), result.stderr.as_str(), result.code),
        ("\u{fffd}", "\u{fffd}", 0)
    );
    assert!(!result.killed && !result.truncated);
}

async fn discards_pending_bytes(stream: &str) {
    let (first, second) = if stream == "stdout" {
        ("", " >&2")
    } else {
        (" >&2", "")
    };
    let script = format!(
        "printf 'a\\342'{first}; sleep 0.3; printf '\\342'{second}; sleep 0.3; printf '\\202\\254'{first}; sleep 5"
    );
    let result = shell(&script, capped(3)).await;
    let (kept, other) = if stream == "stdout" {
        (&result.stdout, &result.stderr)
    } else {
        (&result.stderr, &result.stdout)
    };
    assert_eq!((kept.as_str(), other.as_str()), ("a", ""));
    assert!(result.truncated && result.killed);
    assert_ne!(result.code, 0);
}

#[tokio::test]
async fn discards_pending_stdout_utf8_bytes_when_either_stream_exceeds_the_cap() {
    discards_pending_bytes("stdout").await;
}

#[tokio::test]
async fn discards_pending_stderr_utf8_bytes_when_either_stream_exceeds_the_cap() {
    discards_pending_bytes("stderr").await;
}

#[tokio::test]
async fn leaves_output_up_to_the_cap_unchanged() {
    let result = shell("printf '%01000d' 0 | tr 0 a", capped(1000)).await;
    assert_eq!(result.stdout, "a".repeat(1000));
    assert_eq!((result.stderr.as_str(), result.code), ("", 0));
    assert!(!result.killed && !result.truncated);
}

#[tokio::test]
async fn returns_when_a_shells_child_keeps_writing_after_the_shell_is_terminated() {
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        shell("yes; echo done", capped(1000)),
    )
    .await
    .expect("returned in time");
    assert!(result.killed && result.truncated);
    assert_eq!(result.stdout, "y\n".repeat(500));
}

#[tokio::test]
async fn reports_128_plus_sigterm_for_a_timeout() {
    let result = run(
        "sleep",
        &["30"],
        ExecOptions {
            timeout: Some(Duration::from_millis(100)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.code, 143);
    assert!(result.killed && !result.truncated);
}

#[tokio::test]
async fn reports_128_plus_sigterm_for_an_abort() {
    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let result = run(
        "sleep",
        &["30"],
        ExecOptions {
            signal: Some(token),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.code, 143);
    assert!(result.killed && !result.truncated);
}

#[tokio::test]
async fn reports_128_plus_the_signal_number_for_a_command_killed_by_someone_else() {
    let result = shell("kill -KILL $$", Default::default()).await;
    assert_eq!(result.code, 137);
    assert!(!result.killed && !result.truncated);
}

#[tokio::test]
async fn force_kills_a_command_that_ignores_sigterm() {
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        shell(
            "trap '' TERM; printf xx; while :; do sleep 1; done",
            capped(1),
        ),
    )
    .await
    .expect("returned in time");
    assert_eq!(result.stdout, "x");
    assert!(result.killed && result.truncated);
    assert_ne!(result.code, 0);
}
