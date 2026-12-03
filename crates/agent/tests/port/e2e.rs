use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_agent::*;
use pixy_ai::{
    api::openai_completions,
    types::StreamError,
    utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};

use super::{agent::new_agent, support::*};

struct Response {
    chunks: Vec<Bytes>,
    hold_open: bool,
}

struct FauxProvider<F> {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    script: F,
}

impl<F> Fetch for FauxProvider<F>
where
    F: Fn(usize, &HttpRequest) -> Response + Send + Sync,
{
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let index = {
            let mut requests = lock(&self.requests);
            requests.push(request.clone());
            requests.len() - 1
        };
        let Response { chunks, hold_open } = (self.script)(index, request);
        let body = stream::iter(chunks.into_iter().map(Ok));
        let body = if hold_open {
            body.chain(stream::pending()).boxed()
        } else {
            body.boxed()
        };
        Box::pin(async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: [("content-type".into(), "text/event-stream".into())].into(),
                },
                body: Some(body),
            })
        })
    }
}

fn chunk(delta: Value, finish: Option<&str>) -> Bytes {
    let event = json!({
        "id":"chatcmpl-faux","object":"chat.completion.chunk","created":1,"model":"faux",
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]
    });
    Bytes::from(format!("data: {event}\n\n"))
}

fn response(deltas: impl IntoIterator<Item = Value>, finish: &str) -> Response {
    let chunks = deltas
        .into_iter()
        .map(|delta| chunk(delta, None))
        .chain([
            chunk(json!({}), Some(finish)),
            Bytes::from_static(b"data: [DONE]\n\n"),
        ])
        .collect();
    Response {
        chunks,
        hold_open: false,
    }
}

fn reply(text: &str) -> Response {
    response([json!({"content":text})], "stop")
}

fn integration(
    mut initial_state: AgentInitialState,
    script: impl Fn(usize, &HttpRequest) -> Response + Send + Sync + 'static,
) -> (Agent, Arc<Mutex<Vec<HttpRequest>>>) {
    let mut model = (*model_named("faux")).clone();
    model.api = "openai-completions".into();
    initial_state.model = Some(Arc::new(model));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let agent = new_agent(
        Arc::new(|model, context, options| {
            Box::pin(async move { openai_completions::stream_simple(model, context, options) })
        }),
        initial_state,
    );
    let fetch = Arc::new(FauxProvider {
        requests: requests.clone(),
        script,
    });
    agent.update_options(|options| {
        options.stream_options.stream.api_key = Some("faux-token".into());
        options.stream_options.stream.fetch = Some(fetch);
    });
    (agent, requests)
}

fn guidance() -> AgentInitialState {
    AgentInitialState {
        system_prompt: Some("You are a helpful assistant.".into()),
        ..Default::default()
    }
}

fn transcript(agent: &Agent) -> Value {
    json!(agent.state().messages)
}

#[tokio::test]
async fn basic_text_prompt() {
    let (agent, requests) = integration(guidance(), |_, _| reply("4"));
    agent
        .prompt("What is 2+2? Answer with just the number.")
        .await
        .unwrap();
    let state = agent.state();
    assert!(!state.is_streaming);
    assert_eq!(roles(&state.messages), ["system", "user", "assistant"]);
    assert!(text(&transcript(&agent)[2]).contains('4'));
    assert_eq!(lock(&requests).len(), 1);
}

fn calculator(execute: ToolExecute) -> Arc<AgentTool> {
    Arc::new(tool(
        "calculate",
        json!({
            "type":"object","properties":{"expression":{"type":"string"}},"required":["expression"]
        }),
        execute,
    ))
}

#[tokio::test]
async fn executes_tools_and_tracks_pending_ids() {
    let tool = calculator(Arc::new(|input| {
        Box::pin(async move {
            let expression = input.args["expression"].as_str().unwrap();
            let (left, right) = expression.split_once(" * ").unwrap();
            Ok(result(&format!(
                "{expression} = {}",
                left.parse::<i64>().unwrap() * right.parse::<i64>().unwrap()
            )))
        })
    }));
    let (agent, requests) = integration(
        AgentInitialState {
            tools: vec![tool],
            ..guidance()
        },
        |index, request| {
            if index == 0 {
                response(
                    [
                        json!({"content":"Let me calculate that."}),
                        json!({"tool_calls":[{"index":0,"id":"calc-1","type":"function",
                    "function":{"name":"calculate","arguments":"{\"expression\":\"123 * 456\"}"}}]}),
                    ],
                    "tool_calls",
                )
            } else {
                let messages = request.body["messages"].as_array().unwrap();
                assert!(messages.iter().any(|message| message["role"] == "tool"
                    && message["tool_call_id"] == "calc-1"
                    && message["content"] == "123 * 456 = 56088"));
                reply("The result is 56088.")
            }
        },
    );
    let pending = Arc::new(Mutex::new(Vec::new()));
    let seen = pending.clone();
    let active = agent.clone();
    let unsubscribe = agent.subscribe(Arc::new(move |(event, _)| {
        let kind = match event {
            AgentEvent::ToolExecutionStart { .. } => Some("tool_execution_start"),
            AgentEvent::ToolExecutionEnd { .. } => Some("tool_execution_end"),
            _ => None,
        };
        if let Some(kind) = kind {
            lock(&seen).push((kind, active.state().pending_tool_calls));
        }
        Box::pin(async { Ok(()) })
    }));
    agent
        .prompt("Calculate 123 * 456 using the calculator tool.")
        .await
        .unwrap();
    let state = agent.state();
    assert_eq!(
        roles(&state.messages),
        ["system", "user", "assistant", "toolResult", "assistant"]
    );
    assert!(text(&transcript(&agent)[3]).contains("123 * 456 = 56088"));
    assert!(text(&transcript(&agent)[4]).contains("56088"));
    assert!(!state.is_streaming && state.pending_tool_calls.is_empty());
    assert_eq!(
        *lock(&pending),
        [
            ("tool_execution_start", ["calc-1".to_owned()].into()),
            ("tool_execution_end", Default::default()),
        ]
    );
    assert_eq!(lock(&requests).len(), 2);
    unsubscribe();
}

#[tokio::test]
async fn abort_during_streaming() {
    let (agent, _) = integration(guidance(), |_, _| Response {
        chunks: vec![chunk(json!({"content":"one two"}), None)],
        hold_open: true,
    });
    let active = agent.clone();
    let unsubscribe = agent.subscribe(Arc::new(move |(event, _)| {
        if matches!(event, AgentEvent::MessageUpdate { .. }) {
            active.abort();
        }
        Box::pin(async { Ok(()) })
    }));
    tokio::time::timeout(
        Duration::from_secs(2),
        agent.prompt("Count slowly from 1 to 20."),
    )
    .await
    .unwrap()
    .unwrap();
    let state = agent.state();
    let last = json!(state.messages.last().unwrap());
    assert!(!state.is_streaming);
    assert!(state.messages.len() >= 2);
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["stopReason"], "aborted");
    assert!(last["errorMessage"].as_str().is_some());
    assert_eq!(
        state.error_message.as_deref(),
        last["errorMessage"].as_str()
    );
    unsubscribe();
}

#[tokio::test]
async fn emits_streaming_lifecycle_updates() {
    let (agent, _) = integration(guidance(), |_, _| {
        response(
            [json!({"content":"1 2 3"}), json!({"content":" 4 5"})],
            "stop",
        )
    });
    let events = Events::default();
    let sink = events.sink();
    let _unsubscribe = agent.subscribe(Arc::new(move |(event, _)| sink(event)));
    agent.prompt("Count from 1 to 5.").await.unwrap();
    let kinds = events.kinds();
    let index = |kind| kinds.iter().position(|current| current == kind).unwrap();
    for pair in [
        "agent_start",
        "turn_start",
        "message_start",
        "message_end",
        "turn_end",
        "agent_end",
    ]
    .windows(2)
    {
        assert!(index(pair[0]) < index(pair[1]));
    }
    assert!(index("message_update") < index("turn_end"));
    assert!(!agent.state().is_streaming);
    assert_eq!(agent.state().messages.len(), 3);
}

#[tokio::test]
async fn maintains_context_across_prompts() {
    let (agent, requests) = integration(guidance(), |index, request| {
        if index == 0 {
            return reply("Nice to meet you, Alice.");
        }
        let has_alice = request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "user" && message["content"].to_string().contains("Alice")
            });
        reply(if has_alice {
            "Your name is Alice."
        } else {
            "I do not know your name."
        })
    });
    agent.prompt("My name is Alice.").await.unwrap();
    assert_eq!(agent.state().messages.len(), 3);
    agent.prompt("What is my name?").await.unwrap();
    assert_eq!(agent.state().messages.len(), 5);
    assert!(
        text(&transcript(&agent)[4])
            .to_lowercase()
            .contains("alice")
    );
    assert_eq!(lock(&requests).len(), 2);
}

#[tokio::test]
async fn preserves_thinking_blocks() {
    let (agent, _) = integration(
        AgentInitialState {
            thinking_level: Some(ThinkingLevel::Low),
            ..guidance()
        },
        |_, _| {
            response(
                [
                    json!({"reasoning_content":"step by step"}),
                    json!({"content":"4"}),
                ],
                "stop",
            )
        },
    );
    agent.prompt("What is 2+2?").await.unwrap();
    let assistant = &transcript(&agent)[2];
    let content = assistant["content"].as_array().unwrap();
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["thinkingLevel"], "low");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "thinking");
    assert_eq!(content[0]["thinking"], "step by step");
    assert_eq!(content[1], json!({"type":"text","text":"4"}));
}

#[tokio::test]
async fn rejects_context_without_conversation_messages() {
    let (agent, requests) = integration(guidance(), |_, _| panic!("unexpected provider request"));
    assert_eq!(
        agent.r#continue().await.unwrap_err().message,
        "No messages to continue from"
    );
    assert!(lock(&requests).is_empty());
}

#[tokio::test]
async fn rejects_assistant_tail_without_queued_input() {
    let (agent, requests) = integration(guidance(), |_, _| panic!("unexpected provider request"));
    agent.set_messages(vec![Arc::new(answer("Hello")).into()]);
    assert_eq!(
        agent.r#continue().await.unwrap_err().message,
        "Cannot continue from message role: assistant"
    );
    assert!(lock(&requests).is_empty());
}

#[tokio::test]
async fn continues_from_user_message() {
    let (agent, _) = integration(guidance(), |_, request| {
        assert!(
            request.body["messages"]
                .to_string()
                .contains("Say exactly: HELLO WORLD")
        );
        reply("HELLO WORLD")
    });
    agent.set_messages(vec![user("Say exactly: HELLO WORLD")]);
    agent.r#continue().await.unwrap();
    let state = agent.state();
    assert!(!state.is_streaming);
    assert_eq!(roles(&state.messages), ["user", "assistant"]);
    assert!(
        text(&transcript(&agent)[1])
            .to_uppercase()
            .contains("HELLO WORLD")
    );
}

#[tokio::test]
async fn continues_from_tool_result() {
    let (agent, _) = integration(
        AgentInitialState {
            tools: vec![calculator(failing_tool())],
            ..guidance()
        },
        |_, request| {
            assert!(request.body["messages"].to_string().contains("5 + 3 = 8"));
            reply("The answer is 8.")
        },
    );
    let issuing = assistant(
        vec![call("calc-1", "calculate", json!({"expression":"5 + 3"}))],
        pixy_ai::types::StopReason::ToolUse,
    );
    agent.set_messages(vec![
        user("What is 5 + 3?"),
        Arc::new(issuing).into(),
        decode(json!({
            "role":"toolResult","toolCallId":"calc-1","toolName":"calculate",
            "content":[{"type":"text","text":"5 + 3 = 8"}],"isError":false,"timestamp":1
        })),
    ]);
    agent.r#continue().await.unwrap();
    let state = agent.state();
    assert!(!state.is_streaming);
    assert!(state.messages.len() >= 4);
    let last = json!(state.messages.last().unwrap());
    assert_eq!(last["role"], "assistant");
    assert!(text(&last).contains('8'));
}
