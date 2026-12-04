use std::cmp::Ordering;

use pixy_ai::providers::registration::builtin_provider;

pub fn is_preferred_provider(provider_id: &str) -> bool {
    preferred_rank(provider_id).is_some()
}

/// Orders providers: preferred partners first, in their order, then all others alphabetically by name.
pub fn compare_providers(a: (&str, &str), b: (&str, &str)) -> Ordering {
    preferred_rank(a.0)
        .unwrap_or(usize::MAX)
        .cmp(&preferred_rank(b.0).unwrap_or(usize::MAX))
        .then_with(|| locale_compare(a.1, b.1))
}

fn preferred_rank(provider_id: &str) -> Option<usize> {
    builtin_provider(provider_id)?.preferred_rank()
}

fn locale_compare(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}
