use pixy_core::core::extensions::CommandOptions;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::*;

async fn send(writer: &mut (impl AsyncWrite + Unpin), command: Value) {
    writer
        .write_all(format!("{command}\n").as_bytes())
        .await
        .unwrap();
}

async fn recv(lines: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> Value {
    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn an_extension_prompt_panicking_after_yield_fails_the_request_and_closes_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let agent_dir = dir.path().join("agent");
    std::fs::create_dir(&agent_dir).unwrap();
    std::fs::write(
        agent_dir.join("models.json"),
        json!({"providers": {"mock": {
            "baseUrl": "http://127.0.0.1:0",
            "api": "openai-completions",
            "apiKey": "test-key",
            "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
        }}}).to_string(),
    )
    .unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), move |name| {
        (name == pixy_identity::ENV_CODING_AGENT_DIR)
            .then(|| agent_dir.to_string_lossy().into_owned())
    });
    let mut config = HostConfig::new(environment, dir.path().join("package"));
    config.before_rpc = Some(|session| {
        session
            .extension_runner()
            .register_extension("panic", |api| {
                api.register_command(
                    "panic",
                    CommandOptions {
                        description: None,
                        get_argument_completions: None,
                        handler: Arc::new(|_| {
                            Box::pin(async {
                                tokio::task::yield_now().await;
                                panic!("extension command panicked");
                            })
                        }),
                    },
                )
            })
            .unwrap();
    });
    let host = Host::new(config);
    let (client, server) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(server);
    tokio::spawn(host.clone().serve_connection(reader, writer));
    let (reader, mut writer) = tokio::io::split(client);
    let mut lines = BufReader::new(reader).lines();
    assert_eq!(recv(&mut lines).await["type"], "host.hello");
    send(
        &mut writer,
        json!({
            "id": "create", "type": "host.create", "cwd": dir.path(),
            "args": ["--no-session", "--model", "mock/mock-1"],
        }),
    )
    .await;
    let created = recv(&mut lines).await;
    assert_eq!(created["success"], true, "{created}");
    let session = &created["data"]["session"];

    tokio::time::pause();
    send(
        &mut writer,
        json!({
            "id": "prompt-id", "type": "prompt", "session": session,
            "expected": created["data"]["key"], "message": "/panic",
        }),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut closed = false;
        let mut failure = false;
        while !(closed && failure) {
            let wire = recv(&mut lines).await;
            if wire["type"] == "host.session_closed" {
                assert_eq!(&wire["session"], session);
                assert_eq!(wire["exitCode"], 1);
                closed = true;
            } else if wire["id"] == "prompt-id" {
                assert_eq!(wire["type"], "response");
                assert_eq!(wire["command"], "prompt");
                assert_eq!(wire["success"], false, "{wire}");
                failure = true;
            }
        }
    })
    .await
    .expect("prompt panic should fail the request and close the session");
}
