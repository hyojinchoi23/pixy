use std::sync::Arc;

use futures::FutureExt;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::{
    api::openai_completions::convert_messages,
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxResponseFactory, FauxResponseStep,
        faux_assistant_message, faux_tool_call,
    },
    types::{OpenAICompletionsCompat, StopReason},
};
use pixy_core::{
    core::{
        agent_session::PromptOptions,
        extensions::{BeforeAgentStartEvent, BeforeAgentStartEventResult},
        system_prompt::{
            BuildSystemPromptOptions, build_system_prompt_sections, build_system_prompt_state,
            diff_system_prompt_sections,
        },
    },
    extensions::codemode::create_codemode_extension,
};
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::settings,
    session_support::{
        Harness, HarnessOptions, create_harness, factory, provider_config_for, text_result,
        text_tool,
    },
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
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await
}

#[tokio::test]
async fn sends_the_date_and_shell_platform_in_every_tool_mode() {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        "android" => "Android",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    for mode in ["shell", "codemode", "direct"] {
        for bash in [json!({}), json!({"platformNote": false})] {
            let harness = create_harness(HarnessOptions {
                uses_default_tools: true,
                builtin_extension_factories: vec![(
                    "codemode".into(),
                    Arc::new(create_codemode_extension(Default::default())),
                )],
                settings: Some(settings(json!({
                    "toolMode": mode,
                    "experimental": {"bash": bash},
                }))),
                ..Default::default()
            })
            .await;
            let requests: Requests = Arc::default();
            harness.set_responses(vec![recording(&requests, text("reply"))]);

            let before = chrono::Local::now();
            prompt(&harness, "request").await;
            let after = chrono::Local::now();

            let requests = requests.lock();
            let head = &requests[0]["messages"][0];
            let sections = head["sections"].as_object().unwrap();
            let mut names = sections.keys();
            assert!(names.any(|name| name == "cwd"));
            assert_eq!(names.next().map(String::as_str), Some("environment"));
            let environment = sections["environment"].as_str().unwrap();
            assert!(
                [before, after].iter().any(|local| {
                    environment
                        == format!(
                            "<environment>\nDate: {}\n</environment>",
                            local.format("%Y-%m-%d (UTC%:z)")
                        )
                }),
                "{mode}: {environment}"
            );
            let descriptions = head["toolsAdded"].as_array().unwrap();
            let expected_tools = if mode == "codemode" {
                ["codemode", "js_repl"]
            } else {
                ["bash", "powershell"]
            };
            assert!(
                descriptions.iter().any(|tool| {
                    expected_tools.contains(&tool["name"].as_str().unwrap_or_default())
                        && tool["description"].as_str().is_some_and(|description| {
                            description.contains(os) && description.contains(arch)
                        })
                }),
                "{mode}: {descriptions:?}"
            );
        }
    }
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
    assert_eq!(
        sections,
        ["preamble", "tools", "rules", "docs", "cwd", "environment"]
    );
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

fn prompt_date() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::UNIX_EPOCH.fixed_offset()
}

#[test]
fn diffs_sections_into_a_patch() {
    let previous =
        build_system_prompt_sections(options(None, &[("plan_mode", "Plan only.")]), prompt_date())
            .unwrap();
    let current = build_system_prompt_sections(
        options(None, &[("plan_mode", "Implementation allowed.")]),
        prompt_date(),
    )
    .unwrap();

    let patch = diff_system_prompt_sections(&previous_of(&previous), &current).unwrap();
    assert_eq!(
        serde_json::to_value(&patch).unwrap(),
        json!({"plan_mode": "<plan_mode>\nImplementation allowed.\n</plan_mode>"})
    );
    assert!(diff_system_prompt_sections(&previous_of(&previous), &previous).is_none());
    let removed = build_system_prompt_sections(options(None, &[]), prompt_date()).unwrap();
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
    let previous =
        build_system_prompt_sections(options(Some("You are A."), &[]), prompt_date()).unwrap();
    let current =
        build_system_prompt_sections(options(Some("You are B."), &[]), prompt_date()).unwrap();
    assert_eq!(previous["preamble"], "You are A.");
    assert_eq!(
        serde_json::to_value(
            diff_system_prompt_sections(&previous_of(&previous), &current).unwrap()
        )
        .unwrap(),
        json!({"preamble": "You are B."})
    );

    let forced = build_system_prompt_state(
        BuildSystemPromptOptions {
            force_system_prompt: Some("Exact prompt.".into()),
            cwd: "/tmp".into(),
            ..Default::default()
        },
        prompt_date(),
    )
    .unwrap();
    assert_eq!(forced.content, "Exact prompt.");
    assert!(forced.sections.is_none());
    let state = build_system_prompt_state(options(None, &[]), prompt_date()).unwrap();
    assert_eq!(state.content, "");
    assert_eq!(
        state.sections,
        Some(build_system_prompt_sections(options(None, &[]), prompt_date()).unwrap())
    );
    let error = build_system_prompt_sections(options(None, &[("preamble", "x")]), prompt_date())
        .unwrap_err();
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

async fn reload_host_context(harness: &Harness) {
    harness.session.reload(Default::default()).await.unwrap();
    harness
        .session
        .model_runtime()
        .lock()
        .register_provider(
            &harness.model().provider,
            provider_config_for(&harness.faux),
        )
        .unwrap();
}

async fn host_context_harness(instructions: &str) -> Harness {
    host_context_harness_with(instructions, HarnessOptions::default()).await
}

async fn host_context_harness_with(instructions: &str, mut options: HarnessOptions) -> Harness {
    let extension = factory(|api| {
        api.on_sync::<BeforeAgentStartEvent>(|event, _ctx| {
            let mut options = event.prompt.options.write();
            options
                .sections
                .insert("mcp_servers".into(), "Test server catalog".into());
            options
                .sections
                .insert("extension_note".into(), "Test extension note".into());
            Ok(None)
        })?;
        Ok(())
    });
    options.with_context_files = true;
    options.extension_factories.push(extension);
    let mut host_settings = settings(json!({
        "experimental": {"hostContext": true},
        "compaction": {"keepRecentTokens": 1}
    }));
    host_settings.extend(options.settings.take().unwrap_or_default());
    options.settings = Some(host_settings);
    let harness = create_harness(options).await;
    std::fs::write(harness.root.join("project/AGENTS.md"), instructions).unwrap();
    reload_host_context(&harness).await;
    harness
}

#[tokio::test]
async fn meter_prefix_survives_a_model_change_and_resume_with_meter_off() {
    let read = || text_tool("read", |_| async { Ok(text_result("result")) }.boxed());
    let harness = create_harness(HarnessOptions {
        tools: vec![read()],
        models: vec![
            FauxModelDefinition {
                id: "small".into(),
                context_window: Some(64_000),
                ..Default::default()
            },
            FauxModelDefinition {
                id: "large".into(),
                context_window: Some(128_000),
                ..Default::default()
            },
        ],
        settings: Some(settings(json!({"experimental": {"meter": "log"}}))),
        ..Default::default()
    })
    .await;
    let call = |id: &'static str| {
        move || {
            faux_assistant_message(
                vec![faux_tool_call("read", json!({}), Some(id.into()))],
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                },
            )
        }
    };
    let requests = Requests::default();
    harness.set_responses(vec![
        recording(&requests, call("first")),
        recording(&requests, text("first reply")),
        recording(&requests, call("second")),
        recording(&requests, text("second reply")),
    ]);
    prompt(&harness, "first request").await;
    harness
        .session
        .set_model(harness.faux.get_model(Some("large")).unwrap())
        .await
        .unwrap();
    prompt(&harness, "second request").await;

    let (original, switched) = {
        let requests = requests.lock();
        (
            request_messages(&requests[1]),
            request_messages(&requests[3]),
        )
    };
    assert!(text_of(original.last().unwrap()).contains("/ 64,000 tokens"));
    assert_eq!(&switched[..original.len()], original);
    assert!(text_of(switched.last().unwrap()).contains("/ 128,000 tokens"));

    let resumed = create_harness(HarnessOptions {
        tools: vec![read()],
        session_manager: Some(harness.session_manager.clone()),
        ..Default::default()
    })
    .await;
    resumed.set_responses(vec![
        recording(&requests, call("third")),
        recording(&requests, text("third reply")),
    ]);
    prompt(&resumed, "third request").await;
    let continued = request_messages(&requests.lock()[5]);
    assert_eq!(&continued[..switched.len()], switched);
    assert_eq!(continued.last().unwrap()["role"], "toolResult");
}

#[tokio::test]
async fn host_context_prefix_survives_resuming_with_the_setting_off() {
    let first = host_context_harness("Original project instructions").await;
    let requests = Requests::default();
    first.set_responses(vec![recording(&requests, text("first reply"))]);
    prompt(&first, "first request").await;

    let resumed = create_harness(HarnessOptions {
        session_manager: Some(first.session_manager.clone()),
        ..Default::default()
    })
    .await;
    resumed.set_responses(vec![recording(&requests, text("second reply"))]);
    prompt(&resumed, "second request").await;

    let mut model = (*resumed.model()).clone();
    model.compat = Some(OpenAICompletionsCompat {
        supports_mid_convo_system_messages: Some(false),
        ..Default::default()
    });
    let requests = requests.lock();
    let convert = |request: &Value| {
        convert_messages(&model, &serde_json::from_value(request.clone()).unwrap()).unwrap()
    };
    let original = convert(&requests[0]);
    let continued = convert(&requests[1]);
    assert_eq!(&continued[..original.len()], original);
}

#[tokio::test]
async fn compacted_host_context_survives_resuming_with_the_setting_off() {
    let first = host_context_harness("Original project instructions").await;
    let requests = Requests::default();
    first.set_responses(vec![
        recording(&requests, text("first reply")),
        text("conversation summary")().into(),
        text("turn summary")().into(),
    ]);
    prompt(&first, "first request").await;
    first.session.compact(None).await.unwrap();

    let resumed = create_harness(HarnessOptions {
        session_manager: Some(first.session_manager.clone()),
        settings: Some(settings(json!({"experimental": {"hostContext": false}}))),
        with_context_files: true,
        ..Default::default()
    })
    .await;
    std::fs::write(
        resumed.root.join("project/AGENTS.md"),
        "Resumed project instructions",
    )
    .unwrap();
    reload_host_context(&resumed).await;
    resumed.set_responses(vec![recording(&requests, text("second reply"))]);
    prompt(&resumed, "second request").await;

    let mut model = (*resumed.model()).clone();
    model.compat = Some(OpenAICompletionsCompat {
        supports_mid_convo_system_messages: Some(false),
        ..Default::default()
    });
    let requests = requests.lock();
    let convert = |request: &Value| {
        convert_messages(&model, &serde_json::from_value(request.clone()).unwrap()).unwrap()
    };
    let original = convert(&requests[0]);
    let continued = convert(&requests[1]);
    assert!(text_of(&original[1]).contains("Original project instructions"));
    assert_eq!(&continued[..3], &original[..3]);
    assert!(continued[3..].iter().any(|message| {
        let text = text_of(message);
        text.starts_with("<host_context>") && text.contains("Resumed project instructions")
    }));
}

#[tokio::test]
async fn host_context_reports_the_configured_shell_executable() {
    let directory = tempfile::tempdir().unwrap();
    let shell = directory.path().join("configured-shell");
    std::fs::File::create(&shell).unwrap();
    let harness = host_context_harness_with(
        "Project instructions",
        HarnessOptions {
            uses_default_tools: true,
            settings: Some(settings(json!({"shellPath": shell}))),
            ..Default::default()
        },
    )
    .await;
    let requests = Requests::default();
    harness.set_responses(vec![recording(&requests, text("reply"))]);
    prompt(&harness, "request").await;

    assert_eq!(harness.session.get_active_tool_names(), ["bash"]);
    let messages = request_messages(&requests.lock()[0]);
    let environment = text_of(&messages[1]);
    assert_eq!(
        environment
            .lines()
            .find_map(|line| line.strip_prefix("Shell: ")),
        Some("configured-shell")
    );
}

#[tokio::test]
async fn sends_identical_leading_system_text_in_different_working_directories() {
    let first = host_context_harness("First AGENTS instruction").await;
    let second = host_context_harness("Second AGENTS instruction").await;
    let requests: Requests = Arc::default();
    first.set_responses(vec![recording(&requests, text("first reply"))]);
    second.set_responses(vec![recording(&requests, text("second reply"))]);

    prompt(&first, "request").await;
    prompt(&second, "request").await;

    let requests = requests.lock();
    let first_messages = request_messages(&requests[0]);
    let second_messages = request_messages(&requests[1]);
    let leading = text_of(&first_messages[0]);
    assert_eq!(first_messages[0]["role"], "system");
    assert_eq!(second_messages[0]["role"], "system");
    assert!(!leading.is_empty());
    assert_eq!(leading.as_bytes(), text_of(&second_messages[0]).as_bytes());
    for (harness, messages, instruction) in [
        (&first, first_messages, "First AGENTS instruction"),
        (&second, second_messages, "Second AGENTS instruction"),
    ] {
        let cwd = harness.root.join("project");
        let cwd = cwd.to_string_lossy().replace('\\', "/");
        assert!(!leading.contains(&cwd));
        assert!(!leading.contains(instruction));
        let context = text_of(&messages[1]);
        assert!(context.contains(&format!("Working directory: {cwd}")));
        assert!(context.contains(instruction));
    }
}

#[tokio::test]
async fn sends_environment_instructions_and_catalogs_as_developer() {
    let skills = tempfile::tempdir().unwrap();
    let skill = skills.path().join("cache-probe");
    std::fs::create_dir(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: cache-probe\ndescription: Test skill catalog entry\n---\nSkill body.",
    )
    .unwrap();
    let mut read = text_tool("read", |_| Box::pin(async { Ok(text_result("")) }));
    read.options.prompt_snippet = Some("Test tool catalog entry".into());
    let harness = host_context_harness_with(
        "Test AGENTS instructions",
        HarnessOptions {
            tools: vec![read],
            initial_active_tool_names: Some(vec!["read".into()]),
            skill_dirs: vec![skill],
            ..Default::default()
        },
    )
    .await;
    let requests: Requests = Arc::default();
    harness.set_responses(vec![recording(&requests, text("reply"))]);

    let before = chrono::Local::now();
    prompt(&harness, "first request").await;
    let after = chrono::Local::now();

    let requests = requests.lock();
    let messages = request_messages(&requests[0]);
    assert_eq!(
        roles(&messages),
        ["system", "developer", "developer", "user"]
    );
    let leading = text_of(&messages[0]);
    let environment = text_of(&messages[1]);
    let catalogs = text_of(&messages[2]);
    for entry in [
        "<environment>",
        "Date: ",
        "AGENTS.md",
        "Test AGENTS instructions",
    ] {
        assert!(environment.contains(entry), "{entry}");
        assert!(!leading.contains(entry), "{entry}");
        assert!(!catalogs.contains(entry), "{entry}");
    }
    assert!(!environment.contains("OS: "));
    let date = environment
        .lines()
        .find_map(|line| line.strip_prefix("Date: "))
        .unwrap();
    assert!(
        [before, after]
            .iter()
            .any(|local| date == local.format("%Y-%m-%d (UTC%:z)").to_string()),
        "unexpected local date: {date}"
    );
    for entry in [
        "Test tool catalog entry",
        "Test skill catalog entry",
        "Test server catalog",
        "Test extension note",
    ] {
        assert!(catalogs.contains(entry), "{entry}");
        assert!(!leading.contains(entry), "{entry}");
        assert!(!environment.contains(entry), "{entry}");
    }
    assert_eq!(text_of(&messages[3]), "first request");

    let mut model = (*harness.model()).clone();
    model.reasoning = true;
    model.compat = Some(OpenAICompletionsCompat {
        supports_developer_role: Some(true),
        supports_mid_convo_system_messages: Some(true),
        ..Default::default()
    });
    let wire = convert_messages(
        &model,
        &serde_json::from_value(requests[0].clone()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        roles(&wire),
        ["developer", "developer", "developer", "user"]
    );
}

#[tokio::test]
async fn appends_host_context_for_a_model_without_inline_system_updates() {
    let harness = host_context_harness("Original project instructions").await;
    let mut model = (*harness.model()).clone();
    model.compat = Some(OpenAICompletionsCompat {
        supports_mid_convo_system_messages: Some(false),
        ..Default::default()
    });
    let requests: Requests = Arc::default();
    harness.set_responses(vec![
        recording(&requests, text("first reply")),
        recording(&requests, text("second reply")),
    ]);
    prompt(&harness, "first request").await;
    std::fs::write(
        harness.root.join("project/AGENTS.md"),
        "Revised project instructions",
    )
    .unwrap();
    reload_host_context(&harness).await;
    prompt(&harness, "second request").await;

    let requests = requests.lock();
    let convert = |request: &Value| {
        convert_messages(&model, &serde_json::from_value(request.clone()).unwrap()).unwrap()
    };
    let original = convert(&requests[0]);
    let revised = convert(&requests[1]);
    assert_eq!(roles(&original), ["system", "user", "user", "user"]);
    assert!(text_of(&original[1]).starts_with("<host_context>"));
    assert!(text_of(&original[2]).starts_with("<host_context>"));
    assert!(text_of(&original[1]).contains("Original project instructions"));
    assert!(text_of(&original[2]).contains("Test server catalog"));
    assert_eq!(
        serde_json::to_vec(&revised[..original.len()]).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
    let appended = &revised[original.len()..];
    assert_eq!(roles(appended), ["assistant", "user", "user"]);
    let update = text_of(&appended[1]);
    assert!(update.starts_with("<host_context>"));
    assert!(update.contains("Supersedes"));
    assert!(update.contains("Revised project instructions"));
    assert_eq!(text_of(&appended[2]), "second request");
}

#[cfg(unix)]
#[tokio::test]
async fn bash_tool_appends_one_host_context_notice_per_round_and_replays_it_after_reload() {
    use pixy_core::core::session_manager::{SessionManager, share_session};

    for count in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let environment = crate::session_support::environment(dir.path());
        std::fs::create_dir(environment.cwd()).unwrap();
        let manager =
            SessionManager::create(&environment, Some(dir.path()), Default::default()).unwrap();
        let options = |manager| HarnessOptions {
            session_manager: Some(share_session(manager)),
            uses_default_tools: true,
            initial_active_tool_names: Some(vec!["bash".into()]),
            settings: Some(settings(json!({
                "toolMode": "direct", "experimental": {"bash": {"commands": true}},
            }))),
            ..Default::default()
        };
        let harness = create_harness(options(manager)).await;
        let requests: Requests = Arc::default();
        harness.set_responses(vec![
            recording(&requests, move || {
                let calls: Vec<_> = (1..=count)
                    .map(|index| {
                        faux_tool_call(
                            "bash",
                            json!({
                                "command": format!("exit {index}"),
                                "background": true,
                            }),
                            Some(format!("call-{index}")),
                        )
                    })
                    .collect();
                faux_assistant_message(
                    calls,
                    FauxAssistantMessageOptions {
                        stop_reason: Some(StopReason::ToolUse),
                        ..Default::default()
                    },
                )
            }),
            recording(&requests, text("done")),
        ]);
        prompt(&harness, "run the tasks").await;
        let captured = std::mem::take(&mut *requests.lock());
        let [first, next]: [Value; 2] = captured.try_into().unwrap();
        let first = request_messages(&first);
        let next = request_messages(&next);
        assert_eq!(next[..first.len()], first);
        for result in next
            .iter()
            .filter(|message| message["role"] == "toolResult")
        {
            assert_ne!(result["isError"], true, "{result}");
        }
        let notices: Vec<_> = next
            .iter()
            .filter(|message| message["hostContext"] == true)
            .collect();
        let [notice] = notices.as_slice() else {
            panic!("Expected one completion notice, got {notices:?}");
        };
        assert_eq!(Some(*notice), next.last());
        assert_eq!(notice["role"], "developer");
        assert_eq!(next[next.len() - 2]["role"], "toolResult");
        for index in 1..=count {
            let body = text_of(notice);
            assert!(body.contains(&format!("t{index}")));
            assert!(body.contains(&format!("exit {index}")));
            assert!(body.contains(&format!("exited with code {index}")));
            assert!(body.contains(&format!("pixy task output t{index}")));
        }
        let expected = serde_json::to_vec(notice).unwrap();
        let file = harness.session.session_file().unwrap();
        drop(harness);
        let manager = SessionManager::open(&environment, &file, Some(dir.path()), None).unwrap();
        let resumed = create_harness(options(manager)).await;
        let after: Requests = Arc::default();
        resumed.set_responses(vec![recording(&after, text("resumed"))]);
        prompt(&resumed, "next question").await;
        let reloaded = request_messages(&after.lock()[0]);
        let notices: Vec<_> = reloaded
            .iter()
            .filter(|message| message["hostContext"] == true)
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(serde_json::to_vec(notices[0]).unwrap(), expected);
    }
}

#[tokio::test]
async fn records_host_context_before_the_first_request_and_appends_file_revisions() {
    let first = host_context_harness("First project instructions").await;
    let second = host_context_harness("Second project instructions").await;
    let first_requests: Requests = Arc::default();
    let second_requests: Requests = Arc::default();
    first.set_responses(vec![
        recording(&first_requests, text("first reply")),
        recording(&first_requests, text("next reply")),
    ]);
    second.set_responses(vec![recording(&second_requests, text("second reply"))]);

    prompt(&first, "first request").await;
    prompt(&second, "second request").await;
    let original = request_messages(&first_requests.lock()[0]);
    let other = request_messages(&second_requests.lock()[0]);
    assert_eq!(text_of(&original[0]), text_of(&other[0]));
    assert!(!text_of(&original[0]).contains("project instructions"));
    assert_eq!(
        roles(&original),
        ["system", "developer", "developer", "user"]
    );
    let environment = text_of(&original[1]);
    assert!(environment.contains(&first.root.to_string_lossy().into_owned()));
    assert!(!environment.lines().any(|line| line.starts_with("OS: ")));
    assert!(environment.contains("Shell: "));
    let date = environment
        .lines()
        .find_map(|line| line.strip_prefix("Date: "))
        .and_then(|date| date.split_whitespace().next())
        .unwrap();
    assert_eq!(
        chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .unwrap()
            .to_string(),
        date
    );
    assert!(environment.contains("First project instructions"));
    assert!(text_of(&other[1]).contains("Second project instructions"));
    assert!(text_of(&original[2]).contains("Test server catalog"));

    std::fs::write(
        first.root.join("project/AGENTS.md"),
        "Revised project instructions",
    )
    .unwrap();
    reload_host_context(&first).await;
    prompt(&first, "next request").await;
    let revised = request_messages(&first_requests.lock()[1]);
    assert_eq!(
        serde_json::to_vec(&revised[..original.len()]).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
    assert_eq!(
        roles(&revised[original.len()..]),
        ["assistant", "developer", "user"]
    );
    let update = text_of(&revised[original.len() + 1]);
    assert!(update.contains("Supersedes"));
    assert!(update.contains("Revised project instructions"));
    assert!(!update.contains("Date: "));
}

#[tokio::test]
async fn compaction_excludes_host_context_from_the_summary_and_restores_it_once() {
    let harness = host_context_harness("Original host instruction").await;
    let requests: Requests = Arc::default();
    harness.set_responses(vec![
        recording(&requests, text("first reply")),
        recording(&requests, text("second reply")),
    ]);

    prompt(&harness, "first request").await;
    std::fs::write(
        harness.root.join("project/AGENTS.md"),
        "Current host instruction",
    )
    .unwrap();
    reload_host_context(&harness).await;
    prompt(&harness, "second request").await;
    harness.set_responses(vec![
        recording(&requests, text("conversation summary")),
        recording(&requests, text("turn summary")),
    ]);
    harness.session.compact(None).await.unwrap();
    harness.set_responses(vec![recording(&requests, text("reply after compaction"))]);
    prompt(&harness, "request after compaction").await;

    let requests = requests.lock();
    let (compacted, before_compaction) = requests.split_last().unwrap();
    assert!(!before_compaction[2..].is_empty());
    for request in &before_compaction[2..] {
        let summary = request.to_string();
        assert!(!summary.contains("host instruction"));
        assert!(!summary.contains("Test server catalog"));
    }
    assert!(!compacted.to_string().contains("Original host instruction"));
    let compacted = request_messages(compacted);
    assert_eq!(
        roles(&compacted[..4]),
        ["system", "developer", "developer", "user"]
    );
    assert!(text_of(&compacted[3]).contains("<summary>"));
    assert_eq!(
        compacted
            .iter()
            .filter(|message| text_of(message).starts_with("<host_context>"))
            .count(),
        2
    );
    assert!(text_of(&compacted[1]).contains("Current host instruction"));
    assert!(text_of(&compacted[2]).contains("Test server catalog"));
}

#[tokio::test]
async fn a_new_date_appends_one_host_context_item() {
    let harness = host_context_harness("Instructions for either day").await;
    let requests: Requests = Arc::default();
    harness.set_responses(vec![
        recording(&requests, text("first reply")),
        recording(&requests, text("next reply")),
        recording(&requests, text("last reply")),
    ]);
    prompt(&harness, "first request").await;
    {
        let manager = harness.session_manager.lock();
        let entries = manager.get_entries();
        let previous = entries
            .iter()
            .map(|entry| &entry["message"])
            .find(|message| message["group"] == "environment")
            .unwrap();
        let environment = previous["sections"]["environment"].as_str().unwrap();
        let old_environment = environment
            .lines()
            .map(|line| {
                if line.starts_with("Date: ") {
                    "Date: 2000-01-01"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut past = previous.clone();
        past.as_object_mut().unwrap().remove("group");
        past["llmRole"] = json!("user");
        past["sections"] = json!({"environment": old_environment});
        past["content"] = json!(format!(
            "<host_context>\n{old_environment}\n</host_context>"
        ));
        drop(manager);
        harness
            .session_manager
            .lock()
            .append_message(pixy_core::core::messages::AgentMessage::new(past))
            .unwrap();
    }
    harness.session.refresh_context();
    prompt(&harness, "next request").await;
    prompt(&harness, "last request").await;

    let requests = requests.lock();
    let next = request_messages(&requests[1]);
    let update = text_of(&next[next.len() - 2]);
    assert_eq!(
        roles(&next),
        [
            "system",
            "developer",
            "developer",
            "user",
            "assistant",
            "developer",
            "developer",
            "user"
        ]
    );
    assert!(update.contains("Supersedes the earlier revision of environment."));
    assert!(update.contains("Date: "));
    assert!(!update.contains("2000-01-01"));
    assert!(!update.contains("Instructions for either day"));
    let last = request_messages(&requests[2]);
    assert_eq!(&last[..next.len()], next);
    assert_eq!(roles(&last[next.len()..]), ["assistant", "user"]);
}
