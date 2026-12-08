#![forbid(unsafe_code)]

pub fn fuzzy_match(query: String, text: String) -> Result<serde_json::Value, String> {
    let matched = pixy_tui::fuzzy::fuzzy_match(&query, &text);
    Ok(serde_json::json!({ "matches": matched.matches, "score": matched.score }))
}
