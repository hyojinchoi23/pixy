use std::{
    fs,
    path::{Path, PathBuf},
};

use pixy_core::core::{
    extensions::{
        AgentEndEvent, AgentStartEvent, LoadedExtensionPaths, ToolCallEvent,
        discover_and_load_extensions, load_extensions,
    },
    session_environment::SessionEnvironment,
};
use pixy_identity::{EXTENSION_CODING_AGENT_MODULE, EXTENSION_PACKAGE_MANIFEST};
use serde_json::json;

struct Fx {
    root: PathBuf,
    extensions: PathBuf,
    env: SessionEnvironment,
    _temp: tempfile::TempDir,
}

impl Fx {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let extensions = root.join("extensions");
        fs::create_dir(&extensions).unwrap();
        Self {
            env: SessionEnvironment::new(&root, &root, |_| None),
            root,
            extensions,
            _temp: temp,
        }
    }

    fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn discover(&self) -> LoadedExtensionPaths {
        discover_and_load_extensions(&[], &self.root, &self.root, &self.env)
    }
}

const COMMAND_EXTENSION: &str = r#"
    export default function(pixy) {
        pixy.registerCommand("test", { handler: async () => {} });
    }
"#;

fn tool_extension(name: &str) -> String {
    format!(
        r#"
        import {{ Type }} from "typebox";
        export default function(pixy) {{
            pixy.registerTool({{
                name: "{name}",
                label: "{name}",
                description: "Test tool",
                parameters: Type.Object({{}}),
                execute: async () => ({{ content: [{{ type: "text", text: "ok" }}] }}),
            }});
        }}
    "#
    )
}

fn names(result: &LoadedExtensionPaths) -> Vec<String> {
    result
        .paths
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn tools(result: &LoadedExtensionPaths) -> Vec<String> {
    result
        .runner
        .get_all_registered_tools()
        .iter()
        .map(|tool| tool.definition.name().to_owned())
        .collect()
}

fn commands(result: &LoadedExtensionPaths) -> Vec<String> {
    result
        .runner
        .get_registered_commands()
        .iter()
        .map(|command| command.command.name.clone())
        .collect()
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[test]
fn discovers_direct_ts_files_in_extensions() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("foo.ts"), COMMAND_EXTENSION);
    fx.write(&fx.extensions.join("bar.ts"), COMMAND_EXTENSION);
    let result = fx.discover();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(sorted(names(&result)), ["bar.ts", "foo.ts"]);
}

#[test]
fn loads_the_coding_agent_entrypoint() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("coding-agent-import.ts"),
        &format!(
            r#"
        import {{ getAgentDir }} from "{EXTENSION_CODING_AGENT_MODULE}";
        void getAgentDir;
        export default function(pixy) {{
            pixy.registerCommand("test", {{ handler: async () => {{}} }});
        }}
    "#
        ),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.paths.len(), 1);
}

#[test]
fn does_not_resolve_legacy_pi_virtual_module_aliases() {
    let fx = Fx::new();
    let aliases = [
        "@earendil-works/pi-ai",
        "@earendil-works/pi-coding-agent",
        "@mariozechner/pi-ai",
        "@mariozechner/pi-coding-agent",
    ];
    for (index, alias) in aliases.iter().enumerate() {
        fx.write(
            &fx.extensions.join(format!("legacy-{index}.ts")),
            &format!("import {alias:?};\n{COMMAND_EXTENSION}"),
        );
    }
    let result = fx.discover();
    assert!(result.paths.is_empty());
    assert_eq!(result.errors.len(), aliases.len());
    for alias in aliases {
        assert!(
            result
                .errors
                .iter()
                .any(|error| error.error.contains(alias))
        );
    }
}

#[test]
fn discovers_direct_js_files_in_extensions() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("foo.js"), COMMAND_EXTENSION);
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["foo.js"]);
}

#[test]
fn discovers_subdirectory_with_index_ts() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("my-extension/index.ts"),
        COMMAND_EXTENSION,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 1);
    assert!(result.paths[0].ends_with("my-extension/index.ts"));
}

#[test]
fn discovers_subdirectory_with_index_js() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("my-extension/index.js"),
        COMMAND_EXTENSION,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["index.js"]);
}

#[test]
fn prefers_index_ts_over_index_js() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("my-extension/index.ts"),
        COMMAND_EXTENSION,
    );
    fx.write(
        &fx.extensions.join("my-extension/index.js"),
        COMMAND_EXTENSION,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["index.ts"]);
}

#[test]
fn discovers_subdirectory_with_package_json_pi_field() {
    let fx = Fx::new();
    let dir = fx.extensions.join("my-package");
    fx.write(&dir.join("src/main.ts"), COMMAND_EXTENSION);
    fx.write(
        &dir.join("package.json"),
        &json!({"name": "my-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./src/main.ts"]}}).to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths, [dir.join("src/main.ts")]);
}

#[test]
fn keeps_package_json_pi_extension_entries_with_leading_tilde_package_relative() {
    let fx = Fx::new();
    let dir = fx.extensions.join("tilde-package");
    let direct = dir.join("~entry.ts");
    let slash = dir.join("~").join("entry.ts");
    fx.write(&direct, COMMAND_EXTENSION);
    fx.write(&slash, COMMAND_EXTENSION);
    fx.write(
        &dir.join("package.json"),
        &json!({"name": "tilde-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["~entry.ts", "~/entry.ts"]}}).to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let mut expected = vec![direct, slash];
    expected.sort();
    let mut found = result.paths.clone();
    found.sort();
    assert_eq!(found, expected);
}

#[test]
fn package_json_can_declare_multiple_extensions() {
    let fx = Fx::new();
    let dir = fx.extensions.join("my-package");
    fx.write(&dir.join("ext1.ts"), COMMAND_EXTENSION);
    fx.write(&dir.join("ext2.ts"), &tool_extension("second"));
    fx.write(
        &dir.join("package.json"),
        &json!({"name": "my-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./ext1.ts", "./ext2.ts"]}}).to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 2);
}

#[test]
fn package_json_with_pi_field_takes_precedence_over_index_ts() {
    let fx = Fx::new();
    let dir = fx.extensions.join("my-package");
    fx.write(&dir.join("index.ts"), &tool_extension("from-index"));
    fx.write(&dir.join("custom.ts"), &tool_extension("from-custom"));
    fx.write(
        &dir.join("package.json"),
        &json!({"name": "my-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./custom.ts"]}}).to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["custom.ts"]);
    assert_eq!(tools(&result), ["from-custom"]);
}

#[test]
fn ignores_package_json_without_pi_field_and_falls_back_to_index_ts() {
    let fx = Fx::new();
    let dir = fx.extensions.join("my-package");
    fx.write(&dir.join("index.ts"), COMMAND_EXTENSION);
    fx.write(
        &dir.join("package.json"),
        r#"{"name":"my-package","version":"1.0.0"}"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["index.ts"]);
}

#[test]
fn ignores_subdirectory_without_index_or_package_json() {
    let fx = Fx::new();
    let dir = fx.extensions.join("not-an-extension");
    fx.write(&dir.join("helper.ts"), COMMAND_EXTENSION);
    fx.write(&dir.join("utils.ts"), COMMAND_EXTENSION);
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert!(result.paths.is_empty());
}

#[test]
fn does_not_recurse_beyond_one_level() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("container/nested/index.ts"),
        COMMAND_EXTENSION,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert!(result.paths.is_empty());
}

#[test]
fn handles_mixed_direct_files_and_subdirectories() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("direct.ts"), COMMAND_EXTENSION);
    fx.write(
        &fx.extensions.join("with-index/index.ts"),
        COMMAND_EXTENSION,
    );
    fx.write(
        &fx.extensions.join("with-manifest/entry.ts"),
        COMMAND_EXTENSION,
    );
    fx.write(
        &fx.extensions.join("with-manifest/package.json"),
        &json!({(EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./entry.ts"]}}).to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 3);
}

#[test]
fn skips_non_existent_paths_declared_in_package_json() {
    let fx = Fx::new();
    let dir = fx.extensions.join("my-package");
    fx.write(&dir.join("exists.ts"), COMMAND_EXTENSION);
    fx.write(
        &dir.join("package.json"),
        &json!({(EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./exists.ts", "./missing.ts"]}})
            .to_string(),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["exists.ts"]);
}

#[test]
fn loads_extensions_and_registers_commands() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("with-command.ts"), COMMAND_EXTENSION);
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(commands(&result), ["test"]);
}

#[test]
fn loads_extensions_and_registers_tools() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("with-tool.ts"),
        &tool_extension("my-tool"),
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(tools(&result), ["my-tool"]);
}

#[test]
fn reports_errors_for_invalid_extension_code() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("invalid.ts"),
        "this is not valid typescript export",
    );
    let result = fx.discover();
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].path.ends_with("invalid.ts"));
    assert!(result.paths.is_empty());
}

#[test]
fn handles_explicitly_configured_paths() {
    let fx = Fx::new();
    let custom = fx.root.join("custom-location/my-ext.ts");
    fx.write(&custom, COMMAND_EXTENSION);
    let result = discover_and_load_extensions(
        &[custom.to_string_lossy().into_owned()],
        &fx.root,
        &fx.root,
        &fx.env,
    );
    assert!(result.errors.is_empty());
    assert_eq!(names(&result), ["my-ext.ts"]);
}

#[test]
fn reports_error_when_extension_throws_during_initialization() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("throws.ts"),
        r#"export default function(pixy) { throw new Error("Initialization failed!"); }"#,
    );
    let result = fx.discover();
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].error.contains("Initialization failed!"));
    assert!(result.paths.is_empty());
}

#[test]
fn reports_error_when_extension_has_no_default_export() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("no-default.ts"),
        r#"export function notDefault(pixy) { pixy.registerCommand("test", { handler: async () => {} }); }"#,
    );
    let result = fx.discover();
    assert_eq!(result.errors.len(), 1);
    assert!(
        result.errors[0]
            .error
            .contains("does not export a valid factory function")
    );
    assert!(result.paths.is_empty());
}

#[test]
fn allows_multiple_extensions_to_register_different_tools() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("tool-a.ts"), &tool_extension("tool-a"));
    fx.write(&fx.extensions.join("tool-b.ts"), &tool_extension("tool-b"));
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 2);
    assert_eq!(sorted(tools(&result)), ["tool-a", "tool-b"]);
}

#[tokio::test]
async fn loads_extension_with_event_handlers() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("with-handlers.ts"),
        r#"export default function(pixy) {
            pixy.on("agent_start", async () => {});
            pixy.on("tool_call", async (event) => undefined);
            pixy.on("agent_end", async () => {});
        }"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 1);
    assert!(result.runner.has_handlers::<AgentStartEvent>());
    assert!(result.runner.has_handlers::<ToolCallEvent>());
    assert!(result.runner.has_handlers::<AgentEndEvent>());
}

#[test]
fn loads_extension_with_shortcuts() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("with-shortcut.ts"),
        r#"export default function(pixy) {
            pixy.registerShortcut("ctrl+t", { description: "Test shortcut", handler: async (ctx) => {} });
        }"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 1);
    assert!(
        result
            .runner
            .get_shortcuts(&Default::default())
            .contains_key("ctrl+t")
    );
}

#[test]
fn registers_message_and_entry_renderers() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("with-renderer.ts"),
        r#"export default function(pixy) {
            pixy.registerMarkdownTransformer((markdown) => markdown);
            pixy.registerMessageRenderer("my-custom-type", (message, options, theme) => null);
            pixy.registerEntryRenderer("my-entry-type", (entry, options, theme) => null);
        }"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.paths.len(), 1);
    assert_eq!(result.runner.get_markdown_transformers().len(), 1);
    assert!(result.runner.get_entry_renderer("my-entry-type").is_some());
}

#[test]
fn loads_extension_with_flags() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("with-flag.ts"),
        r#"export default function(pixy) {
            pixy.registerFlag("my-flag", { description: "My custom flag", type: "boolean" });
        }"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty());
    assert!(result.runner.get_flags().contains_key("my-flag"));
}

#[test]
fn load_extensions_only_loads_explicit_paths_without_discovery() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("discovered.ts"),
        &tool_extension("discovered"),
    );
    let explicit = fx.root.join("explicit.ts");
    fx.write(&explicit, &tool_extension("explicit"));
    let result = load_extensions(&[explicit], &fx.root, &fx.env);
    assert!(result.errors.is_empty());
    assert_eq!(result.paths.len(), 1);
    assert_eq!(tools(&result), ["explicit"]);
}

#[test]
fn load_extensions_with_no_paths_loads_nothing() {
    let fx = Fx::new();
    fx.write(&fx.extensions.join("discovered.ts"), COMMAND_EXTENSION);
    let result = load_extensions(&[], &fx.root, &fx.env);
    assert!(result.errors.is_empty());
    assert!(result.paths.is_empty());
}

#[test]
fn reports_unsupported_node_modules_and_packages_as_load_errors() {
    let fx = Fx::new();
    fx.write(
        &fx.extensions.join("uses-fs.ts"),
        r#"import * as fs from "node:fs"; void fs; export default function(pixy) {}"#,
    );
    fx.write(
        &fx.extensions.join("uses-package.ts"),
        r#"import ms from "ms"; void ms; export default function(pixy) {}"#,
    );
    fx.write(
        &fx.extensions.join("uses-web-ui.ts"),
        r#"import { Text } from "@earendil-works/pi-web-ui"; void Text; export default function(pixy) {}"#,
    );
    let result = fx.discover();
    assert!(result.paths.is_empty());
    assert_eq!(result.errors.len(), 3);
    let text = |name: &str| {
        result
            .errors
            .iter()
            .find(|error| error.path.ends_with(name))
            .unwrap()
            .error
            .clone()
    };
    assert!(text("uses-fs.ts").contains("Node module \"node:fs\" is not supported"));
    assert!(text("uses-package.ts").contains("Cannot resolve \"ms\""));
    assert!(text("uses-web-ui.ts").contains("Cannot resolve \"@earendil-works/pi-web-ui\""));
}

#[test]
fn resolves_relative_imports_between_extension_files() {
    let fx = Fx::new();
    let dir = fx.extensions.join("multi");
    fx.write(
        &dir.join("helpers/names.ts"),
        "export const toolName: string = 'from-helper';\n",
    );
    fx.write(
        &dir.join("index.ts"),
        r#"import { toolName } from "./helpers/names";
        import { Type } from "typebox";
        export default function(pixy: any) {
            pixy.registerTool({ name: toolName, label: toolName, description: "d", parameters: Type.Object({}), execute: async () => ({ content: [] }) });
        }"#,
    );
    let result = fx.discover();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(tools(&result), ["from-helper"]);
}
