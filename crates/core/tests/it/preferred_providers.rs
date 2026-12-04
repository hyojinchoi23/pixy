use pixy_ai::models_generated::builtin_provider_ids;
use pixy_core::core::preferred_providers::{compare_providers, is_preferred_provider};

#[test]
fn orders_preferred_partners_first_in_their_order_then_the_rest_by_name() {
    let mut providers = [
        ("zai", "Z.AI"),
        ("openrouter", "OpenRouter"),
        ("anthropic", "Anthropic"),
        ("google", "Google"),
    ];

    providers.sort_by(|a, b| compare_providers(*a, *b));
    assert_eq!(
        providers.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        ["openrouter", "anthropic", "google", "zai"]
    );
}

#[test]
fn recognizes_only_the_preferred_partners() {
    assert!(!is_preferred_provider("radius"));
    let preferred: Vec<_> = builtin_provider_ids()
        .into_iter()
        .filter(|id| is_preferred_provider(id))
        .collect();
    assert_eq!(preferred, ["openrouter"]);
}
