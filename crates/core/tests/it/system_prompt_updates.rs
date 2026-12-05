use std::sync::Arc;

use futures::FutureExt;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseFactory, FauxResponseStep, faux_assistant_message,
        faux_tool_call,
    },
    types::StopReason,
};
use pixy_core::core::{
    agent_session::PromptOptions,
    extensions::{BeforeAgentStartEvent, BeforeAgentStartEventResult},
    system_prompt::{
        BuildSystemPromptOptions, build_system_prompt_sections, build_system_prompt_state,
        diff_system_prompt_sections,
    },
};
use serde_json::{Value, json};

use crate::session_support::{
    Harness, HarnessOptions, create_harness, factory, text_result, text_tool,
};

type Requests = Arc<Mutex<Vec<Value>>>;

fn recording(
    requests: &Requests,
    response: impl Fn() -> pixy_ai::types::AssistantMessage + Send + Sync + 'static,
) -> FauxResponseStep {
    let requests = requests.clone();
    let response = Arc::new(response);
    let step: FauxResponseFactory = Arc::new(move |request| {
        requests
            .lock()
            .push(serde_json::to_value(&request.context).expect("context"));
        let message = response();
        async move { Ok(message) }.boxed()
    });
    FauxResponseStep::Factory(step)
}

fn text(
    text: &'static str,
) -> impl Fn() -> pixy_ai::types::AssistantMessage + Send + Sync + 'static {
    move || faux_assistant_message(text, FauxAssistantMessageOptions::default())
}

fn messages_of(harness: &Harness) -> Vec<Value> {
    harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).expect("message"))
        .collect()
}

fn system_messages(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|message| message["role"] == "system")
        .collect()
}

fn roles(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message["role"].as_str().unwrap_or_default())
        .collect()
}

fn request_messages(request: &Value) -> Vec<Value> {
    request["messages"].as_array().cloned().unwrap_or_default()
}

fn names(tools: &Value) -> Vec<&str> {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

fn text_of(message: &Value) -> String {
    let content = match &message["content"] {
        Value::String(text) => text.clone(),
        other => other
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    std::iter::once(content)
        .chain(
            message["sections"]
                .as_object()
                .into_iter()
                .flat_map(|sections| sections.values())
                .filter_map(|section| section.as_str().map(str::to_owned)),
        )
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn fold_system_messages(messages: &[Value]) -> (Vec<String>, String) {
    let mut tools: Vec<String> = Vec::new();
    let mut sections: IndexMap<String, String> = IndexMap::new();
    let mut content = Vec::new();
    for message in system_messages(messages) {
        let own = text_of(&json!({"content": message["content"]}));
        if !own.is_empty() {
            content.push(own);
        }
        for (name, value) in message["sections"].as_object().into_iter().flatten() {
            match value.as_str() {
                Some(text) => {
                    sections.insert(name.clone(), text.to_owned());
                }
                None => {
                    sections.shift_remove(name);
                }
            }
        }
        for removed in message["toolsRemoved"].as_array().into_iter().flatten() {
            tools.retain(|name| Some(name.as_str()) != removed["name"].as_str());
        }
        for added in message["toolsAdded"].as_array().into_iter().flatten() {
            tools.push(added["name"].as_str().unwrap_or_default().to_owned());
        }
    }
    let prompt = content
        .into_iter()
        .chain(sections.into_values())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (tools, prompt)
}

async fn prompt(harness: &Harness, text: &str) {
    harness
        .session
        .prompt(text, PromptOptions::default())
        .await
        .expect("prompt");
}

async fn default_tools_harness() -> Harness {
    create_harness(HarnessOptions {
        uses_default_tools: true,
        ..Default::default()
    })
    .await
}

#[tokio::test]
async fn declares_the_prompt_and_tools_once_and_reuses_them_across_resume() {
    let harness = default_tools_harness().await;
    harness.set_responses(vec![
        faux_assistant_message("first", Default::default()).into(),
        faux_assistant_message("second", Default::default()).into(),
    ]);

    prompt(&harness, "one").await;
    prompt(&harness, "two").await;

    let entries = harness.session_manager.lock().get_entries();
    let system_entries = entries
        .iter()
        .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "system")
        .count();
    assert_eq!(system_entries, 1);
    let messages = messages_of(&harness);
    assert_eq!(
        roles(&messages),
        ["system", "user", "assistant", "user", "assistant"]
    );
    let head = &messages[0];
    assert_eq!(head["content"], "");
    let sections: Vec<&str> = head["sections"]
        .as_object()
        .expect("sections")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(sections, ["preamble", "tools", "rules", "docs", "cwd"]);
    assert_eq!(
        names(&head["toolsAdded"]),
        ["read", "bash", "edit", "write", "grep", "find", "webfetch"]
    );
    assert_eq!(text_of(head), harness.session.system_prompt());
}

#[tokio::test]
async fn does_not_patch_the_prompt_when_the_active_tools_are_only_reordered() {
    let harness = default_tools_harness().await;
    harness.set_responses(vec![
        faux_assistant_message("first", Default::default()).into(),
        faux_assistant_message("second", Default::default()).into(),
    ]);
    prompt(&harness, "one").await;
    let before = harness.session.get_active_tool_names();
    let mut reversed = before.clone();
    reversed.reverse();

    harness.session.set_active_tools_by_name(&reversed);

    assert_eq!(harness.session.get_active_tool_names(), before);
    prompt(&harness, "two").await;
    assert_eq!(system_messages(&messages_of(&harness)).len(), 1);
}

#[tokio::test]
async fn opens_a_transcript_without_a_system_message_and_declares_the_prompt_on_the_first_request()
{
    let harness = create_harness(HarnessOptions::default()).await;
    harness
        .session_manager
        .lock()
        .append_message(pixy_core::core::messages::AgentMessage::new(
            json!({"role": "user", "content": "existing", "timestamp": 1}),
        ))
        .unwrap();
    harness.session.refresh_context();

    let messages = messages_of(&harness);
    assert_eq!(roles(&messages), ["user"]);
    let context = harness.session_manager.lock().build_session_context();
    assert_eq!(context.messages.len(), 1);
    assert!(system_messages(&messages).is_empty());
}

fn previous_of(sections: &IndexMap<String, String>) -> IndexMap<String, Option<String>> {
    sections
        .iter()
        .map(|(name, text)| (name.clone(), Some(text.clone())))
        .collect()
}

fn options(custom_prompt: Option<&str>, sections: &[(&str, &str)]) -> BuildSystemPromptOptions {
    BuildSystemPromptOptions {
        custom_prompt: custom_prompt.map(str::to_owned),
        cwd: "/tmp".into(),
        sections: sections
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn diffs_sections_into_a_patch() {
    let previous =
        build_system_prompt_sections(options(None, &[("plan_mode", "Plan only.")])).unwrap();
    let current =
        build_system_prompt_sections(options(None, &[("plan_mode", "Implementation allowed.")]))
            .unwrap();

    let patch = diff_system_prompt_sections(&previous_of(&previous), &current).unwrap();
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        json!({"plan_mode": "<plan_mode>\nImplementation allowed.\n</plan_mode>"})
    );
    assert!(diff_system_prompt_sections(&previous_of(&previous), &previous).is_none());
    let removed = build_system_prompt_sections(options(None, &[])).unwrap();
    assert_eq!(
        serde_json::to_value(
            diff_system_prompt_sections(&previous_of(&previous), &removed).unwrap()
        )
        .unwrap(),
        json!({"plan_mode": null})
    );
}

#[test]
fn keeps_the_preamble_untagged_and_replaces_it_like_any_section() {
    let previous = build_system_prompt_sections(options(Some("You are A."), &[])).unwrap();
    let current = build_system_prompt_sections(options(Some("You are B."), &[])).unwrap();
    assert_eq!(previous["preamble"], "You are A.");
    assert_eq!(
        serde_json::to_value(
            diff_system_prompt_sections(&previous_of(&previous), &current).unwrap()
        )
        .unwrap(),
        json!({"preamble": "You are B."})
    );

    let forced = build_system_prompt_state(BuildSystemPromptOptions {
        force_system_prompt: Some("Exact prompt.".into()),
        cwd: "/tmp".into(),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(forced.content, "Exact prompt.");
    assert!(forced.sections.is_none());
    let state = build_system_prompt_state(options(None, &[])).unwrap();
    assert_eq!(state.content, "");
    assert_eq!(
        state.sections,
        Some(build_system_prompt_sections(options(None, &[])).unwrap())
    );
    let error = build_system_prompt_sections(options(None, &[("preamble", "x")])).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Invalid system prompt section name")
    );
}

#[tokio::test]
async fn a_forced_prompt_is_sent_as_the_leading_prompt_for_the_run_and_never_recorded() {
    let turn = Arc::new(Mutex::new(0));
    let counter = turn.clone();
    let extension = factory(move |api| {
        let counter = counter.clone();
        api.on_sync::<BeforeAgentStartEvent>(move |event, _ctx| {
            let mut turn = counter.lock();
            *turn += 1;
            if *turn == 3 {
                event
                    .prompt
                    .options
                    .write()
                    .sections
                    .insert("plan_mode".into(), "Plan only.".into());
            }
            Ok(
                (*turn == 2 || *turn == 3).then(|| BeforeAgentStartEventResult {
                    system_prompt: Some("Exact prompt.".into()),
                    ..Default::default()
                }),
            )
        })?;
        Ok(())
    });
    let harness = create_harness(HarnessOptions {
        uses_default_tools: true,
        extension_factories: vec![extension],
        ..Default::default()
    })
    .await;
    let requests: Requests = Arc::default();
    harness.set_responses(
        ["one", "two", "three", "four"]
            .into_iter()
            .map(|word| recording(&requests, text(word)))
            .collect(),
    );

    for word in ["one", "two", "three", "four"] {
        prompt(&harness, word).await;
    }

    let requests: Vec<Vec<Value>> = requests.lock().iter().map(request_messages).collect();
    let system: Vec<Vec<&Value>> = requests
        .iter()
        .map(|messages| system_messages(messages))
        .collect();
    assert_eq!(
        system.iter().map(Vec::len).collect::<Vec<_>>(),
        [1, 1, 1, 3]
    );

    let forced = system[1].last().unwrap();
    assert_eq!(forced["role"], "system");
    assert_eq!(forced["content"], "Exact prompt.");
    assert_eq!(forced["toolsAdded"], system[0][0]["toolsAdded"]);
    assert_eq!(forced["timestamp"], system[0][0]["timestamp"]);
    assert!(forced.get("sections").is_none_or(Value::is_null));
    assert_eq!(system[2].last().unwrap(), forced);
    assert_eq!(text_of(system[2].last().unwrap()), "Exact prompt.");
    assert_eq!(
        roles(&requests[2]),
        ["system", "user", "assistant", "user", "assistant", "user"]
    );

    let messages = messages_of(&harness);
    let recorded: Vec<&Value> = system_messages(&messages)
        .into_iter()
        .map(|message| &message["sections"])
        .collect();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0], &system[0][0]["sections"]);
    assert_eq!(
        recorded[1],
        &json!({"plan_mode": "<plan_mode>\nPlan only.\n</plan_mode>"})
    );
    assert_eq!(recorded[2], &json!({"plan_mode": null}));
}

fn registered_tools() -> crate::session_support::Factory {
    factory(|api| {
        for name in ["first", "second"] {
            let mut definition = text_tool(name, move |_args| {
                Box::pin(async move { Ok(text_result(name)) })
            });
            definition.options.prompt_snippet = Some(format!("{name} prompt snippet"));
            definition.options.prompt_guidelines = vec![format!("Use {name} carefully.")];
            api.register_tool(definition)?;
        }
        Ok(())
    })
}

#[tokio::test]
async fn set_active_tools_emits_prompt_sections_and_tool_changes_before_the_next_request() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![registered_tools()],
        initial_active_tool_names: Some(vec!["first".into()]),
        ..Default::default()
    })
    .await;
    let requests: Requests = Arc::default();
    harness.set_responses(vec![
        recording(&requests, text("first")),
        recording(&requests, || {
            faux_assistant_message(
                vec![faux_tool_call("first", json!({}), None)],
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                },
            )
        }),
        recording(&requests, text("second")),
    ]);

    prompt(&harness, "first").await;
    harness
        .session
        .set_active_tools_by_name(&["second".to_owned()]);
    prompt(&harness, "second").await;

    let requests: Vec<Vec<Value>> = requests.lock().iter().map(request_messages).collect();
    assert_eq!(requests.len(), 3);
    let initial = &requests[0][0];
    assert_eq!(initial["role"], "system");
    assert_eq!(names(&initial["toolsAdded"]), ["first", "second"]);
    assert!(
        initial["sections"]["tools"]
            .as_str()
            .unwrap()
            .contains("first prompt snippet")
    );

    let update = *system_messages(&requests[1]).last().unwrap();
    assert_eq!(update["role"], "system");
    assert_eq!(update["content"], "");
    assert_eq!(update["toolsRemoved"], json!([{"name": "first"}]));
    let section_names: Vec<&str> = update["sections"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(section_names, ["tools", "rules"]);
    assert!(
        update["sections"]["tools"]
            .as_str()
            .unwrap()
            .contains("second prompt snippet")
    );
    assert!(
        !update["sections"]["tools"]
            .as_str()
            .unwrap()
            .contains("first prompt snippet")
    );
    assert!(
        !update["sections"]["rules"]
            .as_str()
            .unwrap()
            .contains("Use first carefully.")
    );
    assert!(update["timestamp"].is_number());

    let result = requests[2]
        .iter()
        .rfind(|message| message["role"] == "toolResult")
        .unwrap();
    assert_eq!(result["toolName"], "first");
    assert_eq!(result["isError"], true);

    let messages = messages_of(&harness);
    let (tools, prompt) = fold_system_messages(&messages);
    assert_eq!(tools, ["second"]);
    assert_eq!(prompt, harness.session.system_prompt());
}

#[tokio::test]
async fn set_active_tools_in_before_agent_start_controls_the_same_request() {
    let extension = factory(|api| {
        for name in ["first", "second"] {
            api.register_tool(text_tool(name, move |_args| {
                Box::pin(async move { Ok(text_result(name)) })
            }))?;
        }
        let turn = Arc::new(Mutex::new(0));
        let handle = api.clone();
        api.on_sync::<BeforeAgentStartEvent>(move |_event, _ctx| {
            let mut turn = turn.lock();
            if *turn == 1 {
                handle.set_active_tools(vec!["second".to_owned()])?;
            }
            *turn += 1;
            Ok(None)
        })?;
        Ok(())
    });
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![extension],
        initial_active_tool_names: Some(vec!["first".into()]),
        ..Default::default()
    })
    .await;
    let requests: Requests = Arc::default();
    harness.set_responses(vec![
        recording(&requests, text("first")),
        recording(&requests, text("second")),
    ]);

    prompt(&harness, "first").await;
    prompt(&harness, "second").await;

    let requests: Vec<Vec<Value>> = requests.lock().iter().map(request_messages).collect();
    assert_eq!(requests.len(), 2);
    let update = *system_messages(&requests[1]).last().unwrap();
    assert_eq!(update["toolsRemoved"], json!([{"name": "first"}]));
    assert!(update.get("toolsAdded").is_none_or(Value::is_null));
    assert_eq!(harness.session.get_active_tool_names(), ["second"]);
}

#[tokio::test]
async fn keeps_tool_declarations_stable_across_a_session_json_round_trip() {
    let mut plain = text_tool("plain", |_args| Box::pin(async { Ok(text_result("")) }));
    plain.options.prompt_snippet = None;
    let harness = create_harness(HarnessOptions {
        tools: vec![plain],
        initial_active_tool_names: Some(vec!["plain".into()]),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        faux_assistant_message("first", Default::default()).into(),
        faux_assistant_message("second", Default::default()).into(),
    ]);

    prompt(&harness, "one").await;
    let messages = messages_of(&harness);
    let head = &messages[0];
    assert_eq!(head["role"], "system");
    let declaration = head["toolsAdded"][0].as_object().expect("declaration");
    assert!(!declaration.contains_key("constrainedSampling"));
    assert!(!declaration.contains_key("execute"));

    let restored: Vec<pixy_agent::types::AgentMessage> =
        serde_json::from_value(Value::Array(messages)).expect("round trip");
    harness.session.agent().set_messages(restored);
    prompt(&harness, "two").await;

    assert_eq!(system_messages(&messages_of(&harness)).len(), 1);
}
