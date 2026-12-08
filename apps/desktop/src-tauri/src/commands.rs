use serde_json::{Map, Value};
use tauri::{AppHandle, Manager, Runtime, State, ipc::Response};

use crate::bridge::{Bridge, BridgeError, ConnectReply, ErrorKind, QUIT_DEADLINE};

type Answer<T> = Result<T, BridgeError>;

#[tauri::command]
pub async fn connect(bridge: State<'_, Bridge>) -> Answer<ConnectReply> {
    bridge.connect().await
}

#[tauri::command]
pub async fn next_batch(bridge: State<'_, Bridge>, after: u64) -> Answer<Response> {
    let batch = bridge.next_batch(after).await;
    let json = serde_json::to_string(&batch.as_deref())
        .map_err(|error| BridgeError::new(ErrorKind::Protocol, error.to_string()))?;
    Ok(Response::new(json))
}

#[tauri::command]
pub fn set_open_sessions(bridge: State<'_, Bridge>, ids: Vec<String>) {
    bridge.set_open_sessions(ids);
}

#[tauri::command]
pub async fn list_sessions(bridge: State<'_, Bridge>) -> Answer<Vec<Value>> {
    bridge.list_sessions().await
}

#[tauri::command]
pub async fn list_stored(
    bridge: State<'_, Bridge>,
    cwd: Option<String>,
    all: Option<bool>,
) -> Answer<Vec<Value>> {
    bridge.list_stored(cwd, all.unwrap_or(false)).await
}

#[tauri::command]
pub async fn create_session(
    bridge: State<'_, Bridge>,
    cwd: String,
    args: Option<Vec<String>>,
) -> Answer<Value> {
    bridge.create_session(cwd, args.unwrap_or_default()).await
}

#[tauri::command]
pub async fn attach_session(
    bridge: State<'_, Bridge>,
    session: String,
    since: u64,
    expected_conversation_id: Option<String>,
) -> Answer<Value> {
    bridge
        .attach_session(&session, since, expected_conversation_id.as_deref())
        .await
}

#[tauri::command]
pub async fn detach_session(bridge: State<'_, Bridge>, session: String) -> Answer<()> {
    bridge.detach_session(&session).await
}

#[tauri::command]
pub async fn close_session(bridge: State<'_, Bridge>, session: String) -> Answer<()> {
    bridge.close_session(&session).await
}

#[tauri::command]
pub async fn session_request(
    bridge: State<'_, Bridge>,
    session: String,
    kind: String,
    fields: Option<Map<String, Value>>,
) -> Answer<Value> {
    bridge
        .session_request(&session, &kind, fields.unwrap_or_default())
        .await
}

#[tauri::command]
pub async fn quit_and_stop_sessions<R: Runtime>(app: AppHandle<R>) -> Answer<()> {
    quit_and_stop(&app).await
}

pub async fn quit_and_stop<R: Runtime>(app: &AppHandle<R>) -> Answer<()> {
    app.state::<Bridge>().stop_sessions(QUIT_DEADLINE).await?;
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ipc_exposes_next_batch_and_open_sessions_and_rejects_the_retired_send_command() {
        use tauri::{
            WebviewWindowBuilder,
            ipc::{CallbackFn, InvokeBody},
            test,
            webview::InvokeRequest,
        };
        let app = test::mock_builder()
            .manage(Bridge::new(crate::Environment::default(), None))
            .invoke_handler(crate::desktop_commands())
            .build(test::mock_context(test::noop_assets()))
            .unwrap();
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |cmd: &str, body: Value| {
            test::get_ipc_response(
                &webview,
                InvokeRequest {
                    cmd: cmd.into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: if cfg!(windows) {
                        "http://tauri.localhost"
                    } else {
                        "tauri://localhost"
                    }
                    .parse()
                    .unwrap(),
                    body: InvokeBody::Json(body),
                    headers: Default::default(),
                    invoke_key: test::INVOKE_KEY.into(),
                },
            )
        };
        assert!(invoke("set_open_sessions", json!({"ids": ["s1"]})).is_ok());
        app.state::<Bridge>()
            .report(BridgeError::new(ErrorKind::Io, "Retained reply"));
        let item = json!({
            "kind": "failure", "error": {"kind": "io", "message": "Retained reply"},
        });
        let size = serde_json::to_vec(&item).unwrap().len() + 1;
        let batch = json!({"batchId": 1, "byteSize": size, "itemBytes": [size], "items": [item]});
        for _ in 0..2 {
            assert_eq!(
                invoke("next_batch", json!({"after": 0}))
                    .unwrap()
                    .deserialize::<Value>()
                    .unwrap(),
                batch
            );
        }
        assert_eq!(invoke("session_send", json!({
            "session": "s1", "kind": "extension_ui_response",
            "fields": {"expected": {"conversationId": "c1", "generation": 1}, "requestId": "q1", "answer": {"value": "yes"}},
        })).unwrap_err(), "Command session_send not found");
    }
}
