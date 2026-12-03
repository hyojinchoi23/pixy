/// Matches provider IDs and display names exactly, ignoring case and surrounding whitespace in the reference.
pub fn find_matching_providers<'a, T>(
    providers: &'a [T],
    provider_ref: &str,
    id: impl Fn(&T) -> &str,
    name: impl Fn(&T) -> &str,
) -> Vec<&'a T> {
    let normalized = provider_ref.trim().to_lowercase();
    if normalized.is_empty() {
        return Vec::new();
    }
    providers
        .iter()
        .filter(|provider| {
            id(provider).to_lowercase() == normalized || name(provider).to_lowercase() == normalized
        })
        .collect()
}
