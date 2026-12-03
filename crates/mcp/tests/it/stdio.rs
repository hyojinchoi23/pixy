#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Instant;

use pixy_mcp::client::{McpClient, McpClientOptions, McpRequestOptions};
use pixy_mcp::transports::stdio::{StdioTransport, StdioTransportOptions};
#[cfg(unix)]
use pixy_mcp::transports::transport::McpTransport;
use serde_json::json;

#[cfg(unix)]
use crate::support::settle;
use crate::support::{fixture, lock, object, wait_for};

#[cfg(unix)]
fn is_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn node_options(script: &str) -> StdioTransportOptions {
    let mut options = StdioTransportOptions::new("node");
    options.args = Some(vec![script.to_owned()]);
    options
}

#[cfg(unix)]
fn grandchild_of(stderr: &str) -> Option<u32> {
    let rest = &stderr[stderr.find("grandchild ")? + "grandchild ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(unix)]
fn helper_of(stderr: &str) -> Option<u32> {
    let rest = &stderr[stderr.find("helper ")? + "helper ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[tokio::test]
async fn connects_to_a_newline_delimited_mcp_server_and_captures_stderr() {
    let stderr: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut options = node_options(&fixture("stdio-server.mjs"));
    options.on_stderr = Some({
        let stderr = stderr.clone();
        Arc::new(move |chunk| lock(&stderr).push(chunk))
    });
    let transport = StdioTransport::new(options);
    let client = McpClient::new(McpClientOptions::new("stdio-test", "1.0.0"));
    client
        .connect(Arc::new(transport.clone()))
        .await
        .expect("connect");
    let request = McpRequestOptions::default();
    assert_eq!(
        serde_json::to_value(client.list_tools(&request).await.expect("tools")).expect("json"),
        json!([{"name": "echo", "inputSchema": {"type": "object"}}])
    );
    let called = client
        .call_tool("echo", Some(object(json!({"text": "hello"}))), &request)
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(&called).expect("json"),
        json!({"content": [{"type": "text", "text": "hello"}]})
    );
    assert!(transport.pid().is_some());
    assert!(wait_for(|| lock(&stderr).join("").contains("stdio fixture ready")).await);
    assert!(transport.stderr().contains("stdio fixture ready"));
    client.close().await;
    assert_eq!(client.connection_state().as_str(), "closed");
}

#[cfg(unix)]
#[tokio::test]
async fn kills_a_server_that_ignores_shutdown_including_its_children() {
    let mut options = node_options(&fixture("stubborn-server.mjs"));
    options.close_timeout_ms = Some(100);
    let transport = StdioTransport::new(options);
    let client = McpClient::new(McpClientOptions::new("stdio-test", "1.0.0"));
    client
        .connect(Arc::new(transport.clone()))
        .await
        .expect("connect");
    assert!(wait_for(|| grandchild_of(&transport.stderr()).is_some()).await);
    let grandchild = grandchild_of(&transport.stderr()).expect("grandchild pid");

    let started_at = Instant::now();
    client.close().await;
    assert!(started_at.elapsed().as_millis() < 5_000);
    assert!(wait_for(|| !is_alive(grandchild)).await);
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_shutting_the_server_down_after_the_first_close_call_is_dropped() {
    let mut options = node_options(&fixture("stubborn-server.mjs"));
    options.close_timeout_ms = Some(100);
    let transport = StdioTransport::new(options);
    transport.start().await.expect("start");
    let server_pid = transport.pid().expect("pid");
    assert!(wait_for(|| grandchild_of(&transport.stderr()).is_some()).await);
    let dropped =
        tokio::time::timeout(std::time::Duration::from_millis(10), transport.close()).await;
    assert!(dropped.is_err());
    transport.close().await;
    assert!(!is_alive(server_pid));
}

#[cfg(unix)]
#[tokio::test]
async fn kills_children_still_holding_the_pipes_after_the_server_process_exited() {
    let mut options = node_options(&fixture("exiting-parent-server.mjs"));
    options.close_timeout_ms = Some(100);
    let transport = StdioTransport::new(options);
    let close_events = Arc::new(AtomicUsize::new(0));
    let _ = transport.on_close({
        let close_events = close_events.clone();
        Arc::new(move || {
            close_events.fetch_add(1, Ordering::SeqCst);
        })
    });
    transport.start().await.expect("start");
    let server_pid = transport.pid().expect("pid");
    assert!(wait_for(|| helper_of(&transport.stderr()).is_some()).await);
    let helper = helper_of(&transport.stderr()).expect("helper pid");
    assert!(wait_for(|| !is_alive(server_pid)).await);
    let outcome = async {
        assert!(is_alive(helper));
        transport.close().await;
        assert!(wait_for(|| !is_alive(helper)).await);
        settle().await;
        assert_eq!(close_events.load(Ordering::SeqCst), 1);
    }
    .await;
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &helper.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    outcome
}

#[cfg(unix)]
fn sh_options(script: &str) -> StdioTransportOptions {
    let mut options = StdioTransportOptions::new("/bin/sh");
    options.args = Some(vec!["-c".to_owned(), script.to_owned()]);
    options
}

#[cfg(unix)]
#[tokio::test]
async fn closes_within_the_timeout_while_a_send_is_blocked_on_a_server_that_never_reads() {
    let mut options = sh_options("sleep 30");
    options.close_timeout_ms = Some(200);
    let transport = StdioTransport::new(options);
    transport.start().await.expect("start");
    let blocked = {
        let transport = transport.clone();
        tokio::spawn(async move {
            let big = "x".repeat(4 * 1024 * 1024);
            transport
                .send(
                    pixy_mcp::protocol::jsonrpc::JsonRpcMessage::notification(
                        "big",
                        Some(json!({ "text": big })),
                    ),
                    Default::default(),
                )
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let started_at = Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(5), transport.close())
        .await
        .expect("close must not wait on the blocked write");
    assert!(started_at.elapsed().as_millis() < 3_000);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), blocked).await;
}

#[cfg(unix)]
#[tokio::test]
async fn terminates_a_server_waiting_for_stdin_when_the_last_handle_is_dropped() {
    let mut options = sh_options("echo $$ >&2; cat >/dev/null");
    options.inherit_stderr = false;
    let transport = StdioTransport::new(options);
    transport.start().await.expect("start");
    assert!(wait_for(|| transport.stderr().trim().parse::<u32>().is_ok()).await);
    let pid: u32 = transport.stderr().trim().parse().expect("pid");
    assert!(is_alive(pid));
    drop(transport);
    assert!(wait_for(|| !is_alive(pid)).await);
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_start_a_server_after_the_transport_was_closed() {
    let transport = StdioTransport::new(sh_options("sleep 30"));
    transport.close().await;
    assert!(transport.start().await.is_err());
    assert!(transport.pid().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn gives_the_server_only_the_given_environment_when_inheritance_is_off() {
    let mut options = sh_options("env >&2; sleep 30");
    options.inherit_env = Some(false);
    options.env = Some(
        [("ONLY_VAR".to_owned(), "yes".to_owned())]
            .into_iter()
            .collect(),
    );
    options.close_timeout_ms = Some(100);
    let transport = StdioTransport::new(options);
    transport.start().await.expect("start");
    assert!(wait_for(|| transport.stderr().contains("ONLY_VAR=yes")).await);
    let seen = transport.stderr();
    assert!(!seen.contains("HOME="), "{seen}");
    assert!(!seen.contains("USER="), "{seen}");
    transport.close().await;
}

#[test]
fn resolves_windows_commands_through_the_given_path_and_pathext() {
    use pixy_mcp::transports::stdio::resolve_windows_command;
    use std::path::Path;
    let is_file = |path: &Path| {
        path == Path::new("/node").join("npx.cmd") || path == Path::new("/tools").join("a.exe")
    };
    let path = "/other;/node";
    let resolved = resolve_windows_command("npx", None, Some(path), Some(".EXE;.cmd"), is_file);
    assert_eq!(resolved, Some(Path::new("/node").join("npx.cmd")));
    assert!(
        resolve_windows_command("missing", None, Some(path), Some(".EXE;.cmd"), is_file).is_none()
    );
    assert!(resolve_windows_command("npx", None, Some("/other"), Some(".EXE"), is_file).is_none());
    assert!(resolve_windows_command("npx", None, Some(path), Some(".EXE"), is_file).is_none());
}
