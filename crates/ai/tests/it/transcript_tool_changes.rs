use pixy_ai::types::Model;
use pixy_identity::PROVIDER_TOOL_LOAD_CALL_ID_PREFIX;
use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, builtin, ok_script, responses_completed, run_simple},
    provider_support::{Script, context, message, model},
};

fn tool(name: &str) -> Value {
    json!({"name": name, "description": format!("{name} tool"), "parameters": {"type": "object", "properties": {}}})
}

async fn capture_payload(model: &Model, messages: Vec<Value>) -> Value {
    let messages = messages.into_iter().map(message).collect();
    let script = if model.api == "openai-responses" {
        Script::constant(responses_completed)
    } else {
        ok_script()
    };
    let outcome: Outcome = run_simple(model, context(messages, vec![]), json!({}), script).await;
    outcome.payload
}

fn model_base(props: Value) -> Model {
    let mut base = json!({
        "baseUrl": "http://127.0.0.1:9",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 100000,
        "maxTokens": 1000,
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    model(base)
}

fn additional_tools_model() -> Model {
    model_base(json!({
        "id": "gpt-5.4", "name": "GPT-5.4", "api": "openai-responses", "provider": "openai",
        "compat": {"supportsMidConvoSystemMessages": true, "supportsAdditionalTools": true},
    }))
}

fn sections_context() -> Vec<Value> {
    vec![
        json!({
            "role": "system", "content": "base prompt",
            "sections": {"rules": "<rules>\nold rules\n</rules>", "docs": "<docs>\nread docs\n</docs>"},
            "toolsAdded": [tool("base_tool")], "timestamp": 0,
        }),
        json!({"role": "user", "content": "before", "timestamp": 1}),
        json!({
            "role": "system", "content": "updated guidance",
            "sections": {"rules": "<rules>\nnew rules\n</rules>", "docs": null},
            "toolsRemoved": [{"name": "base_tool"}], "toolsAdded": [tool("late_tool")], "timestamp": 2,
        }),
    ]
}

fn addition_context() -> Vec<Value> {
    vec![
        json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool")], "timestamp": 0}),
        json!({"role": "user", "content": "before", "timestamp": 1}),
        json!({"role": "system", "content": "updated guidance", "toolsAdded": [tool("late_tool")], "timestamp": 2}),
    ]
}

async fn capture_tool_history(model: &Model) -> Vec<Value> {
    let steps = [
        vec![json!({"role": "user", "content": "first", "timestamp": 1})],
        vec![
            json!({"role": "system", "content": "", "toolsRemoved": [{"name": "drop_tool"}], "timestamp": 2}),
            json!({"role": "user", "content": "after removal", "timestamp": 3}),
        ],
        vec![
            json!({"role": "system", "content": "", "toolsAdded": [tool("late_tool")], "timestamp": 4}),
            json!({"role": "user", "content": "after first load", "timestamp": 5}),
        ],
        vec![
            json!({"role": "system", "content": "", "toolsAdded": [tool("later_tool")], "timestamp": 6}),
            json!({"role": "user", "content": "after second load", "timestamp": 7}),
        ],
    ];
    let mut messages = vec![
        json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool"), tool("drop_tool")], "timestamp": 0}),
    ];
    let mut payloads = Vec::new();
    for step in steps {
        messages.extend(step);
        payloads.push(capture_payload(model, messages.clone()).await);
    }
    payloads
}

fn expect_growing_prefix(inputs: &[&Vec<Value>]) {
    for index in 1..inputs.len() {
        let previous = inputs[index - 1];
        assert_eq!(&inputs[index][..previous.len()], previous.as_slice());
    }
}

fn input(payload: &Value) -> &Vec<Value> {
    payload["input"].as_array().expect("input")
}

fn messages(payload: &Value) -> &Vec<Value> {
    payload["messages"].as_array().expect("messages")
}

fn tool_names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| {
                    tool["name"]
                        .as_str()
                        .or_else(|| tool["function"]["name"].as_str())
                        .expect("tool name")
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn additional_tool_names(items: &[Value]) -> Vec<Vec<String>> {
    items
        .iter()
        .filter(|item| item["type"] == "additional_tools")
        .map(|item| tool_names(&item["tools"]))
        .collect()
}

fn content_of(item: &Value) -> &str {
    item["content"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn declares_every_open_ai_tool_in_additional_tools_at_its_developer_message() {
    let payload = capture_payload(&additional_tools_model(), addition_context()).await;
    assert!(payload.get("tools").is_none());
    let first_names: Vec<String> = input(&payload)
        .iter()
        .filter(|item| item["type"] == "additional_tools")
        .map(|item| item["tools"][0]["name"].as_str().expect("name").to_owned())
        .collect();
    assert_eq!(first_names, ["base_tool", "late_tool"]);
    let shape: Vec<String> = input(&payload)
        .iter()
        .map(|item| {
            item["type"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| match &item["content"] {
                    Value::String(text) if text.contains("incremental tools update") => {
                        "incremental".into()
                    }
                    Value::String(text) => text.clone(),
                    Value::Array(_) => "array".into(),
                    other => other.to_string(),
                })
        })
        .collect();
    assert_eq!(
        shape,
        [
            "additional_tools",
            "base prompt",
            "array",
            "incremental",
            "additional_tools",
            "updated guidance"
        ]
    );
}

#[tokio::test]
async fn maps_system_message_additions_into_synthetic_tool_search() {
    let model = model_base(json!({
        "id": "gpt-5.4", "name": "GPT-5.4", "api": "openai-responses", "provider": "openai",
        "compat": {"supportsMidConvoSystemMessages": true, "supportsToolSearch": true},
    }));
    let payload = capture_payload(&model, addition_context()).await;
    assert_eq!(tool_names(&payload["tools"]), ["base_tool"]);
    let call = input(&payload)
        .iter()
        .find(|item| item["type"] == "tool_search_call")
        .expect("tool search call");
    let call_id = call["call_id"].as_str().expect("call ID");
    assert!(
        call_id
            .strip_prefix(PROVIDER_TOOL_LOAD_CALL_ID_PREFIX)
            .is_some_and(|suffix| !suffix.is_empty())
    );
    let output = input(&payload)
        .iter()
        .find(|item| item["type"] == "tool_search_output")
        .expect("tool search output");
    assert_eq!(output["call_id"], call_id);
    assert_eq!(tool_names(&output["tools"]), ["late_tool"]);
}

#[tokio::test]
async fn folds_open_ai_updates_into_the_leading_developer_message_without_native_support() {
    let model = model_base(json!({
        "id": "gpt-4.1", "name": "GPT-4.1", "api": "openai-responses", "provider": "openai",
        "compat": {"supportsAdditionalTools": true},
    }));
    let payload = capture_payload(&model, sections_context()).await;
    assert_eq!(tool_names(&payload["tools"]), ["late_tool"]);
    let roles: Vec<&str> = input(&payload)
        .iter()
        .map(|item| {
            item["type"]
                .as_str()
                .or(item["role"].as_str())
                .expect("role")
        })
        .collect();
    assert_eq!(roles, ["developer", "user"]);
    assert_eq!(
        input(&payload)[0]["content"],
        "base prompt\n\nupdated guidance\n\n<rules>\nnew rules\n</rules>"
    );
}

#[tokio::test]
async fn announces_open_ai_removals_as_text() {
    let payload = capture_payload(&additional_tools_model(), sections_context()).await;
    assert!(payload.get("tools").is_none());
    let names: Vec<String> = input(&payload)
        .iter()
        .filter(|item| item["type"] == "additional_tools")
        .map(|item| item["tools"][0]["name"].as_str().expect("name").to_owned())
        .collect();
    assert_eq!(names, ["base_tool", "late_tool"]);
    let update = content_of(input(&payload).last().expect("last"));
    assert!(update.contains("updated guidance"));
    assert!(
        update.contains(
            "The following tools are no longer available. Do not call them:\n- base_tool"
        )
    );
}

#[tokio::test]
async fn redefines_an_open_ai_tool_with_additional_tools_instead_of_announcing_a_removal() {
    let mut changed = tool("base_tool");
    changed["description"] = json!("changed");
    let payload = capture_payload(
        &additional_tools_model(),
        vec![
            json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool")], "timestamp": 0}),
            json!({"role": "user", "content": "before", "timestamp": 1}),
            json!({"role": "system", "content": "", "toolsRemoved": [{"name": "base_tool"}], "toolsAdded": [changed], "timestamp": 2}),
        ],
    )
    .await;
    assert!(payload.get("tools").is_none());
    let items = input(&payload);
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["type"], "additional_tools");
    assert_eq!(items[0]["tools"][0]["name"], "base_tool");
    assert_eq!(items[0]["tools"][0]["description"], "base_tool tool");
    assert_eq!(items[1]["role"], "developer");
    assert_eq!(items[1]["content"], "base prompt");
    assert_eq!(items[2]["role"], "user");
    assert_eq!(items[3]["role"], "developer");
    assert!(content_of(&items[3]).contains("latest definition replaces the earlier one"));
    assert_eq!(items[4]["type"], "additional_tools");
    assert_eq!(items[4]["tools"][0]["name"], "base_tool");
    assert_eq!(items[4]["tools"][0]["description"], "changed");
}

#[tokio::test]
async fn keeps_the_open_ai_request_prefix_across_a_removal_and_later_loads() {
    let payloads = capture_tool_history(&additional_tools_model()).await;
    for payload in &payloads {
        assert!(payload.get("tools").is_none());
    }
    let inputs: Vec<&Vec<Value>> = payloads.iter().map(input).collect();
    expect_growing_prefix(&inputs);
    let last = inputs.last().expect("last");
    assert_eq!(
        additional_tool_names(last),
        [
            vec!["base_tool", "drop_tool"],
            vec!["late_tool"],
            vec!["later_tool"]
        ]
    );
    assert!(last.iter().any(|item| {
        content_of(item).contains("no longer available. Do not call them:\n- drop_tool")
    }));
    let notices: Vec<&str> = last
        .iter()
        .map(content_of)
        .filter(|content| content.contains("incremental tools update"))
        .collect();
    assert_eq!(notices.len(), 2);
    for notice in notices {
        assert!(
            notice.contains("\nStill unavailable: drop_tool."),
            "{notice}"
        );
    }
}

#[tokio::test]
async fn stops_listing_a_tool_as_unavailable_once_it_is_declared_again() {
    let payload = capture_payload(
        &additional_tools_model(),
        vec![
            json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool"), tool("drop_tool")], "timestamp": 0}),
            json!({"role": "system", "content": "", "toolsRemoved": [{"name": "drop_tool"}], "timestamp": 1}),
            json!({"role": "system", "content": "", "toolsAdded": [tool("drop_tool")], "timestamp": 2}),
            json!({"role": "user", "content": "go", "timestamp": 3}),
        ],
    )
    .await;
    let items = input(&payload);
    let notice = items
        .iter()
        .map(content_of)
        .find(|content| content.contains("incremental tools update"))
        .expect("notice");
    assert!(!notice.contains("Still unavailable"));
    let before_last = &items[items.len() - 2];
    assert_eq!(before_last["type"], "additional_tools");
    assert_eq!(before_last["tools"][0]["name"], "drop_tool");
}

#[tokio::test]
async fn does_not_list_a_tool_as_still_unavailable_before_its_removal_is_announced() {
    let payload = capture_payload(
        &additional_tools_model(),
        vec![
            json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool"), tool("drop_tool")], "timestamp": 0}),
            json!({"role": "system", "content": "", "toolsAdded": [tool("late_tool")], "toolsRemoved": [{"name": "drop_tool"}], "timestamp": 1}),
            json!({"role": "user", "content": "go", "timestamp": 2}),
        ],
    )
    .await;
    let items = input(&payload);
    let tail = &items[items.len() - 4..];
    assert!(content_of(&tail[0]).contains("incremental tools update"));
    assert!(!content_of(&tail[0]).contains("Still unavailable"));
    assert_eq!(tail[1]["type"], "additional_tools");
    assert_eq!(tail[1]["tools"][0]["name"], "late_tool");
    assert!(content_of(&tail[2]).contains("no longer available. Do not call them:\n- drop_tool"));
    assert_eq!(tail[3]["role"], "user");
}

#[tokio::test]
async fn keeps_the_open_ai_tool_search_prefix_across_loads_after_a_removal() {
    let model = model_base(json!({
        "id": "gpt-5.4", "name": "GPT-5.4", "api": "openai-responses", "provider": "openai",
        "compat": {"supportsMidConvoSystemMessages": true, "supportsToolSearch": true},
    }));
    let payloads = capture_tool_history(&model).await;
    assert_eq!(
        tool_names(&payloads[0]["tools"]),
        ["base_tool", "drop_tool"]
    );
    for payload in &payloads[1..] {
        assert_eq!(tool_names(&payload["tools"]), ["base_tool"]);
    }
    let inputs: Vec<&Vec<Value>> = payloads[1..].iter().map(input).collect();
    expect_growing_prefix(&inputs);
    let loaded: Vec<String> = inputs
        .last()
        .expect("last")
        .iter()
        .filter(|item| item["type"] == "tool_search_output")
        .map(|item| item["tools"][0]["name"].as_str().expect("name").to_owned())
        .collect();
    assert_eq!(loaded, ["late_tool", "later_tool"]);
}

fn kimi_names(payload: &Value) -> Vec<String> {
    tool_names(&payload["tools"])
}

fn kimi_message_tools(payload: &Value) -> Vec<String> {
    messages(payload)
        .iter()
        .find(|message| message.get("tools").is_some())
        .map(|message| tool_names(&message["tools"]))
        .unwrap_or_default()
}

fn system_contents(payload: &Value) -> Vec<Value> {
    messages(payload)
        .iter()
        .filter(|message| message["role"] == "system")
        .map(|message| message.get("content").cloned().unwrap_or(Value::Null))
        .collect()
}

#[tokio::test]
async fn anchors_kimi_additions_in_tool_bearing_system_messages() {
    let model = model_base(json!({
        "id": "kimi-k3", "name": "Kimi K3", "api": "openai-completions", "provider": "moonshotai",
        "compat": {"supportsMidConvoSystemMessages": true, "supportsMidConvoToolAdditions": true},
    }));
    let payload = capture_payload(&model, addition_context()).await;
    assert_eq!(kimi_names(&payload), ["base_tool"]);
    assert_eq!(kimi_message_tools(&payload), ["late_tool"]);
    assert_eq!(
        system_contents(&payload),
        [json!("base prompt"), Value::Null, json!("updated guidance")]
    );
}

#[tokio::test]
async fn keeps_the_kimi_prefix_across_loads_after_a_removal() {
    let payloads = capture_tool_history(&builtin("kimi-coding", "k3")).await;
    assert_eq!(kimi_names(&payloads[0]), ["base_tool", "drop_tool"]);
    for payload in &payloads[1..] {
        assert_eq!(kimi_names(payload), ["base_tool"]);
    }
    let inputs: Vec<&Vec<Value>> = payloads[1..].iter().map(messages).collect();
    expect_growing_prefix(&inputs);
    let loaded: Vec<String> = inputs
        .last()
        .expect("last")
        .iter()
        .filter(|message| message.get("tools").is_some())
        .map(|message| tool_names(&message["tools"])[0].clone())
        .collect();
    assert_eq!(loaded, ["late_tool", "later_tool"]);
}

#[tokio::test]
async fn anchors_additions_for_kimi_coding_models() {
    for id in ["k3", "k3-256k", "kimi-for-coding"] {
        let payload = capture_payload(&builtin("kimi-coding", id), addition_context()).await;
        assert_eq!(kimi_names(&payload), ["base_tool"], "{id}");
        assert_eq!(kimi_message_tools(&payload), ["late_tool"], "{id}");
    }
}

#[tokio::test]
async fn keeps_kimi_coding_highspeed_additions_in_top_level_tools() {
    let payload = capture_payload(
        &builtin("kimi-coding", "kimi-for-coding-highspeed"),
        addition_context(),
    )
    .await;
    assert_eq!(kimi_names(&payload), ["base_tool", "late_tool"]);
    assert!(
        messages(&payload)
            .iter()
            .all(|message| message.get("tools").is_none())
    );
}

#[tokio::test]
async fn keeps_kimi_k2_system_text_inline_without_dynamic_tool_messages() {
    let model = model_base(json!({
        "id": "kimi-k2.7-code", "name": "Kimi K2.7 Code", "api": "openai-completions",
        "provider": "moonshotai", "compat": {"supportsMidConvoSystemMessages": true},
    }));
    let payload = capture_payload(&model, addition_context()).await;
    assert_eq!(kimi_names(&payload), ["base_tool", "late_tool"]);
    assert!(
        messages(&payload)
            .iter()
            .all(|message| message.get("tools").is_none())
    );
    assert_eq!(
        system_contents(&payload),
        [json!("base prompt"), json!("updated guidance")]
    );
}

#[tokio::test]
async fn folds_open_ai_compatible_updates_into_the_system_prompt_without_native_support() {
    let model = model_base(json!({
        "id": "custom-model", "name": "Custom model", "api": "openai-completions",
        "provider": "custom-provider", "reasoning": false,
    }));
    let payload = capture_payload(&model, sections_context()).await;
    assert_eq!(kimi_names(&payload), ["late_tool"]);
    let roles: Vec<&str> = messages(&payload)
        .iter()
        .map(|message| message["role"].as_str().expect("role"))
        .collect();
    assert_eq!(roles, ["system", "user"]);
    assert_eq!(
        messages(&payload)[0]["content"],
        "base prompt\n\nupdated guidance\n\n<rules>\nnew rules\n</rules>"
    );
}
