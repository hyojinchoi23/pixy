use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use percent_encoding::percent_decode_str;
use url::Url;

use crate::Value;
use crate::value::array_index;

pub const DEFAULT_BASE: &str = "https://json-schema.invalid/root.json";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Draft {
    #[default]
    Draft2020,
    Draft7,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UnresolvedRefs {
    #[default]
    Error,
    Reject,
}

#[derive(Default)]
pub struct ResolverOptions<'a> {
    pub draft: Draft,
    pub unresolved_refs: UnresolvedRefs,
    pub schemas: Vec<(&'a str, &'a Value)>,
}

pub struct Resolved<'a> {
    pub node: Cow<'a, Value>,
    pub base: String,
}

pub struct Resolver<'a> {
    pub draft: Draft,
    pub root_base: &'static str,
    root: &'a Value,
    options: ResolverOptions<'a>,
    indexed: bool,
    base_of: HashMap<usize, String>,
    schema_nodes: HashMap<usize, &'a Value>,
    registry: HashMap<String, &'a Value>,
    resources: HashMap<String, &'a Value>,
    anchors: HashMap<String, &'a Value>,
    dynamic_anchors: HashMap<String, &'a Value>,
    unresolved: HashSet<String>,
}

impl<'a> Resolver<'a> {
    pub fn new(root: &'a Value, options: ResolverOptions<'a>) -> Self {
        Self {
            draft: options.draft,
            root_base: DEFAULT_BASE,
            root,
            options,
            indexed: false,
            base_of: HashMap::new(),
            schema_nodes: HashMap::new(),
            registry: HashMap::new(),
            resources: HashMap::new(),
            anchors: HashMap::new(),
            dynamic_anchors: HashMap::new(),
            unresolved: HashSet::new(),
        }
    }

    pub fn base_of(&self, node: &'a Value) -> Option<&str> {
        self.base_of.get(&identity(node)).map(String::as_str)
    }

    pub(crate) fn follow_link(&mut self, link: &'a Value) -> Option<&'a Value> {
        if !matches!(link, Value::SchemaLink(_)) {
            return Some(link);
        }
        self.ensure_indexed();
        self.schema_nodes.get(&link.identity()).copied()
    }

    pub fn dynamic_anchors(&self) -> &HashMap<String, &'a Value> {
        &self.dynamic_anchors
    }

    pub fn base_for(&mut self, node: &'a Value, base: &str) -> String {
        if let Some(base) = self.base_of(node) {
            return base.to_owned();
        }
        let Some(id) = keyword(node, "$id") else {
            return base.to_owned();
        };
        if !self.indexed {
            self.ensure_indexed();
            if let Some(base) = self.base_of(node) {
                return base.to_owned();
            }
        }
        if self.draft == Draft::Draft7 && (keyword(node, "$ref").is_some() || id.starts_with('#')) {
            return base.to_owned();
        }
        document_of(&resolve_uri(id, base)).to_owned()
    }

    pub fn ensure_indexed(&mut self) {
        if self.indexed {
            return;
        }
        self.indexed = true;
        for &(uri, schema) in &self.options.schemas {
            self.registry.insert(
                document_of(&resolve_uri(uri, DEFAULT_BASE)).to_owned(),
                schema,
            );
        }
        self.resources.insert(DEFAULT_BASE.to_owned(), self.root);
        self.index(self.root, DEFAULT_BASE);
    }

    pub fn resolve(&mut self, reference: &str, base: &str) -> Result<Resolved<'a>, String> {
        self.ensure_indexed();
        let uri = resolve_uri(reference, base);
        match self.find(reference, &uri) {
            Err(_) if self.options.unresolved_refs == UnresolvedRefs::Reject => {
                self.unresolved.insert(uri);
                Ok(Resolved {
                    node: Cow::Borrowed(&Value::Bool(false)),
                    base: base.to_owned(),
                })
            }
            result => result,
        }
    }

    pub fn is_unresolved(&self, reference: &str, base: &str) -> bool {
        self.unresolved.contains(&resolve_uri(reference, base))
    }

    pub fn is_resource(&mut self, node: &'a Value, base: &str) -> bool {
        self.ensure_indexed();
        self.resources
            .get(base)
            .is_some_and(|root| root.identity() == node.identity())
    }

    fn find(&mut self, reference: &str, uri: &str) -> Result<Resolved<'a>, String> {
        let doc = document_of(uri);
        let fragment = uri
            .split_once('#')
            .map_or(Ok(String::new()), |(_, fragment)| decode_fragment(fragment))?;
        let root = self.resource(doc).ok_or_else(|| {
            format!("Unresolved $ref {reference} (no schema registered for {doc})")
        })?;
        if fragment.is_empty() {
            return Ok(Resolved {
                node: Cow::Borrowed(root),
                base: doc.to_owned(),
            });
        }
        if fragment.starts_with('/') {
            return self.pointer(root, doc, &fragment);
        }
        let node = *self
            .anchors
            .get(&format!("{doc}#{fragment}"))
            .ok_or_else(|| {
                format!("Unresolved $ref {reference} (no anchor {fragment} in {doc})")
            })?;
        Ok(Resolved {
            node: Cow::Borrowed(node),
            base: self.base_of(node).unwrap_or(doc).to_owned(),
        })
    }

    fn resource(&mut self, doc: &str) -> Option<&'a Value> {
        if let Some(&resource) = self.resources.get(doc) {
            return Some(resource);
        }
        let schema = *self.registry.get(doc)?;
        self.resources.insert(doc.to_owned(), schema);
        self.index(schema, doc);
        Some(schema)
    }

    fn index(&mut self, node: &'a Value, base: &str) {
        if !is_schema_object(node) || self.base_of.contains_key(&identity(node)) {
            return;
        }
        let mut base = base.to_owned();
        let ref_only = self.draft == Draft::Draft7 && keyword(node, "$ref").is_some();
        if !ref_only && let Some(id) = keyword(node, "$id") {
            if self.draft == Draft::Draft7 && id.starts_with('#') {
                self.anchors
                    .insert(format!("{}{id}", document_of(&base)), node);
            } else {
                let uri = resolve_uri(id, &base);
                base = document_of(&uri).to_owned();
                self.resources.insert(base.clone(), node);
                if uri.len() > base.len() + 1 {
                    self.anchors.insert(uri, node);
                }
            }
        }
        self.base_of.insert(identity(node), base.clone());
        self.schema_nodes.insert(identity(node), node);
        if ref_only {
            return;
        }
        if self.draft != Draft::Draft7 {
            if let Some(anchor) = keyword(node, "$anchor") {
                self.anchors.insert(format!("{base}#{anchor}"), node);
            }
            if let Some(anchor) = keyword(node, "$dynamicAnchor") {
                let uri = format!("{base}#{anchor}");
                self.anchors.insert(uri.clone(), node);
                self.dynamic_anchors.insert(uri, node);
            }
        }
        for key in SCHEMA_KEYWORDS {
            if let Some(child) = node.own(key) {
                self.index(child, &base);
            }
        }
        for key in MAP_KEYWORDS {
            if let Some(map) = node.own(key).and_then(Value::as_object) {
                for schema in map.values() {
                    self.index(schema, &base);
                }
            }
        }
        for key in ARRAY_KEYWORDS {
            if let Some(list) = node.own(key).and_then(Value::as_array) {
                for schema in list {
                    self.index(schema, &base);
                }
            }
        }
    }

    fn pointer(
        &self,
        mut node: &'a Value,
        doc: &str,
        fragment: &str,
    ) -> Result<Resolved<'a>, String> {
        let mut base = doc;
        let mut segments = fragment.split('/').skip(1).peekable();
        let missing = || format!("Unresolved $ref #{fragment} in {doc}");
        while let Some(raw) = segments.next() {
            let key = raw.replace("~1", "/").replace("~0", "~");
            let child = match node {
                Value::Array(items) if key == "length" => {
                    if segments.peek().is_some() {
                        return Err(missing());
                    }
                    return Ok(Resolved {
                        node: Cow::Owned(Value::Number(items.len() as f64)),
                        base: base.to_owned(),
                    });
                }
                Value::Array(items) => {
                    array_index(&key).and_then(|index| items.get(index as usize))
                }
                Value::Bytes(bytes) => {
                    let index = array_index(&key).ok_or_else(missing)? as usize;
                    let byte = bytes.get(index).ok_or_else(missing)?;
                    if segments.peek().is_some() {
                        return Err(missing());
                    }
                    return Ok(Resolved {
                        node: Cow::Owned(Value::Number(f64::from(*byte))),
                        base: base.to_owned(),
                    });
                }
                _ => node.own(&key),
            };
            node = child
                .filter(|v| !matches!(v, Value::Undefined))
                .ok_or_else(missing)?;
            base = self.base_of(node).unwrap_or(base);
        }
        Ok(Resolved {
            node: Cow::Borrowed(node),
            base: base.to_owned(),
        })
    }
}

const SCHEMA_KEYWORDS: &[&str] = &[
    "additionalProperties",
    "propertyNames",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "unevaluatedProperties",
    "unevaluatedItems",
    "additionalItems",
    "contentSchema",
    "items",
];

const MAP_KEYWORDS: &[&str] = &[
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "dependencies",
];

const ARRAY_KEYWORDS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems", "items"];

fn identity(node: &Value) -> usize {
    node.identity()
}

fn keyword<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.own(key)?.as_str()
}

fn decode_fragment(fragment: &str) -> Result<String, String> {
    let invalid = || "URI malformed".to_owned();
    for (i, b) in fragment.bytes().enumerate() {
        if b == b'%'
            && !fragment
                .as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(invalid());
        }
    }
    percent_decode_str(fragment)
        .decode_utf8()
        .map(|text| text.into_owned())
        .map_err(|_| invalid())
}

pub fn is_schema_object(value: &Value) -> bool {
    crate::checks::is_object(value) || matches!(value, Value::Bytes(_))
}

fn parse_uri(reference: &str, base: &str) -> Option<Url> {
    Url::parse(base).ok()?.join(reference).ok()
}

pub fn resolve_uri(reference: &str, base: &str) -> String {
    if let Some(url) = parse_uri(reference, base) {
        return url.into();
    }
    if reference.starts_with('#') {
        format!("{}{reference}", document_of(base))
    } else {
        reference.to_owned()
    }
}

pub fn document_of(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(doc, _)| doc)
}

pub fn document_of_units(uri: &[u16]) -> &[u16] {
    uri.split(|&unit| unit == u16::from(b'#'))
        .next()
        .unwrap_or_default()
}

pub fn resolve_uri_value(reference: &Value, base: &Value) -> Result<Vec<u16>, String> {
    if let Ok(reference) = reference.js_string() {
        let url = if matches!(base, Value::Undefined) {
            Url::parse(&reference).ok()
        } else {
            base.js_string()
                .ok()
                .and_then(|base| parse_uri(&reference, &base))
        };
        if let Some(url) = url {
            return Ok(url.as_str().encode_utf16().collect());
        }
    }
    let Some(reference) = reference.as_string() else {
        return Err(bad_method(reference, "ref", "startsWith"));
    };
    let units = reference.units();
    if units.first() == Some(&u16::from(b'#')) {
        let mut doc = match base {
            Value::String(base) => document_of_units(&base.units()).to_vec(),
            Value::Array(items) => {
                let len = items
                    .iter()
                    .position(|item| item.as_str() == Some("#"))
                    .unwrap_or(items.len());
                Value::array(items[..len].to_vec())
                    .js_string()?
                    .encode_utf16()
                    .collect()
            }
            _ => return Err(bad_method(base, "uri", "indexOf")),
        };
        doc.extend(units.iter().copied());
        return Ok(doc);
    }
    Ok(units.into_owned())
}

pub fn document_of_bridge(uri: serde_json::Value) -> Result<serde_json::Value, String> {
    if let serde_json::Value::Array(mut items) = uri {
        if let Some(hash) = items.iter().position(|item| item == "#") {
            items.truncate(hash);
        }
        return Ok(serde_json::Value::Array(items));
    }
    let uri = Value::from_bridge(uri);
    let Some(text) = uri.as_string() else {
        return Err(bad_method(&uri, "uri", "indexOf"));
    };
    let units = text.units();
    let document = document_of_units(&units);
    Ok(match String::from_utf16(document) {
        Ok(text) => serde_json::Value::String(text),
        Err(_) => serde_json::json!({ "$utf16": document }),
    })
}

fn bad_method(value: &Value, parameter: &str, method: &str) -> String {
    match value {
        Value::Null => format!("TypeError: Cannot read properties of null (reading '{method}')"),
        Value::Undefined => {
            format!("TypeError: Cannot read properties of undefined (reading '{method}')")
        }
        _ => format!("TypeError: {parameter}.{method} is not a function"),
    }
}
