use serde_json::{Value, json};

use super::context;
use crate::utils::transcript::{TranscriptToolSupport, resolve_transcript_tools};

fn tool(name: &str, description: &str) -> Value {
    json!({"name": name, "description": description, "parameters": {"type": "object", "properties": {}}})
}

fn messages() -> Vec<Value> {
    vec![
        json!({"role": "system", "content": "base prompt", "toolsAdded": [tool("base_tool", "base_tool tool"), tool("drop_tool", "drop_tool tool")], "timestamp": 0}),
        json!({"role": "system", "content": "", "toolsRemoved": [{"name": "drop_tool"}], "timestamp": 1}),
        json!({"role": "system", "content": "", "toolsAdded": [tool("drop_tool", "drop_tool tool")], "timestamp": 2}),
        json!({"role": "system", "content": "", "toolsAdded": [tool("late_tool", "x")], "timestamp": 3}),
        json!({"role": "system", "content": "", "toolsAdded": [tool("late_tool", "y")], "timestamp": 4}),
    ]
}

fn resolved(count: usize, support: TranscriptToolSupport) -> (Vec<Value>, usize) {
    let context = context(json!({"messages": messages()[..count].to_vec()}));
    let tools = resolve_transcript_tools(&context.messages, support);
    (
        tools
            .request_tools
            .iter()
            .map(|tool| serde_json::to_value(tool).expect("tool"))
            .collect(),
        tools.folded_system_messages,
    )
}

fn described(name: &str, description: &str) -> Value {
    tool(name, description)
}

#[test]
fn resolves_the_top_level_tool_boundary_per_transport() {
    let (tools, folded) = resolved(2, TranscriptToolSupport::Additions);
    assert_eq!(
        (tools, folded),
        (vec![described("base_tool", "base_tool tool")], 2)
    );

    let (tools, folded) = resolved(4, TranscriptToolSupport::Additions);
    assert_eq!(
        (tools, folded),
        (
            vec![
                described("base_tool", "base_tool tool"),
                described("drop_tool", "drop_tool tool"),
            ],
            3
        )
    );

    let expected = vec![
        described("base_tool", "base_tool tool"),
        described("drop_tool", "drop_tool tool"),
        described("late_tool", "y"),
    ];
    assert_eq!(
        resolved(5, TranscriptToolSupport::Additions),
        (expected.clone(), 5)
    );
    assert_eq!(resolved(5, TranscriptToolSupport::None), (expected, 5));
    assert_eq!(resolved(5, TranscriptToolSupport::Changes), (Vec::new(), 0));
}
