use std::fs;

use tempfile::TempDir;

use crate::management_commands::run;

#[tokio::test]
async fn sets_name_on_the_selected_session_before_runtime_model_validation() {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(dir.path().join("agent")).unwrap();
    let session = dir.path().join("session.jsonl");
    let header = serde_json::json!({"type": "session", "version": 3, "id": "existing-session", "timestamp": "2026-01-01T00:00:00.000Z", "cwd": project});
    let message = serde_json::json!({
        "type": "message", "id": "assistant-1", "parentId": null, "timestamp": "2026-01-01T00:00:00.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}], "provider": "anthropic", "model": "claude-sonnet-4-5", "timestamp": 1},
    });
    fs::write(&session, format!("{header}\n{message}\n")).unwrap();

    let result = run(
        dir.path(),
        &[
            "--session",
            session.to_str().unwrap(),
            "--name",
            "  CLI Named Session  ",
            "--model",
            "missing-model",
            "-p",
            "hi",
        ],
    )
    .await;

    assert_eq!(result.code, 1);
    let names: Vec<String> = fs::read_to_string(&session)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|entry| entry["type"] == "session_info")
        .map(|entry| entry["name"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(names, ["CLI Named Session"]);
}
