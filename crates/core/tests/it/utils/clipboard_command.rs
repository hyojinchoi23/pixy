use std::time::Duration;

use pixy_core::utils::{
    clipboard_command::{ClipboardCommandOptions, run_clipboard_command},
    platform::HostPlatform,
};

async fn run(command: &str, args: &[&str], options: &ClipboardCommandOptions) -> Option<Vec<u8>> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    run_clipboard_command(HostPlatform::current(), command, &args, options).await
}

#[tokio::test]
async fn preserves_binary_output_and_distinguishes_empty_success_from_failure() {
    let options = ClipboardCommandOptions::default();
    assert_eq!(
        run("sh", &["-c", "printf '\\000\\377\\n'"], &options).await,
        Some(vec![0, 255, 10])
    );
    assert_eq!(run("sh", &["-c", ""], &options).await, Some(Vec::new()));
    assert_eq!(run("sh", &["-c", "exit 1"], &options).await, None);
    assert_eq!(
        run("pi-clipboard-command-does-not-exist", &[], &options).await,
        None
    );
}

#[tokio::test]
async fn sends_unicode_input_to_clipboard_writers() {
    let options = ClipboardCommandOptions {
        input: Some("café 日本語".into()),
        ..ClipboardCommandOptions::default()
    };
    let script = "[ \"$(cat)\" = 'café 日本語' ]";
    assert_eq!(run("sh", &["-c", script], &options).await, Some(Vec::new()));
}

#[tokio::test]
async fn times_out_without_blocking_the_event_loop() {
    let ticks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = ticks.clone();
    let ticker = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let options = ClipboardCommandOptions::with_timeout(200);
    assert_eq!(run("sh", &["-c", "sleep 5"], &options).await, None);
    ticker.abort();
    assert!(ticks.load(std::sync::atomic::Ordering::SeqCst) > 5);
}

#[cfg(unix)]
#[tokio::test]
async fn runs_commands_outside_the_parent_process_group() {
    let options = ClipboardCommandOptions::default();
    let child = run("sh", &["-c", "ps -o pgid= -p $$"], &options)
        .await
        .unwrap();
    let own = run(
        "ps",
        &["-o", "pgid=", "-p", &std::process::id().to_string()],
        &options,
    )
    .await
    .unwrap();
    let child = String::from_utf8(child).unwrap().trim().to_owned();
    let own = String::from_utf8(own).unwrap().trim().to_owned();
    assert!(child.chars().all(|ch| ch.is_ascii_digit()) && !child.is_empty());
    assert!(own.chars().all(|ch| ch.is_ascii_digit()) && !own.is_empty());
    assert_ne!(child, own);
}

#[tokio::test]
async fn runs_commands_from_the_filesystem_root() {
    let options = ClipboardCommandOptions::default();
    let (cwd, expected) = if cfg!(windows) {
        let cwd = run("cmd", &["/C", "cd"], &options).await.unwrap();
        let root = std::path::absolute("/").unwrap();
        (cwd, root.to_string_lossy().into_owned())
    } else {
        (run("pwd", &[], &options).await.unwrap(), "/".to_owned())
    };
    assert_eq!(String::from_utf8(cwd).unwrap().trim(), expected);
}

#[tokio::test]
async fn rejects_output_above_the_buffer_limit() {
    let options = ClipboardCommandOptions {
        max_buffer_bytes: Some(16),
        ..ClipboardCommandOptions::default()
    };
    assert_eq!(
        run("head", &["-c", "1024", "/dev/zero"], &options).await,
        None
    );
}
