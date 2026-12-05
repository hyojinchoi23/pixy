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
    CODEMODE_SOURCE_GRAMMAR, RenderSignatureOptions, ToolView, declarations::tool_output_type,
    render_tool_sample, resolve_schema_ref, to_codemode_identifier,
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
    tools::ToolName,
};

use crate::utils::text::trim_js as js_trim;

use super::execute::{CodemodeEnv, CodemodeWorkerLimiter, execute_codemode};

pub const CODEMODE_TOOL_NAME: &str = "codemode";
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CodemodeMode {
    On,
    #[default]
    Only,
}

impl CodemodeMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on" => Some(Self::On),
            "only" => Some(Self::Only),
            _ => None,
        }
    }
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
    pub get_mode: Option<Arc<dyn Fn() -> CodemodeMode + Send + Sync>>,
    pub get_inline_budget: Option<Arc<dyn Fn() -> Option<usize> + Send + Sync>>,
    pub docs_path: Option<String>,
    pub limiter: Arc<CodemodeWorkerLimiter>,
    pub env: Option<CodemodeEnv>,
}

impl CodemodeToolOptions {
    pub(super) fn is_builtin_read(&self, name: &str) -> bool {
        name == ToolName::Read.as_str() && self.has_builtin_read.as_ref().is_some_and(|get| get())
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

fn describe_globals(models: bool, docs_path: &str) -> String {
    let mut lines = vec![
        "Globals:".to_owned(),
        "- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block. `image()` also saves the image to a temp file and the result names its path.".to_owned(),
        "- `store(key, value)` and `load(key)` keep JSON values across codemode calls.".to_owned(),
        "- `ALL_TOOLS`, `await searchTools(query, { limit?, namespace? })`, `await describeTool(name)`, `await describeNamespace(name)`: find unlisted tools, such as MCP tools.".to_owned(),
    ];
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
    let empty: Vec<String> = Vec::new();
    let declarations: Vec<CodemodeDeclaration> = get_codemode_callable_tools(tools)
        .into_iter()
        .filter(|tool| !options.deferred.contains(&tool.name))
        .map(|tool| {
            to_codemode_declaration(tool, options.guidelines.get(&tool.name).unwrap_or(&empty))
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
        let section = render_tool_section(declaration);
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

    let mut sections = vec![
        DESCRIPTION_INTRO.to_owned(),
        describe_globals(options.models, docs_path),
    ];
    if options.builtin_read_callable {
        sections.push(
            r#"`tools.read` returns text whose every line starts with its 1-based line number and `|` (`N|`). Show or cite lines from that text as is and use those numbers; only in code that compares or parses file content, strip the prefixes first with `.replace(/^\d+\|/gm, "")`."#
                .to_owned(),
        );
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
                if description.is_empty() {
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

fn follow_ref(schema: &Value, root: &Value) -> Value {
    let mut seen: HashSet<String> = HashSet::new();
    let mut current = schema.clone();
    while let Some(reference) = current
        .get("$ref")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        if !current.is_object() || !seen.insert(reference.clone()) {
            break;
        }
        match resolve_schema_ref(&reference, root) {
            Some(target) => current = target,
            None => break,
        }
    }
    current
}

fn describe_fields(schema: &Value, root: &Value, depth: usize) -> Option<String> {
    let resolved = follow_ref(schema, root);
    let object = resolved.as_object()?;
    if object.get("type").and_then(Value::as_str) != Some("object") {
        return None;
    }
    let properties = object.get("properties")?.as_object()?;
    let required: HashSet<&str> = object
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let fields: Vec<String> = properties
        .iter()
        .map(|(name, field)| {
            let const_value = follow_ref(field, root).get("const").cloned();
            let nested = match const_value {
                Some(value) => serde_json::to_string(&value).ok(),
                None if depth > 0 => describe_fields(field, root, depth - 1),
                None => None,
            };
            format!(
                "{name}{}{}",
                if required.contains(name.as_str()) {
                    ""
                } else {
                    "?"
                },
                nested
                    .map(|nested| format!(": {nested}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    Some(format!("{{ {} }}", fields.join(", ")))
}

fn describe_union_fields(schema: &Value, root: &Value) -> Option<String> {
    let resolved = follow_ref(schema, root);
    let object = resolved.as_object()?;
    let variants = object
        .get("anyOf")
        .or_else(|| object.get("oneOf"))?
        .as_array()?;
    if variants.is_empty() {
        return None;
    }
    let described: Option<Vec<String>> = variants
        .iter()
        .map(|variant| describe_fields(variant, root, 0))
        .collect();
    Some(described?.join(" | "))
}

fn describe_output(name: &str, schema: Option<&Value>) -> String {
    let output_type = tool_output_type(schema);
    if output_type.is_string() {
        return "a string".to_owned();
    }
    let fields = schema.and_then(|schema| {
        describe_fields(schema, schema, 1).or_else(|| describe_union_fields(schema, schema))
    });
    if let Some(fields) = fields {
        return format!("`{fields}`");
    }
    if !output_type.is_multiline() {
        return format!("`{output_type}`");
    }
    format!(
        "a value; `await describeTool({})` shows its type",
        serde_json::to_string(name).unwrap_or_default()
    )
}

fn describe_script_call(tool: &CodemodeToolSpec) -> String {
    let declaration = to_codemode_declaration(tool, &[]);
    format!(
        "{}\n\nCodemode: `tools.{}(args)` resolves to {}.",
        js_trim(&tool.description),
        to_codemode_identifier(&tool.name),
        describe_output(&tool.name, Some(&declaration.output_schema))
    )
}

fn prepare_codemode_loadout(
    loadout: &ToolLoadout,
    options: &CodemodeToolOptions,
) -> ToolLoadoutChanges {
    let mode = options
        .get_mode
        .as_ref()
        .map(|get| get())
        .unwrap_or_default();
    let mut known: HashMap<&str, &ToolDefinition> = HashMap::new();
    for tool in loadout
        .declared
        .iter()
        .chain(&loadout.callable)
        .chain(&loadout.registered)
    {
        known.entry(tool.name()).or_insert(tool.as_ref());
    }
    let exposure_of = |name: &str| {
        known
            .get(name)
            .map(|tool| tool.options.exposure)
            .unwrap_or_default()
    };
    let is_direct = |name: &str| exposure_of(name) == ToolExposure::Direct;
    let callable: Vec<&Arc<ToolDefinition>> = loadout
        .callable
        .iter()
        .filter(|tool| tool.name() != CODEMODE_TOOL_NAME)
        .collect();
    let callable_names: HashSet<&str> = callable.iter().map(|tool| tool.name()).collect();
    let declared_names: HashSet<&str> = loadout.declared.iter().map(|tool| tool.name()).collect();
    let mut descriptions: IndexMap<String, String> = IndexMap::new();
    if mode == CodemodeMode::On {
        for tool in &loadout.declared {
            if callable_names.contains(tool.name()) {
                descriptions.insert(
                    tool.name().to_owned(),
                    describe_script_call(&CodemodeToolSpec::from(tool.as_ref())),
                );
            }
        }
    }
    let listed: Vec<&Arc<ToolDefinition>> = callable
        .iter()
        .copied()
        .filter(|tool| mode == CodemodeMode::Only || !is_direct(tool.name()))
        .collect();
    let namespaces: HashMap<String, ToolNamespace> = listed
        .iter()
        .filter_map(|tool| {
            known
                .get(tool.name())
                .and_then(|tool| tool.options.namespace.clone())
                .map(|namespace| (tool.name().to_owned(), namespace))
        })
        .collect();
    let guidelines: HashMap<String, Vec<String>> = listed
        .iter()
        .map(|tool| {
            (
                tool.name().to_owned(),
                known
                    .get(tool.name())
                    .map(|tool| tool.options.prompt_guidelines.clone())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let deferred: HashSet<String> = listed
        .iter()
        .filter(|tool| exposure_of(tool.name()) == ToolExposure::Deferred)
        .map(|tool| tool.name().to_owned())
        .collect();
    let specs: Vec<CodemodeToolSpec> = listed
        .iter()
        .map(|tool| CodemodeToolSpec::from(&***tool))
        .collect();
    descriptions.insert(
        CODEMODE_TOOL_NAME.to_owned(),
        create_codemode_description(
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
                builtin_read_callable: callable
                    .iter()
                    .any(|tool| options.is_builtin_read(tool.name())),
            },
        ),
    );
    ToolLoadoutChanges {
        descriptions,
        hidden_declarations: if mode == CodemodeMode::Only {
            callable
                .iter()
                .filter(|tool| is_direct(tool.name()) && declared_names.contains(tool.name()))
                .map(|tool| tool.name().to_owned())
                .collect()
        } else {
            Vec::new()
        },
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
            Some(prepare_codemode_loadout(loadout, &loadout_options))
        })),
        reaches_tools: Some(Arc::new(|input| get_script_reach(input.get("code")))),
        ..ToolOptions::default()
    };
    definition
}
