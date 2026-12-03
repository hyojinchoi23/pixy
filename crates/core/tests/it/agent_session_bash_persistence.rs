use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_core::core::{
    agent_session::{AgentSessionEvent, ExecuteBashOptions, PromptOptions},
    bash_executor::{BashResult, ChunkCallback},
    extensions::{CustomMessage, MessageContent, SendMessageOptions},
    session_manager::SessionStorage,
    tools::bash::{BashExecError, BashOperations, ExecOptions, ExecOutcome},
};
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{
    agent_session_compaction::{reply, tool_reply},
    session_support::{Harness, HarnessOptions, create_harness, role_of, text_result, text_tool},
};

type ExecFuture = BoxFuture<'static, Result<ExecOutcome, BashExecError>>;

fn entry_types(harness: &Harness) -> Vec<String> {
    harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .map(|entry| entry["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn last_role(harness: &Harness) -> Option<String> {
    harness.session.messages().last().map(role_of)
}

fn has_role(harness: &Harness, role: &str) -> bool {
    harness
        .session
        .messages()
        .iter()
        .any(|message| role_of(message) == role)
}

fn sample_result() -> BashResult {
    BashResult {
        output: "hi".to_owned(),
        exit_code: Some(0),
        cancelled: false,
        truncated: false,
        full_output_path: None,
        full_output_error: None,
    }
}

fn operations(
    run: impl Fn(String, PathBuf, ExecOptions) -> ExecFuture + Send + Sync + 'static,
) -> Arc<dyn BashOperations> {
    Arc::new(run)
}

fn emitting(chunks: Vec<Vec<u8>>) -> Arc<dyn BashOperations> {
    operations(move |_command, _cwd, options| {
        let chunks = chunks.clone();
        Box::pin(async move {
            for chunk in &chunks {
                (options.on_data)(chunk);
            }
            Ok(ExecOutcome { exit_code: Some(0) })
        })
    })
}

#[derive(Clone)]
struct Invocation {
    signal: Option<CancellationToken>,
    finish: Arc<Notify>,
}

fn controlled(invocations: Arc<Mutex<Vec<Invocation>>>) -> Arc<dyn BashOperations> {
    operations(move |_command, _cwd, options| {
        let finish = Arc::new(Notify::new());
        invocations.lock().push(Invocation {
            signal: options.signal.clone(),
            finish: finish.clone(),
        });
        Box::pin(async move {
            finish.notified().await;
            Ok(ExecOutcome { exit_code: Some(0) })
        })
    })
}

fn with_operations(operations: Arc<dyn BashOperations>) -> ExecuteBashOptions {
    ExecuteBashOptions {
        operations: Some(operations),
        ..Default::default()
    }
}

#[tokio::test]
async fn records_bash_results_immediately_while_idle() {
    let harness = create_harness(HarnessOptions::default()).await;

    harness
        .session
        .record_bash_result("echo hi", &sample_result(), None);

    assert!(!harness.session.has_pending_bash_messages());
    assert_eq!(last_role(&harness).as_deref(), Some("bashExecution"));
    assert!(entry_types(&harness).contains(&"message".to_owned()));
}

#[tokio::test]
async fn defers_bash_results_while_streaming_and_flushes_them_before_the_next_prompt() {
    let release = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let wait_tool = {
        let release = release.clone();
        let started = started.clone();
        text_tool("wait", move |_args| {
            let release = release.clone();
            let started = started.clone();
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(text_result("released"))
            })
        })
    };
    let harness = create_harness(HarnessOptions {
        tools: vec![wait_tool],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("done"),
        reply("after flush"),
    ]);

    let session = harness.session.clone();
    let first =
        tokio::spawn(async move { session.prompt("start", PromptOptions::default()).await });
    started.notified().await;
    harness
        .session
        .record_bash_result("echo hi", &sample_result(), None);

    assert!(harness.session.has_pending_bash_messages());
    assert!(!has_role(&harness, "bashExecution"));

    release.notify_one();
    first.await.unwrap().unwrap();

    assert!(!harness.session.has_pending_bash_messages());
    assert!(has_role(&harness, "bashExecution"));

    harness
        .session
        .prompt("next turn", PromptOptions::default())
        .await
        .unwrap();

    assert!(!harness.session.has_pending_bash_messages());
    assert!(has_role(&harness, "bashExecution"));
    assert!(entry_types(&harness).iter().any(|kind| kind == "message"));
}

#[tokio::test]
async fn executes_bash_commands_and_records_the_result() {
    let harness = create_harness(HarnessOptions::default()).await;

    let result = harness
        .session
        .execute_bash("printf 'hello'", None, ExecuteBashOptions::default())
        .await
        .unwrap();

    assert!(result.output.contains("hello"));
    assert_eq!(last_role(&harness).as_deref(), Some("bashExecution"));
}

#[tokio::test]
async fn cancels_running_bash_commands_with_abort_bash() {
    let harness = create_harness(HarnessOptions::default()).await;
    let started = Arc::new(Notify::new());
    let ops = {
        let started = started.clone();
        operations(move |_command, _cwd, options| {
            let started = started.clone();
            Box::pin(async move {
                started.notify_one();
                if let Some(signal) = options.signal {
                    signal.cancelled().await;
                }
                Err(BashExecError::Aborted)
            })
        })
    };

    let session = harness.session.clone();
    let bash = tokio::spawn(async move {
        session
            .execute_bash("sleep", None, with_operations(ops))
            .await
    });
    started.notified().await;
    assert!(harness.session.is_bash_running());
    harness.session.abort_bash();

    let result = bash.await.unwrap().unwrap();
    assert!(result.cancelled);
    assert!(!harness.session.is_bash_running());
}

async fn wait_for_invocations(invocations: &Arc<Mutex<Vec<Invocation>>>, count: usize) {
    while invocations.lock().len() < count {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn keeps_newer_bash_execution_tracked_when_an_older_execution_finishes() {
    let harness = create_harness(HarnessOptions::default()).await;
    let invocations = Arc::new(Mutex::new(Vec::new()));
    let ops = controlled(invocations.clone());

    let first_session = harness.session.clone();
    let first_ops = ops.clone();
    let first = tokio::spawn(async move {
        first_session
            .execute_bash("first", None, with_operations(first_ops))
            .await
    });
    wait_for_invocations(&invocations, 1).await;
    let second_session = harness.session.clone();
    let second = tokio::spawn(async move {
        second_session
            .execute_bash("second", None, with_operations(ops))
            .await
    });
    wait_for_invocations(&invocations, 2).await;

    let recorded = invocations.lock().clone();
    recorded[0].finish.notify_one();
    let first_result = first.await.unwrap().unwrap();
    let running_after_first_settles = harness.session.is_bash_running();

    harness.session.abort_bash();
    let second_was_aborted = recorded[1]
        .signal
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled);
    recorded[1].finish.notify_one();
    let second_result = second.await.unwrap().unwrap();

    assert!(!first_result.cancelled);
    assert!(running_after_first_settles);
    assert!(second_was_aborted);
    assert!(second_result.cancelled);
    assert!(!harness.session.is_bash_running());
}

#[tokio::test]
async fn aborts_all_active_bash_executions() {
    let harness = create_harness(HarnessOptions::default()).await;
    let invocations = Arc::new(Mutex::new(Vec::new()));
    let ops = controlled(invocations.clone());

    let first_session = harness.session.clone();
    let first_ops = ops.clone();
    let first = tokio::spawn(async move {
        first_session
            .execute_bash("first", None, with_operations(first_ops))
            .await
    });
    wait_for_invocations(&invocations, 1).await;
    let second_session = harness.session.clone();
    let second = tokio::spawn(async move {
        second_session
            .execute_bash("second", None, with_operations(ops))
            .await
    });
    wait_for_invocations(&invocations, 2).await;

    harness.session.abort_bash();
    let recorded = invocations.lock().clone();
    let aborted: Vec<bool> = recorded
        .iter()
        .map(|invocation| {
            invocation
                .signal
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        })
        .collect();
    for invocation in &recorded {
        invocation.finish.notify_one();
    }
    let results = [
        first.await.unwrap().unwrap(),
        second.await.unwrap().unwrap(),
    ];

    assert_eq!(aborted, [true, true]);
    assert_eq!(
        results
            .iter()
            .map(|result| result.cancelled)
            .collect::<Vec<_>>(),
        [true, true]
    );
    assert!(!harness.session.is_bash_running());
}

#[tokio::test]
async fn persists_user_assistant_tool_result_and_custom_messages_in_order() {
    let echo = text_tool("echo", |args| {
        Box::pin(async move {
            let text = args["text"].as_str().unwrap_or_default().to_owned();
            Ok(text_result(format!("echo:{text}")))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![echo],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        pixy_ai::providers::faux::faux_assistant_message(
            vec![pixy_ai::providers::faux::faux_tool_call(
                "echo",
                json!({"text": "hello"}),
                None,
            )],
            pixy_ai::providers::faux::FauxAssistantMessageOptions {
                stop_reason: Some(pixy_ai::types::StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        reply("done"),
    ]);

    harness
        .session
        .send_custom_message(
            CustomMessage {
                custom_type: "note".into(),
                content: MessageContent::Text("hello".into()),
                display: true,
                details: Some(json!({"a": 1})),
            },
            SendMessageOptions::default(),
        )
        .await
        .unwrap();
    harness
        .session
        .prompt("start", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(
        entry_types(&harness),
        [
            "custom_message",
            "message",
            "message",
            "message",
            "message",
            "message"
        ]
    );
    assert_eq!(
        harness.roles(),
        [
            "custom",
            "system",
            "user",
            "assistant",
            "toolResult",
            "assistant"
        ]
    );
}

#[tokio::test]
async fn does_not_emit_message_end_for_bash_execution_messages() {
    let harness = create_harness(HarnessOptions::default()).await;
    let roles = Arc::new(Mutex::new(Vec::new()));
    let sink = roles.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::MessageEnd { message } = event {
            sink.lock().push(role_of(message));
        }
    });

    harness
        .session
        .record_bash_result("echo hi", &sample_result(), None);
    unsubscribe();

    assert!(roles.lock().is_empty());
}

#[tokio::test]
async fn persists_aborted_assistant_messages() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply(&"x".repeat(20_000))]);
    let seen_update = Arc::new(Notify::new());
    let notify = seen_update.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::MessageUpdate { .. }) {
            notify.notify_one();
        }
    });

    let session = harness.session.clone();
    let prompt = tokio::spawn(async move { session.prompt("hi", PromptOptions::default()).await });
    seen_update.notified().await;
    harness.session.abort().await;
    let _ = prompt.await.unwrap();
    unsubscribe();

    let entries = harness.session_manager.lock().get_entries();
    let last = entries.last().unwrap();
    assert_eq!(last["type"], "message");
    assert_eq!(last["message"]["role"], "assistant");
    assert_eq!(last["message"]["stopReason"], "aborted");
}

#[tokio::test]
async fn records_bash_output_through_custom_operations() {
    let harness = create_harness(HarnessOptions::default()).await;

    let result = harness
        .session
        .execute_bash(
            "custom",
            None,
            with_operations(emitting(vec![b"hello from custom ops".to_vec()])),
        )
        .await
        .unwrap();

    assert!(result.output.contains("hello from custom ops"));
    assert_eq!(last_role(&harness).as_deref(), Some("bashExecution"));
}

#[tokio::test]
async fn streams_bash_output_to_the_callback_and_session_events() {
    let harness = create_harness(HarnessOptions::default()).await;
    let callback_deltas = Arc::new(Mutex::new(Vec::<String>::new()));
    let event_updates = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
    let sink = event_updates.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::BashExecutionUpdate { id, delta } = event {
            sink.lock().push((id.clone(), delta.clone()));
        }
    });
    let callback_sink = callback_deltas.clone();
    let on_chunk: ChunkCallback = Arc::new(move |delta: &str| {
        callback_sink.lock().push(delta.to_owned());
    });

    harness
        .session
        .execute_bash(
            "custom",
            Some(on_chunk),
            ExecuteBashOptions {
                id: Some("bash-1".to_owned()),
                operations: Some(emitting(vec![b"hello ".to_vec(), b"world".to_vec()])),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    unsubscribe();

    assert_eq!(*callback_deltas.lock(), ["hello ", "world"]);
    assert_eq!(
        *event_updates.lock(),
        [
            (Some("bash-1".to_owned()), "hello ".to_owned()),
            (Some("bash-1".to_owned()), "world".to_owned()),
        ]
    );
}

struct Chunked {
    output: String,
    streamed: String,
    recorded: Option<String>,
}

async fn run_chunks(
    chunks: Vec<Vec<u8>>,
    before_exit: Option<Arc<dyn Fn(String) + Send + Sync>>,
) -> Chunked {
    let harness = create_harness(HarnessOptions::default()).await;
    let deltas = Arc::new(Mutex::new(Vec::<String>::new()));
    let ops = {
        let deltas = deltas.clone();
        operations(move |_command, _cwd, options| {
            let chunks = chunks.clone();
            let deltas = deltas.clone();
            let before_exit = before_exit.clone();
            Box::pin(async move {
                for chunk in &chunks {
                    (options.on_data)(chunk);
                }
                tokio::task::yield_now().await;
                if let Some(before_exit) = before_exit {
                    before_exit(deltas.lock().join(""));
                }
                Ok(ExecOutcome { exit_code: Some(0) })
            })
        })
    };
    let sink = deltas.clone();
    let on_chunk: ChunkCallback = Arc::new(move |delta: &str| sink.lock().push(delta.to_owned()));
    let result = harness
        .session
        .execute_bash("custom", Some(on_chunk), with_operations(ops))
        .await
        .unwrap();
    let recorded = harness.session.messages().last().and_then(|message| {
        (role_of(message) == "bashExecution")
            .then(|| {
                serde_json::to_value(message).unwrap()["output"]
                    .as_str()
                    .map(str::to_owned)
            })
            .flatten()
    });
    let streamed = deltas.lock().join("");
    Chunked {
        output: result.output,
        streamed,
        recorded,
    }
}

fn bytes(chunks: &[&str]) -> Vec<Vec<u8>> {
    chunks
        .iter()
        .map(|chunk| chunk.as_bytes().to_vec())
        .collect()
}

#[tokio::test]
async fn strips_a_color_reset_split_inside_its_parameters() {
    let chunked = run_chunks(bytes(&["\x1b[31mERROR: file.py:1\x1b[0", "m\n"]), None).await;

    assert_eq!(chunked.output, "ERROR: file.py:1\n");
    assert_eq!(chunked.streamed, "ERROR: file.py:1\n");
    assert_eq!(chunked.recorded.as_deref(), Some("ERROR: file.py:1\n"));
}

#[tokio::test]
async fn strips_a_color_code_split_right_after_esc() {
    let chunked = run_chunks(bytes(&["before\x1b", "[32mafter\n"]), None).await;

    assert_eq!(chunked.output, "beforeafter\n");
    assert_eq!(chunked.streamed, "beforeafter\n");
}

#[tokio::test]
async fn strips_an_osc_sequence_split_before_its_terminator() {
    let chunked = run_chunks(bytes(&["a\x1b]0;window ", "title\x1b", "\\b\n"]), None).await;

    assert_eq!(chunked.output, "ab\n");
}

#[tokio::test]
async fn flushes_an_incomplete_multi_byte_character_at_the_end_of_output() {
    let mut chunks = bytes(&["ok"]);
    chunks.push("\u{e9}".as_bytes()[..1].to_vec());
    let chunked = run_chunks(chunks, None).await;

    assert_eq!(chunked.output, "ok\u{FFFD}");
    assert_eq!(chunked.streamed, "ok\u{FFFD}");
}

#[tokio::test]
async fn does_not_hold_back_output_behind_a_long_unterminated_sequence() {
    let long = "x".repeat(300);
    let streamed_before_exit = Arc::new(Mutex::new(String::new()));
    let sink = streamed_before_exit.clone();
    let before_exit: Arc<dyn Fn(String) + Send + Sync> =
        Arc::new(move |streamed| *sink.lock() = streamed);
    run_chunks(vec![format!("\x1b]{long}").into_bytes()], Some(before_exit)).await;

    assert_eq!(*streamed_before_exit.lock(), format!("]{long}"));
}
