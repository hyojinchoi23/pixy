mod client;
mod credentials;
mod errors;
mod payload;
mod streaming;
mod thinking;

use std::sync::Arc;

use pixy_ai::{
    api::bedrock_converse_stream::{self, BedrockOptions},
    providers::all::get_builtin_model,
    types::{AssistantMessageEvent, Model, TranscriptContext},
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::provider_support::{Capture, Reply, Script, collect, message, wire};

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (!(crc & 1)).wrapping_add(1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

pub fn frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        header_bytes.push(name.len() as u8);
        header_bytes.extend_from_slice(name.as_bytes());
        header_bytes.push(7);
        header_bytes.extend_from_slice(&(value.len() as u16).to_be_bytes());
        header_bytes.extend_from_slice(value.as_bytes());
    }
    let total = header_bytes.len() + payload.len() + 16;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    let prelude = crc32(&out);
    out.extend_from_slice(&prelude.to_be_bytes());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(payload);
    let message = crc32(&out);
    out.extend_from_slice(&message.to_be_bytes());
    out
}

pub fn event(kind: &str, payload: Value) -> Vec<u8> {
    frame(
        &[
            (":event-type", kind),
            (":content-type", "application/json"),
            (":message-type", "event"),
        ],
        payload.to_string().as_bytes(),
    )
}

pub fn exception(kind: &str, payload: Value) -> Vec<u8> {
    frame(
        &[
            (":exception-type", kind),
            (":content-type", "application/json"),
            (":message-type", "exception"),
        ],
        payload.to_string().as_bytes(),
    )
}

pub fn error_frame(code: &str, message: &str) -> Vec<u8> {
    frame(
        &[
            (":error-code", code),
            (":error-message", message),
            (":message-type", "error"),
        ],
        b"",
    )
}

pub fn reply(frames: Vec<Vec<u8>>) -> Reply {
    Reply::chunks(frames)
        .header("content-type", "application/vnd.amazon.eventstream")
        .header("x-amzn-requestid", "req-test")
}

pub fn ok_script() -> Arc<Script> {
    Script::constant(|| {
        reply(vec![
            event("messageStart", json!({"role": "assistant"})),
            event("messageStop", json!({"stopReason": "end_turn"})),
        ])
    })
}

pub fn hello() -> TranscriptContext {
    crate::provider_support::context(
        vec![message(json!({"role": "user", "content": "hello"}))],
        vec![],
    )
}

pub fn builtin(id: &str) -> Model {
    (*get_builtin_model("amazon-bedrock", id).unwrap_or_else(|| panic!("missing {id}"))).clone()
}

pub fn with(model: &Model, id: &str, name: &str) -> Model {
    Model {
        id: id.into(),
        name: name.into(),
        ..model.clone()
    }
}

pub fn options(edit: impl FnOnce(&mut BedrockOptions)) -> BedrockOptions {
    let mut options = BedrockOptions::default();
    options.stream.cache_retention = Some(pixy_ai::types::CacheRetention::None);
    options.stream.api_key = Some("test-token".into());
    edit(&mut options);
    options
}

pub async fn run(
    model: &Model,
    context: TranscriptContext,
    fetch: Arc<dyn Fetch>,
    edit: impl FnOnce(&mut BedrockOptions),
) -> (Vec<AssistantMessageEvent>, Value) {
    let mut options = options(edit);
    options.stream.fetch = Some(fetch);
    let (events, result) = collect(bedrock_converse_stream::stream(
        Arc::new(model.clone()),
        context,
        options,
    ))
    .await;
    (events, wire(&result))
}

pub async fn capture_payload(
    model: &Model,
    context: TranscriptContext,
    edit: impl FnOnce(&mut BedrockOptions),
) -> Value {
    let capture = Capture::failing();
    let mut options = options(edit);
    options.stream.hooks = Some(capture.clone());
    let _ = collect(bedrock_converse_stream::stream(
        Arc::new(model.clone()),
        context,
        options,
    ))
    .await;
    capture.payload()
}

pub async fn collect_simple(
    model: Arc<Model>,
    context: TranscriptContext,
    options: pixy_ai::types::SimpleStreamOptions,
) -> Value {
    let stream = bedrock_converse_stream::stream_simple(model, context, options).expect("stream");
    wire(&collect(stream).await.1)
}
