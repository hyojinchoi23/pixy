use serde_json::{Map, Value};
use std::collections::HashMap;

use yaml_rust2::{
    Yaml, YamlLoader,
    parser::{Event, MarkedEventReceiver, Parser},
    scanner::Marker,
};

use super::text::strip_bom;

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedFrontmatter {
    pub frontmatter: Value,
    pub body: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FrontmatterError(String);

fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

fn extract_frontmatter(content: &str) -> (Option<String>, String) {
    let normalized = normalize_newlines(strip_bom(content));
    if !normalized.starts_with("---") {
        return (None, normalized);
    }
    let Some(end_index) = normalized[3..].find("\n---").map(|index| index + 3) else {
        return (None, normalized);
    };
    let yaml_start = 3 + normalized[3..].chars().next().map_or(0, char::len_utf8);
    let yaml = normalized
        .get(yaml_start..end_index)
        .unwrap_or_default()
        .to_owned();
    let body = super::text::trim_js(&normalized[end_index + 4..]).to_owned();
    (Some(yaml), body)
}

fn yaml_to_json(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Real(text) => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| Value::String(text.clone()), Value::Number),
        Yaml::Integer(value) => Value::from(*value),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Boolean(value) => Value::Bool(*value),
        Yaml::Array(items) => Value::Array(items.iter().map(yaml_to_json).collect()),
        Yaml::Hash(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                let key = match key {
                    Yaml::String(text) => text.clone(),
                    Yaml::Integer(value) => value.to_string(),
                    Yaml::Real(text) => text.clone(),
                    Yaml::Boolean(value) => value.to_string(),
                    Yaml::Null => "null".to_owned(),
                    other => format!("{other:?}"),
                };
                map.insert(key, yaml_to_json(value));
            }
            Value::Object(map)
        }
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => Value::Null,
    }
}

const MAX_ALIAS_COUNT: usize = 100;
const MAX_EXPANDED_NODES: u64 = 1_000_000;
const ALIAS_LIMIT_MESSAGE: &str = "Excessive alias count indicates a resource exhaustion attack";

#[derive(Default)]
struct AliasBudget {
    stack: Vec<(usize, u64)>,
    sizes: HashMap<usize, u64>,
    aliases: usize,
    exceeded: bool,
}

impl AliasBudget {
    fn add_to_parent(&mut self, nodes: u64) {
        if let Some((_, total)) = self.stack.last_mut() {
            *total = total.saturating_add(nodes);
        }
    }

    fn within_limits(&self) -> bool {
        !self.exceeded && self.aliases <= MAX_ALIAS_COUNT
    }

    fn finish_node(&mut self) {
        let Some((anchor, total)) = self.stack.pop() else {
            return;
        };
        if anchor != 0 {
            self.sizes.insert(anchor, total);
        }
        self.add_to_parent(total);
    }
}

impl MarkedEventReceiver for AliasBudget {
    fn on_event(&mut self, event: Event, _mark: Marker) {
        match event {
            Event::Alias(anchor) => {
                self.aliases += 1;
                let size = self.sizes.get(&anchor).copied().unwrap_or(1);
                if size > MAX_EXPANDED_NODES {
                    self.exceeded = true;
                }
                self.add_to_parent(size);
                if self
                    .stack
                    .iter()
                    .any(|(_, total)| *total > MAX_EXPANDED_NODES)
                {
                    self.exceeded = true;
                }
            }
            Event::Scalar(value, _, anchor, _) => {
                self.stack.push((anchor, 1 + value.len() as u64));
                self.finish_node();
            }
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                self.stack.push((anchor, 1));
            }
            Event::SequenceEnd | Event::MappingEnd => self.finish_node(),
            Event::DocumentStart => self.stack.clear(),
            _ => {}
        }
    }
}

fn check_alias_budget(source: &str) -> Result<(), FrontmatterError> {
    let mut budget = AliasBudget::default();
    let mut parser = Parser::new_from_str(source);
    let _ = parser.load(&mut budget, true);
    if !budget.within_limits() {
        return Err(FrontmatterError(ALIAS_LIMIT_MESSAGE.to_owned()));
    }
    Ok(())
}

fn parse_yaml(source: &str) -> Result<Value, FrontmatterError> {
    check_alias_budget(source)?;
    let documents = YamlLoader::load_from_str(source).map_err(|error| {
        let marker = error.marker();
        let (line, column) = if marker.col() == 0 && marker.line() > 1 {
            let previous = source.lines().nth(marker.line() - 2).unwrap_or("");
            (marker.line() - 1, previous.chars().count() + 1)
        } else {
            (marker.line(), marker.col() + 1)
        };
        FrontmatterError(format!("{} at line {line}, column {column}", error.info()))
    })?;
    Ok(documents.first().map_or(Value::Null, yaml_to_json))
}

pub fn parse_frontmatter(content: &str) -> Result<ParsedFrontmatter, FrontmatterError> {
    let (yaml, body) = extract_frontmatter(content);
    let Some(yaml) = yaml.filter(|yaml| !yaml.is_empty()) else {
        return Ok(ParsedFrontmatter {
            frontmatter: Value::Object(Map::new()),
            body,
        });
    };
    let parsed = parse_yaml(&yaml)?;
    Ok(ParsedFrontmatter {
        frontmatter: if parsed.is_null() {
            Value::Object(Map::new())
        } else {
            parsed
        },
        body,
    })
}

pub fn strip_frontmatter(content: &str) -> Result<String, FrontmatterError> {
    parse_frontmatter(content).map(|parsed| parsed.body)
}
