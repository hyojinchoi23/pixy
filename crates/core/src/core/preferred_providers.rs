use std::cmp::Ordering;

use crate::core::radius::RADIUS_PROVIDER_ID;

/// Ids of the preferred partner providers, most preferred first.
pub const PREFERRED_PROVIDER_IDS: [&str; 2] = [RADIUS_PROVIDER_ID, "openrouter"];

pub fn is_preferred_provider(provider_id: &str) -> bool {
    PREFERRED_PROVIDER_IDS.contains(&provider_id)
}

/// Orders providers: preferred partners first, in their order, then all others alphabetically by name.
pub fn compare_providers(a: (&str, &str), b: (&str, &str)) -> Ordering {
    preferred_rank(a.0)
        .cmp(&preferred_rank(b.0))
        .then_with(|| locale_compare(a.1, b.1))
}

fn preferred_rank(provider_id: &str) -> usize {
    PREFERRED_PROVIDER_IDS
        .iter()
        .position(|id| *id == provider_id)
        .unwrap_or(PREFERRED_PROVIDER_IDS.len())
}

fn locale_compare(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}
