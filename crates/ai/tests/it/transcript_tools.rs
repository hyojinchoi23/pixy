use pixy_ai::{
    types::{ConstrainedSampling, Tool},
    utils::transcript::{declarations_equal, get_tool_state_changes},
};
use serde_json::json;

fn tool(name: &str, description: Option<&str>) -> Tool {
    serde_json::from_value(json!({
        "name": name,
        "description": description.map_or_else(|| format!("{name} tool"), str::to_owned),
        "parameters": {"type": "object", "properties": {}},
    }))
    .expect("tool")
}

fn names(tools: &[Tool]) -> Vec<(String, String)> {
    tools
        .iter()
        .map(|tool| (tool.name.clone(), tool.description.clone()))
        .collect()
}

#[test]
fn compares_tool_declarations_without_executable_or_undefined_fields() {
    assert!(declarations_equal(&tool("a", None), &tool("a", None)));
    assert!(!declarations_equal(
        &tool("a", None),
        &tool("a", Some("changed"))
    ));
    let mut flagged = tool("a", None);
    flagged.constrained_sampling = Some(ConstrainedSampling::Flag(false));
    assert!(!declarations_equal(&tool("a", None), &flagged));
}

#[test]
fn tool_state_changes_treat_changed_definitions_as_removal_plus_addition() {
    let changes = get_tool_state_changes(
        &[tool("a", None), tool("b", None)],
        &[tool("b", Some("changed")), tool("c", None)],
    );
    assert_eq!(
        names(&changes.tools_added),
        vec![
            ("b".to_owned(), "changed".to_owned()),
            ("c".to_owned(), "c tool".to_owned())
        ]
    );
    assert_eq!(
        changes
            .tools_removed
            .iter()
            .map(|reference| reference.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    let unchanged = get_tool_state_changes(&[tool("a", None)], &[tool("a", None)]);
    assert!(unchanged.tools_added.is_empty() && unchanged.tools_removed.is_empty());
}
