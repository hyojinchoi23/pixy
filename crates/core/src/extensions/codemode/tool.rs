use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, LazyLock},
};

use futures::FutureExt;
use indexmap::IndexMap;
use pixy_agent::types::AgentTool;
use pixy_ai::types::{ConstrainedSampling, ConstrainedSamplingConfig, GrammarVariants, Tool};
use pixy_codemode::{
    CODEMODE_SOURCE_GRAMMAR, RenderSignatureOptions, ToolView, render_tool_sample,
    render_tool_signature, to_codemode_identifier,
};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::core::{
    extensions::{
        ToolDefinition, ToolExposure, ToolLoadout, ToolLoadoutChanges, ToolNamespace, ToolOptions,
        ToolReach,
    },
    settings_defaults,
    settings_schema::ToolMode,
    tools::{ToolName, is_command_shell_tool},
};

use crate::utils::text::trim_js as js_trim;

use super::execute::{CodemodeEnv, CodemodeWorkerLimiter, ReplState, execute_codemode};

pub const CODEMODE_TOOL_NAME: &str = "codemode";
pub(crate) const JS_REPL_TOOL_NAME: &str = "js_repl";
pub const DIRECT_TOOL_CALL_NOTICE: &str =
    "Directly declared tools are unavailable as `tools.*` in scripts";
pub const CODEMODE_STORE_ENTRY_TYPE: &str = "codemode-store";
pub const DEFAULT_CODEMODE_INLINE_BUDGET: usize =
    settings_defaults::CODEMODE_INLINE_BUDGET as usize;
const CHARS_PER_TOKEN: usize = 4;
const DEFAULT_DOCS_PATH: &str = "docs/codemode.md";

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CodemodeStoreEntryData {
    pub set: Map<String, Value>,
    pub delete: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeNestedCallStatus {
    Running,
    Ok,
    Error,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeNestedCall {
    pub id: String,
    pub name: String,
    pub args: String,
    pub status: CodemodeNestedCallStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeToolDetails {
    pub calls: Vec<CodemodeNestedCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lean_result: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub surfaced_failures: bool,
}

pub type NamespaceGetter = Arc<dyn Fn(&str) -> Option<ToolNamespace> + Send + Sync>;
pub type GuidelinesGetter = Arc<dyn Fn() -> HashMap<String, Vec<String>> + Send + Sync>;
pub type AppendEntry =
    Arc<dyn Fn(&str, CodemodeStoreEntryData) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Default)]
pub struct CodemodeToolOptions {
    pub get_tool_namespace: Option<NamespaceGetter>,
    pub get_tool_guidelines: Option<GuidelinesGetter>,
    pub has_builtin_read: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    pub models: bool,
    pub append_entry: Option<AppendEntry>,
    pub get_tool_mode: Option<Arc<dyn Fn() -> ToolMode + Send + Sync>>,
    pub get_inline_budget: Option<Arc<dyn Fn() -> Option<usize> + Send + Sync>>,
    pub get_experimental_settings: Option<Arc<dyn Fn() -> Option<Value> + Send + Sync>>,
    pub docs_path: Option<String>,
    pub limiter: Arc<CodemodeWorkerLimiter>,
    pub env: Option<CodemodeEnv>,
    pub repl: Arc<tokio::sync::Mutex<ReplState>>,
}

impl CodemodeToolOptions {
    pub(super) fn tool_mode(&self) -> ToolMode {
        self.get_tool_mode
            .as_ref()
            .map(|get| get())
            .unwrap_or_default()
    }

    pub(super) fn is_builtin_read(&self, name: &str) -> bool {
        name == ToolName::Read.as_str() && self.has_builtin_read.as_ref().is_some_and(|get| get())
    }

    pub(super) fn experimental_setting_is(&self, pointer: &str, expected: &str) -> bool {
        self.get_experimental_settings
            .as_ref()
            .and_then(|get| get())
            .is_some_and(|settings| {
                settings.pointer(pointer).and_then(Value::as_str) == Some(expected)
            })
    }

    pub(super) fn persistent(&self) -> bool {
        self.experimental_setting_enabled("/codemode/persistent")
    }

    pub(super) fn experimental_setting_enabled(&self, pointer: &str) -> bool {
        self.get_experimental_settings
            .as_ref()
            .and_then(|get| get())
            .is_some_and(|settings| settings.pointer(pointer) == Some(&Value::Bool(true)))
    }

    pub(super) fn direct_tools(&self, mode: ToolMode) -> HashSet<String> {
        if mode != ToolMode::Codemode {
            return HashSet::new();
        }
        self.get_experimental_settings
            .as_ref()
            .and_then(|get| get())
            .and_then(|settings| {
                Some(
                    settings
                        .pointer("/codemode/direct")?
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                )
            })
            .unwrap_or_default()
    }

    pub fn docs_path(&self) -> &str {
        self.docs_path.as_deref().unwrap_or(DEFAULT_DOCS_PATH)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodemodeToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub output_schema: Option<Value>,
}

impl CodemodeToolSpec {
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            output_schema: None,
        }
    }
}

impl From<&AgentTool> for CodemodeToolSpec {
    fn from(tool: &AgentTool) -> Self {
        let declaration = tool.declaration();
        Self {
            name: declaration.name.clone(),
            description: declaration.description.clone(),
            parameters: declaration.parameters.clone(),
            output_schema: tool.output_schema.clone(),
        }
    }
}

impl From<&ToolDefinition> for CodemodeToolSpec {
    fn from(tool: &ToolDefinition) -> Self {
        Self {
            name: tool.declaration.name.clone(),
            description: tool.declaration.description.clone(),
            parameters: tool.declaration.parameters.clone(),
            output_schema: tool.options.output_schema.clone(),
        }
    }
}

pub fn codemode_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "code": { "description": "Raw JavaScript source.", "type": "string" }
        },
        "required": ["code"]
    })
}

pub const CODEMODE_SNIPPET: &str = "Run JavaScript that calls other tools";
pub const CODEMODE_GUIDELINES: [&str; 1] = [
    "Use codemode to batch independent tool calls (Promise.allSettled), chain them, or filter large output, instead of many separate calls.",
];

const DESCRIPTION_INTRO: &str = "Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level `await` and `return` work. No Node, file system, network, or timers.\n- `await tools.<name>({ ...args })` resolves to a string, or an object if the tool's declaration says so, and rejects with an Error on failure. A tool whose declaration returns an object resolves on failure too when it returned that object; check its fields. Calls still running when the script ends are cancelled.\n- Optional first line: `// @options: {\"max_output_tokens\": 10000, \"timeout_ms\": 60000}`";
const SLIM_DESCRIPTION_INTRO: &str = "Run raw JavaScript as an async function body (no JSON or code fences). Use `await tools.<name>(args)` to call tools and `text(value)` or `return` for output. Find unlisted tools with `searchTools`, `describeTool`, `describeNamespace`, or `ALL_TOOLS`.";
const NUMBERED_READ_NOTE: &str = r#"`tools.read` returns text whose every line starts with its 1-based line number and `|` (`N|`). Show or cite lines from that text as is and use those numbers; only in code that compares or parses file content, strip the prefixes first with `.replace(/^\d+\|/gm, "")`."#;
const MINIMAL_READ_NOTE: &str = r#"Keep `read`'s line numbers (`N|`) when showing or citing lines. Strip them with `.replace(/^\d+\|/gm, "")` for comparisons or parsing. `read` of an image returns an image block: show it with `image(r)` to see it."#;
const BATCH_HINT: &str =
    "Put independent steps in one script and return only what the next decision needs.";

fn describe_globals(models: bool, docs_path: &str, persistent: bool) -> String {
    let mut lines = vec![
        "Globals:".to_owned(),
        "- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.".to_owned(),
        "- `store(key, value)` and `load(key)` keep JSON values across codemode calls.".to_owned(),
        "- `ALL_TOOLS`, `await searchTools(query, { limit?, namespace? })`, `await describeTool(name)`, `await describeNamespace(name)`: find unlisted tools, such as MCP tools.".to_owned(),
    ];
    if persistent {
        lines[1] = lines[1]
            .replacen(", and top-level `return` add output", " add output", 1)
            .replacen(", `console.log", ", and `console.log", 1);
    }
    if models {
        lines.push(format!(
            "- `models`: classifiers and image generation. Read {docs_path} first."
        ));
    }
    lines.join("\n")
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

pub struct CodemodeDeclaration {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Value,
}

impl CodemodeDeclaration {
    pub(super) fn view(&self) -> ToolView<'_> {
        ToolView {
            name: &self.name,
            description: Some(&self.description),
            input_schema: Some(&self.input_schema),
            output_schema: Some(&self.output_schema),
        }
    }
}

pub fn to_codemode_declaration(
    tool: &CodemodeToolSpec,
    guidelines: &[String],
) -> CodemodeDeclaration {
    let bullets: Vec<String> = guidelines
        .iter()
        .filter(|guideline| !js_trim(guideline).is_empty())
        .map(|guideline| format!("- {}", js_trim(guideline)))
        .collect();
    CodemodeDeclaration {
        name: tool.name.clone(),
        description: if bullets.is_empty() {
            tool.description.clone()
        } else {
            format!("{}\n\n{}", js_trim(&tool.description), bullets.join("\n"))
        },
        input_schema: tool.parameters.clone(),
        output_schema: tool
            .output_schema
            .clone()
            .unwrap_or_else(|| json!({ "type": "string" })),
    }
}

pub fn get_codemode_callable_tools(tools: &[CodemodeToolSpec]) -> Vec<&CodemodeToolSpec> {
    tools
        .iter()
        .filter(|tool| tool.name != CODEMODE_TOOL_NAME)
        .collect()
}

#[derive(Clone, Default)]
pub struct CodemodeDescriptionOptions {
    pub models: bool,
    pub namespaces: HashMap<String, ToolNamespace>,
    pub deferred: HashSet<String>,
    pub guidelines: HashMap<String, Vec<String>>,
    pub inline_budget: Option<usize>,
    pub docs_path: Option<String>,
    pub builtin_read_callable: bool,
    pub slim: bool,
    pub minimal: bool,
    pub batch_hint: bool,
    pub persistent: bool,
}

pub(crate) fn first_sentence(description: &str) -> String {
    let description = js_trim(description);
    let sentence_end = description
        .match_indices(['.', '!', '?'])
        .map(|(index, punctuation)| index + punctuation.len())
        .find(|&end| {
            description[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        })
        .unwrap_or(description.len());
    description[..sentence_end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn compact_tool_summary(name: &str, description: &str) -> String {
    let mut summary = first_sentence(description);
    if is_command_shell_tool(name)
        && let Some((_, notes)) = description.split_once('\n')
    {
        summary.push('\n');
        summary.push_str(notes);
    }
    summary
}

fn render_slim_tool_section(declaration: &CodemodeDeclaration) -> String {
    let summary = compact_tool_summary(&declaration.name, &declaration.description);
    let id = to_codemode_identifier(&declaration.name);
    let summary = if id == declaration.name {
        summary
    } else {
        format!("`{}` {summary}", declaration.name)
    };
    let signature = render_tool_signature(&declaration.view(), &RenderSignatureOptions::default());
    let signature = signature
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("// "))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{summary}\n```ts\ndeclare const tools: {{ {signature} }};\n```")
}

fn render_tool_section(declaration: &CodemodeDeclaration) -> String {
    let id = to_codemode_identifier(&declaration.name);
    let heading = if id == declaration.name {
        format!("### `{id}`")
    } else {
        format!("### `{id}` (`{}`)", declaration.name)
    };
    format!(
        "{heading}\n{}",
        js_trim(&render_tool_sample(
            &declaration.view(),
            &RenderSignatureOptions::default()
        ))
    )
}

pub(crate) fn minimal_argument_summary(parameters: &Value) -> String {
    let required = parameters.get("required").and_then(Value::as_array);
    parameters
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| {
            let mut names: Vec<_> = properties.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    if required.is_some_and(|keys| keys.iter().any(|key| key == name.as_str())) {
                        name.clone()
                    } else {
                        format!("{name}?")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| "args".to_owned())
}

fn render_minimal_description(
    tools: &[CodemodeToolSpec],
    options: &CodemodeDescriptionOptions,
) -> String {
    let output = if options.persistent {
        "`text(value)` or the completion value"
    } else {
        "`text(value)` or `return`"
    };
    let mut lines = vec![format!(
        "Run raw JavaScript. Call `await tools.<name>({{...}})` with one object argument as listed below; output with {output}. `await describeTool(name)` gives the full declaration."
    )];
    if options.batch_hint {
        lines.push(BATCH_HINT.to_owned());
    }
    if options.builtin_read_callable
        && tools
            .iter()
            .any(|tool| tool.name == ToolName::Read.as_str())
    {
        lines.push(MINIMAL_READ_NOTE.to_owned());
    }
    for tool in get_codemode_callable_tools(tools) {
        let args = minimal_argument_summary(&tool.parameters);
        let name = to_codemode_identifier(&tool.name);
        let summary = compact_tool_summary(&tool.name, &tool.description);
        let shape = minimal_result_shape(tool.output_schema.as_ref());
        lines.push(format!("tools.{name}({{{args}}}) -> {shape} - {summary}"));
    }
    lines.join("\n")
}

pub(crate) fn minimal_result_shape(schema: Option<&Value>) -> String {
    let Some(schema) = schema else {
        return "string".to_owned();
    };
    if let Some(variants) = schema.get("anyOf").and_then(Value::as_array) {
        return variants
            .iter()
            .map(|variant| minimal_result_shape(Some(variant)))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return schema
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string")
            .to_owned();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut fields: Vec<&str> = properties
        .keys()
        .map(String::as_str)
        .filter(|key| required.contains(key))
        .collect();
    fields.sort_unstable();
    if properties.len() > fields.len() {
        fields.push("...");
    }
    format!("{{{}}}", fields.join(", "))
}

struct CatalogEntry {
    name: String,
    section: String,
    cost: usize,
}

struct CatalogGroup {
    namespace: Option<ToolNamespace>,
    entries: Vec<CatalogEntry>,
}

fn select_catalog(groups: &[CatalogGroup], budget: Option<usize>) -> HashSet<String> {
    let Some(budget) = budget else {
        return groups
            .iter()
            .flat_map(|group| group.entries.iter().map(|entry| entry.name.clone()))
            .collect();
    };
    let mut queues: Vec<VecDeque<&CatalogEntry>> = groups
        .iter()
        .map(|group| {
            let mut entries: Vec<&CatalogEntry> = group.entries.iter().collect();
            entries.sort_by_key(|entry| entry.cost);
            entries.into()
        })
        .collect();
    let mut shown = HashSet::new();
    let mut remaining = budget;
    let mut active: Vec<usize> = (0..queues.len())
        .filter(|index| !queues[*index].is_empty())
        .collect();
    while !active.is_empty() {
        active.retain(|index| {
            let queue = &mut queues[*index];
            let Some(next) = queue.front() else {
                return false;
            };
            if next.cost > remaining {
                return false;
            }
            remaining -= next.cost;
            shown.insert(next.name.clone());
            queue.pop_front();
            !queue.is_empty()
        });
    }
    shown
}

pub(crate) fn locale_compare(a: &str, b: &str) -> Ordering {
    static COLLATOR: LazyLock<icu_collator::CollatorBorrowed<'static>> = LazyLock::new(|| {
        // INFALLIBLE: The compiled root collation data is always present.
        icu_collator::Collator::try_new(Default::default(), Default::default())
            .expect("root collator")
    });
    COLLATOR.compare(a, b)
}

pub fn create_codemode_description(
    tools: &[CodemodeToolSpec],
    options: &CodemodeDescriptionOptions,
) -> String {
    if options.minimal {
        return render_minimal_description(tools, options);
    }
    let empty: Vec<String> = Vec::new();
    let declarations: Vec<CodemodeDeclaration> = get_codemode_callable_tools(tools)
        .into_iter()
        .filter(|tool| !options.deferred.contains(&tool.name))
        .map(|tool| {
            let guidelines = if options.slim {
                &empty
            } else {
                options.guidelines.get(&tool.name).unwrap_or(&empty)
            };
            to_codemode_declaration(tool, guidelines)
        })
        .collect();
    let mut groups: IndexMap<String, CatalogGroup> = IndexMap::new();
    groups.insert(
        String::new(),
        CatalogGroup {
            namespace: None,
            entries: Vec::new(),
        },
    );
    for declaration in &declarations {
        let namespace = options.namespaces.get(&declaration.name);
        let key = namespace
            .map(|namespace| format!("ns:{}", namespace.name))
            .unwrap_or_default();
        let group = groups.entry(key).or_insert_with(|| CatalogGroup {
            namespace: namespace.cloned(),
            entries: Vec::new(),
        });
        let section = if options.slim {
            render_slim_tool_section(declaration)
        } else {
            render_tool_section(declaration)
        };
        group.entries.push(CatalogEntry {
            name: declaration.name.clone(),
            cost: utf16_len(&section).div_ceil(CHARS_PER_TOKEN),
            section,
        });
    }
    let mut ordered: Vec<CatalogGroup> = groups.into_values().collect();
    ordered.sort_by(|a, b| match (&a.namespace, &b.namespace) {
        (None, _) => Ordering::Less,
        (_, None) => Ordering::Greater,
        (Some(a), Some(b)) => locale_compare(&a.name, &b.name),
    });
    let shown = select_catalog(&ordered, options.inline_budget);
    let docs_path = options.docs_path.as_deref().unwrap_or(DEFAULT_DOCS_PATH);

    let mut sections = if options.slim {
        let intro = if options.persistent {
            SLIM_DESCRIPTION_INTRO
                .replacen(
                    "an async function body",
                    "a global script with top-level `await`",
                    1,
                )
                .replacen(" or `return`", "", 1)
        } else {
            SLIM_DESCRIPTION_INTRO.to_owned()
        };
        let mut intro = vec![intro];
        if options.models {
            intro.push("`models` offers classifiers and image generation.".to_owned());
        }
        intro
    } else {
        vec![
            if options.persistent {
                DESCRIPTION_INTRO.replacen(
                    "as an async function body in a QuickJS sandbox: top-level `await` and `return` work",
                    "as a global script in a QuickJS sandbox with top-level `await`",
                    1,
                )
            } else {
                DESCRIPTION_INTRO.to_owned()
            },
            describe_globals(options.models, docs_path, options.persistent),
        ]
    };
    if options.persistent {
        sections.insert(1, "Bindings and globals persist between calls in this session. The script's completion value is shown when it is not `undefined`. Top-level `return` is a syntax error.".to_owned());
    }
    if options.batch_hint {
        sections.push(BATCH_HINT.to_owned());
    }
    if options.builtin_read_callable {
        sections.push(NUMBERED_READ_NOTE.to_owned());
    }
    if declarations.is_empty() {
        return sections.join("\n\n");
    }
    let mut tool_sections = vec!["Nested tools:".to_owned()];
    for group in &ordered {
        let visible: Vec<&CatalogEntry> = group
            .entries
            .iter()
            .filter(|entry| shown.contains(&entry.name))
            .collect();
        if let Some(namespace) = &group.namespace {
            let listing = if visible.len() == group.entries.len() {
                ""
            } else if visible.is_empty() {
                " (tools not listed)"
            } else {
                " (some tools not listed)"
            };
            let description = namespace.description.as_deref().map(js_trim).unwrap_or("");
            tool_sections.push(format!(
                "## {}{}{}",
                namespace.name,
                listing,
                if options.slim || description.is_empty() {
                    String::new()
                } else {
                    format!("\n{description}")
                }
            ));
        }
        for entry in visible {
            tool_sections.push(entry.section.clone());
        }
    }
    sections.push(tool_sections.join("\n\n"));
    sections.join("\n\n")
}

pub(super) fn is_script_callable(
    name: &str,
    mode: ToolMode,
    declared: bool,
    direct: &HashSet<String>,
) -> bool {
    name != CODEMODE_TOOL_NAME && !(declared && (mode == ToolMode::Direct || direct.contains(name)))
}

fn describe_codemode_loadout(loadout: &ToolLoadout, options: &CodemodeToolOptions) -> String {
    let mode = options.tool_mode();
    let direct = options.direct_tools(mode);
    let declared_names: HashSet<&str> = loadout.declared.iter().map(|tool| tool.name()).collect();
    let listed: Vec<&ToolDefinition> = loadout
        .callable
        .iter()
        .map(Arc::as_ref)
        .filter(|tool| {
            is_script_callable(
                tool.name(),
                mode,
                declared_names.contains(tool.name()),
                &direct,
            )
        })
        .collect();
    let namespaces: HashMap<String, ToolNamespace> = listed
        .iter()
        .filter_map(|tool| {
            tool.options
                .namespace
                .clone()
                .map(|namespace| (tool.name().to_owned(), namespace))
        })
        .collect();
    let guidelines: HashMap<String, Vec<String>> = listed
        .iter()
        .map(|tool| {
            (
                tool.name().to_owned(),
                tool.options.prompt_guidelines.clone(),
            )
        })
        .collect();
    let deferred: HashSet<String> = listed
        .iter()
        .filter(|tool| {
            tool.options.exposure == ToolExposure::Deferred
                && !(mode == ToolMode::Direct && tool.options.inline_in_direct_codemode)
        })
        .map(|tool| tool.name().to_owned())
        .collect();
    let specs: Vec<CodemodeToolSpec> = listed.iter().copied().map(CodemodeToolSpec::from).collect();
    let description = create_codemode_description(
        &specs,
        &CodemodeDescriptionOptions {
            models: options.models,
            namespaces,
            deferred,
            guidelines,
            inline_budget: Some(
                options
                    .get_inline_budget
                    .as_ref()
                    .and_then(|get| get())
                    .unwrap_or(DEFAULT_CODEMODE_INLINE_BUDGET),
            ),
            docs_path: options.docs_path.clone(),
            builtin_read_callable: listed
                .iter()
                .any(|tool| options.is_builtin_read(tool.name())),
            slim: options.experimental_setting_is("/codemode/description", "slim"),
            minimal: options.experimental_setting_is("/codemode/description", "minimal"),
            batch_hint: options.experimental_setting_enabled("/codemode/batchHint"),
            persistent: options.persistent(),
        },
    );
    if mode == ToolMode::Direct
        || direct
            .iter()
            .any(|name| declared_names.contains(name.as_str()))
    {
        format!("{DIRECT_TOOL_CALL_NOTICE} and must be called directly.\n\n{description}")
    } else {
        description
    }
}

static DISCOVERY_GLOBALS: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the reach tests.
    Regex::new(r"(?-u:\b)(searchTools|describeNamespace|describeTool|ALL_TOOLS)(?-u:\b)")
        .expect("static pattern")
});
static WORDS: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the reach tests.
    Regex::new(r"[A-Za-z0-9_]+").expect("static pattern")
});

pub fn get_script_reach(code: Option<&Value>) -> ToolReach {
    let Some(Value::String(code)) = code else {
        return ToolReach::Names(Vec::new());
    };
    if DISCOVERY_GLOBALS.is_match(code) {
        return ToolReach::All;
    }
    ToolReach::Names(
        WORDS
            .find_iter(code)
            .map(|word| word.as_str().to_owned())
            .collect(),
    )
}

pub fn create_codemode_tool_definition(options: CodemodeToolOptions) -> ToolDefinition {
    let declaration = Tool {
        name: CODEMODE_TOOL_NAME.to_owned(),
        description: create_codemode_description(
            &[],
            &CodemodeDescriptionOptions {
                models: options.models,
                docs_path: options.docs_path.clone(),
                slim: options.experimental_setting_is("/codemode/description", "slim"),
                minimal: options.experimental_setting_is("/codemode/description", "minimal"),
                batch_hint: options.experimental_setting_enabled("/codemode/batchHint"),
                persistent: options.persistent(),
                ..Default::default()
            },
        ),
        parameters: codemode_schema(),
        constrained_sampling: Some(ConstrainedSampling::Config(
            ConstrainedSamplingConfig::Grammar {
                variants: GrammarVariants {
                    openai_lark: Some(CODEMODE_SOURCE_GRAMMAR.to_owned()),
                    openai_regex: None,
                },
            },
        )),
    };
    let execute_options = options.clone();
    let mut definition = ToolDefinition::new(
        declaration,
        CODEMODE_TOOL_NAME,
        Arc::new(move |(execution, ctx)| {
            let options = execute_options.clone();
            async move { execute_codemode(execution, Some(ctx), options).await }.boxed()
        }),
    );
    let loadout_options = options.clone();
    definition.options = ToolOptions {
        prompt_snippet: Some(CODEMODE_SNIPPET.to_owned()),
        prompt_guidelines: CODEMODE_GUIDELINES.map(str::to_owned).into(),
        exposure: ToolExposure::ModelOnly,
        prepare_loadout: Some(Arc::new(move |loadout| {
            let mode = loadout_options.tool_mode();
            (mode == ToolMode::Codemode).then(|| {
                let direct = loadout_options.direct_tools(mode);
                ToolLoadoutChanges {
                    hidden_declarations: loadout
                        .declared
                        .iter()
                        .filter(|tool| {
                            tool.options.exposure == ToolExposure::Direct
                                && !direct.contains(tool.name())
                        })
                        .map(|tool| tool.name().to_owned())
                        .collect(),
                    ..Default::default()
                }
            })
        })),
        describe_loadout: Some(Arc::new({
            let options = options.clone();
            move |loadout| describe_codemode_loadout(loadout, &options)
        })),
        reaches_tools: Some(Arc::new({
            let options = options.clone();
            move |input| {
                if options.persistent() {
                    ToolReach::All
                } else {
                    get_script_reach(input.get("code"))
                }
            }
        })),
        ..ToolOptions::default()
    };
    definition
}
