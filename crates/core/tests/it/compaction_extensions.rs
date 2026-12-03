use std::sync::Arc;

use parking_lot::Mutex;
use pixy_core::core::{
    agent_session::PromptOptions,
    extensions::{
        CompactionResult as ExtensionCompaction, SessionBeforeCompactEvent,
        SessionBeforeCompactResult, SessionCompactEvent,
    },
    session_manager::SessionStorage,
};
use serde_json::{Value, json};

use crate::agent_session_compaction::{reply, settings};
use crate::session_support::{Factory, Harness, HarnessOptions, create_harness, factory};

type Log = Arc<Mutex<Vec<String>>>;

type BeforeHandler = Arc<
    dyn Fn(&SessionBeforeCompactEvent) -> Result<Option<SessionBeforeCompactResult>, String>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
struct Captured {
    before: Arc<Mutex<Vec<Value>>>,
    branch_entries: Arc<Mutex<Vec<usize>>>,
    compact: Arc<Mutex<Vec<(String, bool)>>>,
}

fn capturing_extension(
    name: &'static str,
    log: Log,
    captured: Captured,
    before: Option<BeforeHandler>,
) -> Factory {
    factory(move |api| {
        let (log_before, captured_before, before) = (log.clone(), captured.clone(), before.clone());
        api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
            log_before.lock().push(format!("{name}-before"));
            captured_before
                .before
                .lock()
                .push(event.preparation.clone());
            captured_before
                .branch_entries
                .lock()
                .push(event.branch_entries.len());
            match &before {
                Some(handler) => handler(event),
                None => Ok(None),
            }
        })?;
        let (log_after, captured_after) = (log.clone(), captured.clone());
        api.on_sync::<SessionCompactEvent>(move |event, _ctx| {
            log_after.lock().push(format!("{name}-after"));
            captured_after.compact.lock().push((
                event.compaction_entry["summary"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                event.from_extension,
            ));
            Ok(None)
        })?;
        Ok(())
    })
}

fn custom_compaction(summary: &'static str, tokens_before: Option<u64>) -> BeforeHandler {
    Arc::new(move |event| {
        Ok(Some(SessionBeforeCompactResult {
            cancel: None,
            compaction: Some(ExtensionCompaction {
                summary: summary.to_owned(),
                first_kept_entry_id: event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned),
                tokens_before: tokens_before
                    .unwrap_or_else(|| event.preparation["tokensBefore"].as_u64().unwrap_or(0)),
                details: None,
                usage: None,
            }),
        }))
    })
}

async fn session_with(extensions: Vec<Factory>) -> Harness {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: extensions,
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply("4"),
        reply("6"),
        reply("## Goal\nsummary"),
        reply("## Goal\nsummary"),
        reply("## Goal\nsummary"),
    ]);
    harness
}

async fn ask(harness: &Harness, text: &str) {
    harness
        .session
        .prompt(text, PromptOptions::default())
        .await
        .unwrap();
    harness.session.agent().wait_for_idle().await;
}

#[tokio::test]
async fn should_emit_before_compact_and_compact_events() {
    let captured = Captured::default();
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        captured.clone(),
        None,
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;
    ask(&harness, "What is 3+3? Reply with just the number.").await;

    harness.session.compact(None).await.unwrap();

    let before = captured.before.lock();
    assert_eq!(before.len(), 1);
    assert!(before[0]["messagesToSummarize"].is_array());
    assert!(before[0]["turnPrefixMessages"].is_array());
    assert!(before[0]["tokensBefore"].as_i64().unwrap() >= 0);
    assert!(before[0]["isSplitTurn"].is_boolean());
    assert_eq!(captured.branch_entries.lock().len(), 1);
    let compact = captured.compact.lock();
    assert_eq!(compact.len(), 1);
    assert!(!compact[0].0.is_empty());
    assert!(!compact[0].1);
}

#[tokio::test]
async fn should_allow_extensions_to_cancel_compaction() {
    let captured = Captured::default();
    let cancel: BeforeHandler = Arc::new(|_| {
        Ok(Some(SessionBeforeCompactResult {
            cancel: Some(true),
            compaction: None,
        }))
    });
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        captured.clone(),
        Some(cancel),
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;

    let error = harness.session.compact(None).await.unwrap_err();

    assert!(error.contains("Compaction cancelled"), "{error}");
    assert!(captured.compact.lock().is_empty());
}

#[tokio::test]
async fn should_allow_extensions_to_provide_custom_compaction() {
    let captured = Captured::default();
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        captured.clone(),
        Some(custom_compaction("Custom summary from extension", None)),
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;
    ask(&harness, "What is 3+3? Reply with just the number.").await;

    let result = harness.session.compact(None).await.unwrap();

    assert_eq!(result.summary, "Custom summary from extension");
    let compact = captured.compact.lock();
    assert_eq!(
        *compact,
        [("Custom summary from extension".to_owned(), true)]
    );
}

#[tokio::test]
async fn should_include_entries_in_compact_event_after_compaction_is_saved() {
    let captured = Captured::default();
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        captured.clone(),
        None,
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;

    harness.session.compact(None).await.unwrap();

    assert_eq!(captured.compact.lock().len(), 1);
    assert!(
        harness
            .session_manager
            .lock()
            .get_entries()
            .iter()
            .any(|entry| entry["type"] == "compaction")
    );
}

#[tokio::test]
async fn should_continue_with_default_compaction_if_extension_throws_error() {
    let captured = Captured::default();
    let throwing: BeforeHandler = Arc::new(|_| Err("Extension intentionally throws".to_owned()));
    let harness = session_with(vec![capturing_extension(
        "throwing-extension",
        Arc::default(),
        captured.clone(),
        Some(throwing),
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;

    let result = harness.session.compact(None).await.unwrap();

    assert!(!result.summary.is_empty());
    let compact = captured.compact.lock();
    assert_eq!(compact.len(), 1);
    assert!(!compact[0].1);
}

#[tokio::test]
async fn should_call_multiple_extensions_in_order() {
    let log: Log = Arc::default();
    let harness = session_with(vec![
        capturing_extension("extension1", log.clone(), Captured::default(), None),
        capturing_extension("extension2", log.clone(), Captured::default(), None),
    ])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;

    harness.session.compact(None).await.unwrap();

    assert_eq!(
        *log.lock(),
        [
            "extension1-before",
            "extension2-before",
            "extension1-after",
            "extension2-after"
        ]
    );
}

#[tokio::test]
async fn should_pass_correct_data_in_before_compact_event() {
    let captured = Captured::default();
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        captured.clone(),
        None,
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;
    ask(&harness, "What is 3+3? Reply with just the number.").await;

    harness.session.compact(None).await.unwrap();

    let before = captured.before.lock();
    let preparation = &before[0];
    assert!(preparation["isSplitTurn"].is_boolean());
    assert!(preparation["firstKeptEntryId"].is_string());
    assert!(preparation["messagesToSummarize"].is_array());
    assert!(preparation["turnPrefixMessages"].is_array());
    assert!(preparation["tokensBefore"].is_number());
    assert!(!captured.branch_entries.lock().is_empty());
    assert!(!harness.session_manager.lock().get_entries().is_empty());
}

#[tokio::test]
async fn should_use_extension_compaction_even_with_different_values() {
    let harness = session_with(vec![capturing_extension(
        "extension",
        Arc::default(),
        Captured::default(),
        Some(custom_compaction(
            "Custom summary with modified values",
            Some(999),
        )),
    )])
    .await;
    ask(&harness, "What is 2+2? Reply with just the number.").await;

    let result = harness.session.compact(None).await.unwrap();

    assert_eq!(result.summary, "Custom summary with modified values");
    assert_eq!(result.tokens_before, 999);
}
