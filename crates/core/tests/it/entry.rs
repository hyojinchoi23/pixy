use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, mpsc},
    thread,
};

use pixy_core::{
    core::{output_guard::OutputGuard, session_environment::SessionEnvironment},
    main::entry::{
        EntryIo, EntryOutcome, EntryRequest, StdinReader, restore_session_file, run_entry,
    },
    utils::shell::DetachedChildTracker,
};
use tempfile::TempDir;

use crate::runtime_support::{FakeProcess, MemorySink};

fn serve(reply: &'static str) -> (u16, mpsc::Receiver<String>) {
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

fn write_models(root: &Path, port: Option<u16>) {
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

fn request(root: &Path, argv: &[&str], tty: bool) -> EntryRequest {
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

fn never_read() -> StdinReader {
    Box::new(|| Box::pin(async { panic!("stdin was read before the call was accepted") }))
}

struct Run {
    outcome: EntryOutcome,
    stdout: String,
    stderr: String,
}

async fn run(request: EntryRequest, stdin: StdinReader) -> Run {
    let sink = Arc::new(MemorySink::default());
    let outcome = run_entry(
        request,
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin,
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
async fn declines_calls_it_does_not_handle_before_reading_stdin() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    for (argv, tty) in [
        (&["--mode", "rpc", "--session", "abc"][..], false),
        (&["--mode", "rpc", "--fork", "abc"][..], false),
        (&["--mode", "rpc", "--resume"][..], false),
        (&["--mode", "rpc", "@file.txt"][..], false),
        (&["--mode", "rpc", "--no-session", "--offline"][..], false),
        (&["--no-session", "-p", "hi", "--extension", "x"][..], false),
        (&["-p", "--session", "abc", "hi"][..], false),
        (&["-p", "--session-id", "abc", "hi"][..], false),
        (&["-p", "--fork", "abc", "hi"][..], false),
        (&["-p", "--resume", "hi"][..], false),
        (&["-p", "--name", "  ", "hi"][..], false),
        (&["--no-session", "-p", "--name", "  ", "hi"][..], false),
        (&["--no-session", "--help"][..], false),
        (&["--no-session", "hi"][..], true),
        (&["--no-session", "--mode", "bogus"][..], false),
    ] {
        let run = run(request(dir.path(), argv, tty), never_read()).await;
        assert_eq!(run.outcome, EntryOutcome::Original, "{argv:?}");
        assert_eq!(
            (run.stdout.as_str(), run.stderr.as_str()),
            ("", ""),
            "{argv:?}"
        );
    }
}

#[tokio::test]
async fn declines_when_no_model_can_be_chosen_before_reading_stdin() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let run = run(
        request(dir.path(), &["--no-session", "-p", "hi"], false),
        never_read(),
    )
    .await;
    assert_eq!(run.outcome, EntryOutcome::Original);
    assert_eq!((run.stdout.as_str(), run.stderr.as_str()), ("", ""));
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

fn none_stdin() -> StdinReader {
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

fn session_header(cwd: &Path) -> String {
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
async fn declines_when_a_user_extension_file_needs_the_original() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    let extensions = dir.path().join("agent").join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(extensions.join("hook.ts"), "export default function() {}").unwrap();

    let run = run(
        request(dir.path(), &["--model", "mock/mock-1", "-p", "hi"], false),
        never_read(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Original);
    assert_eq!(run.stdout, "");
}

#[tokio::test]
async fn leaves_the_session_file_untouched_when_it_hands_the_call_to_the_original() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let session = dir.path().join("existing.jsonl");
    let header = format!(
        "{}{}\n{}\n",
        session_header(&project),
        serde_json::json!({
            "type": "message",
            "id": "a1b2c3d4",
            "parentId": null,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": {"role": "user", "content": "hi", "timestamp": 1},
        }),
        serde_json::json!({
            "type": "thinking_level_change",
            "id": "e5f6a7b8",
            "parentId": "a1b2c3d4",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "thinkingLevel": "off",
        })
    );
    fs::write(&session, &header).unwrap();

    let run = run(
        request(
            dir.path(),
            &[
                "--session",
                session.to_str().unwrap(),
                "--name",
                "fresh name",
                "-p",
                "hi",
            ],
            false,
        ),
        never_read(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Original);
    assert_eq!(fs::read_to_string(&session).unwrap(), header);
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

#[tokio::test]
async fn cuts_off_only_its_own_appended_entries_when_it_hands_the_call_over() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let session = dir.path().join("existing.jsonl");
    let original = format!(
        "{}{}\n",
        session_header(&project),
        serde_json::json!({
            "type": "message",
            "id": "a1b2c3d4",
            "parentId": null,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": {"role": "user", "content": "hi", "timestamp": 1},
        })
    );
    fs::write(&session, &original).unwrap();

    let run = run(
        request(
            dir.path(),
            &["--session", session.to_str().unwrap(), "-p", "hi"],
            false,
        ),
        never_read(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Original);
    assert_eq!(fs::read_to_string(&session).unwrap(), original);
}

#[tokio::test]
async fn declines_when_the_startup_benchmark_flag_is_set() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));

    for value in ["1", "true", "YES"] {
        let run = run(
            request_with_env(
                dir.path(),
                &["--model", "mock/mock-1", "-p", "hi"],
                false,
                &[("PI_STARTUP_BENCHMARK", value)],
            ),
            never_read(),
        )
        .await;
        assert_eq!(run.outcome, EntryOutcome::Original, "{value}");
    }
}

#[tokio::test]
async fn declines_when_the_global_settings_name_an_http_proxy() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), Some(1));
    fs::write(
        dir.path().join("agent").join("settings.json"),
        "{\"httpProxy\":\"http://proxy.invalid:3128\"}",
    )
    .unwrap();

    let run = run(
        request(dir.path(), &["--model", "mock/mock-1", "-p", "hi"], false),
        never_read(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Original);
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
async fn keeps_the_current_session_when_an_rpc_switch_needs_the_original() {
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
    assert_eq!(responses[0]["success"], false, "{}", responses[0]);
    assert_eq!(responses[1]["success"], true, "{}", responses[1]);
    assert_eq!(responses[1]["data"]["model"]["id"], "mock-1");
}

#[tokio::test]
async fn leaves_a_session_without_a_thinking_entry_untouched_when_it_hands_over() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path(), None);
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let session = dir.path().join("existing.jsonl");
    let content = format!(
        "{}{}\n",
        session_header(&project),
        serde_json::json!({
            "type": "message",
            "id": "a1b2c3d4",
            "parentId": null,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": {"role": "user", "content": "hi", "timestamp": 1},
        }),
    );
    fs::write(&session, &content).unwrap();

    let run = run(
        request(
            dir.path(),
            &["--session", session.to_str().unwrap(), "-p", "hi"],
            false,
        ),
        never_read(),
    )
    .await;

    assert_eq!(run.outcome, EntryOutcome::Original);
    assert_eq!(fs::read_to_string(&session).unwrap(), content);
}
