use super::request::system;
use super::*;
use pixy_ai::types::{CacheRetention, StreamHooks};
use tokio_util::sync::CancellationToken;

const THREAD_BETA: &str = "message-threads-2026-08-12";
const STRICT_ERROR: &str =
    "The compiled grammar is too large, which would cause performance issues.";

fn threaded(compat: Value) -> (Model, Arc<RecordingFetch>, AnthropicOptions) {
    let (fetch, mut options) = harness();
    options.stream.session_id = Some("test-session".into());
    let mut model = model(compat);
    model.base_url = "https://api.anthropic.com".into();
    (model, fetch, options)
}

async fn turn(
    model: &Model,
    options: &AnthropicOptions,
    messages: &[Message],
) -> SharedAssistantMessage {
    run(
        model,
        context_with(messages.to_vec(), vec![regular_tool("lookup")]),
        options.clone(),
    )
    .await
    .1
}

async fn say(
    model: &Model,
    options: &AnthropicOptions,
    messages: &mut Vec<Message>,
) -> SharedAssistantMessage {
    let reply = turn(model, options, messages).await;
    messages.push(history(&reply));
    reply
}

#[tokio::test]
async fn creates_and_continues_with_only_new_messages() {
    let (model, fetch, options) = threaded(Value::Null);
    let mut messages = vec![user("first")];
    say(&model, &options, &mut messages).await;
    messages.push(user("second"));
    say(&model, &options, &mut messages).await;
    let requests = fetch.requests();
    assert_eq!(requests[0].body["thread"], json!({"type":"create"}));
    assert_eq!(requests[0].body["tools"][0]["name"], "lookup");
    assert_eq!(requests[0].body["system"][0]["text"], "System prompt.");
    assert_eq!(
        requests[0].body["messages"][0]["content"],
        json!([{"type":"text","text":"first","cache_control":{"type":"ephemeral"}}])
    );
    assert_eq!(
        requests[1].body["thread"],
        json!({"type":"continue","previous_message_id":"msg_1"})
    );
    assert!(requests[1].body.get("tools").is_none());
    assert!(requests[1].body.get("system").is_none());
    assert_eq!(
        requests[1].body["messages"],
        json!([{"role":"user","content":[{"type":"text","text":"second","cache_control":{"type":"ephemeral"}}]}])
    );
    assert_eq!(requests[0].headers["anthropic-beta"], THREAD_BETA);
    assert_eq!(requests[1].headers["anthropic-beta"], THREAD_BETA);
}

#[tokio::test]
async fn continues_after_tool_use_and_normalizes_oauth_tool_names() {
    for (key, name) in [("test-key", "read"), ("sk-ant-oat-test", "Read")] {
        let (model, fetch, mut options) = threaded(Value::Null);
        options.stream.api_key = Some(key.into());
        fetch.push(sse([
            start("msg_tool", &model.id, json!({})),
            block(
                0,
                json!({"type":"tool_use","id":"toolu_1","name":name,"input":{}}),
            ),
            delta(
                0,
                json!({"type":"input_json_delta","partial_json":"{\"value\":\"x\"}"}),
            ),
            stop_block(0),
            message_delta("tool_use", json!({})),
            end(),
        ]));
        let mut messages = vec![user("look it up")];
        let tools = vec![regular_tool("read")];
        let (_, first) = run(
            &model,
            context_with(messages.clone(), tools.clone()),
            options.clone(),
        )
        .await;
        assert_eq!(wire(&first)["stopReason"], "toolUse");
        assert_eq!(wire(&first)["content"][0]["name"], "read");
        messages.push(history(&first));
        messages.push(message(
            json!({"role":"toolResult","toolCallId":"toolu_1","toolName":"read",
            "content":[{"type":"text","text":"result"}],"isError":false}),
        ));
        let (_, next) = run(&model, context_with(messages, tools), options).await;
        assert_eq!(wire(&next)["stopReason"], "stop");
        let request = &fetch.requests()[1];
        assert_eq!(
            request.body["thread"],
            json!({"type":"continue","previous_message_id":"msg_tool"})
        );
        assert_eq!(
            request.body["messages"].as_array().expect("messages").len(),
            1
        );
        assert_eq!(
            request.body["messages"][0]["content"][0]["tool_use_id"],
            "toolu_1"
        );
    }
}

#[tokio::test]
async fn continues_across_managed_effort_and_native_tool_changes() {
    let (mut model, fetch, mut options) = threaded(json!({
        "forceAdaptiveThinking":true,"supportsMidConvoEffort":true,
        "supportsMidConvoSystemMessages":true,"supportsMidConvoToolChanges":true,
    }));
    model.reasoning = true;
    options.thinking_enabled = Some(true);
    options.effort = Some("high".into());
    fetch.push(sse([
        start("msg_signed", &model.id, json!({})),
        block(
            0,
            json!({"type":"thinking","thinking":"thought","signature":"signed"}),
        ),
        stop_block(0),
        message_delta("end_turn", json!({})),
        end(),
    ]));
    let mut messages = vec![user("first")];
    say(&model, &options, &mut messages).await;
    messages.extend([
        system("Update", vec![regular_tool("new")], &[]),
        user("second"),
    ]);
    options.effort = Some("low".into());
    say(&model, &options, &mut messages).await;
    let requests = fetch.requests();
    assert_eq!(
        requests[0].body["messages"][1]["output_config"]["effort"],
        "high"
    );
    let next = &requests[1].body;
    assert_eq!(next["thread"]["previous_message_id"], "msg_signed");
    assert_eq!(next["messages"][0]["role"], "user");
    assert_eq!(next["messages"][1]["role"], "system");
    assert_eq!(
        next["messages"][1]["content"][1]["tool"]["definition"]["name"],
        "new"
    );
    assert_eq!(next["messages"][2]["output_config"]["effort"], "low");
}

#[tokio::test]
async fn starts_new_threads_after_fixed_settings_change_or_without_new_messages() {
    for change in [
        "system",
        "tools",
        "model",
        "choice",
        "cache",
        "thinking",
        "no new messages",
    ] {
        let (mut model, fetch, mut options) = threaded(Value::Null);
        if change == "thinking" {
            model.reasoning = true;
            options.thinking_enabled = Some(true);
            options.thinking_budget_tokens = Some(1024);
        }
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        if change != "no new messages" {
            messages.push(user("second"));
        }
        let mut second = context_with(messages, vec![regular_tool("lookup")]);
        match change {
            "system" => {
                second.messages[0] = system("New prompt", vec![regular_tool("lookup")], &[])
            }
            "tools" => {
                second.messages[0] = system(
                    "System prompt.",
                    vec![regular_tool("lookup"), regular_tool("new")],
                    &[],
                )
            }
            "model" => model.id = "different-model".into(),
            "choice" => options.tool_choice = Some(json!("any")),
            "cache" => options.stream.cache_retention = Some(CacheRetention::Long),
            "thinking" => options.thinking_budget_tokens = Some(2048),
            _ => {}
        }
        let (_, result) = run(&model, second, options).await;
        assert_eq!(wire(&result)["stopReason"], "stop");
        let requests = fetch.requests();
        assert_eq!(
            requests[1].body["thread"],
            json!({"type":"create"}),
            "{change}"
        );
        assert_eq!(
            requests[1].body["messages"]
                .as_array()
                .expect("messages")
                .len(),
            if change == "no new messages" { 2 } else { 3 }
        );
    }
}

#[derive(Default)]
struct CountPayload(Mutex<usize>);

impl StreamHooks for CountPayload {
    fn on_payload<'a>(
        &'a self,
        _: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            *self.0.lock().expect("payload count") += 1;
            Ok(())
        })
    }
}

#[tokio::test]
async fn recovers_rejected_continuations_with_a_full_new_thread() {
    for (code, status, retry) in [
        ("thread_not_found", 404, false),
        ("thread_already_continued", 400, false),
        ("thread_continue_in_flight", 400, false),
        ("thread_fingerprint_mismatch", 400, false),
        ("thread_continue_in_flight", 400, true),
    ] {
        let (model, fetch, mut options) = threaded(Value::Null);
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        messages.push(user("second"));
        if retry {
            options.stream.max_retries = 1;
            let mut overloaded = response_error(503, "overloaded_error", "overloaded", None);
            overloaded
                .headers
                .insert("retry-after-ms".into(), "0".into());
            fetch.push(overloaded);
        }
        let hooks = Arc::new(CountPayload::default());
        options.stream.hooks = Some(hooks.clone());
        fetch.push(response_error(
            status,
            "invalid_request_error",
            "thread rejected",
            Some(code),
        ));
        let result = say(&model, &options, &mut messages).await;
        assert_eq!(wire(&result)["stopReason"], "stop");
        assert_eq!(wire(&result)["diagnostics"][0]["details"]["reason"], code);
        assert_eq!(*hooks.0.lock().expect("payload count"), 1);
        let last = if retry { 3 } else { 2 };
        let requests = fetch.requests();
        assert!(
            requests[1..last]
                .iter()
                .all(|request| request.body["thread"]["type"] == "continue")
        );
        assert_eq!(requests[last].body["thread"], json!({"type":"create"}));
        assert_eq!(
            requests[last].body["messages"]
                .as_array()
                .expect("messages")
                .len(),
            3
        );
        assert_eq!(requests[last].body["system"][0]["text"], "System prompt.");
        assert_eq!(requests[last].headers["anthropic-beta"], THREAD_BETA);
        messages.push(user("third"));
        say(&model, &options, &mut messages).await;
        assert_eq!(
            fetch.requests()[last + 1].body["thread"],
            json!({"type":"continue","previous_message_id":format!("msg_{}",last+1)})
        );
    }
}

#[tokio::test]
async fn disables_unsupported_threads_only_after_resend_succeeds() {
    for (code, text, fail_again) in [
        (Some("thread_unsupported_request"), "rejected", false),
        (None, "thread: Extra inputs are not permitted", false),
        (None, "thread: Extra inputs are not permitted", true),
    ] {
        let (model, fetch, options) = threaded(Value::Null);
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        messages.push(user("second"));
        fetch.push(response_error(400, "invalid_request_error", text, code));
        if fail_again {
            fetch.push(response_error(
                400,
                "invalid_request_error",
                "Real problem",
                None,
            ));
        }
        let result = turn(&model, &options, &messages).await;
        assert_eq!(
            wire(&result)["diagnostics"][0]["details"]["reason"],
            code.unwrap_or("400")
        );
        if fail_again {
            assert!(
                wire(&result)["errorMessage"]
                    .as_str()
                    .expect("error")
                    .contains("Real problem")
            );
        } else {
            messages.push(history(&result));
        }
        messages.push(user("third"));
        say(&model, &options, &mut messages).await;
        let requests = fetch.requests();
        assert_eq!(requests[1].body["thread"]["type"], "continue");
        assert!(requests[2].body.get("thread").is_none());
        assert_eq!(requests[3].headers["anthropic-beta"], THREAD_BETA);
        assert_eq!(
            requests[3].body["thread"]["type"].as_str(),
            fail_again.then_some("create")
        );
    }
}

#[tokio::test]
async fn leaves_unrelated_http_errors_without_thread_fallback() {
    for (status, description) in [(400, "prompt is too long"), (404, "model not found")] {
        let (model, fetch, options) = threaded(Value::Null);
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        messages.push(user("second"));
        fetch.push(response_error(
            status,
            "invalid_request_error",
            description,
            None,
        ));
        let result = turn(&model, &options, &messages).await;
        assert!(
            wire(&result)["errorMessage"]
                .as_str()
                .expect("error")
                .contains(description)
        );
        assert!(wire(&result).get("diagnostics").is_none());
        assert_eq!(fetch.requests().len(), 2);
        turn(&model, &options, &messages).await;
        assert_eq!(fetch.requests()[2].body["thread"]["type"], "create");
    }
}

#[tokio::test]
async fn preserves_explicit_beta_overrides_during_thread_fallback() {
    for beta in [None, Some("fine-grained-tool-streaming-2025-05-14")] {
        let (model, fetch, mut options) = threaded(Value::Null);
        options
            .stream
            .headers
            .insert("anthropic-beta".into(), beta.map(str::to_owned));
        fetch.push(response_error(
            400,
            "invalid_request_error",
            "thread: Extra inputs are not permitted",
            None,
        ));
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        messages.push(user("second"));
        say(&model, &options, &mut messages).await;
        let requests = fetch.requests();
        assert_eq!(requests[0].body["thread"]["type"], "create");
        assert!(
            requests[1..]
                .iter()
                .all(|request| request.body.get("thread").is_none())
        );
        assert!(
            requests.iter().all(|request| request
                .headers
                .get("anthropic-beta")
                .map(String::as_str)
                == beta)
        );
    }
}

struct CancelOnStart(CancellationToken);

impl StreamHooks for CancelOnStart {
    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            if event["type"] == "message_start" {
                self.0.cancel();
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn does_not_store_aborted_incomplete_refused_or_fallback_replies() {
    for failure in ["abort", "sse error", "early end", "refusal", "fallback"] {
        let (model, fetch, mut options) = threaded(Value::Null);
        let signal = CancellationToken::new();
        let mut events = vec![
            start(
                "msg_bad",
                if failure == "fallback" {
                    "fallback"
                } else {
                    &model.id
                },
                json!({}),
            ),
            block(0, json!({"type":"text","text":"answer"})),
            stop_block(0),
        ];
        match failure {
            "abort" => {
                options.stream.hooks = Some(Arc::new(CancelOnStart(signal.clone())));
                options.stream.signal = Some(signal);
                events.extend([message_delta("end_turn", json!({})), end()]);
            }
            "sse error" => events.push(json!({"type":"error","error":{"message":"overloaded"}})),
            "early end" => events.push(message_delta("end_turn", json!({}))),
            "refusal" => events.extend([message_delta("refusal", json!({})), end()]),
            _ => events.extend([message_delta("end_turn", json!({})), end()]),
        }
        fetch.push(sse(events));
        let mut messages = vec![user("first")];
        let reply = say(&model, &options, &mut messages).await;
        assert_eq!(
            wire(&reply)["stopReason"],
            match failure {
                "abort" => "aborted",
                "fallback" => "stop",
                _ => "error",
            }
        );
        options.stream.signal = None;
        options.stream.hooks = None;
        messages.push(user("second"));
        say(&model, &options, &mut messages).await;
        assert_eq!(
            fetch.requests()[1].body["thread"],
            json!({"type":"create"}),
            "{failure}"
        );
    }
}

#[tokio::test]
async fn uses_threads_for_anthropic_endpoints_with_caching_enabled() {
    for (disable_cache, on_anthropic, expected) in [
        (false, true, true),
        (true, true, false),
        (false, false, false),
    ] {
        let (mut model, fetch, mut options) = threaded(Value::Null);
        model.provider = "anthropic-alias".into();
        if !on_anthropic {
            model.base_url = "https://gateway.example.com".into();
        }
        if disable_cache {
            options.stream.cache_retention = Some(CacheRetention::None);
        }
        let mut messages = vec![user("first")];
        say(&model, &options, &mut messages).await;
        messages.push(user("second"));
        say(&model, &options, &mut messages).await;
        let requests = fetch.requests();
        assert_eq!(
            requests[0]
                .headers
                .get("anthropic-beta")
                .map(String::as_str),
            expected.then_some(THREAD_BETA)
        );
        assert_eq!(
            requests[0].body["thread"]["type"].as_str(),
            expected.then_some("create")
        );
        assert_eq!(
            requests[1].body["thread"]["previous_message_id"].as_str(),
            expected.then_some("msg_1")
        );
    }
}

#[tokio::test]
async fn cache_warming_omits_thread_and_preserves_continuation() {
    let (model, fetch, options) = threaded(Value::Null);
    let mut messages = vec![user("first")];
    say(&model, &options, &mut messages).await;
    let mut warm = options.clone();
    warm.stream.disable_continuation = true;
    warm.stream.max_tokens = Some(1);
    turn(&model, &warm, &messages[..1]).await;
    messages.push(user("second"));
    say(&model, &options, &mut messages).await;
    let requests = fetch.requests();
    assert!(requests[1].body.get("thread").is_none());
    assert_eq!(requests[1].body["max_tokens"], 1);
    assert_eq!(requests[1].body["messages"], requests[0].body["messages"]);
    assert_eq!(requests[1].headers["anthropic-beta"], THREAD_BETA);
    assert_eq!(requests[2].body["thread"]["previous_message_id"], "msg_1");
}

fn strict_tool(name: &str, mode: Option<&str>) -> Arc<Tool> {
    tool(
        name,
        json!({"type":"object","properties":{"value":{"type":"string"},"optional":{"type":"number"}},
        "required":["value"]}),
        mode,
    )
}

fn strict_context() -> TranscriptContext {
    context_with(
        vec![user("hello")],
        vec![
            strict_tool("preferred", Some("prefer")),
            strict_tool("required", Some("require")),
            strict_tool("ordinary", None),
        ],
    )
}

#[tokio::test]
async fn falls_back_only_for_preferred_tools_and_keeps_required_schemas() {
    for error in [
        STRICT_ERROR,
        "Too many strict tools (32).",
        "Schemas contains too many parameters with union types (480).",
    ] {
        let (model, fetch, mut options) = threaded(json!({"supportsStrictTools":true}));
        options.stream.cache_retention = Some(CacheRetention::Long);
        fetch.push(response_error(400, "invalid_request_error", error, None));
        let (events, result) = run(&model, strict_context(), options).await;
        assert!(matches!(
            events.first(),
            Some(AssistantMessageEvent::Start { .. })
        ));
        assert_eq!(wire(&result)["stopReason"], "stop");
        assert_eq!(
            wire(&result)["diagnostics"][0]["type"],
            "anthropic_strict_tools_fallback"
        );
        let requests = fetch.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|request| request.body["thread"]["type"] == "create"
                    && request.body["stream"] == true)
        );
        let first = &requests[0].body["tools"];
        let second = &requests[1].body["tools"];
        assert_eq!(first[0]["strict"], true);
        assert_eq!(
            first[0]["input_schema"]["required"],
            json!(["value", "optional"])
        );
        assert_eq!(
            first[0]["input_schema"]["properties"]["optional"]["anyOf"],
            json!([{"type":"number"},{"type":"null"}])
        );
        assert!(second[0].get("strict").is_none());
        assert_eq!(second[0]["input_schema"]["required"], json!(["value"]));
        assert_eq!(second[1], first[1]);
        assert_eq!(second[1]["strict"], true);
        assert_eq!(second[2], first[2]);
        assert_eq!(second[2]["cache_control"]["ttl"], "1h");
    }
}

#[tokio::test]
async fn downgrades_preferred_inline_redefinitions() {
    let (fetch, mut options) = harness();
    options.stream.api_key = Some("sk-ant-oat-test".into());
    let model = model(
        json!({"supportsStrictTools":true,"supportsMidConvoSystemMessages":true,"supportsMidConvoToolChanges":true}),
    );
    let transcript = TranscriptContext {
        messages: vec![
            system("base", vec![strict_tool("lookup", Some("require"))], &[]),
            user("hello"),
            system("", vec![strict_tool("lookup", Some("prefer"))], &[]),
            system("", vec![strict_tool("lookup", Some("require"))], &[]),
        ],
    };
    fetch.push(response_error(
        400,
        "invalid_request_error",
        STRICT_ERROR,
        None,
    ));
    let (_, result) = run(&model, transcript, options).await;
    assert_eq!(wire(&result)["stopReason"], "stop");
    let requests = fetch.requests();
    let first = &requests[0].body;
    let second = &requests[1].body;
    assert_eq!(first["tools"], second["tools"]);
    assert_eq!(
        first["messages"][1]["content"][0]["tool"]["definition"]["strict"],
        true
    );
    assert!(
        second["messages"][1]["content"][0]["tool"]["definition"]
            .get("strict")
            .is_none()
    );
    assert_eq!(
        second["messages"][1]["content"][0]["tool"]["definition"]["input_schema"]["required"],
        json!(["value"])
    );
    assert_eq!(first["messages"][2], second["messages"][2]);
}

#[tokio::test]
async fn does_not_downgrade_when_no_preferred_strict_schema_or_wrong_error() {
    let unsupported = tool(
        "unsupported",
        json!({"type":"object","properties":{"n":{"type":"number","minimum":1}}}),
        Some("prefer"),
    );
    let required = strict_tool("required", Some("require"));
    let normal = strict_tool("ordinary", None);
    let preferred = strict_tool("preferred", Some("prefer"));
    for (tool, status, kind, error) in [
        (required, 400, "invalid_request_error", STRICT_ERROR),
        (normal, 400, "invalid_request_error", STRICT_ERROR),
        (unsupported, 400, "invalid_request_error", STRICT_ERROR),
        (
            preferred.clone(),
            400,
            "invalid_request_error",
            "invalid tool schema",
        ),
        (preferred.clone(), 400, "authentication_error", STRICT_ERROR),
        (preferred, 500, "invalid_request_error", STRICT_ERROR),
    ] {
        let (fetch, options) = harness();
        fetch.push(response_error(status, kind, error, None));
        let (_, result) = run(
            &model(json!({"supportsStrictTools":true})),
            context_with(vec![user("hello")], vec![tool]),
            options,
        )
        .await;
        assert_eq!(wire(&result)["stopReason"], "error");
        assert!(
            wire(&result)["errorMessage"]
                .as_str()
                .expect("error")
                .contains(error)
        );
        assert_eq!(fetch.requests().len(), 1);
    }
}

struct FailingPayload;

impl StreamHooks for FailingPayload {
    fn on_payload<'a>(
        &'a self,
        _: &'a mut Value,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async { Err(StreamError::new(STRICT_ERROR)) })
    }
}

struct CancelOnResponse(CancellationToken);

impl StreamHooks for CancelOnResponse {
    fn on_response<'a>(
        &'a self,
        _: &'a HttpResponseInfo,
        _: &'a Model,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async {
            self.0.cancel();
            Ok(())
        })
    }
}

#[tokio::test]
async fn never_retries_a_second_rejection_a_hook_error_a_stream_error_or_a_cancellation() {
    for failure in ["second rejection", "onPayload", "sse", "abort"] {
        let (fetch, mut options) = harness();
        let model = model(json!({"supportsStrictTools":true}));
        match failure {
            "second rejection" => {
                fetch.push(response_error(
                    400,
                    "invalid_request_error",
                    STRICT_ERROR,
                    None,
                ));
                fetch.push(response_error(
                    400,
                    "invalid_request_error",
                    "Required grammar is still too large",
                    None,
                ));
            }
            "onPayload" => options.stream.hooks = Some(Arc::new(FailingPayload)),
            "sse" => fetch.push(sse([
                json!({"type":"error","error":{"message":STRICT_ERROR}}),
            ])),
            _ => {
                fetch.push(response_error(
                    400,
                    "invalid_request_error",
                    STRICT_ERROR,
                    None,
                ));
                let signal = CancellationToken::new();
                options.stream.signal = Some(signal.clone());
                options.stream.hooks = Some(Arc::new(CancelOnResponse(signal)));
            }
        }
        let (_, result) = run(&model, strict_context(), options).await;
        assert_eq!(
            wire(&result)["stopReason"],
            if failure == "abort" {
                "aborted"
            } else {
                "error"
            }
        );
        let requests = fetch.requests();
        assert_eq!(
            requests.len(),
            match failure {
                "second rejection" => 2,
                "onPayload" => 0,
                _ => 1,
            }
        );
        if failure == "second rejection" {
            assert!(
                wire(&result)["errorMessage"]
                    .as_str()
                    .expect("error")
                    .contains("Required grammar is still too large")
            );
            assert_eq!(requests[1].body["tools"][1]["strict"], true);
        } else {
            assert!(wire(&result).get("diagnostics").is_none());
        }
    }
}

#[tokio::test]
async fn remembers_preferred_downgrade_by_session_until_cleanup() {
    for have_session in [false, true] {
        let (fetch, mut options) = harness();
        options.stream.session_id = have_session.then(|| "session".into());
        let model = model(json!({"supportsStrictTools":true}));
        fetch.push(response_error(
            400,
            "invalid_request_error",
            STRICT_ERROR,
            None,
        ));
        let (_, first) = run(&model, strict_context(), options.clone()).await;
        assert_eq!(wire(&first)["stopReason"], "stop");
        let (_, next) = run(&model, strict_context(), options.clone()).await;
        assert_eq!(wire(&next)["stopReason"], "stop");
        let requests = fetch.requests();
        assert_eq!(
            requests[2].body["tools"][0]["strict"].as_bool(),
            (!have_session).then_some(true)
        );
        assert_eq!(requests[2].body["tools"][1]["strict"], true);
        fetch.push(response_error(
            400,
            "invalid_request_error",
            "Required grammar is still too large",
            None,
        ));
        let required = context_with(
            vec![user("hello")],
            vec![strict_tool("required", Some("require"))],
        );
        let (_, rejected) = run(&model, required, options.clone()).await;
        assert_eq!(wire(&rejected)["stopReason"], "error");
        assert_eq!(fetch.requests().len(), 4);
        options
            .stream
            .session_resources
            .as_ref()
            .expect("resources")
            .cleanup_session("session");
        let (_, cleared) = run(&model, strict_context(), options).await;
        assert_eq!(wire(&cleared)["stopReason"], "stop");
        assert_eq!(fetch.requests()[4].body["tools"][0]["strict"], true);
    }
}

struct Gateway {
    upstream: Model,
    options: AnthropicOptions,
    contexts: Mutex<Vec<Value>>,
}

impl Fetch for Gateway {
    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async move {
            let sent = request.body["context"].clone();
            self.contexts.lock().expect("contexts").push(sent.clone());
            let transcript: TranscriptContext = serde_json::from_value(sent).expect("context");
            let (_, upstream) = run(&self.upstream, transcript, self.options.clone()).await;
            let upstream = wire(&upstream);
            let done = json!({"type": "done", "reason": upstream["stopReason"], "usage": upstream["usage"]});
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: 200,
                    headers: HttpHeaders::from([(
                        "content-type".into(),
                        "text/event-stream".into(),
                    )]),
                },
                body: Some(Box::pin(stream::iter([Ok(Bytes::from(format!(
                    "data: {done}\n\n"
                )))]))),
            })
        })
    }
}

#[tokio::test]
async fn preserves_prefer_through_pi_messages_so_the_gateways_anthropic_adapter_can_fall_back() {
    let (fetch, options) = harness();
    let upstream = model(json!({"supportsStrictTools": true}));
    fetch.push(response_error(
        400,
        "invalid_request_error",
        STRICT_ERROR,
        None,
    ));
    let transcript = context_with(
        vec![user("Hello")],
        vec![strict_tool("lookup", Some("prefer"))],
    );
    let gateway = Arc::new(Gateway {
        upstream,
        options,
        contexts: Mutex::default(),
    });
    let mut gateway_model = model(json!({}));
    gateway_model.api = "pi-messages".into();
    gateway_model.provider = "radius".into();
    gateway_model.base_url = "https://radius.example/v1".into();
    gateway_model.compat = None;
    let mut options = pixy_ai::api::pi_messages::PiMessagesOptions::default();
    options.stream.api_key = Some("radius-test".into());
    options.stream.fetch = Some(gateway.clone());

    let result =
        pixy_ai::api::pi_messages::stream(Arc::new(gateway_model), transcript.clone(), options)
            .result()
            .await
            .expect("result");

    assert_eq!(wire(&result)["stopReason"], "stop");
    let contexts = gateway.contexts.lock().expect("contexts");
    assert_eq!(
        contexts[0],
        serde_json::to_value(&transcript).expect("transcript")
    );
    let requests = fetch.requests();
    let strict: Vec<Option<bool>> = requests
        .iter()
        .map(|request| request.body["tools"][0]["strict"].as_bool())
        .collect();
    assert_eq!(strict, [Some(true), None]);
}
