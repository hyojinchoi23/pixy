use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, faux_assistant_message},
    types::{AssistantMessage, StopReason},
    utils::overflow::{is_context_overflow, is_recoverable_length},
};
use serde_json::json;

fn error_message(text: &str, provider: &str) -> AssistantMessage {
    let mut message = faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(text.to_owned()),
            ..Default::default()
        },
    );
    message.api = "openai-completions".to_owned();
    message.provider = provider.to_owned();
    message.model = "qwen3.5:35b".to_owned();
    message
}

fn ollama(text: &str) -> AssistantMessage {
    error_message(text, "ollama")
}

fn length_stop(input: i64, cache_read: i64, output: i64, cache_write: i64) -> AssistantMessage {
    let mut message = faux_assistant_message(
        "",
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Length),
            ..Default::default()
        },
    );
    message.usage = serde_json::from_value(json!({
        "input": input, "output": output, "cacheRead": cache_read, "cacheWrite": cache_write,
        "totalTokens": input + cache_read + cache_write + output,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    }))
    .unwrap();
    message
}

#[test]
fn detects_provider_independent_request_size_overflow() {
    for text in [
        r#"github-copilot API error (413): {"message":"failed to parse request","code":""}"#,
        "custom-provider API error (413): Payload Too Large",
        r#"413 {"error":{"message":"failed to parse request","code":""}}"#,
        r#"413: {"code":"plugin_request_too_large","message":"request too large"}"#,
        "413",
    ] {
        assert!(
            is_context_overflow(&ollama(text), Some(1_000_000)),
            "{text}"
        );
        assert!(is_context_overflow(&ollama(text), None), "{text}");
    }
}

#[test]
fn detects_open_code_go_request_body_size_overflow_sent_as_http_400() {
    let text = r#"400: {"param":null,"type":"invalid_request_error","code":"invalid_request_error","message":"Upstream request failed: [invalid_request_error] decoded body exceeds 50331648 bytes (request_id: gw-ede9672ddf8c-33635dd)"}"#;
    assert!(is_context_overflow(
        &error_message(text, "opencode-go"),
        Some(1_000_000)
    ));
}

#[test]
fn detects_a_complete_request_size_error_code() {
    for text in [
        "request_too_large",
        r#"400 {"error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#,
        "Anthropic error: REQUEST_TOO_LARGE",
    ] {
        assert!(is_context_overflow(&ollama(text), None), "{text}");
    }
}

#[test]
fn does_not_match_request_size_error_codes_inside_longer_identifiers() {
    for text in [
        r#"400 {"code":"plugin_request_too_large","message":"plugin input rejected"}"#,
        "400 invalid_request_error: my_plugin_request_too_large_flag was set",
        "Unknown error code xrequest_too_large",
        "Unknown error code request_too_large2",
        "Unknown error code request_too_large_flag",
    ] {
        assert!(!is_context_overflow(&ollama(text), Some(200_000)), "{text}");
    }
}

#[test]
fn does_not_mistake_unrelated_errors_for_request_size_overflow() {
    for text in [
        r#"github-copilot API error (400): {"message":"failed to parse request","code":""}"#,
        "custom-provider API error (429): Too many requests",
        r#"github-copilot API error (400): {"message":"failed to parse request: invalid value 413"}"#,
        "custom-provider API error (400): upstream mentioned OpenAI API error (413): invalid input",
        "custom-provider API error (4130): invalid input",
        "4130 failed to parse request",
    ] {
        assert!(!is_context_overflow(&ollama(text), None), "{text}");
    }
}

#[test]
fn limits_http_status_matching_to_failed_responses() {
    let message = ollama(r#"OpenAI API error (413): {"message":"failed to parse request"}"#);
    let mut aborted = message.clone();
    aborted.stop_reason = StopReason::Aborted;
    let mut stopped = message;
    stopped.stop_reason = StopReason::Stop;
    assert!(!is_context_overflow(&aborted, None));
    assert!(!is_context_overflow(&stopped, None));
}

#[test]
fn detects_explicit_ollama_prompt_too_long_errors() {
    let message = ollama("400 `prompt too long; exceeded max context length by 100918 tokens`");
    assert!(is_context_overflow(&message, Some(32768)));
}

#[test]
fn detects_z_ai_prompt_too_long_errors() {
    let message = error_message(r#"400 {"code":"1261","message":"Prompt too long"}"#, "zai");
    assert!(is_context_overflow(&message, Some(1_048_576)));
}

#[test]
fn detects_z_ai_cn_endpoint_prompt_exceeds_max_length_errors() {
    let message = error_message(
        r#"400 {"code":"1261","message":"Prompt exceeds max length"}"#,
        "zai",
    );
    assert!(is_context_overflow(&message, Some(1_048_576)));
}

#[test]
fn detects_together_ai_context_length_errors() {
    let message = ollama(
        "400 The input (516368 tokens) is longer than the model's context length (262144 tokens).",
    );
    assert!(is_context_overflow(&message, Some(262_144)));
}

#[test]
fn detects_lite_llm_wrapped_open_ai_maximum_context_length_errors() {
    let message = ollama(
        "Error: 503 litellm.ServiceUnavailableError: litellm.MidStreamFallbackError: litellm.APIConnectionError: APIConnectionError: OpenAIException - Requested token count exceeds the model's maximum context length of 131072 tokens.",
    );
    assert!(is_context_overflow(&message, Some(131_072)));
}

#[test]
fn detects_lite_llm_pre_call_context_window_exceeded_error() {
    let message = ollama(
        "400: {\"message\":\"litellm.ContextWindowExceededError: litellm.BadRequestError: litellm._pre_call_checks: Context Window exceeded for given call. No models have context window large enough for this call.\\nModel=Qwen3.8-Flash-Next, Max Input Tokens=262144, Got=265262\\nmodel=Qwen3.8-Flash-Next. context_window_fallbacks=None. fallbacks=[].\"}",
    );
    assert!(is_context_overflow(&message, Some(262_144)));
}

#[test]
fn detects_open_ai_compatible_parenthesized_maximum_context_length_errors() {
    let message =
        ollama("Error: 400 Input length (265330) exceeds model's maximum context length (262144).");
    assert!(is_context_overflow(&message, Some(262_144)));
}

#[test]
fn detects_open_router_poolside_maximum_allowed_input_length_errors() {
    let message = ollama(
        "Provider returned error: Input length 131393 exceeds the maximum allowed input length of 131040 tokens.",
    );
    assert!(is_context_overflow(&message, Some(131_072)));
}

#[test]
fn detects_ds4_configured_context_size_errors() {
    let message =
        ollama("400 Prompt has 256468 tokens, but the configured context size is 256000 tokens");
    assert!(is_context_overflow(&message, Some(256_000)));
    let comma =
        ollama("Prompt has 5,958,968 tokens, but the configured context size is 256,000 tokens");
    assert!(is_context_overflow(&comma, Some(256_000)));
}

#[test]
fn does_not_treat_generic_non_overflow_ollama_errors_as_overflow() {
    let message = ollama("500 `model runner crashed unexpectedly`");
    assert!(!is_context_overflow(&message, Some(32768)));
}

#[test]
fn only_treats_bodyless_400_errors_as_overflow_for_cerebras() {
    let text = "400 status code (no body)";
    assert!(is_context_overflow(
        &error_message(text, "cerebras"),
        Some(131_072)
    ));
    assert!(!is_context_overflow(
        &error_message(text, "opencode-go"),
        Some(1_000_000)
    ));
}

#[test]
fn does_not_treat_bedrock_throttling_too_many_tokens_as_overflow() {
    let message = ollama("Throttling error: Too many tokens, please wait before trying again.");
    assert!(!is_context_overflow(&message, Some(200_000)));
}

#[test]
fn does_not_treat_bedrock_service_unavailable_as_overflow() {
    let message = ollama("Service unavailable: The service is temporarily unavailable.");
    assert!(!is_context_overflow(&message, Some(200_000)));
}

#[test]
fn does_not_treat_generic_rate_limit_errors_as_overflow() {
    let message = ollama("Rate limit exceeded, please retry after 30 seconds.");
    assert!(!is_context_overflow(&message, Some(200_000)));
}

#[test]
fn does_not_treat_http_429_style_errors_as_overflow() {
    let message = ollama("Too many requests. Please slow down.");
    assert!(!is_context_overflow(&message, Some(200_000)));
}

#[test]
fn detects_xiaomi_style_overflow_length_stop_with_zero_output_and_filled_context() {
    let mut message = length_stop(58, 1_048_512, 0, 0);
    message.provider = "xiaomi".to_owned();
    message.model = "mimo-v2.6-pro".to_owned();
    assert!(is_context_overflow(&message, Some(1_048_576)));
}

#[test]
fn treats_a_length_stop_below_the_desired_output_limit_as_recoverable() {
    let message = length_stop(3, 253_584, 16, 25_554);
    assert!(is_recoverable_length(&message, 128_000));
}

#[test]
fn does_not_recover_a_length_stop_that_reached_the_desired_output_limit() {
    let message = length_stop(4062, 0, 1024, 0);
    assert!(!is_recoverable_length(&message, 1024));
}

#[test]
fn treats_zero_output_length_stops_as_recoverable_without_context_metadata() {
    let message = length_stop(100, 0, 0, 0);
    assert!(is_recoverable_length(&message, 128_000));
}

#[test]
fn does_not_treat_normal_length_stops_with_output_as_context_overflow() {
    let message = length_stop(1000, 0, 4096, 0);
    assert!(!is_context_overflow(&message, Some(200_000)));
}

#[test]
fn does_not_treat_zero_output_length_stops_far_below_context_as_context_overflow() {
    let message = length_stop(100, 0, 0, 0);
    assert!(!is_context_overflow(&message, Some(200_000)));
}
