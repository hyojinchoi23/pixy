#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
    thread,
};

use serde_json::{Value, json};

fn pixy_tool() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pixy"));
    command
        .arg("tool")
        .env_remove("PIXY_TOOL_SOCKET")
        .env_remove("PIXY_TOOL_CALL");
    command
}

#[test]
fn tool_client_reports_missing_bridge_and_invalid_arguments() {
    let output = pixy_tool().arg("--list").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("PIXY_TOOL_SOCKET is not set"));
    assert!(output.stdout.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("missing.sock");
    for (args, code, message) in [
        (&["--list", "read"][..], 2, "Usage: pixy tool"),
        (&["--describe"][..], 2, "Usage: pixy tool"),
        (&["read", "wrong"][..], 2, "Invalid JSON"),
        (&["read", "{}"][..], 1, "Tool bridge request failed"),
    ] {
        let output = pixy_tool()
            .env("PIXY_TOOL_SOCKET", &socket)
            .env("PIXY_TOOL_CALL", "call")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert!(String::from_utf8_lossy(&output.stderr).contains(message));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn tool_client_sends_requests_and_returns_the_servers_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tool.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        for (tool, args, reply) in [
            (
                "--list",
                Value::Null,
                json!({"ok":true,"text":"read {path} - Read a file.","error":null}),
            ),
            (
                "--describe",
                json!("read"),
                json!({"ok":true,"text":"Read a file. Full declaration.","error":null}),
            ),
            (
                "read",
                json!({"path":"note.txt"}),
                json!({"ok":true,"text":"note\n","error":null}),
            ),
            (
                "read",
                json!({"path":"missing.txt"}),
                json!({"ok":false,"text":"","error":"file missing"}),
            ),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"call":"call", "tool":tool, "args":args, "options":{"help":false, "pretty":false, "named":[]}})
            );
            writeln!(stream, "{reply}").unwrap();
        }
    });
    let run = |args: &[&str]| {
        let mut command = pixy_tool();
        command
            .env("PIXY_TOOL_SOCKET", &socket)
            .env("PIXY_TOOL_CALL", "call")
            .args(args);
        command
    };
    for (args, text) in [
        (&["--list"][..], "read {path} - Read a file.\n"),
        (
            &["--describe", "read"][..],
            "Read a file. Full declaration.\n",
        ),
        (&["read", r#"{"path":"note.txt"}"#][..], "note\n"),
    ] {
        let output = run(args).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, text.as_bytes());
        assert!(output.stderr.is_empty());
    }
    let mut child = run(&["read"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"path":"missing.txt"}"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, b"pixy tool: file missing\n");
    assert!(output.stdout.is_empty());
    server.join().unwrap();
}
