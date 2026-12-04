use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, mpsc},
    thread,
};

use pixy_core::{
    config::AppConfig,
    core::{output_guard::OutputGuard, session_environment::SessionEnvironment},
    main::entry::{
        EntryIo, EntryOutcome, EntryRequest, StdinReader, restore_session_file, run_entry,
        serve_session_dir,
    },
    utils::shell::DetachedChildTracker,
};
use pixy_identity::{ENV_STARTUP_BENCHMARK, EXTENSION_CODING_AGENT_MODULE};
use tempfile::TempDir;

use crate::runtime_support::{FakeProcess, MemorySink};

pub(crate) fn serve(reply: &'static str) -> (u16, mpsc::Receiver<String>) {
    let (sent, received) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = stream.read(&mut buffer).unwrap();
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request).into_owned();
            let Some(split) = text.find("\r\n\r\n") else {
                continue;
            };
            let length = text[..split]
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if request.len() >= split + 4 + length {
                let _ = sent.send(text[split + 4..].to_owned());
                break;
            }
        }
        let body = format!(
            "data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"{reply}\"}}}}]}}\n\n\
             data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}}}\n\n\
             data: [DONE]\n\n"
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    (port, received)
}

pub(crate) fn write_models(root: &Path, port: Option<u16>) {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    if let Some(port) = port {
        let models = serde_json::json!({"providers": {"mock": {
            "baseUrl": format!("http:{}127.0.0.1:{port}", "//"),
            "api": "openai-completions",
            "apiKey": "test-key",
            "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
        }}});
        fs::write(agent.join("models.json"), models.to_string()).unwrap();
    }
}

pub(crate) fn request(root: &Path, argv: &[&str], tty: bool) -> EntryRequest {
    request_with_env(root, argv, tty, &[])
}

fn request_with_env(
    root: &Path,
    argv: &[&str],
    tty: bool,
    extra: &[(&'static str, &str)],
) -> EntryRequest {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let agent = root.join("agent");
    let extra: Vec<(&'static str, String)> = extra
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .collect();
    let environment = SessionEnvironment::new(&project, root, move |name| {
        if name == "PIXY_CODING_AGENT_DIR" {
            return Some(agent.to_string_lossy().into_owned());
        }
        extra
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .with_tty(tty, tty);
    EntryRequest {
        argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
        environment,
        package_dir: root.join("package"),
    }
}

pub(crate) fn never_read() -> StdinReader {
    Box::new(|| Box::pin(async { panic!("stdin was read before the call was accepted") }))
}

pub(crate) struct Run {
    pub(crate) outcome: EntryOutcome,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

pub(crate) async fn run(request: EntryRequest, stdin: StdinReader) -> Run {
    let sink = Arc::new(MemorySink::default());
    let outcome = run_entry(
        request,
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin,
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(|| Box::new(tokio::io::empty())),
        },
    )
    .await;
    Run {
        outcome,
        stdout: sink.stdout(),
        stderr: sink.stderr(),
    }
}

#[tokio::test]
async fn reports_unsupported_and_invalid_calls_before_reading_stdin() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    for (argv, tty, expected) in [
        (
            &["--mode", "rpc", "@file.txt"][..],
            false,
            "@file arguments are not supported in RPC mode",
        ),
        (
            &["-p", "--fork", "nope", "hi"][..],
            false,
            "No session found matching 'nope'",
        ),
        (
            &["-p", "--resume", "hi"][..],
            false,
            "--resume needs the interactive session picker",
        ),
        (
            &["-p", "--session", "nope", "hi"][..],
            false,
            "No session found matching 'nope'",
        ),
        (
            &["-p", "--name", "  ", "hi"][..],
            false,
            "--name requires a non-empty value",
        ),
        (
            &["--no-session", "hi"][..],
            true,
            "Interactive mode is not supported yet",
        ),
        (
            &["--no-session", "--mode", "bogus"][..],
            false,
            "Invalid mode \"bogus\"",
        ),
        (
            &["--fork", "a", "--no-session", "-p", "x"][..],
            false,
            "--fork cannot be combined with --no-session",
        ),
        (
            &["--session-id", "a", "--continue", "-p", "x"][..],
            false,
            "--session-id cannot be combined with --continue",
        ),
    ] {
        let run = run(request(dir.path(), argv, tty), never_read()).await;
        assert_eq!(run.outcome, EntryOutcome::Exit(1), "{argv:?}");
        assert_eq!(run.stdout, "", "{argv:?}");
        assert!(run.stderr.contains(expected), "{argv:?}: {}", run.stderr);
    }
}

#[tokio::test]
async fn prints_version_and_help_without_a_model() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let version = run(request(dir.path(), &["--version"], false), never_read()).await;
    assert_eq!(version.outcome, EntryOutcome::Exit(0));
    assert_eq!(version.stdout.lines().count(), 1);
    let help = run(request(dir.path(), &["--help"], false), never_read()).await;
    assert_eq!(help.outcome, EntryOutcome::Exit(0));
    assert!(help.stdout.contains("Usage:"), "{}", help.stdout);
}

#[tokio::test]
async fn lists_the_models_with_configured_auth() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let run = run(
        request(dir.path(), &["--list-models", "mock"], false),
        never_read(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    let mut lines = run.stdout.lines();
    assert!(lines.next().unwrap().starts_with("provider"));
    assert!(
        lines.next().unwrap().starts_with("mock      mock-1"),
        "{}",
        run.stdout
    );
}

#[tokio::test]
async fn lists_models_in_provider_then_model_order() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("models.json"),
        serde_json::json!({"providers": {
            "minimax": {"models": [{"id": "order-probe-b", "name": "B"}]},
            "google": {"models": [
                {"id": "order-probe-z", "name": "Z"},
                {"id": "order-probe-a", "name": "A"}
            ]}
        }})
        .to_string(),
    )
    .unwrap();
    let run = run(
        request_with_env(
            dir.path(),
            &["--list-models", "order-probe"],
            false,
            &[
                ("GEMINI_API_KEY", "test-key"),
                ("MINIMAX_API_KEY", "test-key"),
            ],
        ),
        never_read(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0));
    assert_eq!(run.stderr, "");
    let rows: Vec<_> = run
        .stdout
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().take(2).collect::<Vec<_>>())
        .collect();
    assert_eq!(
        rows,
        [
            ["google", "order-probe-a"],
            ["google", "order-probe-z"],
            ["minimax", "order-probe-b"],
        ]
    );
}

#[tokio::test]
async fn reports_no_models_when_none_can_be_chosen() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let run = run(
        request(dir.path(), &["--no-session", "-p", "hi"], false),
        none_stdin(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(1));
    assert_eq!(run.stdout, "");
    let docs = dir.path().join("package").join("docs");
    let help = format!(
        "Use /login to log into a provider via OAuth or API key. See:\n  {}\n  {}",
        docs.join("providers.md").display(),
        docs.join("models.md").display()
    );
    assert_eq!(
        run.stderr,
        format!(
            "Warning: No models available. {help}\nNo API key found for the selected model.\n\n{help}\n"
        )
    );
}

#[tokio::test]
async fn refuses_the_startup_benchmark_outside_interactive_mode() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    for value in ["1", "true", "YES"] {
        let run = run(
            request_with_env(
                dir.path(),
                &["--model", "mock/mock-1", "-p", "hi"],
                false,
                &[(ENV_STARTUP_BENCHMARK, value)],
            ),
            none_stdin(),
        )
        .await;
        assert_eq!(run.outcome, EntryOutcome::Exit(1), "{value}");
        assert!(
            run.stderr.contains(&format!(
                "{ENV_STARTUP_BENCHMARK} only supports interactive mode"
            )),
            "{}",
            run.stderr
        );
    }
}

#[tokio::test]
async fn reads_at_file_arguments_into_the_prompt() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("ok");
    write_models(dir.path(), Some(port));
    fs::create_dir_all(dir.path().join("project")).unwrap();
    fs::write(dir.path().join("project").join("note.txt"), "file body").unwrap();
    let first = run(
        request(
            dir.path(),
            &[
                "--no-session",
                "--model",
                "mock/mock-1",
                "-p",
                "@note.txt",
                "go",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(first.outcome, EntryOutcome::Exit(0), "{}", first.stderr);
    let body = requests.recv().unwrap();
    assert!(body.contains("file body"), "{body}");
    let missing = run(
        request(
            dir.path(),
            &[
                "--no-session",
                "--model",
                "mock/mock-1",
                "-p",
                "@gone.txt",
                "go",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(missing.outcome, EntryOutcome::Exit(1));
    assert!(
        missing.stderr.contains("File not found"),
        "{}",
        missing.stderr
    );
}

#[tokio::test]
async fn fails_on_a_provider_without_a_model() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let run = run(
        request(
            dir.path(),
            &["--no-session", "--provider", "mock", "-p", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(1));
    assert!(
        run.stderr.contains("--provider requires --model"),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn prints_the_reply_and_sends_piped_stdin_with_the_prompt() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("hello");
    write_models(dir.path(), Some(port));
    let run = run(
        request(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "ask"],
            false,
        ),
        Box::new(|| Box::pin(async { Some("  piped\n".to_owned()) })),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0));
    assert_eq!(run.stdout, "hello\n");
    assert_eq!(run.stderr, "");
    let body = requests.recv().unwrap();
    assert!(body.contains("pipedask"), "{body}");
}

#[tokio::test]
async fn two_calls_in_one_process_keep_their_own_servers_and_output() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    write_models(first.path(), Some(serve("from first").0));
    write_models(second.path(), Some(serve("from second").0));
    let argv = ["--no-session", "--model", "mock/mock-1", "-p", "go"];
    let none = || -> StdinReader { Box::new(|| Box::pin(async { None })) };
    let (one, two) = tokio::join!(
        run(request(first.path(), &argv, false), none()),
        run(request(second.path(), &argv, false), none()),
    );
    assert_eq!(one.stdout, "from first\n");
    assert_eq!(two.stdout, "from second\n");
}

fn session_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.join("agent").join("sessions")];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

pub(crate) fn none_stdin() -> StdinReader {
    Box::new(|| Box::pin(async { None }))
}

#[tokio::test]
async fn keeps_the_conversation_in_a_session_file_that_continue_reopens() {
    let dir = TempDir::new().unwrap();
    let (first_port, first_requests) = serve("first reply");
    write_models(dir.path(), Some(first_port));
    let first = run(
        request(dir.path(), &["--model", "mock/mock-1", "-p", "one"], false),
        none_stdin(),
    )
    .await;
    assert_eq!(first.outcome, EntryOutcome::Exit(0));
    assert_eq!(first.stdout, "first reply\n");
    first_requests.recv().unwrap();
    let files = session_files(dir.path());
    assert_eq!(files.len(), 1);
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("first reply")
    );

    let (second_port, second_requests) = serve("second reply");
    write_models(dir.path(), Some(second_port));
    let second = run(
        request(
            dir.path(),
            &["--model", "mock/mock-1", "--continue", "-p", "two"],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(second.outcome, EntryOutcome::Exit(0));
    assert_eq!(second.stdout, "second reply\n");
    let body = second_requests.recv().unwrap();
    assert!(
        body.contains("first reply") && body.contains("two"),
        "{body}"
    );
    assert_eq!(session_files(dir.path()), files);
    let session = fs::read_to_string(&files[0]).unwrap();
    assert!(session.contains("second reply"), "{session}");
}

#[tokio::test]
async fn opens_a_session_by_path_and_by_id_prefix() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("first reply");
    write_models(dir.path(), Some(port));
    run(
        request(dir.path(), &["--model", "mock/mock-1", "-p", "one"], false),
        none_stdin(),
    )
    .await;
    let file = session_files(dir.path()).remove(0);
    let header: serde_json::Value =
        serde_json::from_str(fs::read_to_string(&file).unwrap().lines().next().unwrap()).unwrap();
    let id = header["id"].as_str().unwrap().to_owned();

    for reference in [file.to_string_lossy().into_owned(), id[..8].to_owned()] {
        let (port, requests) = serve("again");
        write_models(dir.path(), Some(port));
        let run = run(
            request(
                dir.path(),
                &[
                    "--model",
                    "mock/mock-1",
                    "--session",
                    &reference,
                    "-p",
                    "two",
                ],
                false,
            ),
            none_stdin(),
        )
        .await;
        assert_eq!(run.outcome, EntryOutcome::Exit(0), "{reference}");
        let body = requests.recv().unwrap();
        assert!(body.contains("first reply"), "{reference}: {body}");
    }
    assert_eq!(session_files(dir.path()).len(), 1);
}

#[tokio::test]
async fn writes_nothing_to_disk_with_no_session_and_names_a_persistent_one() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("reply");
    write_models(dir.path(), Some(port));
    run(
        request(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "x"],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert!(session_files(dir.path()).is_empty());

    let (port, _requests) = serve("reply");
    write_models(dir.path(), Some(port));
    run(
        request(
            dir.path(),
            &["--model", "mock/mock-1", "--name", "  my name ", "-p", "x"],
            false,
        ),
        none_stdin(),
    )
    .await;
    let files = session_files(dir.path());
    assert_eq!(files.len(), 1);
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("\"name\":\"my name\"")
    );
}

#[tokio::test]
async fn stores_sessions_in_the_session_dir_flag() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("reply");
    write_models(dir.path(), Some(port));
    let custom = dir.path().join("custom");

    run(
        request(
            dir.path(),
            &[
                "--model",
                "mock/mock-1",
                "--session-dir",
                custom.to_str().unwrap(),
                "-p",
                "x",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert!(session_files(dir.path()).is_empty());
    assert_eq!(fs::read_dir(&custom).unwrap().count(), 1);
}

#[tokio::test]
async fn stores_sessions_in_the_app_specific_environment_directory() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let custom = dir.path().join("custom");
    let source = dir.path().join("source.jsonl");
    let mut request = request_with_env(
        dir.path(),
        &[
            "--offline",
            "--mode",
            "rpc",
            "--model",
            "mock/mock-1",
            "--fork",
            source.to_str().unwrap(),
        ],
        false,
        &[
            ("ACME_CODING_AGENT_SESSION_DIR", "~/custom"),
            ("PIXY_CODING_AGENT_SESSION_DIR", "~/default"),
        ],
    );
    request.environment = request
        .environment
        .with_app_config(AppConfig::from_package_json(r#"{"pixyConfig":{"name":"acme"}}"#).unwrap())
        .with_agent_dir(dir.path().join("agent"));
    fs::write(&source, session_header(request.environment.cwd())).unwrap();

    assert_eq!(
        serve_session_dir(&request.environment).unwrap().as_deref(),
        Some(custom.as_path())
    );
    let run = run(request, never_read()).await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    assert_eq!(fs::read_dir(&custom).unwrap().count(), 1);
    assert!(!dir.path().join("default").exists());
}

#[tokio::test]
async fn serves_rpc_mode_without_reading_stdin() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let sink = Arc::new(MemorySink::default());
    let outcome = run_entry(
        request(
            dir.path(),
            &["--mode", "rpc", "--model", "mock/mock-1"],
            false,
        ),
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin: never_read(),
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(|| {
                Box::new(&b"{\"id\":\"1\",\"type\":\"get_state\"}\n{\"id\":\"2\",\"type\":\"get_session_stats\"}\n"[..])
            }),
        },
    )
    .await;

    assert_eq!(outcome, EntryOutcome::Exit(0));
    let stdout = sink.stdout();
    let responses: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses[0]["command"], "get_state");
    assert_eq!(responses[0]["data"]["model"]["id"], "mock-1");
    assert_eq!(responses[0]["data"]["messageCount"], 0);
    assert_eq!(responses[1]["command"], "get_session_stats");
    assert_eq!(sink.stderr(), "");
}

pub(crate) fn session_header(cwd: &Path) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "session",
            "version": 3,
            "id": "11111111-2222-4333-8444-555555555555",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "cwd": cwd.to_string_lossy(),
        })
    )
}

async fn rpc_responses(
    request: EntryRequest,
    commands: Vec<serde_json::Value>,
) -> Vec<serde_json::Value> {
    use tokio::io::AsyncWriteExt;

    let sink = Arc::new(MemorySink::default());
    let (mut writer, reader) = tokio::io::duplex(1 << 20);
    let feeder = {
        let sink = sink.clone();
        async move {
            for (index, command) in commands.iter().enumerate() {
                writer
                    .write_all(format!("{command}\n").as_bytes())
                    .await
                    .unwrap();
                for _ in 0..500 {
                    if sink.stdout().lines().count() > index {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
            drop(writer);
        }
    };
    let entry = run_entry(
        request,
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin: never_read(),
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(move || Box::new(reader)),
        },
    );
    let (outcome, ()) = tokio::join!(entry, feeder);
    assert_eq!(outcome, EntryOutcome::Exit(0), "{}", sink.stderr());
    sink.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn does_not_trust_the_project_of_a_session_an_rpc_switch_opens() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let other = dir.path().join("other");
    let config = other.join(pixy_core::config::CONFIG_DIR_NAME);
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("settings.json"), "{\"steeringMode\":\"all\"}").unwrap();
    let session = dir.path().join("other-session.jsonl");
    fs::write(&session, session_header(&other)).unwrap();
    let input = vec![
        serde_json::json!({"id": "1", "type": "switch_session", "sessionPath": session}),
        serde_json::json!({"id": "2", "type": "get_state"}),
    ];

    let responses = rpc_responses(
        request(
            dir.path(),
            &["--mode", "rpc", "--model", "mock/mock-1"],
            false,
        ),
        input,
    )
    .await;

    assert_eq!(responses.len(), 2, "{responses:?}");
    assert_eq!(responses[0]["success"], true, "{}", responses[0]);
    assert_eq!(responses[1]["data"]["steeringMode"], "one-at-a-time");
}

#[tokio::test]
async fn trusts_a_switched_project_that_the_trust_store_remembers() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let other = dir.path().join("other");
    let config = other.join(pixy_core::config::CONFIG_DIR_NAME);
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("settings.json"), "{\"steeringMode\":\"all\"}").unwrap();
    fs::write(
        dir.path().join("agent").join("trust.json"),
        serde_json::json!({pixy_core::utils::paths::canonicalize_path(&other).to_string_lossy(): true}).to_string(),
    )
    .unwrap();
    let session = dir.path().join("other-session.jsonl");
    fs::write(&session, session_header(&other)).unwrap();
    let input = vec![
        serde_json::json!({"id": "1", "type": "switch_session", "sessionPath": session}),
        serde_json::json!({"id": "2", "type": "get_state"}),
    ];

    let responses = rpc_responses(
        request(
            dir.path(),
            &["--mode", "rpc", "--model", "mock/mock-1"],
            false,
        ),
        input,
    )
    .await;

    assert_eq!(responses[1]["data"]["steeringMode"], "all");
}

#[tokio::test]
async fn runs_a_user_extension_file_that_hooks_the_agent_in_the_pixy_host() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("hello");
    write_models(dir.path(), Some(port));
    let extensions = dir.path().join("agent").join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("hook.ts"),
        "export default function(pixy: any) {\n  pixy.on(\"input\", async (event: { text: string }) => ({ action: \"transform\", text: event.text + \" (hooked)\" }));\n}",
    )
    .unwrap();

    let run = run(
        request(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    let body = requests.recv().unwrap();
    assert!(body.contains("hi (hooked)"), "{body}");
}

#[tokio::test]
async fn runs_an_extension_given_with_dash_e_in_the_pixy_host() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("hello");
    write_models(dir.path(), Some(port));
    let extension = dir.path().join("explicit.ts");
    fs::write(
        &extension,
        "export default function(pixy: any) {\n  pixy.on(\"input\", async (event: { text: string }) => ({ action: \"transform\", text: event.text + \" (explicit)\" }));\n}",
    )
    .unwrap();
    let path = extension.to_string_lossy().into_owned();
    let run = run(
        request(
            dir.path(),
            &[
                "--no-session",
                "-e",
                &path,
                "--model",
                "mock/mock-1",
                "-p",
                "hi",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    let body = requests.recv().unwrap();
    assert!(body.contains("hi (explicit)"), "{body}");
}

#[tokio::test]
async fn reports_a_missing_dash_e_extension_without_delegating() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let missing = dir.path().join("missing.ts").to_string_lossy().into_owned();
    let run = run(
        request(
            dir.path(),
            &[
                "--no-session",
                "-e",
                &missing,
                "--model",
                "mock/mock-1",
                "-p",
                "hi",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(1));
    assert!(
        run.stderr.contains("Extension path does not exist"),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn continues_with_the_session_when_an_extension_package_only_warns() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("hello");
    write_models(dir.path(), Some(port));
    let package = dir.path().join("pkg");
    fs::create_dir_all(package.join("extensions")).unwrap();
    fs::write(
        package.join("package.json"),
        serde_json::json!({"dependencies": {(EXTENSION_CODING_AGENT_MODULE): "1.0.0"}}).to_string(),
    )
    .unwrap();
    fs::write(
        package.join("extensions/ext.ts"),
        "export default function(pixy: any) {\n  pixy.on(\"input\", async (event: { text: string }) => ({ action: \"transform\", text: event.text + \" (packaged)\" }));\n}",
    )
    .unwrap();
    fs::write(
        dir.path().join("agent").join("settings.json"),
        serde_json::json!({"packages": [package.to_string_lossy()]}).to_string(),
    )
    .unwrap();
    let run = run(
        request(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    assert!(
        run.stderr.contains("Warning: Extension package"),
        "{}",
        run.stderr
    );
    let body = requests.recv().unwrap();
    assert!(body.contains("hi (packaged)"), "{body}");
}

#[tokio::test]
async fn reports_a_failing_user_extension_file_and_exits_without_delegating() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let extensions = dir.path().join("agent").join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("broken.ts"),
        "import fs from \"node:fs\";\nexport default function() { void fs; }",
    )
    .unwrap();

    let run = run(
        request(dir.path(), &["--model", "mock/mock-1", "-p", "hi"], false),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(1));
    assert_eq!(run.stdout, "");
    assert!(
        run.stderr.contains("Failed to load extension"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("Node module \"node:fs\" is not supported"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .ends_with("Hint: Start without extensions using \"pixy -ne\".\n"),
        "{}",
        run.stderr
    );
}

#[test]
fn keeps_what_another_process_appends_to_the_session_file_when_it_hands_the_call_over() {
    let dir = TempDir::new().unwrap();
    let session = dir.path().join("existing.jsonl");
    let snapshot =
        "{\"type\":\"session\",\"id\":\"s1\"}\n{\"type\":\"message\",\"id\":\"a1b2c3d4\"}\n";
    let own = "{\"type\":\"thinking_level_change\",\"id\":\"4946038e\"}\n";
    let foreign = "{\"type\":\"message\",\"id\":\"f0f0f0f0\"}\n";
    let own_ids: std::collections::HashSet<String> =
        ["s1", "a1b2c3d4", "4946038e"].map(str::to_owned).into();

    let content = format!("{snapshot}{own}{foreign}");
    fs::write(&session, &content).unwrap();
    restore_session_file(&session, Some(snapshot.as_bytes()), &own_ids);
    assert_eq!(fs::read_to_string(&session).unwrap(), content);

    let content = format!("{snapshot}{foreign}{own}");
    fs::write(&session, &content).unwrap();
    restore_session_file(&session, Some(snapshot.as_bytes()), &own_ids);
    assert_eq!(fs::read_to_string(&session).unwrap(), content);

    fs::write(&session, format!("{snapshot}{own}")).unwrap();
    restore_session_file(&session, Some(snapshot.as_bytes()), &own_ids);
    assert_eq!(fs::read_to_string(&session).unwrap(), snapshot);

    fs::write(&session, format!("{own}{foreign}")).unwrap();
    restore_session_file(&session, None, &own_ids);
    assert!(session.exists());
}

fn tunnel_proxy() -> (u16, mpsc::Receiver<String>) {
    use std::net::TcpStream;

    let (sent, received) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        while let Ok((mut client, _)) = listener.accept() {
            let mut buffer = [0_u8; 2048];
            let read = client.read(&mut buffer).unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let line = text.lines().next().unwrap_or("").to_owned();
            let target = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            let _ = sent.send(line);
            let Ok(mut upstream) = TcpStream::connect(&target) else {
                continue;
            };
            let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            let (mut client_read, mut upstream_write) =
                (client.try_clone().unwrap(), upstream.try_clone().unwrap());
            thread::spawn(move || {
                let _ = std::io::copy(&mut client_read, &mut upstream_write);
            });
            let _ = std::io::copy(&mut upstream, &mut client);
        }
    });
    (port, received)
}

fn write_global_settings(root: &Path, settings: serde_json::Value) {
    fs::write(
        root.join("agent").join("settings.json"),
        settings.to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn sends_requests_through_the_global_http_proxy() {
    let dir = TempDir::new().unwrap();
    let (origin_port, requests) = serve("via proxy");
    let (proxy_port, proxied) = tunnel_proxy();
    write_models(dir.path(), Some(origin_port));
    write_global_settings(
        dir.path(),
        serde_json::json!({"httpProxy": format!("http:{}127.0.0.1:{proxy_port}", "//")}),
    );

    let run = run(
        request(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0));
    assert_eq!(run.stdout, "via proxy\n");
    assert!(requests.recv().unwrap().contains("hi"));
    assert_eq!(
        proxied.recv().unwrap(),
        format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1")
    );
}

#[tokio::test]
async fn lets_each_session_environment_pick_its_own_proxy() {
    let first = TempDir::new().unwrap();
    let second = TempDir::new().unwrap();
    let (first_origin, _) = serve("first origin");
    let (second_origin, _) = serve("second origin");
    let (first_proxy, first_seen) = tunnel_proxy();
    let (second_proxy, second_seen) = tunnel_proxy();
    write_models(first.path(), Some(first_origin));
    write_models(second.path(), Some(second_origin));
    let argv = ["--no-session", "--model", "mock/mock-1", "-p", "go"];
    let first_url = format!("http:{}127.0.0.1:{first_proxy}", "//");
    let second_url = format!("http:{}127.0.0.1:{second_proxy}", "//");

    let (one, two) = tokio::join!(
        run(
            request_with_env(first.path(), &argv, false, &[("HTTP_PROXY", &first_url)]),
            none_stdin()
        ),
        run(
            request_with_env(second.path(), &argv, false, &[("http_proxy", &second_url)]),
            none_stdin()
        ),
    );

    assert_eq!(one.stdout, "first origin\n");
    assert_eq!(two.stdout, "second origin\n");
    assert_eq!(
        first_seen.recv().unwrap(),
        format!("CONNECT 127.0.0.1:{first_origin} HTTP/1.1")
    );
    assert_eq!(
        second_seen.recv().unwrap(),
        format!("CONNECT 127.0.0.1:{second_origin} HTTP/1.1")
    );
}

#[tokio::test]
async fn skips_the_proxy_for_hosts_named_in_no_proxy() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("direct");
    write_models(dir.path(), Some(port));
    write_global_settings(
        dir.path(),
        serde_json::json!({"httpProxy": format!("http:{}127.0.0.1:1", "//")}),
    );

    let run = run(
        request_with_env(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "hi"],
            false,
            &[("NO_PROXY", "localhost,127.0.0.1")],
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0));
    assert_eq!(run.stdout, "direct\n");
    assert!(requests.recv().unwrap().contains("hi"));
}

#[tokio::test]
async fn skips_an_empty_session_dir_flag_and_environment_value() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("reply");
    write_models(dir.path(), Some(port));
    let stored = dir.path().join("stored");
    fs::write(
        dir.path().join("agent").join("settings.json"),
        serde_json::json!({"sessionDir": stored.to_string_lossy()}).to_string(),
    )
    .unwrap();

    let run = run(
        request_with_env(
            dir.path(),
            &["--model", "mock/mock-1", "--session-dir", "", "-p", "x"],
            false,
            &[("PIXY_CODING_AGENT_SESSION_DIR", "")],
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0));
    assert_eq!(fs::read_dir(&stored).unwrap().count(), 1);
}

#[tokio::test]
async fn switches_the_rpc_session_into_a_project_with_extensions() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let other = dir.path().join("other");
    let extensions = other
        .join(pixy_core::config::CONFIG_DIR_NAME)
        .join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(extensions.join("hook.ts"), "export default function() {}").unwrap();
    fs::write(
        dir.path().join("agent").join("trust.json"),
        serde_json::json!({pixy_core::utils::paths::canonicalize_path(&other).to_string_lossy(): true}).to_string(),
    )
    .unwrap();
    let session = dir.path().join("other-session.jsonl");
    fs::write(&session, session_header(&other)).unwrap();
    let input = vec![
        serde_json::json!({"id": "1", "type": "switch_session", "sessionPath": session}),
        serde_json::json!({"id": "2", "type": "get_state"}),
    ];

    let responses = rpc_responses(
        request(
            dir.path(),
            &["--mode", "rpc", "--model", "mock/mock-1"],
            false,
        ),
        input,
    )
    .await;

    assert_eq!(responses.len(), 2, "{responses:?}");
    assert_eq!(responses[0]["success"], true, "{}", responses[0]);
    assert_eq!(responses[1]["success"], true, "{}", responses[1]);
    assert_eq!(responses[1]["data"]["model"]["id"], "mock-1");
}

fn write_session_in(project: &Path, file: &Path) {
    fs::create_dir_all(project).unwrap();
    fs::write(file, session_header(project)).unwrap();
}

#[tokio::test]
async fn keeps_a_relative_agent_dir_tied_to_the_first_working_folder() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("from relative agent dir");
    let project = dir.path().join("project");
    let agent = project.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models = serde_json::json!({"providers": {"mock": {
        "baseUrl": format!("http:{}127.0.0.1:{port}", "//"),
        "api": "openai-completions",
        "apiKey": "test-key",
        "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
    let other = dir.path().join("other");
    let session = dir.path().join("other-session.jsonl");
    write_session_in(&other, &session);
    let environment = SessionEnvironment::new(&project, dir.path(), |name| {
        (name == "PIXY_CODING_AGENT_DIR").then(|| "agent".to_owned())
    })
    .with_tty(false, false);

    let run = run(
        EntryRequest {
            argv: [
                "--session",
                session.to_str().unwrap(),
                "--model",
                "mock/mock-1",
                "-p",
                "go",
            ]
            .map(str::to_owned)
            .to_vec(),
            environment,
            package_dir: dir.path().join("package"),
        },
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    assert_eq!(run.stdout, "from relative agent dir\n");
}

#[tokio::test]
async fn reads_at_files_from_the_folder_the_command_ran_in() {
    let dir = TempDir::new().unwrap();
    let (port, requests) = serve("ok");
    write_models(dir.path(), Some(port));
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("note.txt"), "from the start folder").unwrap();
    let other = dir.path().join("other");
    let session = dir.path().join("other-session.jsonl");
    write_session_in(&other, &session);
    fs::write(other.join("note.txt"), "from the session folder").unwrap();

    let run = run(
        request(
            dir.path(),
            &[
                "--session",
                session.to_str().unwrap(),
                "--model",
                "mock/mock-1",
                "-p",
                "@note.txt",
                "go",
            ],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    let body = requests.recv().unwrap();
    assert!(body.contains("from the start folder"), "{body}");
    assert!(!body.contains("from the session folder"), "{body}");
}

#[tokio::test]
async fn refreshes_model_catalogs_through_the_global_http_proxy() {
    let dir = TempDir::new().unwrap();
    let (proxy_port, proxied) = tunnel_proxy();
    write_models(dir.path(), None);
    fs::write(
        dir.path().join("agent").join("auth.json"),
        r#"{"anthropic": {"type": "api_key", "key": "test-key"}}"#,
    )
    .unwrap();
    write_global_settings(
        dir.path(),
        serde_json::json!({"httpProxy": format!("http:{}127.0.0.1:{proxy_port}", "//")}),
    );

    let run = run(
        request(dir.path(), &["update", "--models"], false),
        never_read(),
    )
    .await;

    let connects: Vec<String> = proxied.try_iter().collect();
    assert!(
        connects.iter().any(|line| line.starts_with("CONNECT ")),
        "{connects:?} {} {}",
        run.stdout,
        run.stderr
    );
}

#[tokio::test]
async fn reports_a_broken_extra_ca_file_to_the_session_stderr() {
    let dir = TempDir::new().unwrap();
    let (port, _requests) = serve("ok");
    write_models(dir.path(), Some(port));
    let broken = dir.path().join("broken.pem");
    fs::write(&broken, "not a certificate").unwrap();
    let broken_path = broken.to_string_lossy().into_owned();

    let run = run(
        request_with_env(
            dir.path(),
            &["--no-session", "--model", "mock/mock-1", "-p", "hi"],
            false,
            &[("NODE_EXTRA_CA_CERTS", &broken_path)],
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Exit(0), "{}", run.stderr);
    assert_eq!(
        run.stderr
            .matches(&format!(
                "Warning: Ignoring extra certs from `{broken_path}`, load failed: no certificates found"
            ))
            .count(),
        1,
        "{}",
        run.stderr
    );
}
