use std::{fs, path::Path, sync::Arc, time::Duration};

use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message},
    types::Message,
};
use serde_json::{Value, json};

use crate::{
    rpc_support::{RpcRun, eventually},
    runtime_support::{RuntimeSetup, create_runtime_fixture, text_step},
    session_support::llm_text,
};

async fn started(steps: Vec<FauxResponseStep>) -> RpcRun {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    fixture.faux.set_responses(steps);
    let run = RpcRun::start(fixture);
    run.started().await;
    run
}

async fn started_for_compaction(steps: Vec<FauxResponseStep>) -> RpcRun {
    let fixture = create_runtime_fixture(RuntimeSetup::default()).await;
    fixture.faux.set_responses(steps);
    fixture
        .runtime
        .session()
        .settings_manager()
        .lock()
        .apply_overrides(
            json!({"compaction": {"keepRecentTokens": 1}})
                .as_object()
                .unwrap(),
        );
    let run = RpcRun::start(fixture);
    run.started().await;
    run
}

async fn prompt_and_wait(run: &mut RpcRun, message: &str) {
    let settled = run.count_type("agent_settled");
    let data = run
        .data(json!({"type": "prompt", "message": message}))
        .await;
    assert_eq!(data["disposition"], "started");
    eventually("the agent to settle", || {
        run.count_type("agent_settled") > settled
    })
    .await;
}

async fn session_file(run: &mut RpcRun) -> String {
    let state = run.data(json!({"type": "get_state"})).await;
    let file = state["sessionFile"]
        .as_str()
        .expect("session file")
        .to_owned();
    assert!(Path::new(&file).exists());
    file
}

async fn session_entries(run: &mut RpcRun) -> Vec<Value> {
    let file = session_file(run).await;
    fs::read_to_string(file)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn of_type<'a>(entries: &'a [Value], kind: &str) -> Vec<&'a Value> {
    entries
        .iter()
        .filter(|entry| entry["type"] == kind)
        .collect()
}

#[tokio::test]
async fn should_get_state() {
    let mut run = started(vec![]).await;

    let state = run.data(json!({"type": "get_state"})).await;

    assert_eq!(state["model"]["provider"], "faux");
    assert_eq!(state["model"]["id"], "faux-1");
    assert_eq!(state["isStreaming"], false);
    assert_eq!(state["messageCount"], 0);
}

#[tokio::test]
async fn should_save_messages_to_session_file() {
    let mut run = started(vec![text_step("hello")]).await;

    prompt_and_wait(&mut run, "Reply with just the word 'hello'").await;

    let message_ends = run
        .records()
        .iter()
        .filter(|record| record["type"] == "message_end")
        .count();
    assert!(message_ends >= 2);
    let entries = session_entries(&mut run).await;
    assert_eq!(entries[0]["type"], "session");
    let messages = of_type(&entries, "message");
    assert!(messages.len() >= 2);
    let roles: Vec<&str> = messages
        .iter()
        .map(|entry| entry["message"]["role"].as_str().unwrap())
        .collect();
    assert!(roles.contains(&"user"));
    assert!(roles.contains(&"assistant"));
    let file = session_file(&mut run).await;
    let siblings = fs::read_dir(Path::new(&file).parent().unwrap())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".jsonl")
        })
        .count();
    assert_eq!(siblings, 1);
}

#[tokio::test]
async fn should_handle_manual_compaction() {
    let mut run = started_for_compaction(vec![
        text_step("hello"),
        text_step("again"),
        text_step("Summary of the chat"),
        text_step("Summary of the prefix"),
    ])
    .await;
    prompt_and_wait(&mut run, "Say hello").await;
    prompt_and_wait(&mut run, "Say it again").await;

    let result = run.data(json!({"type": "compact"})).await;

    assert!(result["summary"].is_string());
    assert!(result["tokensBefore"].as_i64().unwrap() > 0);
    let entries = session_entries(&mut run).await;
    let compactions = of_type(&entries, "compaction");
    assert_eq!(compactions.len(), 1);
    assert!(compactions[0]["summary"].is_string());
}

#[tokio::test]
async fn should_execute_bash_command() {
    let mut run = started(vec![]).await;

    let result = run
        .data(json!({"type": "bash", "command": "echo hello"}))
        .await;

    assert_eq!(result["output"].as_str().unwrap().trim(), "hello");
    assert_eq!(result["exitCode"], 0);
    assert_eq!(result["cancelled"], false);
}

#[tokio::test]
async fn should_add_bash_output_to_context() {
    let mut run = started(vec![text_step("hi")]).await;
    prompt_and_wait(&mut run, "Say hi").await;

    run.data(json!({"type": "bash", "command": "echo test-unique-1"}))
        .await;

    let entries = session_entries(&mut run).await;
    let bash: Vec<&Value> = of_type(&entries, "message")
        .into_iter()
        .filter(|entry| entry["message"]["role"] == "bashExecution")
        .collect();
    assert_eq!(bash.len(), 1);
    assert!(
        bash[0]["message"]["output"]
            .as_str()
            .unwrap()
            .contains("test-unique-1")
    );
}

#[tokio::test]
async fn should_include_bash_output_in_llm_context() {
    let answer = FauxResponseStep::Factory(Arc::new(|request| {
        Box::pin(async move {
            let seen = request.context.messages.iter().any(|message| {
                matches!(message, Message::User(_)) && llm_text(message).contains("unique-77")
            });
            Ok(faux_assistant_message(
                if seen { "unique-77" } else { "missing" },
                FauxAssistantMessageOptions::default(),
            ))
        })
    }));
    let mut run = started(vec![answer]).await;
    run.data(json!({"type": "bash", "command": "echo unique-77"}))
        .await;

    prompt_and_wait(
        &mut run,
        "What was the exact output of the echo command I just ran?",
    )
    .await;

    let assistant = run
        .records()
        .into_iter()
        .find(|record| record["type"] == "message_end" && record["message"]["role"] == "assistant")
        .unwrap();
    assert!(
        assistant["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unique-77")
    );
}

#[tokio::test]
async fn should_set_and_get_thinking_level() {
    let mut run = started(vec![]).await;

    run.data(json!({"type": "set_thinking_level", "level": "high"}))
        .await;

    let state = run.data(json!({"type": "get_state"})).await;
    assert_eq!(state["thinkingLevel"], "high");
}

#[tokio::test]
async fn should_cycle_thinking_level() {
    let mut run = started(vec![]).await;
    let initial = run.data(json!({"type": "get_state"})).await["thinkingLevel"].clone();

    let result = run.data(json!({"type": "cycle_thinking_level"})).await;

    assert_ne!(result["level"], initial);
    let state = run.data(json!({"type": "get_state"})).await;
    assert_eq!(state["thinkingLevel"], result["level"]);
}

#[tokio::test]
async fn should_get_available_thinking_levels() {
    let mut run = started(vec![]).await;

    let levels = run
        .data(json!({"type": "get_available_thinking_levels"}))
        .await["levels"]
        .clone();

    let levels = levels.as_array().unwrap().clone();
    assert!(!levels.is_empty());
    let state = run.data(json!({"type": "get_state"})).await;
    assert!(levels.contains(&state["thinkingLevel"]));
    let cycled = run.data(json!({"type": "cycle_thinking_level"})).await;
    assert!(levels.contains(&cycled["level"]));
    if levels.len() > 1 {
        assert_ne!(cycled["level"], state["thinkingLevel"]);
    }
}

#[tokio::test]
async fn should_get_available_models() {
    let mut run = started(vec![]).await;

    let models = run.data(json!({"type": "get_available_models"})).await["models"].clone();

    let models = models.as_array().unwrap();
    assert!(!models.is_empty());
    for model in models {
        assert!(model["provider"].is_string());
        assert!(model["id"].is_string());
        assert!(model["contextWindow"].as_i64().unwrap() > 0);
        assert!(model["reasoning"].is_boolean());
    }
}

#[tokio::test]
async fn should_get_session_stats() {
    let mut run = started(vec![text_step("hi")]).await;
    prompt_and_wait(&mut run, "Hello").await;

    let stats = run.data(json!({"type": "get_session_stats"})).await;

    assert!(stats["sessionFile"].is_string());
    assert!(stats["sessionId"].is_string());
    assert!(stats["userMessages"].as_i64().unwrap() >= 1);
    assert!(stats["assistantMessages"].as_i64().unwrap() >= 1);
}

#[tokio::test]
async fn should_create_new_session() {
    let mut run = started(vec![text_step("hi")]).await;
    prompt_and_wait(&mut run, "Hello").await;
    let state = run.data(json!({"type": "get_state"})).await;
    assert!(state["messageCount"].as_i64().unwrap() > 0);

    let result = run.data(json!({"type": "new_session"})).await;

    assert_eq!(result["cancelled"], false);
    let state = run.data(json!({"type": "get_state"})).await;
    assert_eq!(state["messageCount"], 0);
}

#[tokio::test]
async fn should_export_to_html() {
    let mut run = started(vec![text_step("hi")]).await;
    prompt_and_wait(&mut run, "Hello").await;

    let data = run.data(json!({"type": "export_html"})).await;

    let path = std::path::PathBuf::from(data["path"].as_str().unwrap());
    assert!(path.to_string_lossy().ends_with(".html"));
    assert!(path.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn blocked_html_export_keeps_other_rpc_sessions_responsive() {
    let mut exporting = started(vec![text_step("hi")]).await;
    prompt_and_wait(&mut exporting, "Hello").await;
    let mut other = started(vec![]).await;
    let manager = exporting
        .fixture
        .runtime
        .session()
        .session_manager()
        .clone();
    let (locked, ready) = tokio::sync::oneshot::channel();
    let (release, unblock) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = manager.lock();
        locked.send(()).unwrap();
        unblock.recv_timeout(Duration::from_secs(3))
    });
    ready.await.unwrap();
    exporting
        .send(json!({"type": "export_html", "id": "export-waiting"}))
        .await;
    tokio::task::yield_now().await;

    let state = other.data(json!({"type": "get_state"})).await;
    assert_eq!(state["isStreaming"], false);
    assert!(exporting.response("export-waiting").is_none());
    release.send(()).unwrap();
    holder.join().unwrap().unwrap();
    eventually("the HTML export", || {
        exporting.response("export-waiting").is_some()
    })
    .await;
    assert_eq!(
        exporting.response("export-waiting").unwrap()["success"],
        true
    );
}

#[tokio::test]
async fn should_get_last_assistant_text() {
    let mut run = started(vec![text_step("test123")]).await;
    let initial = run.data(json!({"type": "get_last_assistant_text"})).await;
    assert!(initial.get("text").is_none());

    prompt_and_wait(&mut run, "Reply with just: test123").await;

    let data = run.data(json!({"type": "get_last_assistant_text"})).await;
    assert!(data["text"].as_str().unwrap().contains("test123"));
}

#[tokio::test]
async fn should_get_session_entries_with_since_cursor() {
    let mut run = started(vec![text_step("ok")]).await;
    prompt_and_wait(&mut run, "Reply with just 'ok'").await;

    let all = run.data(json!({"type": "get_entries"})).await;
    let entries = all["entries"].as_array().unwrap().clone();
    assert!(entries.len() >= 2);
    assert!(entries.iter().all(|entry| entry["id"].is_string()));
    assert_eq!(all["leafId"], entries.last().unwrap()["id"]);

    let since = run
        .data(json!({"type": "get_entries", "since": entries[0]["id"]}))
        .await;
    assert_eq!(since["entries"].as_array().unwrap(), &entries[1..]);
    assert_eq!(since["leafId"], all["leafId"]);

    let unknown = run
        .request(json!({"type": "get_entries", "since": "nonexistent-id"}))
        .await;
    assert_eq!(unknown["success"], false);
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("Entry not found")
    );
}

#[tokio::test]
async fn should_get_session_tree() {
    let mut run = started(vec![text_step("ok")]).await;
    prompt_and_wait(&mut run, "Reply with just 'ok'").await;
    let all = run.data(json!({"type": "get_entries"})).await;

    let tree = run.data(json!({"type": "get_tree"})).await;

    assert_eq!(tree["leafId"], all["leafId"]);
    let roots = tree["tree"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    let mut chain = Vec::new();
    let mut nodes = roots.clone();
    while nodes.len() == 1 {
        chain.push(nodes[0]["entry"]["id"].clone());
        nodes = nodes[0]["children"].as_array().unwrap().clone();
    }
    assert!(nodes.is_empty());
    let ids: Vec<Value> = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].clone())
        .collect();
    assert_eq!(chain, ids);
}

#[tokio::test]
async fn should_retain_pre_compaction_entries_in_get_entries() {
    let mut run = started_for_compaction(vec![
        text_step("ok"),
        text_step("ok again"),
        text_step("Summary"),
        text_step("Summary of the prefix"),
    ])
    .await;
    prompt_and_wait(&mut run, "Reply with just 'ok'").await;
    prompt_and_wait(&mut run, "Reply with just 'ok' again").await;
    let before = run.data(json!({"type": "get_entries"})).await;

    run.data(json!({"type": "compact"})).await;

    let after = run.data(json!({"type": "get_entries"})).await;
    let before_ids: Vec<&Value> = before["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["id"])
        .collect();
    let after_entries = after["entries"].as_array().unwrap();
    let prefix: Vec<&Value> = after_entries
        .iter()
        .take(before_ids.len())
        .map(|entry| &entry["id"])
        .collect();
    assert_eq!(prefix, before_ids);
    assert!(
        after_entries
            .iter()
            .any(|entry| entry["type"] == "compaction")
    );
}

#[tokio::test]
async fn should_set_and_get_session_name() {
    let mut run = started(vec![text_step("ok")]).await;
    let state = run.data(json!({"type": "get_state"})).await;
    assert!(state.get("sessionName").is_none());
    prompt_and_wait(&mut run, "Reply with just 'ok'").await;

    run.data(json!({"type": "set_session_name", "name": "my-test-session"}))
        .await;

    let state = run.data(json!({"type": "get_state"})).await;
    assert_eq!(state["sessionName"], "my-test-session");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let entries = session_entries(&mut run).await;
    let infos = of_type(&entries, "session_info");
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0]["name"], "my-test-session");
}

#[tokio::test]
async fn should_reject_an_empty_session_name() {
    let mut run = started(vec![]).await;

    let response = run
        .request(json!({"type": "set_session_name", "name": "   "}))
        .await;

    assert_eq!(response["success"], false);
    assert_eq!(response["error"], "Session name cannot be empty");
}

#[cfg(unix)]
#[tokio::test]
async fn should_fail_the_response_when_the_session_name_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;

    let mut run = started(vec![text_step("ok")]).await;
    prompt_and_wait(&mut run, "Reply with just 'ok'").await;
    let file = session_file(&mut run).await;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();

    let response = run
        .request(json!({"type": "set_session_name", "name": "blocked"}))
        .await;

    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(response["success"], false, "{response}");
    assert_eq!(response["command"], "set_session_name");
}
