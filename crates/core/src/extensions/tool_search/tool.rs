use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

use futures::FutureExt;
use icu_segmenter::WordSegmenter;
use indexmap::IndexSet;
use pixy_agent::types::AgentToolResult;
use pixy_ai::types::{InputContent, TextContent, Tool};
use pixy_codemode::{canonical_schema_ref, resolve_schema_ref};
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::core::extensions::{
    ExtensionAPI, ExtensionResult, RegisteredTool, ToolDefinition, ToolExposure, ToolNamespace,
    ToolOptions, ToolReach,
};

pub const TOOL_SEARCH_TOOL_NAME: &str = "tool_search";
pub const DEFAULT_TOOL_SEARCH_LIMIT: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct ToolSearchDocument {
    pub name: String,
    pub text: String,
    pub namespace_text: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolSearchMatch {
    pub name: String,
    pub score: f64,
}

pub trait ToolRanker {
    fn rank(
        &self,
        query: &str,
        documents: &[ToolSearchDocument],
        limit: usize,
    ) -> Vec<ToolSearchMatch>;
}

const STOP_WORDS: [&str; 22] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on",
    "or", "that", "the", "this", "to", "with", "",
];

fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.contains(&word)
}

fn stem(term: &str) -> String {
    let length = term.encode_utf16().count();
    if length > 4 && term.ends_with("ies") {
        return format!("{}y", &term[..term.len() - 3]);
    }
    if length > 4
        && ["ches", "shes", "sses", "xes", "zes"]
            .iter()
            .any(|suffix| term.ends_with(suffix))
    {
        return term[..term.len() - 2].to_owned();
    }
    if length > 3 && term.ends_with('s') && !term.ends_with("ss") {
        return term[..term.len() - 1].to_owned();
    }
    term.to_owned()
}

static LOWER_UPPER: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the tokenize tests.
    Regex::new("([a-z0-9])([A-Z])").expect("static pattern")
});
static ACRONYM: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the tokenize tests.
    Regex::new("([A-Z]+)([A-Z][a-z])").expect("static pattern")
});
static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: This is a fixed regular expression, checked by the tokenize tests.
    Regex::new(r"[^\p{L}\p{M}\p{N}]+").expect("static pattern")
});

fn is_plain_ascii(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte == b' ' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn is_ascii_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

pub fn tokenize(text: &str) -> Vec<String> {
    let normalized: String = text.nfc().collect();
    let normalized = LOWER_UPPER.replace_all(&normalized, "$1 $2");
    let normalized = ACRONYM.replace_all(&normalized, "$1 $2");
    let normalized = normalized.to_lowercase();
    let normalized = SEPARATORS.replace_all(&normalized, " ");
    let words: Vec<&str> = if is_plain_ascii(&normalized) {
        normalized.split(' ').collect()
    } else {
        let mut words = Vec::new();
        let mut start = 0;
        for (end, word_type) in WordSegmenter::new_dictionary(Default::default())
            .segment_str(&normalized)
            .iter_with_word_type()
            .skip(1)
        {
            if word_type.is_word_like() {
                words.push(&normalized[start..end]);
            }
            start = end;
        }
        words
    };
    words
        .into_iter()
        .filter(|word| !is_stop_word(word))
        .map(|word| {
            if is_ascii_word(word) {
                stem(word)
            } else {
                word.to_owned()
            }
        })
        .collect()
}

fn schema_text(schema: &Value, root: &Value, parts: &mut Vec<String>, seen: &mut HashSet<String>) {
    let Value::Object(schema) = schema else {
        return;
    };
    if let Some(Value::String(reference)) = schema.get("$ref")
        && let Some(target) = resolve_schema_ref(reference, root)
        && target.is_object()
        && let Some(canonical) = canonical_schema_ref(reference)
        && seen.insert(canonical)
    {
        schema_text(&target, root, parts, seen);
    }
    if let Some(Value::String(description)) = schema.get("description") {
        parts.push(description.clone());
    }
    if let Some(Value::Object(properties)) = schema.get("properties") {
        for (name, property) in properties {
            parts.push(name.clone());
            schema_text(property, root, parts, seen);
        }
    }
    if let Some(items) = schema.get("items") {
        schema_text(items, root, parts, seen);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(variants)) = schema.get(key) {
            for variant in variants {
                schema_text(variant, root, parts, seen);
            }
        }
    }
}

pub fn create_tool_search_document(
    name: &str,
    description: &str,
    parameters: &Value,
    namespace: Option<&ToolNamespace>,
) -> ToolSearchDocument {
    let mut parts = vec![description.to_owned()];
    let mut seen = HashSet::from([String::new()]);
    schema_text(parameters, parameters, &mut parts, &mut seen);
    let namespace_text = match namespace {
        Some(namespace) => [
            namespace.name.as_str(),
            namespace.description.as_deref().unwrap_or(""),
            namespace.instructions.as_deref().unwrap_or(""),
        ]
        .join(" "),
        None => String::new(),
    };
    ToolSearchDocument {
        name: name.to_owned(),
        text: parts
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        namespace_text: Some(namespace_text),
    }
}

fn normalize_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '_'
                || character == '$'
            {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn is_exact_name_query(query: &str, name: &str) -> bool {
    let normalized = normalize_name(name);
    normalized == query || normalized.ends_with(&format!("__{query}"))
}

struct IndexedDocument {
    name: String,
    name_terms: HashSet<String>,
    local_name_terms: Vec<String>,
    text_counts: HashMap<String, usize>,
    text_length: usize,
    namespace_terms: HashSet<String>,
}

fn index_document(document: &ToolSearchDocument) -> IndexedDocument {
    let mut text_counts = HashMap::new();
    for term in tokenize(&document.text) {
        *text_counts.entry(term).or_insert(0) += 1;
    }
    let local = document.name.rsplit("__").next().unwrap_or("");
    let local_name_terms: IndexSet<String> = tokenize(local).into_iter().collect();
    IndexedDocument {
        name: document.name.clone(),
        name_terms: tokenize(&document.name).into_iter().collect(),
        local_name_terms: local_name_terms.into_iter().collect(),
        text_length: text_counts.values().sum(),
        text_counts,
        namespace_terms: tokenize(document.namespace_text.as_deref().unwrap_or(""))
            .into_iter()
            .collect(),
    }
}

const NAME_WEIGHT: f64 = 3.0;
const NAMESPACE_WEIGHT: f64 = 0.5;

pub struct Bm25Ranker {
    k1: f64,
    b: f64,
}

impl Default for Bm25Ranker {
    fn default() -> Self {
        Self { k1: 1.2, b: 0.75 }
    }
}

impl Bm25Ranker {
    pub fn new(k1: Option<f64>, b: Option<f64>) -> Self {
        Self {
            k1: k1.unwrap_or(1.2),
            b: b.unwrap_or(0.75),
        }
    }
}

struct Candidate {
    name: String,
    score: f64,
    covered: usize,
    exact: bool,
}

impl ToolRanker for Bm25Ranker {
    fn rank(
        &self,
        query: &str,
        documents: &[ToolSearchDocument],
        limit: usize,
    ) -> Vec<ToolSearchMatch> {
        let query_terms: IndexSet<String> = tokenize(query).into_iter().collect();
        if query_terms.is_empty() || documents.is_empty() || limit == 0 {
            return Vec::new();
        }
        let indexed: Vec<IndexedDocument> = documents.iter().map(index_document).collect();
        let total = indexed.len() as f64;
        let average_length = {
            let average = indexed
                .iter()
                .map(|document| document.text_length as f64)
                .sum::<f64>()
                / total;
            if average == 0.0 || average.is_nan() {
                1.0
            } else {
                average
            }
        };
        let idf: Vec<f64> = query_terms
            .iter()
            .map(|term| {
                let frequency = indexed
                    .iter()
                    .filter(|document| {
                        document.name_terms.contains(term)
                            || document.text_counts.contains_key(term)
                            || document.namespace_terms.contains(term)
                    })
                    .count() as f64;
                (1.0 + (total - frequency + 0.5) / (frequency + 0.5)).ln()
            })
            .collect();
        let full_name_bonus: f64 = idf.iter().sum();
        let exact_query = normalize_name(query);
        let mut matches: Vec<Candidate> = Vec::new();
        for document in &indexed {
            let norm =
                self.k1 * (1.0 - self.b + (self.b * document.text_length as f64) / average_length);
            let mut score = 0.0;
            let mut covered = 0;
            for (term, term_idf) in query_terms.iter().zip(&idf) {
                let count = document.text_counts.get(term).copied().unwrap_or(0) as f64;
                let weight = (if document.name_terms.contains(term) {
                    NAME_WEIGHT
                } else {
                    0.0
                }) + (if document.namespace_terms.contains(term) {
                    NAMESPACE_WEIGHT
                } else {
                    0.0
                }) + (count * (self.k1 + 1.0)) / (count + norm);
                if weight > 0.0 {
                    covered += 1;
                }
                score += term_idf * weight;
            }
            if score == 0.0 {
                continue;
            }
            let local = &document.local_name_terms;
            if !local.is_empty() && local.iter().all(|term| query_terms.contains(term)) {
                score += full_name_bonus;
            }
            matches.push(Candidate {
                name: document.name.clone(),
                score,
                covered,
                exact: is_exact_name_query(&exact_query, &document.name),
            });
        }
        matches.sort_by(|a, b| {
            b.exact.cmp(&a.exact).then(b.covered.cmp(&a.covered)).then(
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        matches
            .into_iter()
            .take(limit)
            .map(|candidate| ToolSearchMatch {
                name: candidate.name,
                score: candidate.score,
            })
            .collect()
    }
}

pub fn tool_search_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "description": "Search query for deferred tools.", "type": "string" },
            "limit": {
                "description": format!("Maximum number of tools to return. Defaults to {DEFAULT_TOOL_SEARCH_LIMIT}."),
                "type": "number"
            }
        },
        "required": ["query"]
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSearchResultTool {
    pub name: String,
    pub description: String,
}

pub trait ToolSearchTools: Send + Sync {
    fn get_all_tools(&self) -> ExtensionResult<Vec<RegisteredTool>>;
    fn get_active_tools(&self) -> ExtensionResult<Vec<String>>;
    fn set_active_tools(&self, names: Vec<String>) -> ExtensionResult<()>;
}

impl ToolSearchTools for ExtensionAPI {
    fn get_all_tools(&self) -> ExtensionResult<Vec<RegisteredTool>> {
        ExtensionAPI::get_all_tools(self)
    }

    fn get_active_tools(&self) -> ExtensionResult<Vec<String>> {
        ExtensionAPI::get_active_tools(self)
    }

    fn set_active_tools(&self, names: Vec<String>) -> ExtensionResult<()> {
        ExtensionAPI::set_active_tools(self, names)
    }
}

#[derive(Clone, Default)]
pub struct ToolSearchToolOptions {
    pub tools: Option<Arc<dyn ToolSearchTools>>,
}

fn is_searchable(exposure: ToolExposure) -> bool {
    matches!(exposure, ToolExposure::Codemode | ToolExposure::Deferred)
}

fn search_and_load(
    tools: &dyn ToolSearchTools,
    query: &str,
    limit: usize,
) -> ExtensionResult<Vec<ToolSearchResultTool>> {
    let active = tools.get_active_tools()?;
    let candidates: Vec<RegisteredTool> = tools
        .get_all_tools()?
        .into_iter()
        .filter(|tool| {
            is_searchable(tool.definition.options.exposure)
                && !active.iter().any(|name| name == tool.definition.name())
        })
        .collect();
    let documents: Vec<ToolSearchDocument> = candidates
        .iter()
        .map(|tool| {
            create_tool_search_document(
                tool.definition.name(),
                &tool.definition.declaration.description,
                &tool.definition.declaration.parameters,
                tool.definition.options.namespace.as_ref(),
            )
        })
        .collect();
    let matches = Bm25Ranker::default().rank(query, &documents, limit);
    if !matches.is_empty() {
        let mut names = active;
        names.extend(matches.iter().map(|found| found.name.clone()));
        tools.set_active_tools(names)?;
    }
    Ok(matches
        .into_iter()
        .map(|found| ToolSearchResultTool {
            description: candidates
                .iter()
                .find(|tool| tool.definition.name() == found.name)
                .map(|tool| tool.definition.declaration.description.clone())
                .unwrap_or_default(),
            name: found.name,
        })
        .collect())
}

pub fn tool_search_description() -> String {
    format!(
        "# Tool discovery\n\nSearches over deferred tool metadata with BM25 and exposes matching tools for the next model call.\n\nSome of the tools, such as tools of MCP servers, may not have been provided to you upfront, and you should use this tool (`{TOOL_SEARCH_TOOL_NAME}`) to search for the required tools. For MCP tool discovery, always use `{TOOL_SEARCH_TOOL_NAME}`."
    )
}

pub fn create_tool_search_tool_definition(options: ToolSearchToolOptions) -> ToolDefinition {
    let declaration = Tool {
        name: TOOL_SEARCH_TOOL_NAME.to_owned(),
        description: tool_search_description(),
        parameters: tool_search_schema(),
        constrained_sampling: None,
    };
    let tools = options.tools;
    let mut definition = ToolDefinition::new(
        declaration,
        TOOL_SEARCH_TOOL_NAME,
        Arc::new(move |(execution, _ctx)| {
            let tools = tools.clone();
            async move {
                let args = execution.args.as_object().cloned().unwrap_or_else(Map::new);
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                if query.trim().is_empty() {
                    return Err("query must not be empty".to_owned());
                }
                let limit = match args.get("limit") {
                    None | Some(Value::Null) => DEFAULT_TOOL_SEARCH_LIMIT,
                    Some(value) => match value.as_f64() {
                        Some(number) if number.fract() == 0.0 && number > 0.0 => number as usize,
                        _ => return Err("limit must be a positive integer".to_owned()),
                    },
                };
                let found = match &tools {
                    Some(tools) => search_and_load(tools.as_ref(), query, limit)?,
                    None => Vec::new(),
                };
                let text = if found.is_empty() {
                    "No matching tools found.".to_owned()
                } else {
                    format!(
                        "Loaded {} tool{}. They are available from your next call:\n{}",
                        found.len(),
                        if found.len() == 1 { "" } else { "s" },
                        found
                            .iter()
                            .map(|tool| format!(
                                "- {}: {}",
                                tool.name,
                                first_line(tool.description.trim())
                            ))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                };
                Ok(AgentToolResult {
                    content: Some(vec![InputContent::Text(TextContent {
                        text,
                        text_signature: None,
                    })]),
                    details: Some(json!({
                        "loaded": found.iter().map(|tool| tool.name.clone()).collect::<Vec<_>>()
                    })),
                    ..Default::default()
                })
            }
            .boxed()
        }),
    );
    definition.options = ToolOptions {
        prompt_snippet: Some(
            "Search for tools that are not loaded yet and load the matches".to_owned(),
        ),
        exposure: ToolExposure::ModelOnly,
        reaches_tools: Some(Arc::new(|_| ToolReach::All)),
        ..ToolOptions::default()
    };
    definition
}

fn first_line(text: &str) -> &str {
    text.split(['\n'])
        .next()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .unwrap_or("")
}
