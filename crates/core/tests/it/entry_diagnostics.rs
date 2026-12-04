use std::{fs, path::Path, sync::Arc};

use pixy_core::{
    core::output_guard::OutputGuard,
    main::entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
    utils::shell::DetachedChildTracker,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

use crate::{
    entry::{none_stdin, request, run, session_header},
    runtime_support::{FakeProcess, MemorySink},
};

fn count(text: &str, search: &str) -> usize {
    text.matches(search).count()
}

fn write_agent(root: &Path, models: Value, settings: Option<Value>) {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
    if let Some(settings) = settings {
        fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
    }
}

fn invalid_models_json(root: &Path) {
    write_agent(
        root,
        json!({"providers": {"local": {
            "baseUrl": "http://127.0.0.1:9/v1", "api": "openai-completions", "apiKey": "test",
            "models": [{"id": "local-model", "contextWindow": "32000"}],
        }}}),
        None,
    );
}

fn fake_model_agent(root: &Path, settings: Value) {
    write_agent(
        root,
        json!({"providers": {"fake": {
            "baseUrl": "http://127.0.0.1:9/v1", "api": "openai-completions", "apiKey": "test",
            "models": [{"id": "fake-model"}],
        }}}),
        Some(settings),
    );
}

async fn rpc_run(request: EntryRequest, commands: Vec<Value>, until: &str) -> (String, String) {
    let sink = Arc::new(MemorySink::default());
    let (mut writer, reader) = tokio::io::duplex(1 << 20);
    let feeder = {
        let sink = sink.clone();
        let until = until.to_owned();
        async move {
            for command in &commands {
                writer
                    .write_all(format!("{command}\n").as_bytes())
                    .await
                    .unwrap();
                for _ in 0..500 {
                    if sink.stdout().contains(&until) {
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
            stdin: none_stdin(),
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(move || Box::new(reader)),
        },
    );
    let (outcome, ()) = tokio::join!(entry, feeder);
    assert_eq!(outcome, EntryOutcome::Exit(0), "{}", sink.stderr());
    (sink.stdout(), sink.stderr())
}

#[tokio::test]
async fn is_written_to_stderr_once_in_print_mode() {
    let dir = TempDir::new().unwrap();
    invalid_models_json(dir.path());

    let result = run(
        request(
            dir.path(),
            &["-p", "--model", "local/local-model", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(
        count(&result.stderr, "Warning: models.json error:"),
        1,
        "{}",
        result.stderr
    );
    assert_eq!(
        count(&result.stderr, "providers.local.models.0.contextWindow"),
        1
    );
}

#[tokio::test]
async fn is_written_to_stderr_once_in_json_mode() {
    let dir = TempDir::new().unwrap();
    invalid_models_json(dir.path());

    let result = run(
        request(
            dir.path(),
            &["--mode", "json", "--model", "local/local-model", "hi"],
            false,
        ),
        none_stdin(),
    )
    .await;

    assert_eq!(
        count(&result.stderr, "Warning: models.json error:"),
        1,
        "{}",
        result.stderr
    );
    assert!(!result.stdout.contains("models.json error"));
}

#[tokio::test]
async fn is_written_to_stderr_once_in_rpc_mode() {
    let dir = TempDir::new().unwrap();
    invalid_models_json(dir.path());

    let (stdout, stderr) = rpc_run(
        request(dir.path(), &["--mode", "rpc", "--no-session"], false),
        vec![json!({"id": "1", "type": "get_state"})],
        "\"command\":\"get_state\"",
    )
    .await;

    assert_eq!(count(&stderr, "Warning: models.json error:"), 1, "{stderr}");
    assert!(!stdout.contains("models.json error"));
}

#[tokio::test]
async fn is_written_to_stderr_once_by_list_models() {
    let dir = TempDir::new().unwrap();
    invalid_models_json(dir.path());

    let result = run(request(dir.path(), &["--list-models"], false), none_stdin()).await;

    assert_eq!(
        count(&result.stderr, "Warning: models.json error:"),
        1,
        "{}",
        result.stderr
    );
    assert_eq!(count(&result.stderr, "contextWindow"), 1);
}

#[tokio::test]
async fn model_fallback_message_is_written_to_stderr_in_rpc_mode_when_switch_session_falls_back() {
    assert_model_fallback_in_rpc("openai-completions", "gone", "missing-model").await;
}

#[tokio::test]
async fn restores_the_default_model_and_warns_for_an_unknown_assistant_record() {
    assert_model_fallback_in_rpc("unknown", "unknown", "unknown").await;
}

async fn assert_model_fallback_in_rpc(api: &str, provider: &str, model: &str) {
    let dir = TempDir::new().unwrap();
    fake_model_agent(
        dir.path(),
        json!({"defaultProvider": "fake", "defaultModel": "fake-model"}),
    );
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let session = dir.path().join("sessions").join("missing-model.jsonl");
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    let usage = json!({"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}});
    let entries = [
        json!({"type": "message", "id": "aaaaaaa1", "parentId": null,
            "timestamp": "2026-01-01T00:00:01.000Z",
            "message": {"role": "user", "content": "hello", "timestamp": 1}}),
        json!({"type": "message", "id": "aaaaaaa2", "parentId": "aaaaaaa1",
            "timestamp": "2026-01-01T00:00:02.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}],
                "api": api, "provider": provider, "model": model,
                "usage": usage, "stopReason": "stop", "timestamp": 2}}),
    ];
    let mut text = session_header(&project);
    for entry in entries {
        text.push_str(&format!("{entry}\n"));
    }
    fs::write(&session, text).unwrap();

    let (stdout, stderr) = rpc_run(
        request(dir.path(), &["--mode", "rpc", "--no-session"], false),
        vec![
            json!({"id": "1", "type": "switch_session", "sessionPath": session}),
            json!({"id": "2", "type": "get_state"}),
        ],
        "\"command\":\"switch_session\"",
    )
    .await;

    assert!(
        stderr.lines().any(|line| line
            == format!(
                "Warning: Could not restore model {provider}/{model}. Using fake/fake-model"
            )),
        "{stderr}"
    );
    assert!(!stdout.contains("Could not restore model"));
    let state = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["command"] == "get_state")
        .expect("get_state response");
    assert_eq!(state["data"]["model"]["provider"], "fake");
    assert_eq!(state["data"]["model"]["id"], "fake-model");
}

#[tokio::test]
async fn reports_unmatched_enabled_models_patterns_once_at_startup_not_again_on_new_session() {
    let dir = TempDir::new().unwrap();
    fake_model_agent(
        dir.path(),
        json!({"defaultProvider": "fake", "defaultModel": "fake-model",
            "enabledModels": ["fake/fake-model", "github-copilot/missing-model"]}),
    );

    let (_, stderr) = rpc_run(
        request(dir.path(), &["--mode", "rpc", "--no-session"], false),
        vec![json!({"id": "1", "type": "new_session"})],
        "\"command\":\"new_session\"",
    )
    .await;

    assert_eq!(
        count(
            &stderr,
            "No models match pattern \"github-copilot/missing-model\""
        ),
        1,
        "{stderr}"
    );
}

#[tokio::test]
async fn prints_a_friendly_error_and_preserves_non_session_file_content() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("agent")).unwrap();
    let session = dir.path().join("not-a-session.log");
    let original = "{\"type\":\"event\",\"data\":\"not a session\"}\n";
    fs::write(&session, original).unwrap();
    let session_arg = session.to_string_lossy().into_owned();

    let result = run(
        request(dir.path(), &["--session", &session_arg, "-p", "hi"], false),
        none_stdin(),
    )
    .await;

    assert_eq!(result.outcome, EntryOutcome::Exit(1), "{}", result.stderr);
    assert!(
        result.stderr.contains(&format!(
            "Error: Session file is not a valid pixy session: {session_arg}"
        )),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("SessionManager.open"));
    assert!(!result.stderr.contains("at "));
    assert_eq!(fs::read_to_string(&session).unwrap(), original);
}
