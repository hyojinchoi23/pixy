use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use pixy_ai::{
    api::{
        google_generative_ai,
        google_shared::{
            GoogleApiError, GoogleRetryOptions, ResolvedGoogleThinkingLevel, convert_messages,
            convert_tools, is_thinking_part, map_stop_reason, requires_tool_call_id,
            resolve_google_function_calling_mode, resolve_google_thinking_level,
            retain_thought_signature, retry_google_request, supports_google_strict_tool_sampling,
        },
        google_vertex,
    },
    types::{
        ConstrainedSampling, ConstrainedSamplingConfig, Model, SimpleStreamOptions, StopReason,
        StreamError, StrictSampling, ThinkingLevel, Tool,
    },
    utils::http::HttpResponseInfo,
};
use serde_json::{Value, json};

use crate::provider_support::{Capture, assistant, collect, context, message, model};

fn tool(parameters: Value) -> Arc<Tool> {
    Arc::new(Tool {
        name: "test_tool".into(),
        description: "A test tool".into(),
        parameters,
        constrained_sampling: None,
    })
}

fn strict_tool(strict: StrictSampling) -> Arc<Tool> {
    Arc::new(Tool {
        name: "test_tool".into(),
        description: "A test tool".into(),
        parameters: json!({"type":"object","properties":{}}),
        constrained_sampling: Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::JsonSchema { strict },
        )),
    })
}

fn declaration(tools: &[Arc<Tool>], use_parameters: bool) -> Value {
    convert_tools(tools, use_parameters, true)
        .expect("tools")
        .expect("declarations")[0]["functionDeclarations"][0]
        .clone()
}

fn google_model(id: &str, compat: Value) -> Model {
    let mut props = json!({
        "id": id, "api": "google-generative-ai", "provider": "test-google",
        "baseUrl": "https://example.invalid/v1beta", "reasoning": true,
        "contextWindow": 128000, "maxTokens": 4096,
    });
    if !compat.is_null() {
        props["compat"] = compat;
    }
    model(props)
}

fn vertex_model(id: &str, compat: Value) -> Model {
    let mut model = serde_json::to_value(google_model(id, compat)).expect("model");
    model["api"] = json!("google-vertex");
    model["provider"] = json!("test-vertex");
    model["baseUrl"] = json!("https://example.invalid/v1");
    serde_json::from_value(model).expect("model")
}

#[test]
fn strips_meta_keys_from_parameters_when_use_parameters() {
    let tools = [tool(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$id": "urn:bash-tool",
        "$comment": "A bash tool for demonstration",
        "$defs": { "commandDef": { "type": "string" } },
        "definitions": { "legacyDef": { "type": "number" } },
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"],
    }))];
    let declaration = declaration(&tools, true);
    assert_eq!(
        declaration["parameters"],
        json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]})
    );
}

#[test]
fn recursively_strips_nested_meta_keys() {
    let tools = [tool(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "deep": { "$schema": "http://json-schema.org/draft-07/schema#", "$id": "urn:nested", "type": "string" },
        },
    }))];
    assert_eq!(
        declaration(&tools, true)["parameters"],
        json!({"type":"object","properties":{"deep":{"type":"string"}}})
    );
}

#[test]
fn preserves_ref_while_stripping_meta_keys() {
    let tools = [tool(json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "refProp": { "$ref": "#/$defs/someDef", "type": "string" } },
    }))];
    assert_eq!(
        declaration(&tools, true)["parameters"],
        json!({"type":"object","properties":{"refProp":{"$ref":"#/$defs/someDef","type":"string"}}})
    );
}

#[test]
fn does_not_mutate_the_original_tool_parameters() {
    let original = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"],
    });
    let tools = [tool(original.clone())];
    convert_tools(&tools, true, true).expect("tools");
    assert_eq!(tools[0].parameters, original);
}

#[test]
fn preserves_schema_in_parameters_json_schema_when_not_using_parameters() {
    let parameters = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"],
    });
    let declaration = declaration(&[tool(parameters.clone())], false);
    assert_eq!(declaration["parametersJsonSchema"], parameters);
    assert!(declaration.get("parameters").is_none());
}

#[test]
fn handles_tools_without_schema_gracefully() {
    let tools = [tool(json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
        "required": ["path"],
    }))];
    assert_eq!(
        declaration(&tools, true)["parameters"],
        json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]})
    );
}

#[test]
fn uses_validated_function_calling_for_strict_tools_on_gemini_3() {
    let tool = strict_tool(StrictSampling::Require);
    assert!(supports_google_strict_tool_sampling(&google_model(
        "gemini-3.1-pro-preview",
        Value::Null
    )));
    assert!(!supports_google_strict_tool_sampling(&google_model(
        "gemini-2.5-pro",
        Value::Null
    )));
    assert_eq!(
        resolve_google_function_calling_mode(std::slice::from_ref(&tool), None, true)
            .expect("mode"),
        Some("VALIDATED")
    );
    let error = resolve_google_function_calling_mode(&[tool], None, false).expect_err("error");
    assert!(
        error
            .message
            .contains("Tool \"test_tool\" requires JSON-schema constrained sampling")
    );
}

#[test]
fn detects_prefixed_gemini_3_ids_and_lets_compat_override_the_detection() {
    let supports =
        |id: &str, compat: Value| supports_google_strict_tool_sampling(&google_model(id, compat));
    assert!(supports("randomprefix-gemini-4-argon", Value::Null));
    assert!(!supports("vendor-gemini-2.5-pro", Value::Null));
    assert!(!supports("argon-latest", Value::Null));
    assert!(supports("argon-latest", json!({"supportsStrictMode":true})));
    assert!(!supports(
        "gemini-3.1-pro-preview",
        json!({"supportsStrictMode":false})
    ));
}

async fn captured_function_calling_mode(model: Model) -> Option<String> {
    let tool = strict_tool(StrictSampling::Prefer);
    let context = context(
        vec![message(json!({"role":"user","content":"Hi","timestamp":0}))],
        vec![tool],
    );
    let capture = Capture::failing();
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("test".into());
    options.stream.hooks = Some(capture.clone());
    let model = Arc::new(model);
    let stream = if model.api == "google-vertex" {
        google_vertex::stream_simple(model, context, options)
    } else {
        google_generative_ai::stream_simple(model, context, options)
    }
    .expect("stream");
    let (_, result) = collect(stream).await;
    let error = result.read(|message| message.error_message.clone());
    assert!(error.is_some_and(|error| error.contains("payload captured")));
    capture.payload()["config"]["toolConfig"]["functionCallingConfig"]["mode"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn sends_validated_for_prefixed_gemini_3_ids_and_compat_strict_mode() {
    for make in [google_model, vertex_model] {
        assert_eq!(
            captured_function_calling_mode(make("randomprefix-gemini-4-argon", Value::Null)).await,
            Some("VALIDATED".into())
        );
        assert_eq!(
            captured_function_calling_mode(make("argon-latest", Value::Null)).await,
            None
        );
        assert_eq!(
            captured_function_calling_mode(make(
                "argon-latest",
                json!({"supportsStrictMode":true})
            ))
            .await,
            Some("VALIDATED".into())
        );
    }
}

#[test]
fn returns_none_for_an_empty_tool_list() {
    assert!(convert_tools(&[], false, true).expect("tools").is_none());
    assert!(convert_tools(&[], true, true).expect("tools").is_none());
}

#[test]
fn preserves_literal_data_under_non_schema_keys() {
    for key in ["default", "examples", "enum", "const", "x-custom"] {
        let literal = json!({"const":"literal-data","properties":{"nested":{"const":1}}});
        let value = if key == "enum" || key == "examples" {
            json!([literal])
        } else {
            literal
        };
        let mut property = json!({"type":"object"});
        property[key] = value;
        let parameters = json!({"type":"object","properties":{"value":property}});
        let original = parameters.clone();
        let tools = [tool(parameters.clone())];
        assert_eq!(
            declaration(&tools, false)["parametersJsonSchema"],
            original,
            "{key}"
        );
        assert_eq!(parameters, original);
    }
}

#[test]
fn preserves_names_while_rewriting_schemas_in_name_maps() {
    for key in [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
        "dependencies",
    ] {
        let mut parameters = json!({"type":"object"});
        parameters[key] = serde_json::from_str(
            r#"{"__proto__":{"const":"x"},"const":{"const":"y"},"properties":{"const":"z"}}"#,
        )
        .expect("json");
        let mut expected = json!({"type":"object"});
        expected[key] = serde_json::from_str(
            r#"{"__proto__":{"enum":["x"]},"const":{"enum":["y"]},"properties":{"enum":["z"]}}"#,
        )
        .expect("json");
        let original = parameters.clone();
        let result =
            declaration(&[tool(parameters.clone())], false)["parametersJsonSchema"].clone();
        assert_eq!(result, expected, "{key}");
        assert_eq!(result.to_string(), expected.to_string(), "{key}");
        assert_eq!(parameters, original);
    }
}

#[test]
fn rewrites_only_schema_bearing_keywords() {
    let parameters = json!({
        "type": "object",
        "additionalProperties": { "const": "x" },
        "unevaluatedProperties": false,
        "propertyNames": { "const": "name" },
        "allOf": [{ "if": { "const": "x" }, "then": { "const": "y" }, "else": { "not": { "const": "z" } } }],
        "properties": {
            "list": {
                "type": "array",
                "items": [{ "const": 1 }],
                "prefixItems": [{ "const": 2 }],
                "additionalItems": { "const": 3 },
                "contains": { "const": 4 },
                "unevaluatedItems": { "const": 5 },
            },
        },
        "dependencies": { "list": ["other"] },
    });
    assert_eq!(
        declaration(&[tool(parameters)], false)["parametersJsonSchema"],
        json!({
            "type": "object",
            "additionalProperties": { "enum": ["x"] },
            "unevaluatedProperties": false,
            "propertyNames": { "enum": ["name"] },
            "allOf": [{ "if": { "enum": ["x"] }, "then": { "enum": ["y"] }, "else": { "not": { "enum": ["z"] } } }],
            "properties": {
                "list": {
                    "type": "array",
                    "items": [{ "enum": [1] }],
                    "prefixItems": [{ "enum": [2] }],
                    "additionalItems": { "enum": [3] },
                    "contains": { "enum": [4] },
                    "unevaluatedItems": { "enum": [5] },
                },
            },
            "dependencies": { "list": ["other"] },
        })
    );
}

#[test]
fn rewrites_string_and_number_const_values_to_single_value_enums() {
    let parameters = json!({
        "type": "object",
        "properties": {
            "origin": { "type": "string", "const": "zq-src-7" },
            "mode": { "anyOf": [{ "type": "string", "const": "a" }, { "type": "string", "const": "b" }] },
            "level": { "oneOf": [{ "const": 1 }, { "const": 2 }] },
            "flag": { "type": "boolean", "const": true },
            "list": { "type": "array", "items": { "const": "x" } },
            "const": { "type": "string" },
        },
        "required": ["origin"],
    });
    let tools = [tool(parameters.clone())];
    assert_eq!(
        declaration(&tools, false)["parametersJsonSchema"],
        json!({
            "type": "object",
            "properties": {
                "origin": { "type": "string", "enum": ["zq-src-7"] },
                "mode": { "anyOf": [{ "type": "string", "enum": ["a"] }, { "type": "string", "enum": ["b"] }] },
                "level": { "oneOf": [{ "enum": [1] }, { "enum": [2] }] },
                "flag": { "type": "boolean", "const": true },
                "list": { "type": "array", "items": { "enum": ["x"] } },
                "const": { "type": "string" },
            },
            "required": ["origin"],
        })
    );
    assert_eq!(
        tools[0].parameters["properties"]["origin"],
        json!({"type":"string","const":"zq-src-7"})
    );
}

fn gemini_3_model(api: &str, provider: &str, id: &str) -> Model {
    model(json!({
        "id": id, "name": "Gemini 3 Pro Preview", "api": api, "provider": provider,
        "reasoning": true, "baseUrl": "https://example.com",
    }))
}

fn tool_call_context(source: &Model, signature: Option<&str>) -> pixy_ai::types::TranscriptContext {
    let mut first =
        json!({"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"echo hi"}});
    if let Some(signature) = signature {
        first["thoughtSignature"] = json!(signature);
    }
    context(
        vec![
            message(json!({"role":"user","content":"Hi"})),
            assistant(
                &source.api,
                &source.provider,
                &source.id,
                json!([
                    first,
                    {"type":"toolCall","id":"call_2","name":"bash","arguments":{"command":"ls -la"}},
                ]),
            ),
            message(
                json!({"role":"toolResult","toolCallId":"call_1","toolName":"bash","content":[{"type":"text","text":"hi"}],"isError":false}),
            ),
            message(
                json!({"role":"toolResult","toolCallId":"call_2","toolName":"bash","content":[{"type":"text","text":"files"}],"isError":false}),
            ),
        ],
        vec![],
    )
}

fn all_parts(contents: &[Value]) -> Vec<Value> {
    contents
        .iter()
        .flat_map(|content| content["parts"].as_array().cloned().unwrap_or_default())
        .collect()
}

fn model_turn(contents: &[Value]) -> Value {
    contents
        .iter()
        .find(|content| content["role"] == "model")
        .cloned()
        .expect("model turn")
}

fn function_call_parts(turn: &Value) -> Vec<Value> {
    turn["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .filter(|part| !part["functionCall"].is_null())
        .cloned()
        .collect()
}

#[test]
fn preserves_tool_call_ids_for_gemini_3_history() {
    for model in [
        gemini_3_model("google-generative-ai", "google", "gemini-3-pro-preview"),
        gemini_3_model("google-generative-ai", "google", "gemini-3.6-flash"),
        gemini_3_model("google-vertex", "google-vertex", "gemini-3-pro-preview"),
    ] {
        let contents = convert_messages(&model, &tool_call_context(&model, None));
        let parts = all_parts(&contents);
        let call_ids: Vec<_> = parts
            .iter()
            .filter_map(|part| part["functionCall"]["id"].as_str())
            .collect();
        let response_ids: Vec<_> = parts
            .iter()
            .filter_map(|part| part["functionResponse"]["id"].as_str())
            .collect();
        assert_eq!(call_ids, ["call_1", "call_2"], "{}", model.id);
        assert_eq!(response_ids, ["call_1", "call_2"], "{}", model.id);
    }
}

#[test]
fn does_not_add_skip_thought_signature_validator_for_unsigned_tool_calls() {
    for api in [
        ("google-generative-ai", "google", true),
        ("google-vertex", "google-vertex", false),
    ] {
        let model = gemini_3_model(api.0, api.1, "gemini-3-pro-preview");
        let mut source = model.clone();
        if api.2 {
            source.id = "other-model".into();
        }
        let contents = convert_messages(&model, &tool_call_context(&source, None));
        let turn = model_turn(&contents);
        let calls = function_call_parts(&turn);
        assert_eq!(calls.len(), 2);
        assert!(calls[0]["thoughtSignature"].is_null());
        assert!(calls[1]["thoughtSignature"].is_null());
        assert!(
            !turn
                .to_string()
                .contains("skip_thought_signature_validator")
        );
        let historical = turn["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .filter(|part| {
                part["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Historical context"))
            })
            .count();
        assert_eq!(historical, 0);
    }
}

#[test]
fn preserves_valid_thought_signature_for_the_same_provider_and_model() {
    let model = gemini_3_model("google-generative-ai", "google", "gemini-3-pro-preview");
    let signature = "AAAAAAAAAAAAAAAAAAAAAA==";
    let contents = convert_messages(&model, &tool_call_context(&model, Some(signature)));
    let calls = function_call_parts(&model_turn(&contents));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["thoughtSignature"], signature);
    assert!(calls[1]["thoughtSignature"].is_null());
}

#[test]
fn preserves_url_safe_base64_thought_signature() {
    let model = gemini_3_model("google-generative-ai", "google", "gemini-3-pro-preview");
    let signature = "AY89a18tFAnVDb0ig_7rIyoV";
    let contents = convert_messages(&model, &tool_call_context(&model, Some(signature)));
    let calls = function_call_parts(&model_turn(&contents));
    assert_eq!(calls[0]["thoughtSignature"], signature);
}

#[test]
fn does_not_add_a_thought_signature_for_non_gemini_3_models() {
    let model = gemini_3_model("google-generative-ai", "google", "gemini-2.5-flash");
    let mut source = model.clone();
    source.id = "other-model".into();
    let contents = convert_messages(&model, &tool_call_context(&source, None));
    let calls = function_call_parts(&model_turn(&contents));
    let responses: Vec<_> = all_parts(&contents)
        .into_iter()
        .filter(|part| !part["functionResponse"].is_null())
        .collect();
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|part| part["functionCall"]["id"].is_null())
    );
    assert!(calls.iter().all(|part| part["thoughtSignature"].is_null()));
    assert_eq!(responses.len(), 2);
    assert!(
        responses
            .iter()
            .all(|part| part["functionResponse"]["id"].is_null())
    );
}

#[test]
fn requires_tool_call_id_matches_the_model_family() {
    for (expected, id) in [
        (false, "gemini-2.5-flash"),
        (true, "gemini-3.6-flash"),
        (true, "randomprefix-gemini-4-argon"),
        (false, "vendor-gemini-2.5-flash"),
        (true, "claude-sonnet-4-5"),
        (true, "gpt-oss-120b"),
    ] {
        assert_eq!(requires_tool_call_id(id), expected, "{id}");
    }
}

fn image_model(id: &str) -> Model {
    model(json!({
        "id": id, "api": "google-generative-ai", "provider": "google",
        "reasoning": true, "input": ["text", "image"],
    }))
}

fn image_context(
    model: &Model,
    edit: impl Fn(&mut Vec<Value>),
) -> pixy_ai::types::TranscriptContext {
    let mut results = vec![
        json!({"role":"toolResult","toolCallId":"call_a","toolName":"read","content":[{"type":"text","text":"alpha text"}],"isError":false}),
        json!({"role":"toolResult","toolCallId":"call_img","toolName":"read","content":[{"type":"image","data":"abc","mimeType":"image/png"}],"isError":false}),
        json!({"role":"toolResult","toolCallId":"call_b","toolName":"read","content":[{"type":"text","text":"beta text"}],"isError":false}),
    ];
    edit(&mut results);
    let mut messages = vec![
        message(json!({"role":"user","content":"read the files"})),
        assistant(
            &model.api,
            &model.provider,
            &model.id,
            json!([
                {"type":"toolCall","id":"call_a","name":"read","arguments":{"path":"a.txt"}},
                {"type":"toolCall","id":"call_img","name":"read","arguments":{"path":"image.png"}},
                {"type":"toolCall","id":"call_b","name":"read","arguments":{"path":"b.txt"}},
            ]),
        ),
    ];
    messages.extend(results.into_iter().map(message));
    context(messages, vec![])
}

#[test]
fn keeps_a_separate_synthetic_image_turn_for_gemini_2_models() {
    let model = image_model("gemini-2.5-flash");
    let contents = convert_messages(&model, &image_context(&model, |_| {}));
    assert_eq!(contents.len(), 5);
    assert!(
        contents[2]["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .all(|part| !part["functionResponse"].is_null())
    );
    assert_eq!(contents[3]["parts"][0]["text"], "Tool result image:");
    assert!(!contents[3]["parts"][1]["inlineData"].is_null());
    assert!(!contents[4]["parts"][0]["functionResponse"].is_null());
}

#[test]
fn nests_image_tool_results_for_gemini_3_models() {
    for id in ["gemini-3-pro-preview", "randomprefix-gemini-4-argon"] {
        let model = image_model(id);
        let contents = convert_messages(&model, &image_context(&model, |_| {}));
        assert_eq!(contents.len(), 3, "{id}");
        let turn = &contents[2];
        assert_eq!(turn["parts"].as_array().expect("parts").len(), 3);
        let response = &turn["parts"][1]["functionResponse"];
        assert_eq!(response["parts"].as_array().expect("parts").len(), 1);
        assert!(!response["parts"][0]["inlineData"].is_null());
    }
}

#[test]
fn treats_whitespace_only_tool_result_text_as_no_text() {
    let model = image_model("gemini-3-pro-preview");
    let contents = convert_messages(
        &model,
        &image_context(&model, |results| {
            results[0]["content"] = json!([{"type":"text","text":"\r\n"}]);
            results[1]["content"] = json!([
                {"type":"text","text":" \n"},
                {"type":"image","data":"abc","mimeType":"image/png"},
            ]);
        }),
    );
    let responses: Vec<_> = contents[2]["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|part| part["functionResponse"]["response"].clone())
        .collect();
    assert_eq!(responses[0], json!({"output":""}));
    assert_eq!(responses[1], json!({"output":"(see attached image)"}));
    assert_eq!(responses[2], json!({"output":"beta text"}));
}

const VALID_SIGNATURE: &str = "AAAAAAAAAAAAAAAAAAAAAA==";

fn signed_blocks_model() -> Model {
    model(json!({
        "id": "gemini-3-pro-preview", "api": "google-generative-ai", "provider": "google",
        "reasoning": true,
    }))
}

fn signed_blocks_context(source_id: &str, content: Value) -> pixy_ai::types::TranscriptContext {
    context(
        vec![
            message(json!({"role":"user","content":"Hi"})),
            assistant("google-generative-ai", "google", source_id, content),
        ],
        vec![],
    )
}

fn parts_with_signature(contents: &[Value]) -> Vec<Value> {
    model_turn(contents)["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .filter(|part| part["thoughtSignature"] == VALID_SIGNATURE)
        .cloned()
        .collect()
}

#[test]
fn keeps_a_signed_empty_thinking_block() {
    let model = signed_blocks_model();
    let contents = convert_messages(
        &model,
        &signed_blocks_context(
            &model.id,
            json!([
                {"type":"thinking","thinking":"","thinkingSignature":VALID_SIGNATURE},
                {"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"ls"}},
            ]),
        ),
    );
    let signed = parts_with_signature(&contents);
    assert_eq!(signed.len(), 1);
    assert_eq!(signed[0]["thought"], true);
}

#[test]
fn keeps_a_signed_empty_text_block() {
    let model = signed_blocks_model();
    let contents = convert_messages(
        &model,
        &signed_blocks_context(
            &model.id,
            json!([
                {"type":"text","text":"","textSignature":VALID_SIGNATURE},
                {"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"ls"}},
            ]),
        ),
    );
    assert_eq!(parts_with_signature(&contents).len(), 1);
}

#[test]
fn still_drops_unsigned_empty_blocks() {
    let model = signed_blocks_model();
    let contents = convert_messages(
        &model,
        &signed_blocks_context(
            &model.id,
            json!([
                {"type":"thinking","thinking":""},
                {"type":"text","text":"   "},
                {"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"ls"}},
            ]),
        ),
    );
    let turn = model_turn(&contents);
    assert_eq!(turn["parts"].as_array().expect("parts").len(), 1);
    assert!(!turn["parts"][0]["functionCall"].is_null());
}

#[test]
fn drops_signed_empty_blocks_from_a_different_model() {
    let model = signed_blocks_model();
    let contents = convert_messages(
        &model,
        &signed_blocks_context(
            "other-model",
            json!([
                {"type":"thinking","thinking":"","thinkingSignature":VALID_SIGNATURE},
                {"type":"text","text":"","textSignature":VALID_SIGNATURE},
                {"type":"toolCall","id":"call_1","name":"bash","arguments":{"command":"ls"}},
            ]),
        ),
    );
    let turn = model_turn(&contents);
    assert_eq!(turn["parts"].as_array().expect("parts").len(), 1);
    assert!(!turn["parts"][0]["functionCall"].is_null());
    assert!(!turn.to_string().contains(VALID_SIGNATURE));
}

#[test]
fn only_thought_true_marks_thinking_parts() {
    assert!(is_thinking_part(&json!({"thought":true})));
    assert!(is_thinking_part(
        &json!({"thought":true,"thoughtSignature":"opaque-signature"})
    ));
    assert!(!is_thinking_part(
        &json!({"thoughtSignature":"opaque-signature"})
    ));
    assert!(!is_thinking_part(
        &json!({"thought":false,"thoughtSignature":"opaque-signature"})
    ));
    assert!(!is_thinking_part(&json!({})));
    assert!(!is_thinking_part(
        &json!({"thought":false,"thoughtSignature":""})
    ));
}

#[test]
fn retains_the_last_non_empty_thought_signature() {
    let first = retain_thought_signature(None, Some("sig-1"));
    assert_eq!(first.as_deref(), Some("sig-1"));
    let second = retain_thought_signature(first.as_deref(), None);
    assert_eq!(second.as_deref(), Some("sig-1"));
    let third = retain_thought_signature(second.as_deref(), Some(""));
    assert_eq!(third.as_deref(), Some("sig-1"));
    assert_eq!(
        retain_thought_signature(Some("sig-1"), Some("sig-2")).as_deref(),
        Some("sig-2")
    );
}

fn api_error(status: u16) -> GoogleApiError {
    GoogleApiError {
        error: StreamError::new(format!("got status: {status}")),
        status: Some(status),
    }
}

async fn no_response(_: HttpResponseInfo) -> Result<(), StreamError> {
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn retries_a_headers_less_error_with_a_retryable_status() {
    let calls = AtomicUsize::new(0);
    let result = retry_google_request(
        || async {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(api_error(429))
            } else {
                Ok("ok")
            }
        },
        GoogleRetryOptions {
            max_retries: 1,
            signal: None,
        },
        no_response,
    )
    .await;
    assert_eq!(result.expect("retried"), "ok");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_when_max_retries_is_unset() {
    let calls = AtomicUsize::new(0);
    let result: Result<&str, _> = retry_google_request(
        || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(api_error(429))
        },
        GoogleRetryOptions {
            max_retries: 0,
            signal: None,
        },
        no_response,
    )
    .await;
    assert_eq!(result.expect_err("error").status, Some(429));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_a_non_retryable_status() {
    let calls = AtomicUsize::new(0);
    let result: Result<&str, _> = retry_google_request(
        || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(api_error(400))
        },
        GoogleRetryOptions {
            max_retries: 2,
            signal: None,
        },
        no_response,
    )
    .await;
    assert_eq!(result.expect_err("error").status, Some(400));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn reports_the_failed_status_to_on_response_with_empty_headers() {
    let responses = std::sync::Mutex::new(Vec::new());
    let result: Result<&str, _> = retry_google_request(
        || async { Err(api_error(429)) },
        GoogleRetryOptions {
            max_retries: 0,
            signal: None,
        },
        |response: HttpResponseInfo| {
            responses.lock().expect("lock").push(response);
            async { Ok(()) }
        },
    )
    .await;
    assert_eq!(result.expect_err("error").error.message, "got status: 429");
    let responses = responses.lock().expect("lock");
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].status, 429);
    assert!(responses[0].headers.is_empty());
}

#[test]
fn resolves_logical_levels_and_mapping_values() {
    let model_with = |map: Value| {
        model(json!({
            "id": "gemini-3.7-flash", "api": "google-generative-ai", "provider": "test-google",
            "reasoning": true, "thinkingLevelMap": map,
        }))
    };
    for (level, expected) in [
        (ThinkingLevel::Minimal, "minimal"),
        (ThinkingLevel::Low, "low"),
        (ThinkingLevel::Medium, "medium"),
        (ThinkingLevel::High, "high"),
        (ThinkingLevel::Xhigh, "xhigh"),
    ] {
        assert_eq!(
            resolve_google_thinking_level(&model_with(json!({})), level)
                .expect("level")
                .as_str(),
            expected
        );
    }
    for (mapped, expected) in [
        ("minimal", "minimal"),
        ("low", "low"),
        ("medium", "medium"),
        ("high", "high"),
        ("xhigh", "xhigh"),
        ("MINIMAL", "minimal"),
        ("LOW", "low"),
        ("MEDIUM", "medium"),
        ("HIGH", "high"),
        ("XHIGH", "xhigh"),
    ] {
        let model = model_with(json!({"high":mapped,"xhigh":mapped,"max":mapped}));
        for level in [
            ThinkingLevel::High,
            ThinkingLevel::Xhigh,
            ThinkingLevel::Max,
        ] {
            assert_eq!(
                resolve_google_thinking_level(&model, level)
                    .expect("level")
                    .as_str(),
                expected
            );
        }
    }
    let error = resolve_google_thinking_level(
        &model_with(json!({"xhigh":"extreme"})),
        ThinkingLevel::Xhigh,
    )
    .expect_err("invalid mapping");
    assert_eq!(
        error.message,
        "Unsupported Google thinking level mapping for test-google/gemini-3.7-flash: xhigh -> extreme"
    );
    let error = resolve_google_thinking_level(&model_with(json!({})), ThinkingLevel::Max)
        .expect_err("unmapped");
    assert_eq!(
        error.message,
        "Unsupported Google thinking level mapping for test-google/gemini-3.7-flash: max -> undefined"
    );
    assert_eq!(ResolvedGoogleThinkingLevel::Xhigh.as_str(), "xhigh");
}

#[test]
fn maps_continuation_to_length_like_max_tokens() {
    assert_eq!(
        map_stop_reason("CONTINUATION").expect("reason"),
        StopReason::Length
    );
    assert_eq!(
        map_stop_reason("MAX_TOKENS").expect("reason"),
        StopReason::Length
    );
    assert_eq!(
        map_stop_reason("UNKNOWN").expect_err("unknown").message,
        "Unhandled stop reason: UNKNOWN"
    );
}
