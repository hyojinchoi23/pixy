use std::collections::{HashMap, HashSet};

use pixy_core::core::extensions::ToolNamespace;
use pixy_core::extensions::codemode::tool::{
    CodemodeDescriptionOptions, CodemodeToolSpec, create_codemode_description,
};
use serde_json::json;

fn tool(name: &str, description: &str) -> CodemodeToolSpec {
    CodemodeToolSpec::new(
        name,
        description,
        json!({ "type": "object", "properties": {} }),
    )
}

fn namespace(name: &str, description: Option<&str>, instructions: Option<&str>) -> ToolNamespace {
    ToolNamespace {
        name: name.to_owned(),
        aliases: Vec::new(),
        description: description.map(str::to_owned),
        instructions: instructions.map(str::to_owned),
    }
}

struct Fixture {
    plain: CodemodeToolSpec,
    github: Vec<CodemodeToolSpec>,
    docs: Vec<CodemodeToolSpec>,
    all: Vec<CodemodeToolSpec>,
    namespaces: HashMap<String, ToolNamespace>,
}

fn fixture() -> Fixture {
    let plain = tool("read_notes", "Read notes.");
    let github: Vec<CodemodeToolSpec> = ["a", "b", "c"]
        .iter()
        .map(|suffix| {
            tool(
                &format!("mcp__github__{suffix}"),
                &format!("GitHub {suffix}."),
            )
        })
        .collect();
    let docs = vec![
        tool("mcp__docs__search", "Search docs."),
        tool("mcp__docs__long", &"Long ".repeat(200)),
    ];
    let mut all = vec![plain.clone()];
    all.extend(github.clone());
    all.extend(docs.clone());
    let mut namespaces = HashMap::new();
    for entry in &github {
        namespaces.insert(
            entry.name.clone(),
            namespace("mcp__github", Some("GitHub server"), None),
        );
    }
    for entry in &docs {
        namespaces.insert(entry.name.clone(), namespace("mcp__docs", None, None));
    }
    Fixture {
        plain,
        github,
        docs,
        all,
        namespaces,
    }
}

fn options(fixture: &Fixture) -> CodemodeDescriptionOptions {
    CodemodeDescriptionOptions {
        namespaces: fixture.namespaces.clone(),
        ..Default::default()
    }
}

#[test]
fn lists_everything_without_a_budget() {
    let fixture = fixture();
    let description = create_codemode_description(&fixture.all, &options(&fixture));
    assert!(description.contains("Nested tools:"));
    assert!(description.contains("## mcp__github\nGitHub server"));
    assert!(description.contains("## mcp__docs\n\n### `mcp__docs"));
    assert!(description.contains("find unlisted tools, such as MCP tools"));
    assert!(description.contains("`await searchTools(query, { limit?, namespace? })`"));
    assert!(description.contains("`await describeTool(name)`"));
    assert!(description.contains("`await describeNamespace(name)`"));
}

#[test]
fn fills_the_budget_round_robin_cheapest_first_and_says_what_is_missing() {
    let fixture = fixture();
    let limited = CodemodeDescriptionOptions {
        inline_budget: Some(170),
        ..options(&fixture)
    };
    let description = create_codemode_description(&fixture.all, &limited);
    assert!(description.contains("### `read_notes`"));
    assert!(description.contains("## mcp__docs (some tools not listed)"));
    assert!(description.contains("### `mcp__docs__search`"));
    assert!(!description.contains("### `mcp__docs__long`"));
    assert!(description.contains("## mcp__github (some tools not listed)"));
    assert!(description.contains("find unlisted tools, such as MCP tools"));
    assert_eq!(
        create_codemode_description(&fixture.all, &limited),
        description
    );
}

#[test]
fn leaves_deferred_tools_and_their_namespaces_out_entirely() {
    let fixture = fixture();
    let deferred: HashSet<String> = fixture
        .github
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    let description = create_codemode_description(
        &fixture.all,
        &CodemodeDescriptionOptions {
            deferred,
            ..options(&fixture)
        },
    );
    assert!(!description.contains("mcp__github"));
    let mut without = vec![fixture.plain.clone()];
    without.extend(fixture.docs.clone());
    assert_eq!(
        description,
        create_codemode_description(&without, &options(&fixture))
    );
}

#[test]
fn leaves_namespace_instructions_out() {
    let fixture = fixture();
    let namespaces = fixture
        .github
        .iter()
        .map(|entry| {
            (
                entry.name.clone(),
                namespace("mcp__github", None, Some("Long usage guide.")),
            )
        })
        .collect();
    let description = create_codemode_description(
        &fixture.github,
        &CodemodeDescriptionOptions {
            namespaces,
            ..Default::default()
        },
    );
    assert!(description.contains("## mcp__github\n\n### `mcp__github__a`"));
    assert!(!description.contains("Long usage guide."));
}

#[test]
fn lists_only_namespaces_with_a_zero_budget() {
    let fixture = fixture();
    let description = create_codemode_description(
        &fixture.all,
        &CodemodeDescriptionOptions {
            inline_budget: Some(0),
            ..options(&fixture)
        },
    );
    assert!(description.contains("## mcp__docs (tools not listed)"));
    assert!(!description.contains("codemode tool declaration:"));
}
