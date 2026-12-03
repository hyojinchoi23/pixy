use std::{fs, path::PathBuf, time::Duration};

use pixy_core::modes::rpc::rpc_client::{RpcClient, RpcClientOptions};
use serde_json::json;
use tempfile::TempDir;

use crate::rpc_support::eventually;

fn options(cli_path: String) -> RpcClientOptions {
    RpcClientOptions {
        cli_path: Some(cli_path),
        env: crate::host_support::host_env_vars().into_iter().collect(),
        ..Default::default()
    }
}

fn minimal_options(cli_path: String) -> RpcClientOptions {
    const KEPT: [&str; 8] = [
        "PATH",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
    ];
    RpcClientOptions {
        cli_path: Some(cli_path),
        env: crate::host_support::host_env_vars()
            .into_iter()
            .filter(|(name, _)| KEPT.contains(&name.to_ascii_uppercase().as_str()))
            .collect(),
        ..Default::default()
    }
}

fn write_child(dir: &TempDir, contents: &str) -> String {
    let path: PathBuf = dir.path().join("child.mjs");
    fs::write(&path, contents).unwrap();
    path.to_string_lossy().into_owned()
}

fn answering_child(command: &str, data: &str) -> String {
    format!(
        r#"
let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {{
	buffer += chunk;
	let index;
	while ((index = buffer.indexOf("\n")) >= 0) {{
		const line = buffer.slice(0, index);
		buffer = buffer.slice(index + 1);
		const request = JSON.parse(line);
		process.stderr.write("RECEIVED " + line + "\n");
		process.stdout.write(JSON.stringify({{ id: request.id, type: "response", command: "{command}", success: true, data: {data} }}) + "\n");
	}}
}});
"#
    )
}

#[tokio::test]
async fn sends_the_clear_queue_rpc_command() {
    let dir = TempDir::new().unwrap();
    let client = RpcClient::new(options(write_child(
        &dir,
        &answering_child(
            "clear_queue",
            r#"{ steering: ["Change direction"], followUp: ["Summarize when finished"] }"#,
        ),
    )));
    client.start().await.unwrap();

    let result = client.clear_queue().await.unwrap();

    eventually("the received command", || {
        client
            .get_stderr()
            .contains("RECEIVED {\"type\":\"clear_queue\",\"id\":\"req_1\"}")
    })
    .await;
    assert_eq!(
        result,
        json!({"steering": ["Change direction"], "followUp": ["Summarize when finished"]})
    );
    client.stop().await;
}

#[tokio::test]
async fn sends_the_clone_rpc_command() {
    let dir = TempDir::new().unwrap();
    let client = RpcClient::new(options(write_child(
        &dir,
        &answering_child("clone", "{ cancelled: false }"),
    )));
    client.start().await.unwrap();

    let result = client.clone_session().await.unwrap();

    eventually("the received command", || {
        client
            .get_stderr()
            .contains("RECEIVED {\"type\":\"clone\",\"id\":\"req_1\"}")
    })
    .await;
    assert_eq!(result, json!({"cancelled": false}));
    client.stop().await;
}

#[tokio::test]
async fn rejects_an_in_flight_request_when_the_child_process_exits() {
    let dir = TempDir::new().unwrap();
    let client = RpcClient::new(options(write_child(
        &dir,
        "process.stdin.once(\"data\", () => {\n\tprocess.exit(43);\n});\nprocess.stdin.resume();\n",
    )));
    client.start().await.unwrap();

    let error = client.get_commands().await.unwrap_err();

    assert!(
        error
            .to_string()
            .starts_with("Agent process exited (code=43 signal=null)"),
        "{error}"
    );
}

#[tokio::test]
async fn reports_a_missing_start_before_any_request() {
    let client = RpcClient::new(RpcClientOptions::default());

    let error = client.get_state().await.unwrap_err();

    assert_eq!(error.to_string(), "Client not started");
}

#[tokio::test]
async fn delivers_events_and_waits_for_the_agent_to_settle() {
    let dir = TempDir::new().unwrap();
    let script = r#"
let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
	buffer += chunk;
	let index;
	while ((index = buffer.indexOf("\n")) >= 0) {
		const request = JSON.parse(buffer.slice(0, index));
		buffer = buffer.slice(index + 1);
		process.stdout.write(JSON.stringify({ id: request.id, type: "response", command: "prompt", success: true, data: { disposition: "started" } }) + "\n");
		process.stdout.write(JSON.stringify({ type: "agent_start" }) + "\n");
		process.stdout.write(JSON.stringify({ type: "agent_settled", aborted: false }) + "\n");
	}
});
"#;
    let client = RpcClient::new(options(write_child(&dir, script)));
    client.start().await.unwrap();

    let events = client
        .prompt_and_wait("hi", None, Some(Duration::from_secs(10)))
        .await
        .unwrap();

    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["agent_start", "agent_settled"]);
    client.stop().await;
}

#[tokio::test]
async fn gives_the_child_only_the_environment_it_was_given() {
    let dir = TempDir::new().unwrap();
    let mut options = minimal_options(write_child(
        &dir,
        &answering_child("get_state", "{ keys: Object.keys(process.env).sort() }"),
    ));
    options.env.insert("ONLY_THIS".to_owned(), "1".to_owned());
    let client = RpcClient::new(options);
    client.start().await.unwrap();

    let state = client.get_state().await.unwrap();

    let keys: Vec<&str> = state["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap())
        .collect();
    assert!(keys.contains(&"ONLY_THIS"), "{keys:?}");
    assert!(!keys.contains(&"HOME"), "{keys:?}");
    client.stop().await;
}

#[tokio::test]
async fn keeps_a_start_that_races_a_stop_from_failing() {
    let dir = TempDir::new().unwrap();
    let client = RpcClient::new(options(write_child(&dir, "setInterval(() => {}, 1000);\n")));

    let (started, ()) = tokio::join!(client.start(), client.stop());

    started.unwrap();
    client.stop().await;
    let error = client.get_state().await.unwrap_err();
    assert_eq!(error.to_string(), "Client not started");
}

#[tokio::test]
async fn times_out_a_request_whose_write_never_finishes_and_closes_the_stream() {
    let dir = TempDir::new().unwrap();
    let client = RpcClient::new(RpcClientOptions {
        request_timeout: Some(Duration::from_secs(2)),
        ..options(write_child(&dir, "setInterval(() => {}, 1000);\n"))
    });
    client.start().await.unwrap();

    let error = tokio::time::timeout(
        Duration::from_secs(60),
        client.prompt(&"x".repeat(16 << 20), None, None),
    )
    .await
    .expect("the request must finish within its time limit")
    .unwrap_err();

    assert!(
        error
            .to_string()
            .starts_with("Timeout waiting for response to prompt"),
        "{error}"
    );
    let next = client.get_state().await.unwrap_err();
    assert!(
        next.to_string().starts_with("Agent process stdin error"),
        "{next}"
    );
    client.stop().await;
}
