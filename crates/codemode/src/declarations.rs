use std::collections::HashSet;
use std::fmt;

use serde_json::{Map, Value};

use crate::js_text::{
    compare_utf16, is_identifier, is_line_terminator, js_number, js_trim, json_stringify,
    string_literal, utf16_len,
};
use crate::types::{CodemodeJsonSchema, CodemodeTool};

pub use crate::identifier::to_codemode_identifier;

const INDENT: &str = "  ";
/// Largest rendered input type, in characters, before it becomes `unknown`.
pub const DEFAULT_INPUT_SCHEMA_MAX_CHARS: usize = 16_000;
const MAX_REF_EXPANSIONS: usize = 32;
const TAG_KEYWORDS: [&str; 11] = [
    "minimum",
    "exclusiveMinimum",
    "maximum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minItems",
    "maxItems",
];
const LOWER_BOUNDS: [&str; 4] = ["minimum", "exclusiveMinimum", "minLength", "minItems"];
const UPPER_BOUNDS: [&str; 4] = ["maximum", "exclusiveMaximum", "maxLength", "maxItems"];
const MAX_TAG_CHARS: usize = 80;

#[derive(Clone, Default)]
pub struct RenderDeclarationsOptions {
    pub tools: Vec<CodemodeTool>,
    pub globals: Vec<CodemodeTool>,
}

/// Render TypeScript declarations for the script-visible API. Tools become members of
/// `declare const tools`, globals become `declare function` statements, and `ns.member` globals
/// members of `declare const ns`. Descriptions become doc comments; schemas become types.
pub fn render_declarations(options: &RenderDeclarationsOptions) -> String {
    let mut sections: Vec<String> = Vec::new();
    if !options.tools.is_empty() {
        let members: Vec<String> = options
            .tools
            .iter()
            .map(|tool| {
                format!(
                    "{}{INDENT}{}",
                    doc_comment(tool.description.as_deref(), INDENT),
                    render_tool_signature(&tool_view(tool), &RenderSignatureOptions::default())
                )
            })
            .collect();
        sections.push(format!(
            "declare const tools: {{\n{}\n}};",
            members.join("\n")
        ));
    }
    let mut namespaces: Vec<(String, Vec<String>)> = Vec::new();
    for global in &options.globals {
        match global.name.find('.') {
            None => sections.push(render_global(
                &format!("declare function {}", global.name),
                global,
                "",
            )),
            Some(dot) => {
                let namespace = &global.name[..dot];
                let member = render_global(&global.name[dot + 1..], global, INDENT);
                match namespaces.iter_mut().find(|(name, _)| name == namespace) {
                    Some((_, members)) => members.push(member),
                    None => namespaces.push((namespace.to_owned(), vec![member])),
                }
            }
        }
    }
    for (namespace, members) in namespaces {
        sections.push(format!(
            "declare const {namespace}: {{\n{}\n}};",
            members.join("\n")
        ));
    }
    sections.join("\n\n")
}

/// The fields of a tool the per-tool renderers read.
#[derive(Clone, Debug, Default)]
pub struct ToolView<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub input_schema: Option<&'a CodemodeJsonSchema>,
    pub output_schema: Option<&'a CodemodeJsonSchema>,
}

pub fn tool_view(tool: &CodemodeTool) -> ToolView<'_> {
    ToolView {
        name: &tool.name,
        description: tool.description.as_deref(),
        input_schema: tool.input_schema.as_ref(),
        output_schema: tool.output_schema.as_ref(),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RenderSignatureOptions {
    pub input_max_chars: Option<usize>,
}

/// One tool as a member of the `tools` object: `name(args: T): Promise<R>;` with the
/// name as the identifier scripts use. Input types longer than `input_max_chars` render as `unknown`.
pub fn render_tool_signature(tool: &ToolView<'_>, options: &RenderSignatureOptions) -> String {
    let input = match tool.input_schema {
        None => "unknown".to_owned(),
        Some(schema) => schema_to_type(
            schema,
            &SchemaToTypeOptions {
                max_chars: Some(
                    options
                        .input_max_chars
                        .unwrap_or(DEFAULT_INPUT_SCHEMA_MAX_CHARS),
                ),
            },
        ),
    };
    format!(
        "{}(args: {input}): Promise<{}>;",
        to_codemode_identifier(tool.name),
        render_tool_output_type(tool.output_schema)
    )
}

/// A tool's sample: the description followed by the tool's declaration. Used for tool
/// listings and `ALL_TOOLS` entries.
pub fn render_tool_sample(tool: &ToolView<'_>, options: &RenderSignatureOptions) -> String {
    let declaration = format!(
        "declare const tools: {{ {} }};",
        render_tool_signature(tool, options)
    );
    format!(
        "{}\n\ncodemode tool declaration:\n```ts\n{declaration}\n```",
        js_trim(tool.description.unwrap_or(""))
    )
}

/// The type a tool call resolves to: the output schema's type, and `unknown` without a schema.
pub fn render_tool_output_type(schema: Option<&CodemodeJsonSchema>) -> String {
    tool_output_type(schema).to_string()
}

pub fn tool_output_type(schema: Option<&CodemodeJsonSchema>) -> TypeExpression {
    schema.map_or_else(TypeExpression::unknown, |schema| {
        schema_type(schema, &SchemaToTypeOptions::default())
    })
}

fn render_global(head: &str, global: &CodemodeTool, indent: &str) -> String {
    if let Some(signature) = &global.signature {
        return format!(
            "{}{indent}{head}{signature};",
            doc_comment(global.description.as_deref(), indent)
        );
    }
    let default = SchemaToTypeOptions::default();
    let input = global.input_schema.as_ref().map_or_else(
        || "unknown".to_owned(),
        |schema| schema_to_type(schema, &default),
    );
    let output = global.output_schema.as_ref().map_or_else(
        || "unknown".to_owned(),
        |schema| schema_to_type(schema, &default),
    );
    format!(
        "{}{indent}{head}(args: {input}): Promise<{output}>;",
        doc_comment(global.description.as_deref(), indent)
    )
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find('\n') {
        let line = &rest[..index];
        lines.push(line.strip_suffix('\r').unwrap_or(line));
        rest = &rest[index + 1..];
    }
    lines.push(rest);
    lines
}

fn doc_comment(description: Option<&str>, indent: &str) -> String {
    let text = js_trim(description.unwrap_or(""));
    if text.is_empty() {
        return String::new();
    }
    let escaped = text.replace("*/", "*\\/");
    let lines = split_lines(&escaped);
    if lines.len() == 1 {
        return format!("{indent}/** {} */\n", lines[0]);
    }
    let body: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                format!("{indent} *")
            } else {
                format!("{indent} * {line}")
            }
        })
        .collect();
    format!("{indent}/**\n{}\n{indent} */\n", body.join("\n"))
}

fn property_key(name: &str) -> String {
    if is_identifier(name) {
        name.to_owned()
    } else {
        string_literal(name)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeKind {
    Unknown,
    String,
    Other,
}

pub struct TypeExpression {
    kind: TypeKind,
    display: TypeDisplay,
}

impl TypeExpression {
    fn unknown() -> Self {
        Self {
            kind: TypeKind::Unknown,
            display: TypeDisplay::text("unknown"),
        }
    }

    fn string() -> Self {
        Self {
            kind: TypeKind::String,
            display: TypeDisplay::text("string"),
        }
    }

    fn other(display: TypeDisplay) -> Self {
        Self {
            kind: TypeKind::Other,
            display,
        }
    }

    pub fn is_string(&self) -> bool {
        self.kind == TypeKind::String
    }

    pub fn is_multiline(&self) -> bool {
        !self.display.lines.is_empty()
    }
}

impl fmt::Display for TypeExpression {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for line in &self.display.lines {
            writeln!(formatter, "{line}")?;
        }
        formatter.write_str(&self.display.last_line)
    }
}

#[derive(Default)]
struct TypeDisplay {
    lines: Vec<String>,
    last_line: String,
    chars: usize,
    wrap_in_intersection: bool,
}

impl TypeDisplay {
    fn text(text: impl Into<String>) -> Self {
        let last_line = text.into();
        Self {
            chars: utf16_len(&last_line),
            last_line,
            ..Self::default()
        }
    }

    fn external_text(text: impl Into<String>) -> Self {
        let mut display = Self::text(text);
        display.wrap_in_intersection = display.last_line.contains(UNION_SEPARATOR);
        display
    }

    fn push(&mut self, text: &str) {
        self.last_line.push_str(text);
        self.chars += utf16_len(text);
    }

    fn newline(&mut self) {
        self.lines.push(std::mem::take(&mut self.last_line));
        self.chars += 1;
    }

    fn append(&mut self, other: Self) {
        self.chars += other.chars;
        self.wrap_in_intersection |= other.wrap_in_intersection;
        let mut lines = other.lines.into_iter();
        if let Some(first) = lines.next() {
            self.last_line.push_str(&first);
            self.lines
                .push(std::mem::replace(&mut self.last_line, other.last_line));
            self.lines.extend(lines);
        } else {
            self.last_line.push_str(&other.last_line);
        }
    }

    fn indent_continuations(&mut self) {
        if !self.lines.is_empty() {
            for line in self.lines.iter_mut().skip(1) {
                line.insert_str(0, INDENT);
            }
            self.last_line.insert_str(0, INDENT);
            self.chars += self.lines.len() * INDENT.len();
        }
    }

    fn join(parts: impl IntoIterator<Item = Self>, separator: &str) -> Self {
        let mut parts = parts.into_iter();
        let mut display = parts.next().unwrap_or_default();
        for part in parts {
            display.push(separator);
            display.append(part);
        }
        display
    }
}

const UNION_SEPARATOR: &str = " | ";

fn union(types: Vec<TypeExpression>) -> TypeExpression {
    let mut unique: Vec<TypeExpression> = Vec::new();
    for entry in types {
        if entry.kind == TypeKind::Unknown {
            return TypeExpression::unknown();
        }
        if !unique.iter().any(|prior| {
            prior.display.lines == entry.display.lines
                && prior.display.last_line == entry.display.last_line
        }) {
            unique.push(entry);
        }
    }
    match unique.len() {
        0 => TypeExpression::other(TypeDisplay::text("never")),
        1 => unique.remove(0),
        _ => {
            let mut display = TypeDisplay::join(
                unique.into_iter().map(|entry| entry.display),
                UNION_SEPARATOR,
            );
            display.wrap_in_intersection = true;
            TypeExpression::other(display)
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SchemaToTypeOptions {
    pub max_chars: Option<usize>,
}

/// Convert a JSON Schema to a TypeScript type expression: objects on one line (`{ a: string; b?: number; }`) with properties sorted by name,
/// or one property per line with `//` comments when a property has a description or constraints the
/// type cannot express (`// @integer @minimum 1 @default 20`); `Array<T>` for arrays. Local references
/// (`#/$defs/...`, `#/definitions/...`) resolve against `schema`; recursive and remote references
/// render as `unknown`. A result longer than `max_chars` is rendered again without the constraint tags,
/// and renders as `unknown` if it is still too long.
pub fn schema_to_type(schema: &CodemodeJsonSchema, options: &SchemaToTypeOptions) -> String {
    schema_type(schema, options).to_string()
}

fn schema_type(schema: &CodemodeJsonSchema, options: &SchemaToTypeOptions) -> TypeExpression {
    let render = |tags: bool| {
        let mut context = SchemaContext {
            root: schema,
            resolving: HashSet::new(),
            expansions: 0,
            tags,
        };
        to_type(schema, &mut context)
    };
    let rendered = render(true);
    let Some(max_chars) = options.max_chars else {
        return rendered;
    };
    if rendered.display.chars <= max_chars {
        return rendered;
    }
    let untagged = render(false);
    if untagged.display.chars <= max_chars {
        untagged
    } else {
        TypeExpression::unknown()
    }
}

struct SchemaContext<'a> {
    root: &'a Value,
    resolving: HashSet<String>,
    expansions: usize,
    tags: bool,
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = segment.get(index + 1..index + 3)?;
            if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// The decoded form of a local `$ref` pointer, the same for every spelling of one target (`#/$defs/Item` and
/// `#/%24defs/Item`), or `None` when the reference is not local or has a malformed escape.
pub fn canonical_schema_ref(reference: &str) -> Option<String> {
    if reference != "#" && !reference.starts_with("#/") {
        return None;
    }
    let mut canonical = String::new();
    if reference.len() > 2 {
        for segment in reference[2..]
            .split('/')
            .filter(|segment| !segment.is_empty())
        {
            let decoded = percent_decode(segment)?;
            canonical.push('/');
            canonical.push_str(&decoded.replace('~', "~0").replace('/', "~1"));
        }
    }
    Some(canonical)
}

/// The subschema a local `$ref` (`#`, `#/$defs/Item`) names in `root`, or `None` for remote references and
/// references that name nothing. Pointer segments are URI-decoded and JSON Pointer unescaped (`~1` is `/`, `~0` is `~`).
pub fn resolve_schema_ref(reference: &str, root: &Value) -> Option<CodemodeJsonSchema> {
    if reference != "#" && !reference.starts_with("#/") {
        return None;
    }
    let mut current = root;
    if reference.len() > 2 {
        for segment in reference[2..]
            .split('/')
            .filter(|segment| !segment.is_empty())
        {
            let decoded = percent_decode(segment)?;
            let key = decoded.replace("~1", "/").replace("~0", "~");
            let Value::Object(map) = current else {
                return None;
            };
            current = map.get(&key)?;
        }
    }
    match current {
        Value::Bool(_) | Value::Object(_) => Some(current.clone()),
        _ => None,
    }
}

fn to_type(schema: &Value, context: &mut SchemaContext<'_>) -> TypeExpression {
    let map = match schema {
        Value::Object(map) => map,
        Value::Bool(false) => return TypeExpression::other(TypeDisplay::text("never")),
        _ => return TypeExpression::unknown(),
    };
    if let Some(Value::String(reference)) = map.get("$ref") {
        if context.resolving.contains(reference) || context.expansions >= MAX_REF_EXPANSIONS {
            return TypeExpression::unknown();
        }
        let Some(target) = resolve_schema_ref(reference, context.root) else {
            return TypeExpression::unknown();
        };
        context.expansions += 1;
        context.resolving.insert(reference.clone());
        let rendered = to_type(&target, context);
        context.resolving.remove(reference);
        return rendered;
    }

    if let Some(constant) = map.get("const") {
        return literal_type(constant);
    }
    if let Some(Value::Array(values)) = map.get("enum") {
        return union(values.iter().map(literal_type).collect());
    }

    let variants = match (map.get("anyOf"), map.get("oneOf")) {
        (Some(Value::Array(variants)), _) => Some(variants),
        (_, Some(Value::Array(variants))) => Some(variants),
        _ => None,
    };
    if let Some(variants) = variants {
        return union(
            variants
                .iter()
                .map(|variant| to_type(variant, context))
                .collect(),
        );
    }
    if let Some(Value::Array(parts)) = map.get("allOf") {
        let mut operands: Vec<_> = parts
            .iter()
            .map(|part| to_type(part, context))
            .filter(|part| part.kind != TypeKind::Unknown)
            .map(|part| {
                if part.display.wrap_in_intersection {
                    let mut display = TypeDisplay::text("(");
                    display.append(part.display);
                    display.push(")");
                    TypeExpression::other(display)
                } else {
                    part
                }
            })
            .collect();
        return match operands.len() {
            0 => TypeExpression::unknown(),
            1 => operands.remove(0),
            _ => TypeExpression::other(TypeDisplay::join(
                operands.into_iter().map(|part| part.display),
                " & ",
            )),
        };
    }

    match map.get("type") {
        Some(Value::Array(entries)) => {
            let rendered = entries
                .iter()
                .map(|entry| {
                    let mut single = map.clone();
                    single.insert("type".to_owned(), entry.clone());
                    to_type(&Value::Object(single), context)
                })
                .collect();
            union(rendered)
        }
        Some(Value::String(kind)) => match kind.as_str() {
            "string" => TypeExpression::string(),
            "number" | "integer" => TypeExpression::other(TypeDisplay::text("number")),
            "boolean" => TypeExpression::other(TypeDisplay::text("boolean")),
            "null" => TypeExpression::other(TypeDisplay::text("null")),
            "array" => array_type(map, context),
            "object" => object_type(map, context),
            _ => TypeExpression::unknown(),
        },
        Some(_) => TypeExpression::unknown(),
        None => {
            if map.contains_key("properties")
                || map.contains_key("additionalProperties")
                || map.contains_key("required")
            {
                return object_type(map, context);
            }
            if map.contains_key("items") || map.contains_key("prefixItems") {
                return array_type(map, context);
            }
            TypeExpression::unknown()
        }
    }
}

fn literal_type(value: &Value) -> TypeExpression {
    TypeExpression::other(TypeDisplay::external_text(json_stringify(value)))
}

fn array_type(schema: &Map<String, Value>, context: &mut SchemaContext<'_>) -> TypeExpression {
    if let Some(items) = schema.get("items")
        && !items.is_array()
    {
        let mut display = TypeDisplay::text("Array<");
        display.append(to_type(items, context).display);
        display.push(">");
        return TypeExpression::other(display);
    }
    let tuple: &[Value] = match (schema.get("prefixItems"), schema.get("items")) {
        (Some(Value::Array(items)), _) => items,
        (_, Some(Value::Array(items))) => items,
        _ => &[],
    };
    if !tuple.is_empty() {
        let mut display = TypeDisplay::text("[");
        display.append(TypeDisplay::join(
            tuple.iter().map(|item| to_type(item, context).display),
            ", ",
        ));
        display.push("]");
        return TypeExpression::other(display);
    }
    TypeExpression::other(TypeDisplay::text("unknown[]"))
}

fn description_of(property: Option<&Value>) -> String {
    match property.and_then(|property| property.get("description")) {
        Some(Value::String(description)) => js_trim(description).to_owned(),
        _ => String::new(),
    }
}

fn number_of(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// Constraints of a property that its TypeScript type cannot express, as JSDoc-style tags:
/// `@integer @minimum 1 @maximum 100 @default 20`. Empty when there are none.
fn constraint_tags(schema: Option<&Value>) -> String {
    let Some(Value::Object(property)) = schema else {
        return String::new();
    };
    let variants = match property.get("anyOf") {
        Some(Value::Array(variants)) => Some(variants),
        _ => match property.get("oneOf") {
            Some(Value::Array(variants)) => Some(variants),
            _ => None,
        },
    };
    let non_null: Vec<&Value> = variants
        .map(|variants| {
            variants
                .iter()
                .filter(|variant| variant.get("type") != Some(&Value::String("null".to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let branch = if non_null.len() == 1 {
        non_null[0].as_object()
    } else {
        None
    };
    let mut branches: Vec<&Map<String, Value>> = vec![property];
    if let Some(branch) = branch {
        branches.push(branch);
    }
    let schemas: Vec<Map<String, Value>> = branches
        .into_iter()
        .map(|schema| {
            let mut schema = schema.clone();
            if schema.get("exclusiveMinimum") == Some(&Value::Bool(true)) {
                let minimum = schema.remove("minimum");
                match minimum {
                    Some(minimum) => schema.insert("exclusiveMinimum".to_owned(), minimum),
                    None => schema.remove("exclusiveMinimum"),
                };
            }
            if schema.get("exclusiveMaximum") == Some(&Value::Bool(true)) {
                let maximum = schema.remove("maximum");
                match maximum {
                    Some(maximum) => schema.insert("exclusiveMaximum".to_owned(), maximum),
                    None => schema.remove("exclusiveMaximum"),
                };
            }
            schema
        })
        .collect();

    let mut tags: Vec<String> = Vec::new();
    let is_integer = |kind: Option<&Value>| match kind {
        Some(Value::String(kind)) => kind == "integer",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "integer"),
        _ => false,
    };
    if schemas.iter().any(|schema| is_integer(schema.get("type"))) {
        tags.push("@integer".to_owned());
    }
    for keyword in TAG_KEYWORDS {
        let values: Vec<Option<&Value>> =
            schemas.iter().map(|schema| schema.get(keyword)).collect();
        let lower = LOWER_BOUNDS.contains(&keyword);
        if lower || UPPER_BOUNDS.contains(&keyword) {
            let numbers: Vec<f64> = values
                .iter()
                .filter_map(|value| value.filter(|value| value.is_number()))
                .filter_map(|value| number_of(Some(value)))
                .collect();
            if numbers.is_empty() {
                continue;
            }
            let bound = if lower {
                numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            } else {
                numbers.iter().copied().fold(f64::INFINITY, f64::min)
            };
            tags.push(format!("@{keyword} {}", js_number(bound)));
            continue;
        }
        let mut seen: Vec<String> = Vec::new();
        for value in values.into_iter().flatten() {
            let rendered = match value {
                Value::Number(number) => number.as_f64().map(js_number),
                Value::String(text) => Some(text.clone()),
                _ => None,
            };
            let Some(rendered) = rendered else { continue };
            let identity = format!("{}:{rendered}", if value.is_number() { "n" } else { "s" });
            if seen.contains(&identity) {
                continue;
            }
            seen.push(identity);
            tags.push(format!("@{keyword} {rendered}"));
        }
    }
    if schemas
        .iter()
        .any(|schema| schema.get("uniqueItems") == Some(&Value::Bool(true)))
    {
        tags.push("@uniqueItems".to_owned());
    }
    match property.get("default") {
        None | Some(Value::Null) => {}
        Some(default) => tags.push(format!("@default {}", json_stringify(default))),
    }
    if property.get("deprecated") == Some(&Value::Bool(true)) {
        tags.push("@deprecated".to_owned());
    }
    tags.into_iter()
        .filter(|tag| utf16_len(tag) <= MAX_TAG_CHARS)
        .map(|tag| escape_line_terminators(&tag))
        .collect::<Vec<_>>()
        .join(" ")
}

fn escape_line_terminators(text: &str) -> String {
    let mut escaped = String::new();
    for character in text.chars() {
        if is_line_terminator(character) {
            escaped.push_str(&format!("\\u{:04x}", character as u32));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

fn object_type(schema: &Map<String, Value>, context: &mut SchemaContext<'_>) -> TypeExpression {
    let empty = Map::new();
    let properties = match schema.get("properties") {
        Some(Value::Object(properties)) => properties,
        _ => &empty,
    };
    let required: HashSet<&str> = match schema.get("required") {
        Some(Value::Array(required)) => required.iter().filter_map(Value::as_str).collect(),
        _ => HashSet::new(),
    };
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort_by(|left, right| compare_utf16(left, right));
    let mut members: Vec<TypeDisplay> = names
        .iter()
        .map(|name| {
            let optional = if required.contains(name.as_str()) {
                ""
            } else {
                "?"
            };
            let mut member = TypeDisplay::external_text(property_key(name));
            member.push(optional);
            member.push(": ");
            member.append(to_type(&properties[name.as_str()], context).display);
            member.push(";");
            member
        })
        .collect();
    let additional = schema.get("additionalProperties");
    match additional {
        Some(Value::Bool(false)) => {}
        Some(additional) => {
            let mut member = TypeDisplay::text("[key: string]: ");
            member.append(to_type(additional, context).display);
            member.push(";");
            members.push(member);
        }
        None if names.is_empty() => members.push(TypeDisplay::text("[key: string]: unknown;")),
        None => {}
    }
    if members.is_empty() {
        return TypeExpression::other(TypeDisplay::text("{}"));
    }
    let comments: Vec<Vec<String>> = names
        .iter()
        .map(|name| {
            let property = properties.get(name.as_str());
            let mut lines: Vec<String> = description_of(property)
                .split(is_line_terminator)
                .map(|line| js_trim(line).to_owned())
                .filter(|line| !line.is_empty())
                .collect();
            let tags = if context.tags {
                constraint_tags(property)
            } else {
                String::new()
            };
            if !tags.is_empty() {
                lines.push(tags);
            }
            lines
        })
        .collect();
    let mut display = TypeDisplay::text("{");
    if comments.iter().all(Vec::is_empty) {
        display.push(" ");
        display.append(TypeDisplay::join(members, " "));
        display.push(" }");
    } else {
        let mut comments = comments.into_iter();
        for mut member in members {
            if let Some(comment) = comments.next() {
                for line in comment {
                    display.newline();
                    display.append(TypeDisplay::external_text(format!("{INDENT}// {line}")));
                }
                member.indent_continuations();
            }
            display.newline();
            display.push(INDENT);
            display.append(member);
        }
        display.newline();
        display.push("}");
    }
    TypeExpression::other(display)
}
