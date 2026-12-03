use std::collections::BTreeMap;

use indexmap::IndexMap;

use crate::types::ProviderHeaders;

pub fn headers_to_record(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for (name, value) in headers {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        result
            .entry(name.as_str().to_owned())
            .and_modify(|existing: &mut String| {
                existing.push_str(", ");
                existing.push_str(&value);
            })
            .or_insert(value);
    }
    result
}

pub fn provider_headers_to_record(
    sources: &[Option<&ProviderHeaders>],
) -> Option<IndexMap<String, String>> {
    let mut merged: IndexMap<String, (String, String)> = IndexMap::new();
    for source in sources.iter().flatten() {
        for (name, value) in *source {
            let normalized = name.to_lowercase();
            merged.shift_remove(&normalized);
            if let Some(value) = value {
                merged.insert(normalized, (name.clone(), value.clone()));
            }
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged.into_values().collect())
    }
}
