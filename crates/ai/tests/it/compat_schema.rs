use pixy_ai::providers::compat_schema::{
    OpenAICompletionsCompat, compat_schema_for_api, named_compat_schema, provider_compat_schema,
};
use serde_json::{Map, Value, json};

fn defaults(schema: &Value) -> Map<String, Value> {
    schema["properties"]
        .as_object()
        .expect("properties")
        .iter()
        .filter_map(|(name, property)| {
            property
                .get("default")
                .map(|default| (name.clone(), default.clone()))
        })
        .collect()
}

#[test]
fn preserves_property_types_in_the_provider_superset() {
    let compat = OpenAICompletionsCompat::default();
    let _: Option<bool> = compat.supports_store;
    let _: Option<String> = compat.session_affinity_format;

    let provider = provider_compat_schema();
    assert_eq!(provider["properties"]["supportsStore"]["type"], "boolean");
    let formats: Vec<&Value> = provider["properties"]["sessionAffinityFormat"]["anyOf"]
        .as_array()
        .expect("anyOf")
        .iter()
        .map(|member| &member["const"])
        .collect();
    assert_eq!(
        formats,
        [
            &json!("openai"),
            &json!("openai-nosession"),
            &json!("openrouter")
        ]
    );
}

#[test]
fn preserves_api_specific_defaults() {
    let completions = defaults(&compat_schema_for_api("openai-completions").expect("completions"));
    assert!(!completions.contains_key("thinkingFormat"));
    assert!(!completions.contains_key("supportsLongCacheRetention"));
    let responses = defaults(&compat_schema_for_api("openai-responses").expect("responses"));
    assert_eq!(responses["supportsDeveloperRole"], json!(true));
    let anthropic = defaults(&compat_schema_for_api("anthropic-messages").expect("anthropic"));
    assert!(!anthropic.contains_key("sendSessionAffinityHeaders"));
    assert_eq!(anthropic["supportsLongCacheRetention"], json!(true));
    let bedrock = defaults(&compat_schema_for_api("bedrock-converse-stream").expect("bedrock"));
    assert_eq!(bedrock["supportsStrictMode"], json!(false));
}

#[test]
fn does_not_assign_api_specific_defaults_to_the_provider_superset() {
    let provider = defaults(&provider_compat_schema());
    for name in [
        "supportsDeveloperRole",
        "sendSessionAffinityHeaders",
        "supportsLongCacheRetention",
        "supportsStrictMode",
    ] {
        assert!(!provider.contains_key(name), "{name}");
    }
    assert!(named_compat_schema("SessionAffinityFormatSchema").is_some());
}
