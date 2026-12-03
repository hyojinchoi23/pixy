use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{FauxModelDefinition, FauxResponseStep, faux_assistant_message, faux_text},
    types::StopReason,
};
use pixy_core::core::{
    agent_session::PromptOptions,
    extensions::{
        CompactionReason, CompactionResult as ExtensionCompaction, SessionBeforeCompactEvent,
        SessionBeforeCompactResult,
    },
};
use serde_json::{Value, json};

use crate::agent_session_compaction::{
    AssistantOptions, append_assistant, append_user, assistant_for, compaction_ends,
    compaction_starts, error_reply, now, register_ambient_bearer_provider, reply, settings,
    sync_messages, usage_of,
};
use crate::session_support::{Factory, Harness, HarnessOptions, create_harness, factory};

type Preparation = (Value, CompactionReason, Option<String>);

fn collecting_extension(summary: &'static str, sink: Arc<Mutex<Vec<Preparation>>>) -> Factory {
    factory(move |api| {
        let sink = sink.clone();
        api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
            let first_kept = event.preparation["firstKeptEntryId"]
                .as_str()
                .map(str::to_owned);
            sink.lock().push((
                event.preparation["settings"].clone(),
                event.reason,
                first_kept.clone(),
            ));
            Ok(Some(SessionBeforeCompactResult {
                cancel: None,
                compaction: Some(ExtensionCompaction {
                    summary: summary.to_owned(),
                    first_kept_entry_id: first_kept,
                    tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                    details: Some(json!({})),
                    usage: None,
                }),
            }))
        })?;
        Ok(())
    })
}

fn seed_history(harness: &Harness, total_tokens: i64) -> String {
    let mut recent_user_id = String::new();
    for label in ["old", "recent"] {
        recent_user_id = append_user(harness, &format!("{label:x<400}"), now() - 2000);
        let mut assistant = assistant_for(
            harness,
            AssistantOptions {
                stop_reason: StopReason::Stop,
                error_message: None,
                total_tokens,
                timestamp: now() - 1000,
            },
        );
        assistant.content = vec![faux_text(format!("{label:y<400}"))];
        assistant.usage = usage_of(total_tokens);
        append_assistant(harness, &assistant);
    }
    sync_messages(harness);
    recent_user_id
}

fn model(id: &str, context_window: i64) -> FauxModelDefinition {
    FauxModelDefinition {
        id: id.to_owned(),
        context_window: Some(context_window),
        ..Default::default()
    }
}

async fn uses_model_token_settings(path: &str) {
    let preparations = Arc::new(Mutex::new(Vec::new()));
    let manual = path == "manual";
    let harness = create_harness(HarnessOptions {
        models: vec![model("faux-1", 4000)],
        settings: Some(settings(json!({"compaction": {
            "enabled": !manual,
            "reserveTokens": 10,
            "keepRecentTokens": 20000,
            "modelOverrides": {"faux/faux-1": {"reserveTokens": 2000, "keepRecentTokens": 150}},
        }}))),
        extension_factories: vec![collecting_extension(
            "compacted history",
            preparations.clone(),
        )],
        ..Default::default()
    })
    .await;
    let recent_user_id = seed_history(&harness, if path == "pre-prompt" { 2500 } else { 650 });

    if manual {
        harness.session.compact(None).await.unwrap();
    } else {
        harness.set_responses(match path {
            "overflow" => vec![error_reply("prompt is too long"), reply("recovered")],
            "post-run" => vec![reply(&"z".repeat(8000))],
            _ => vec![reply("done")],
        });
        harness
            .session
            .prompt("continue", PromptOptions::default())
            .await
            .unwrap();
    }

    let recorded = preparations.lock().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].0,
        json!({"enabled": !manual, "reserveTokens": 2000, "keepRecentTokens": 150})
    );
    let expected_reason = match path {
        "manual" => CompactionReason::Manual,
        "overflow" => CompactionReason::Overflow,
        _ => CompactionReason::Threshold,
    };
    assert_eq!(recorded[0].1, expected_reason);
    if manual || path == "pre-prompt" {
        assert_eq!(recorded[0].2.as_deref(), Some(recent_user_id.as_str()));
    }
    let ends = compaction_ends(&harness);
    assert_eq!(ends.len(), 1);
    match &ends[0] {
        pixy_core::core::agent_session::AgentSessionEvent::CompactionEnd {
            aborted,
            will_retry,
            result,
            ..
        } => {
            assert!(!aborted);
            assert_eq!(*will_retry, path == "overflow");
            assert_eq!(result.as_ref().unwrap().summary, "compacted history");
        }
        _ => unreachable!(),
    }
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn uses_model_token_settings_for_manual_compaction_and_extension_preparation() {
    uses_model_token_settings("manual").await;
}

#[tokio::test]
async fn uses_model_token_settings_for_pre_prompt_compaction_and_extension_preparation() {
    uses_model_token_settings("pre-prompt").await;
}

#[tokio::test]
async fn uses_model_token_settings_for_post_run_compaction_and_extension_preparation() {
    uses_model_token_settings("post-run").await;
}

#[tokio::test]
async fn uses_model_token_settings_for_overflow_compaction_and_extension_preparation() {
    uses_model_token_settings("overflow").await;
}

#[tokio::test]
async fn uses_the_newly_selected_model_without_changing_ordinary_settings() {
    let preparations = Arc::new(Mutex::new(Vec::new()));
    let harness = create_harness(HarnessOptions {
        models: vec![model("small", 4000), model("big", 10000)],
        settings: Some(settings(json!({"compaction": {
            "reserveTokens": 10,
            "modelOverrides": {"faux/big": {"reserveTokens": 8000, "keepRecentTokens": 150}},
        }}))),
        extension_factories: vec![collecting_extension("big model summary", preparations)],
        ..Default::default()
    })
    .await;
    seed_history(&harness, 2500);
    harness.set_responses(vec![reply("small response"), reply("big response")]);
    harness
        .session
        .prompt("continue on small", PromptOptions::default())
        .await
        .unwrap();
    assert!(compaction_starts(&harness).is_empty());

    seed_history(&harness, 2500);
    harness
        .session
        .set_model(harness.faux.get_model(Some("big")).unwrap())
        .await
        .unwrap();
    harness
        .session
        .prompt("continue on big", PromptOptions::default())
        .await
        .unwrap();

    let ends = compaction_ends(&harness);
    assert_eq!(ends.len(), 1);
    match &ends[0] {
        pixy_core::core::agent_session::AgentSessionEvent::CompactionEnd { result, .. } => {
            assert_eq!(result.as_ref().unwrap().summary, "big model summary")
        }
        _ => unreachable!(),
    }
    assert_eq!(
        harness
            .session
            .settings_manager()
            .lock()
            .get_compaction_reserve_tokens(None)
            .unwrap(),
        10
    );
    harness
        .session
        .set_model(harness.faux.get_model(Some("small")).unwrap())
        .await
        .unwrap();
    let small = harness.session.model();
    assert_eq!(
        harness
            .session
            .settings_manager()
            .lock()
            .get_compaction_reserve_tokens(small.as_deref())
            .unwrap(),
        10
    );
}

#[tokio::test]
async fn captures_model_identity_before_awaiting_summarization_auth() {
    let harness = create_harness(HarnessOptions {
        models: vec![
            FauxModelDefinition {
                id: "first".to_owned(),
                ..Default::default()
            },
            FauxModelDefinition {
                id: "second".to_owned(),
                ..Default::default()
            },
        ],
        without_configured_auth: true,
        settings: Some(settings(json!({"compaction": {"modelOverrides": {
            "faux/first": {"reserveTokens": 2000, "keepRecentTokens": 150},
            "faux/second": {"reserveTokens": 4000, "keepRecentTokens": 20000},
        }}}))),
        ..Default::default()
    })
    .await;
    let session = harness.session.clone();
    let second = harness.faux.get_model(Some("second")).unwrap();
    register_ambient_bearer_provider(
        &harness,
        Some(Arc::new(move || session.agent().set_model(second.clone()))),
    );
    seed_history(&harness, 650);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sink = requests.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        sink.lock().push(request.model.id.clone());
        Box::pin(async {
            Ok(faux_assistant_message(
                "summary",
                pixy_ai::providers::faux::FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    harness.session.compact(None).await.unwrap();

    assert_eq!(*requests.lock(), vec!["first".to_owned()]);
    assert_eq!(harness.session.model().unwrap().id, "second");
}
