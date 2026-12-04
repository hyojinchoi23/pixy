use std::sync::Arc;

use futures::{FutureExt, future::BoxFuture};
use parking_lot::Mutex;
use pixy_core::{
    core::{
        extensions::{
            ExtensionFuture, ExtensionMode, ExtensionRunner, ExtensionUIContext, NotificationLevel,
            UiRequest, UiResponse,
        },
        session_environment::SessionEnvironment,
    },
    extensions::llama::{
        client::{
            LlamaFailure, LlamaModelInfo, LlamaProgress, LlamaResult, SseDecoder, format_bytes,
        },
        create_llama_extension, parse_hugging_face_model,
        ui::{
            ConnectionChoice, LlamaManagerAction, LlamaUi, ModelSearch, ProgressOptions,
            ProgressOutcome, ProgressState, PromptLlamaUi, compact_count, context_label,
            model_description, run_with_progress,
        },
    },
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn info(value: serde_json::Value) -> LlamaModelInfo {
    serde_json::from_value(value).unwrap()
}

#[test]
fn formats_byte_counts_like_the_original() {
    assert_eq!(format_bytes(512.0), "512 B");
    assert_eq!(format_bytes(1024.0), "1.00 KiB");
    assert_eq!(format_bytes(1152.0), "1.13 KiB");
    assert_eq!(format_bytes(10.0 * 1024.0 * 1024.0), "10.0 MiB");
    assert_eq!(format_bytes(5.5 * 1024.0 * 1024.0 * 1024.0), "5.50 GiB");
}

#[test]
fn splits_hugging_face_model_references_at_the_quantization_colon() {
    assert_eq!(
        parse_hugging_face_model("owner/repo"),
        ("owner/repo".to_owned(), None)
    );
    assert_eq!(
        parse_hugging_face_model("owner/repo:Q4_K_M"),
        ("owner/repo".to_owned(), Some("Q4_K_M".to_owned()))
    );
}

#[test]
fn describes_models_for_the_manager_list() {
    assert_eq!(
        model_description(&info(
            json!({"id": "a", "status": {"value": "loaded"}, "meta": {"n_ctx": 65536}})
        )),
        "loaded · 66k context"
    );
    assert_eq!(
        model_description(&info(json!({"id": "a", "status": {"value": "unloaded"}}))),
        ""
    );
    assert_eq!(
        model_description(&info(
            json!({"id": "a", "status": {"value": "downloading"}})
        )),
        "downloading"
    );
    assert_eq!(
        context_label(&info(json!({
            "id": "a",
            "status": {"value": "loading", "args": ["llama-server", "-c", "512"]}
        }))),
        Some("512".to_owned())
    );
    assert_eq!(compact_count(1200.0), "1.2k");
    assert_eq!(compact_count(2_500_000.0), "2.5M");
}

#[test]
fn decodes_server_sent_events_across_chunks_and_line_endings() {
    let mut decoder = SseDecoder::default();
    assert!(decoder.push(b"event: ping\r").is_empty());
    assert!(decoder.push(b"\ndata: one\ndata: tw").is_empty());
    let events = decoder.push("o\r\n\r\n: comment\ndata: é".as_bytes());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.as_deref(), Some("ping"));
    assert_eq!(events[0].data, "one\ntwo");
    let rest = decoder.end();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].data, "é");
}

struct ScriptedUi {
    stop: bool,
    confirmed: Mutex<Vec<String>>,
}

impl LlamaUi for ScriptedUi {
    fn show_models<'a>(
        &'a self,
        _server_url: &'a str,
        _models: &'a [LlamaModelInfo],
    ) -> BoxFuture<'a, LlamaManagerAction> {
        async { LlamaManagerAction::Close }.boxed()
    }

    fn select<'a>(
        &'a self,
        _title: &'a str,
        _options: Vec<String>,
    ) -> BoxFuture<'a, Option<usize>> {
        async { None }.boxed()
    }

    fn confirm<'a>(&'a self, title: &'a str, message: &'a str) -> BoxFuture<'a, bool> {
        self.confirmed.lock().push(format!("{title}|{message}"));
        async { true }.boxed()
    }

    fn connection_error<'a>(
        &'a self,
        _server_url: &'a str,
        _message: &'a str,
    ) -> BoxFuture<'a, ConnectionChoice> {
        async { ConnectionChoice::Close }.boxed()
    }

    fn search_models(&self, _search: ModelSearch) -> BoxFuture<'_, Option<String>> {
        async { None }.boxed()
    }

    fn show_status(&self, _title: &str, _message: &str) {}

    fn progress(&self, _state: ProgressState) -> BoxFuture<'_, ()> {
        if self.stop {
            async {}.boxed()
        } else {
            futures::future::pending().boxed()
        }
    }

    fn update_progress(&self, _state: &ProgressState) {}
}

fn options(
    cancelled: Arc<Mutex<bool>>,
    run: impl FnOnce(CancellationToken) -> BoxFuture<'static, LlamaResult<u32>> + Send + 'static,
) -> ProgressOptions<u32> {
    ProgressOptions {
        title: "Loading model".into(),
        model: "m".into(),
        initial_message: "Starting…".into(),
        cancel_title: "Stop loading?".into(),
        cancel_message: "m".into(),
        run: Box::new(move |signal, update| {
            update(LlamaProgress::message("Working"));
            run(signal)
        }),
        cancel: Box::new(move || {
            *cancelled.lock() = true;
            async { Ok(()) }.boxed()
        }),
    }
}

#[tokio::test]
async fn run_with_progress_returns_the_value_of_a_finished_run() {
    let ui = ScriptedUi {
        stop: false,
        confirmed: Mutex::default(),
    };
    let outcome = run_with_progress(
        &ui,
        options(Arc::default(), |_| {
            async {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                Ok(7)
            }
            .boxed()
        }),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ProgressOutcome::Done(7)));
}

#[tokio::test]
async fn run_with_progress_stops_the_run_after_the_user_confirms() {
    let ui = ScriptedUi {
        stop: true,
        confirmed: Mutex::default(),
    };
    let cancelled = Arc::new(Mutex::new(false));
    let outcome = run_with_progress(
        &ui,
        options(cancelled.clone(), |signal| {
            async move {
                signal.cancelled().await;
                Err(LlamaFailure::Cancelled)
            }
            .boxed()
        }),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, ProgressOutcome::Cancelled));
    assert!(*cancelled.lock());
    assert_eq!(*ui.confirmed.lock(), ["Stop loading?|m"]);
}

struct Capture(Mutex<Vec<(String, NotificationLevel)>>);

impl ExtensionUIContext for Capture {
    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        self.0.lock().push((
            message.to_owned(),
            level.expect("llama always passes a level"),
        ));
    }
}

#[tokio::test]
async fn llama_command_reports_that_it_needs_interactive_mode() {
    let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
    runner
        .register_extension(
            "builtin:llama.cpp",
            create_llama_extension(Default::default()),
        )
        .unwrap();
    let ui = Arc::new(Capture(Mutex::default()));
    runner.set_ui_context(Some(ui.clone()), ExtensionMode::Print);
    let command = runner.get_command("llama").unwrap();
    (command.command.options.handler)((String::new(), runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(
        *ui.0.lock(),
        [(
            "/llama is available in interactive mode".to_owned(),
            NotificationLevel::Warning
        )]
    );
}

struct SelectReply {
    title: &'static str,
    options: &'static [&'static str],
    reply: &'static str,
}

impl ExtensionUIContext for SelectReply {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        async move {
            let UiRequest::Select { title, options, .. } = request else {
                panic!("expected a selection");
            };
            assert_eq!(title, self.title);
            assert_eq!(options, self.options);
            Ok(UiResponse::Text(self.reply.to_owned()))
        }
        .boxed()
    }
}

#[tokio::test]
async fn llama_dialogs_keep_their_labels_and_accept_the_wire_reply() {
    for (reply, expected) in [("Yes", true), ("No", false), ("unknown", false)] {
        let ui = PromptLlamaUi::new(Arc::new(SelectReply {
            title: "Stop loading?\nm",
            options: &["Yes", "No"],
            reply,
        }));
        assert_eq!(ui.confirm("Stop loading?", "m").await, expected);
    }
    for (reply, expected) in [
        ("Retry", ConnectionChoice::Retry),
        ("Close", ConnectionChoice::Close),
        ("unknown", ConnectionChoice::Close),
    ] {
        let ui = PromptLlamaUi::new(Arc::new(SelectReply {
            title: "llama.cpp unavailable\nhttp://localhost\n\nCould not connect to the server.",
            options: &["Retry", "Close"],
            reply,
        }));
        assert_eq!(
            ui.connection_error("http://localhost", "Could not connect to the server.")
                .await,
            expected
        );
    }
}
