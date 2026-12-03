use std::sync::Arc;

use pixy_ai::types::{ConstrainedSampling, ConstrainedSamplingConfig, StrictSampling};
use pixy_core::core::tools::{
    ToolName, ToolsOptions, create_all_tool_definitions, wrap_tool_definition,
};
use serde_json::json;

const STRICT_TOOL_NAMES: [ToolName; 5] = [
    ToolName::Read,
    ToolName::Bash,
    ToolName::Powershell,
    ToolName::Edit,
    ToolName::Write,
];

fn is_strict_prefer(sampling: Option<&ConstrainedSampling>) -> bool {
    matches!(
        sampling,
        Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::JsonSchema {
                strict: StrictSampling::Prefer
            }
        ))
    )
}

#[test]
fn prefers_strict_sampling_for_builtin_tools() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());
    for name in STRICT_TOOL_NAMES {
        let definition = &definitions[&name];
        assert!(
            is_strict_prefer(definition.declaration.constrained_sampling.as_ref()),
            "{name:?}"
        );
        let tool = wrap_tool_definition(definition);
        assert!(
            is_strict_prefer(tool.declaration().constrained_sampling.as_ref()),
            "{name:?}"
        );
    }
    for name in [ToolName::Grep, ToolName::Find, ToolName::Ls] {
        assert!(
            definitions[&name]
                .declaration
                .constrained_sampling
                .is_none(),
            "{name:?}"
        );
    }
    assert_eq!(
        definitions[&ToolName::Read].declaration.parameters["required"],
        json!(["path"])
    );
    assert_eq!(
        definitions[&ToolName::Bash].declaration.parameters["required"],
        json!(["command"])
    );
}

#[test]
fn preserves_explicit_opt_outs_when_wrapping_definitions_for_execution() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());
    for name in STRICT_TOOL_NAMES {
        let definition = &definitions[&name];
        let mut override_definition = definition.clone();
        Arc::make_mut(&mut override_definition.declaration).constrained_sampling =
            Some(ConstrainedSampling::Flag(false));

        let wrapped = wrap_tool_definition(&override_definition);

        assert!(matches!(
            wrapped.declaration().constrained_sampling,
            Some(ConstrainedSampling::Flag(false))
        ));
        assert!(Arc::ptr_eq(
            &override_definition.execute,
            &definition.execute
        ));
        assert_eq!(
            override_definition.options.prepare_arguments.is_some(),
            definition.options.prepare_arguments.is_some()
        );
        if let (Some(left), Some(right)) = (
            &override_definition.options.prepare_arguments,
            &definition.options.prepare_arguments,
        ) {
            assert!(Arc::ptr_eq(left, right));
        }
        assert_eq!(
            override_definition.options.prompt_guidelines,
            definition.options.prompt_guidelines
        );
        assert!(is_strict_prefer(
            definition.declaration.constrained_sampling.as_ref()
        ));
    }
}

#[test]
fn keeps_builtin_tool_order_and_declarations_stable() {
    let definitions = create_all_tool_definitions(&ToolsOptions::default());

    assert_eq!(
        definitions
            .keys()
            .map(|name| name.as_str())
            .collect::<Vec<_>>(),
        [
            "read",
            "bash",
            "powershell",
            "edit",
            "write",
            "grep",
            "find",
            "ls"
        ]
    );
    let wrapped = wrap_tool_definition(&definitions[&ToolName::Edit]);
    assert_eq!(wrapped.label, "edit");
    assert!(wrapped.prepare_arguments.is_some());
}
