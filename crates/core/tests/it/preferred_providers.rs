use pixy_core::core::preferred_providers::{
    PREFERRED_PROVIDER_IDS, compare_providers, is_preferred_provider,
};

#[test]
fn orders_preferred_partners_first_in_their_order_then_the_rest_by_name() {
    let mut providers = [
        ("zai", "Z.AI"),
        ("openrouter", "OpenRouter"),
        ("anthropic", "Anthropic"),
        ("radius", "Radius"),
        ("google", "Google"),
    ];

    assert_eq!(PREFERRED_PROVIDER_IDS, ["radius", "openrouter"]);
    providers.sort_by(|a, b| compare_providers(*a, *b));
    assert_eq!(
        providers.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        ["radius", "openrouter", "anthropic", "google", "zai"]
    );
}

#[test]
fn recognizes_only_the_preferred_partners() {
    assert!(is_preferred_provider("radius"));
    assert!(is_preferred_provider("openrouter"));
    assert!(!is_preferred_provider("anthropic"));
}
