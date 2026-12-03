use std::sync::{Arc, Weak};

use futures::StreamExt;
use pixy_ai::{
    api::{
        anthropic_messages::{self, AnthropicOptions},
        mistral_conversations::{self, MistralOptions},
        openai_completions::{self, OpenAICompletionsOptions},
        openai_responses::{self, OpenAIResponsesOptions},
        pi_messages::{self, PiMessagesOptions},
    },
    models::{ApiStreamOptions, CreateModelsOptions, ModelsRequestTransforms, create_models},
    providers::faux::{
        FauxAssistantMessageOptions, RegisterFauxProviderOptions, faux_assistant_message,
        faux_provider, faux_tool_call,
    },
    types::{
        AssistantMessageEvent, AssistantMessageEventStream, Context, StopReason, TranscriptContext,
    },
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::provider_support::{Reply, Script, message, model, wire};

fn content() -> String {
    (0..20_000)
        .map(|line| format!("const line{line} = \"value {line}\"; // \\ done\n"))
        .collect()
}

fn write_call(size: usize) -> (Value, String) {
    let args = json!({"path": "/src/file.ts", "content": content().chars().take(size).collect::<String>()});
    let text = args.to_string();
    (args, text)
}

fn deltas_of(text: &str, size: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(size)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

fn sse(data: Value, event: Option<&str>) -> String {
    match event {
        Some(event) => format!("event: {event}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

fn anthropic_events(deltas: &[String]) -> String {
    let mut out = sse(
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "claude-test", "usage": {"input_tokens": 1, "output_tokens": 1}}}),
        Some("message_start"),
    );
    out += &sse(
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "write", "input": {}}}),
        Some("content_block_start"),
    );
    for delta in deltas {
        out += &sse(
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": delta}}),
            Some("content_block_delta"),
        );
    }
    out += &sse(
        json!({"type": "content_block_stop", "index": 0}),
        Some("content_block_stop"),
    );
    out += &sse(
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 10}}),
        Some("message_delta"),
    );
    out += &sse(json!({"type": "message_stop"}), Some("message_stop"));
    out
}

fn chat_events(deltas: &[String], with_id_every_chunk: bool) -> String {
    let base =
        json!({"id": "chat_1", "object": "chat.completion.chunk", "created": 1, "model": "test"});
    let call = |fields: Value| {
        let mut chunk = base.clone();
        let mut tool_call = json!({"index": 0});
        for (key, value) in fields.as_object().expect("fields") {
            tool_call[key] = value.clone();
        }
        chunk["choices"] = json!([{"index": 0, "delta": {"tool_calls": [tool_call]}}]);
        chunk
    };
    let mut out = sse(
        call(
            json!({"id": "call_1", "type": "function", "function": {"name": "write", "arguments": ""}}),
        ),
        None,
    );
    for delta in deltas {
        let fields = if with_id_every_chunk {
            json!({"id": "call_1", "function": {"name": "write", "arguments": delta}})
        } else {
            json!({"function": {"arguments": delta}})
        };
        out += &sse(call(fields), None);
    }
    let mut finish = base.clone();
    finish["choices"] = json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]);
    finish["usage"] = json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2});
    out += &sse(finish, None);
    out += "data: [DONE]\n\n";
    out
}

fn pi_messages_events(deltas: &[String], args: &Value) -> String {
    let mut out = sse(json!({"type": "start"}), None);
    out += &sse(
        json!({"type": "toolcall_start", "contentIndex": 0, "id": "call_1", "toolName": "write"}),
        None,
    );
    for delta in deltas {
        out += &sse(
            json!({"type": "toolcall_delta", "contentIndex": 0, "delta": delta}),
            None,
        );
    }
    out += &sse(
        json!({"type": "toolcall_end", "contentIndex": 0, "toolCall": {"type": "toolCall", "id": "call_1", "name": "write", "arguments": args}}),
        None,
    );
    out += &sse(
        json!({"type": "done", "reason": "toolUse", "usage": {
            "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        }}),
        None,
    );
    out
}

fn responses_events(deltas: &[String], text: &str) -> String {
    let item = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "write", "arguments": "", "status": "in_progress"});
    let mut out = sse(
        json!({"type": "response.output_item.added", "output_index": 0, "sequence_number": 0, "item": item}),
        None,
    );
    for delta in deltas {
        out += &sse(
            json!({"type": "response.function_call_arguments.delta", "output_index": 0, "item_id": "fc_1", "sequence_number": 0, "delta": delta}),
            None,
        );
    }
    out += &sse(
        json!({"type": "response.function_call_arguments.done", "output_index": 0, "item_id": "fc_1", "sequence_number": 0, "arguments": text}),
        None,
    );
    let mut done = item.clone();
    done["arguments"] = json!(text);
    done["status"] = json!("completed");
    out += &sse(
        json!({"type": "response.output_item.done", "output_index": 0, "sequence_number": 0, "item": done}),
        None,
    );
    out += &sse(
        json!({"type": "response.completed", "sequence_number": 0, "response": {
            "id": "resp_1", "status": "completed", "output": [],
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
        }}),
        None,
    );
    out
}

fn transcript() -> TranscriptContext {
    crate::provider_support::context(
        vec![message(
            json!({"role": "user", "content": "write", "timestamp": 0}),
        )],
        vec![],
    )
}

fn base_model(id: &str, api: &str, provider: &str, base_url: &str) -> Arc<pixy_ai::types::Model> {
    Arc::new(model(json!({
        "id": id, "name": id, "api": api, "provider": provider, "baseUrl": base_url,
        "reasoning": false, "contextWindow": 200_000, "maxTokens": 64_000,
    })))
}

fn body_script(body: String) -> Arc<Script> {
    Script::constant(move || Reply::sse(body.clone()))
}

pub const PATHS: [&str; 6] = [
    "anthropic-messages",
    "openai-completions",
    "openai-responses",
    "mistral-conversations",
    "pi-messages",
    "faux",
];

struct Started {
    stream: AssistantMessageEventStream,
    owner: Weak<dyn std::any::Any + Send + Sync>,
}

fn start(path: &str, deltas: &[String], args: &Value, text: &str) -> Started {
    if path == "faux" {
        let faux = faux_provider(RegisterFauxProviderOptions {
            token_size_min: Some(8),
            token_size_max: Some(8),
            ..Default::default()
        });
        faux.set_responses(vec![
            faux_assistant_message(
                vec![faux_tool_call("write", args.clone(), Some("call_1".into()))],
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                },
            )
            .into(),
        ]);
        let mut models = create_models(CreateModelsOptions::default());
        models.set_provider(faux.provider.clone());
        let models = Arc::new(models);
        let owner: Arc<dyn std::any::Any + Send + Sync> = models.clone();
        let context: Context = serde_json::from_value(
            json!({"messages": [{"role": "user", "content": "write", "timestamp": 0}]}),
        )
        .expect("context");
        let stream = models.stream(
            faux.get_model(None).expect("model"),
            context,
            ApiStreamOptions::default(),
            ModelsRequestTransforms::default(),
        );
        return Started {
            stream,
            owner: Arc::downgrade(&owner),
        };
    }
    let (body, api, provider, id, url) = match path {
        "anthropic-messages" => (
            anthropic_events(deltas),
            "anthropic-messages",
            "anthropic",
            "claude-test",
            "https://api.anthropic.com",
        ),
        "openai-completions" => (
            chat_events(deltas, false),
            "openai-completions",
            "openai",
            "gpt-test",
            "https://api.openai.com/v1",
        ),
        "openai-responses" => (
            responses_events(deltas, text),
            "openai-responses",
            "openai",
            "gpt-test",
            "https://api.openai.com/v1",
        ),
        "mistral-conversations" => (
            chat_events(deltas, true),
            "mistral-conversations",
            "mistral",
            "devstral",
            "https://api.mistral.ai",
        ),
        _ => (
            pi_messages_events(deltas, args),
            "pi-messages",
            "radius",
            "auto",
            "https://example.test/v1",
        ),
    };
    let script = body_script(body);
    let owner: Arc<dyn std::any::Any + Send + Sync> = script.clone();
    let fetch = Some(script as Arc<dyn Fetch>);
    let model = base_model(id, api, provider, url);
    let stream = match api {
        "anthropic-messages" => {
            let mut options = AnthropicOptions::default();
            options.stream.api_key = Some("sk-ant-test".into());
            options.stream.fetch = fetch;
            anthropic_messages::stream(model, transcript(), options)
        }
        "openai-completions" => {
            let mut options = OpenAICompletionsOptions::default();
            options.stream.api_key = Some("sk-test".into());
            options.stream.fetch = fetch;
            openai_completions::stream(model, transcript(), options)
        }
        "openai-responses" => {
            let mut options = OpenAIResponsesOptions::default();
            options.stream.api_key = Some("sk-test".into());
            options.stream.fetch = fetch;
            openai_responses::stream(model, transcript(), options)
        }
        "mistral-conversations" => {
            let mut options = MistralOptions::default();
            options.stream.api_key = Some("test".into());
            options.stream.fetch = fetch;
            mistral_conversations::stream(model, transcript(), options)
        }
        _ => {
            let mut options = PiMessagesOptions::default();
            options.stream.api_key = Some("test".into());
            options.stream.fetch = fetch;
            pi_messages::stream(model, transcript(), options)
        }
    };
    Started {
        stream,
        owner: Arc::downgrade(&owner),
    }
}

const BLOCK_KEYS: [(&str, &[&str]); 3] = [
    ("text", &["type", "text", "textSignature"]),
    (
        "thinking",
        &["type", "thinking", "thinkingSignature", "redacted"],
    ),
    (
        "toolCall",
        &[
            "type",
            "id",
            "name",
            "arguments",
            "argumentsError",
            "thoughtSignature",
            "namespace",
        ],
    ),
];

fn expect_no_stream_state(message: &Value, label: &str) {
    for block in message["content"].as_array().expect("content") {
        let kind = block["type"].as_str().expect("type");
        let allowed = BLOCK_KEYS
            .iter()
            .find(|(name, _)| *name == kind)
            .map(|(_, keys)| *keys)
            .expect("known block");
        for key in block.as_object().expect("block").keys() {
            assert!(allowed.contains(&key.as_str()), "{label}: {kind}.{key}");
        }
    }
}

async fn consume(
    mut stream: AssistantMessageEventStream,
    mut on_event: impl FnMut(&AssistantMessageEvent),
) -> Value {
    while let Some(event) = stream.next().await {
        on_event(&event);
    }
    wire(&stream.result().await.expect("result"))
}

fn partial_of(event: &AssistantMessageEvent) -> Value {
    match event {
        AssistantMessageEvent::Done { message, .. } => wire(message),
        AssistantMessageEvent::Error { error, .. } => wire(error),
        AssistantMessageEvent::Start { partial }
        | AssistantMessageEvent::TextStart { partial, .. }
        | AssistantMessageEvent::TextDelta { partial, .. }
        | AssistantMessageEvent::TextEnd { partial, .. }
        | AssistantMessageEvent::ThinkingStart { partial, .. }
        | AssistantMessageEvent::ThinkingDelta { partial, .. }
        | AssistantMessageEvent::ThinkingEnd { partial, .. }
        | AssistantMessageEvent::ToolCallStart { partial, .. }
        | AssistantMessageEvent::ToolCallDelta { partial, .. }
        | AssistantMessageEvent::ToolCallEnd { partial, .. } => wire(partial),
    }
}

#[tokio::test]
async fn shows_growing_partial_arguments_keeps_stream_state_off_every_partial_and_finishes_with_the_exact_arguments()
 {
    for path in PATHS {
        let (args, text) = write_call(5_000);
        let full = args["content"].as_str().expect("content").to_owned();
        let mut shown = 0_usize;
        let mut partials = 0_usize;
        let started = start(path, &deltas_of(&text, 24), &args, &text);
        let message = consume(started.stream, |event| {
            let partial = partial_of(event);
            expect_no_stream_state(&partial, path);
            let AssistantMessageEvent::ToolCallDelta { content_index, .. } = event else {
                return;
            };
            let call = &partial["content"][*content_index];
            let Some(shown_content) = call["arguments"]["content"].as_str() else {
                return;
            };
            partials += 1;
            assert!(full.starts_with(shown_content), "{path}");
            assert!(shown_content.chars().count() >= shown, "{path}");
            shown = shown_content.chars().count();
        })
        .await;
        assert_eq!(message["stopReason"], "toolUse", "{path}");
        assert!(partials > 100, "{path}: {partials}");
        let blocks = message["content"].as_array().expect("content");
        assert_eq!(blocks.len(), 1, "{path}");
        assert_eq!(blocks[0]["type"], "toolCall", "{path}");
        assert_eq!(blocks[0]["name"], "write", "{path}");
        assert!(blocks[0]["id"].is_string(), "{path}");
        assert_eq!(blocks[0]["arguments"], args, "{path}");
    }
}

async fn cpu_ratio(path: &str) -> f64 {
    let run = |size: usize| {
        let (args, text) = write_call(size);
        let deltas = deltas_of(&text, 32);
        async move {
            let started = cpu_time::ThreadTime::now();
            let stream = start(path, &deltas, &args, &text).stream;
            consume(stream, |_| {}).await;
            started.elapsed().as_secs_f64()
        }
    };
    let small = run(40_000).await.max(0.001);
    let large = run(400_000).await;
    large / small
}

#[tokio::test]
async fn grows_cpu_time_linearly_in_the_argument_text() {
    let mut slow = Vec::new();
    for path in PATHS {
        let ratio = cpu_ratio(path).await;
        if ratio >= 25.0 {
            slow.push(format!("{path} {ratio:.1}x"));
        }
    }
    assert!(slow.is_empty(), "ten times the text took: {slow:?}");
}

#[tokio::test]
async fn releases_the_stream_and_its_resources_once_the_caller_drops_them() {
    for path in PATHS {
        let (args, text) = write_call(2_000);
        let owner = {
            let started = start(path, &deltas_of(&text, 16), &args, &text);
            let owner = started.owner.clone();
            consume(started.stream, |_| {}).await;
            owner
        };
        for _ in 0..50 {
            if owner.upgrade().is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            owner.upgrade().is_none(),
            "{path} still holds its resources"
        );
    }
}

#[tokio::test]
async fn leaves_no_stream_state_on_the_error_message_of_a_stream_cut_off_mid_call() {
    let (_, text) = write_call(2_000);
    let cut: Vec<String> = deltas_of(&text, 16).into_iter().take(20).collect();
    let mut events: Vec<String> = anthropic_events(&cut)
        .split("\n\n")
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| format!("{chunk}\n\n"))
        .collect();
    events.truncate(events.len() - 3);
    let script = body_script(events.concat());
    let mut options = AnthropicOptions::default();
    options.stream.api_key = Some("sk-ant-test".into());
    options.stream.fetch = Some(script as Arc<dyn Fetch>);
    let model = base_model(
        "claude-test",
        "anthropic-messages",
        "anthropic",
        "https://api.anthropic.com",
    );
    let message = consume(
        anthropic_messages::stream(model, transcript(), options),
        |_| {},
    )
    .await;
    assert_eq!(message["stopReason"], "error");
    expect_no_stream_state(&message, "error");
    assert_eq!(message["content"][0]["type"], "toolCall");
    assert_eq!(message["content"][0]["arguments"]["path"], "/src/file.ts");
}
