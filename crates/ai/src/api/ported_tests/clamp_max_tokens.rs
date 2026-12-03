use serde_json::json;

use super::{assistant_with_usage, context, model};
use crate::api::simple_options::clamp_max_tokens_to_context;

const WINDOW: i64 = 1_048_576;

fn clamp(max_tokens: i64, context_window: i64, input_tokens: i64) -> i64 {
    let model = model(json!({"contextWindow": context_window, "maxTokens": max_tokens}));
    let mut assistant = assistant_with_usage(2, input_tokens);
    assistant["model"] = json!("gpt-4o-mini");
    assistant["api"] = json!("openai-completions");
    let context = context(json!({"messages": [
        {"role": "user", "content": "hi", "timestamp": 1},
        assistant,
    ]}));
    clamp_max_tokens_to_context(&model, &context, max_tokens)
}

#[test]
fn leaves_15_of_the_input_unused_so_an_open_router_overcount_still_fits_10497() {
    let max_tokens = clamp(943_718, WINDOW, 220_815);
    assert_eq!(max_tokens, WINDOW - 220_815 - 33_123);
    assert!(229_747 + max_tokens <= WINDOW);
}

#[test]
fn leaves_at_least_4096_tokens_unused_for_small_inputs() {
    assert_eq!(clamp(WINDOW, WINDOW, 10_000), WINDOW - 10_000 - 4096);
}

#[test]
fn keeps_the_model_output_limit_when_it_already_fits() {
    assert_eq!(clamp(64_000, WINDOW, 100_000), 64_000);
}

#[test]
fn sends_up_to_32768_tokens_when_the_proportional_margin_leaves_no_room() {
    assert_eq!(clamp(943_718, WINDOW, 912_000), 32_768);
}

#[test]
fn uses_the_real_room_minus_4096_when_less_than_32768_tokens_fit() {
    assert_eq!(clamp(943_718, WINDOW, 1_030_000), WINDOW - 1_030_000 - 4096);
}

#[test]
fn keeps_only_the_fixed_4096_margin_for_small_windows() {
    assert_eq!(clamp(32_768, 32_768, 20_000), 32_768 - 20_000 - 4096);
}

#[test]
fn sends_1_token_when_the_input_already_exceeds_the_window() {
    assert_eq!(clamp(943_718, WINDOW, 1_050_000), 1);
}
