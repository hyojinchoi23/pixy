use std::sync::Arc;

use chrono::DateTime;
use parking_lot::Mutex;
use pixy_agent::{Agent, AgentInitialState, AgentOptions};
use pixy_ai::{
    api::openai_completions::convert_messages,
    providers::faux::{faux_assistant_message, faux_provider, faux_tool_call},
    types::{Message, OpenAICompletionsCompat, StopReason},
};
use serde_json::json;

use super::*;
use crate::core::{
    agent_session::PromptOptions,
    model_runtime::{CreateModelRuntimeOptions, ModelsPath},
    resource_loader::{DefaultResourceLoader, DefaultResourceLoaderOptions},
    session_manager::{NewSessionOptions, SessionManager, share_session},
};

#[tokio::test]
async fn system_prompt_date_change_appends_only_the_environment_update() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "contents").unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        serde_json::from_value(json!({"toolMode": "direct"})).unwrap(),
        Default::default(),
    )));
    let loader = DefaultResourceLoader::new(
        &environment,
        dir.path(),
        dir.path(),
        settings.clone(),
        DefaultResourceLoaderOptions::default(),
    );
    let faux = faux_provider(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            faux_tool_call("read", json!({"path": "file.txt"}), Some("call_1".into())),
            Default::default(),
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    let mut model = (*faux.get_model(None).unwrap()).clone();
    model.reasoning = true;
    model.compat = Some(OpenAICompletionsCompat {
        supports_developer_role: Some(true),
        supports_mid_convo_system_messages: Some(true),
        ..Default::default()
    });
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runtime.set_runtime_api_key(&model.provider, "test-key".into());

    let before = DateTime::parse_from_rfc3339("2026-12-08T23:59:59+09:00").unwrap();
    let after = DateTime::parse_from_rfc3339("2026-12-09T00:00:00+09:00").unwrap();
    let clock = Arc::new(Mutex::new(before));
    let captures = Arc::new(Mutex::new(Vec::new()));
    let observed = captures.clone();
    let next_clock = clock.clone();
    let agent = Agent::new(AgentOptions {
        initial_state: Some(Arc::new(AgentInitialState {
            model: Some(Arc::new(model)),
            ..Default::default()
        })),
        stream_fn: Some(Arc::new(move |model, context, options| {
            let stream = faux
                .provider
                .stream_simple(model.clone(), context.clone(), options);
            *next_clock.lock() = after;
            observed.lock().push((model, context));
            Box::pin(async move { stream })
        })),
        ..Default::default()
    })
    .unwrap();
    let storage =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap();
    let config = AgentSessionConfig::new(
        agent,
        share_session(storage),
        settings,
        environment,
        Arc::new(Mutex::new(runtime)),
        Box::new(loader),
    );
    let session = AgentSession::new_inner(config, Box::new(move || *clock.lock())).await;

    session
        .prompt("read the file", PromptOptions::default())
        .await
        .unwrap();

    let captures = captures.lock();
    let [(model, first), (_, second)] = captures.as_slice() else {
        panic!("expected two model calls, got {}", captures.len());
    };
    let Some(Message::System(update)) = second.messages.last() else {
        panic!("expected an appended system update");
    };
    let updated_section = "<environment>\nDate: 2026-12-09 (UTC+09:00)\n</environment>";
    assert_eq!(
        update.sections,
        IndexMap::from([("environment".to_owned(), Some(updated_section.to_owned()))])
    );
    assert!(update.tools_added.is_empty() && update.tools_removed.is_empty());
    let first_wire = convert_messages(model, first).unwrap();
    let second_wire = convert_messages(model, second).unwrap();
    let first_bytes = serde_json::to_vec(&first_wire).unwrap();
    let second_bytes = serde_json::to_vec(&second_wire).unwrap();
    assert!(
        first_wire[0]["content"]
            .as_str()
            .unwrap()
            .contains("Date: 2026-12-08 (UTC+09:00)")
    );
    assert!(second_bytes.starts_with(&first_bytes[..first_bytes.len() - 1]));
    assert_eq!(
        second_wire.last().unwrap(),
        &json!({
            "role": "developer",
            "content": format!("Updated system prompt section \"environment\":\n\n{updated_section}"),
        })
    );
    assert!(session.messages().iter().any(|message| matches!(message,
        AgentMessage::Llm(Message::Assistant(reply)) if reply.stop_reason == StopReason::Stop
    )));

    let mut folding_model = (**model).clone();
    folding_model
        .compat
        .as_mut()
        .unwrap()
        .supports_mid_convo_system_messages = Some(false);
    let folded = convert_messages(&folding_model, second).unwrap();
    assert!(
        folded[0]["content"]
            .as_str()
            .unwrap()
            .contains(updated_section)
    );
    assert!(folded.iter().all(|message| {
        !message["content"].as_str().is_some_and(|content| {
            content.contains("2026-12-08") || content.contains("Updated system prompt section")
        })
    }));
}
