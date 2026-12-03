use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pixy_mcp::protocol::jsonrpc::JsonRpcMessage;
use serde_json::{Map, Value};

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

pub async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(0)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

pub async fn wait_for(mut condition: impl FnMut() -> bool) -> bool {
    for _ in 0..400 {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    condition()
}

pub fn values(messages: &Arc<Mutex<Vec<JsonRpcMessage>>>) -> Vec<Value> {
    lock(messages)
        .iter()
        .map(JsonRpcMessage::to_value)
        .collect()
}

pub fn fixture(name: &str) -> String {
    format!(
        "{}/../../packages/mcp/test/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}
