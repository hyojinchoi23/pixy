use std::borrow::Cow;
use std::cmp::Ordering::{Equal, Greater, Less};
use std::collections::HashMap;

use crate::annotations::new_annotations;
use crate::checks::{const_check, contains_check, enum_check, is_object, type_check, unique_check};
use crate::compiler::{
    Compiler, array, array_members, bound, contains_bounds, entries, get, keyword, number, tags,
    type_list,
};
use crate::number::number_to_string;
use crate::resolver::is_schema_object;
use crate::{Draft, Object, ValidationError, Value};

pub(crate) struct Explainer<'schema, 'cache> {
    pub(crate) compiler: Compiler<'schema, 'cache>,
    memo: HashMap<(usize, usize, String), Vec<ValidationError>>,
}

impl<'schema, 'cache> Explainer<'schema, 'cache> {
    pub(crate) fn errors(
        compiler: Compiler<'schema, 'cache>,
        schema: &'schema Value,
        value: &Value,
    ) -> Vec<ValidationError> {
        let mut explainer = Self {
            compiler,
            memo: HashMap::new(),
        };
        let mut out = Vec::new();
        let base = explainer.compiler.resolver.root_base;
        explainer.walk(schema, base, value, "", &mut out);
        if out.is_empty() {
            push(&mut out, "", "schema", "invalid");
        }
        out
    }

    fn ok(&mut self, node: &'schema Value, base: &str, value: &Value) -> bool {
        self.compiler
            .check(node, base)
            .is_ok_and(|check| check.test(value))
    }

    fn walk(
        &mut self,
        node: &'schema Value,
        base: &str,
        value: &Value,
        path: &str,
        out: &mut Vec<ValidationError>,
    ) {
        let Some(node) = self.compiler.resolver.follow_link(node) else {
            return;
        };
        if matches!(node, Value::Bool(false)) {
            push(out, path, "false", "no value is allowed here");
        }
        if !is_schema_object(node) {
            return;
        }
        let base = self.compiler.resolver.base_for(node, base);
        let base = base.as_str();
        if self.ok(node, base, value) {
            return;
        }
        let start = out.len();
        if self.compiler.draft == Draft::Draft7
            && let Some(reference) = keyword(node, "$ref")
        {
            self.walk_ref(reference, base, value, path, out);
            return;
        }
        if let Some(types) = get(node, "type").map(type_list)
            && !type_check(types.iter().filter_map(Value::as_str)).test(value)
        {
            let names = types
                .iter()
                .map(|value| match value {
                    Value::Null | Value::Undefined => Cow::Borrowed(""),
                    _ => value.js_string().unwrap_or_default(),
                })
                .collect::<Vec<_>>()
                .join(" or ");
            push(
                out,
                path,
                "type",
                format!("expected {names}, got {}", type_name(value)),
            );
            return;
        }
        if let Some(values) = array(node, "enum")
            && !enum_check(values.to_vec()).test(value)
        {
            push(
                out,
                path,
                "enum",
                format!("expected one of {}", list_values(values)),
            );
        }
        if let Some(constant) = node.own("const")
            && !const_check(constant.clone()).test(value)
        {
            push(
                out,
                path,
                "const",
                format!("expected {}", constant.json_string()),
            );
        }
        if let Some(string) = value.as_string()
            && keyword(node, "type") != Some("bytes")
        {
            limits(
                node,
                string.code_points(),
                ["minLength", "maxLength"],
                "characters",
                path,
                out,
            );
            if let Some(pattern) = get(node, "pattern").and_then(Value::as_string)
                && self
                    .compiler
                    .string_pattern(pattern)
                    .is_ok_and(|re| !re.test(string))
            {
                push(
                    out,
                    path,
                    "pattern",
                    format!("expected to match {}", pattern.lossy()),
                );
            }
            if let Some(format) = keyword(node, "format")
                && self
                    .compiler
                    .formats
                    .get(format)
                    .is_some_and(|check| !check(string))
            {
                push(out, path, "format", format!("expected format {format}"));
            }
        }
        if let Value::Bytes(bytes) = value
            && keyword(node, "type") == Some("bytes")
        {
            limits(
                node,
                bytes.len(),
                ["minLength", "maxLength"],
                "bytes",
                path,
                out,
            );
        }
        walk_number(node, value, path, out);
        if let Some(object) = value.as_object() {
            self.walk_object(node, base, value, object, path, out);
        }
        if let Some(items) = value.as_array() {
            self.walk_array(node, base, value, items, path, out);
        }
        if let Some(branches) = array(node, "allOf") {
            for branch in branches {
                self.walk(branch, base, value, path, out);
            }
        }
        for (key, exactly_one) in [("anyOf", false), ("oneOf", true)] {
            if let Some(branches) = array(node, key) {
                self.walk_union(branches, base, value, path, out, exactly_one);
            }
        }
        if let Some(not) = get(node, "not")
            && self.ok(not, base, value)
        {
            push(out, path, "not", "must not match the schema in not");
        }
        if let Some(condition) = get(node, "if") {
            let branch = if self.ok(condition, base, value) {
                "then"
            } else {
                "else"
            };
            if let Some(branch) = get(node, branch) {
                self.walk(branch, base, value, path, out);
            }
        }
        if let Some(reference) = keyword(node, "$ref") {
            self.walk_ref(reference, base, value, path, out);
        }
        if out.len() == start
            && (get(node, "unevaluatedProperties").is_some()
                || get(node, "unevaluatedItems").is_some())
        {
            self.walk_unevaluated(node, base, value, path, out);
        }
        if out.len() == start && keyword(node, "$dynamicRef").is_some() {
            push(
                out,
                path,
                "$dynamicRef",
                "does not match the dynamically referenced schema",
            );
        }
    }

    fn walk_ref(
        &mut self,
        reference: &str,
        base: &str,
        value: &Value,
        path: &str,
        out: &mut Vec<ValidationError>,
    ) {
        let Ok(target) = self.compiler.resolver.resolve(reference, base) else {
            return;
        };
        if matches!(*target.node, Value::Bool(false))
            && self.compiler.resolver.is_unresolved(reference, base)
        {
            push(
                out,
                path,
                "$ref",
                format!("unresolved reference {reference}"),
            );
            return;
        }
        let Cow::Borrowed(node) = target.node else {
            return;
        };
        if !is_schema_object(node)
            || !(is_object(value) || value.as_array().is_some() || matches!(value, Value::Bytes(_)))
        {
            self.walk(node, &target.base, value, path, out);
            return;
        }
        let key = (node.identity(), value.identity(), path.to_owned());
        if let Some(errors) = self.memo.get(&key) {
            out.extend_from_slice(errors);
            return;
        }
        let mut errors = Vec::new();
        self.walk(node, &target.base, value, path, &mut errors);
        out.extend_from_slice(&errors);
        self.memo.insert(key, errors);
    }

    fn walk_object(
        &mut self,
        node: &'schema Value,
        base: &str,
        value: &Value,
        object: &Object,
        path: &str,
        out: &mut Vec<ValidationError>,
    ) {
        let properties = get(node, "properties").and_then(Value::as_object);
        for required in array(node, "required")
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let missing = match object.get(required) {
                None => true,
                Some(Value::Undefined) => !properties
                    .and_then(|props| props.get(required))
                    .is_some_and(|schema| self.ok(schema, base, &Value::Undefined)),
                _ => false,
            };
            if missing {
                push(out, &pointer(path, required), "required", "missing");
            }
        }
        for (key, schema) in entries(node, "properties") {
            if let Some(value) = object
                .get(key)
                .filter(|value| !matches!(value, Value::Undefined))
            {
                self.walk(schema, base, value, &pointer(path, key), out);
            }
        }
        let patterns: Vec<_> = entries(node, "patternProperties")
            .filter_map(|(source, schema)| Some((self.compiler.pattern(source).ok()?, schema)))
            .collect();
        for (key, value) in object {
            let at = pointer(path, key);
            let mut matched = properties.is_some_and(|props| props.contains_key(key));
            for (pattern, schema) in &patterns {
                if pattern.test_str(key) {
                    matched = true;
                    self.walk(schema, base, value, &at, out);
                }
            }
            if !matched && let Some(additional) = get(node, "additionalProperties") {
                if matches!(additional, Value::Bool(false)) {
                    push(out, &at, "additionalProperties", "unknown field");
                } else {
                    self.walk(additional, base, value, &at, out);
                }
            }
            if let Some(names) = get(node, "propertyNames")
                && !self.ok(names, base, &Value::from(key.as_str()))
            {
                push(out, &at, "propertyNames", "invalid property name");
            }
        }
        limits(
            node,
            object.len(),
            ["minProperties", "maxProperties"],
            "properties",
            path,
            out,
        );
        let mut dependencies = indexmap::IndexMap::new();
        if self.compiler.draft != Draft::Draft7 {
            dependencies.extend(entries(node, "dependentRequired"));
        }
        dependencies.extend(entries(node, "dependencies"));
        for (key, dependency) in dependencies {
            if !object.contains_key(key) {
                continue;
            }
            if let Some(required) = dependency.as_array() {
                for required in required.iter().filter_map(|item| item.js_string().ok()) {
                    if !object.contains_key(required.as_ref()) {
                        push(
                            out,
                            &pointer(path, &required),
                            "dependentRequired",
                            format!("required when {key} is present"),
                        );
                    }
                }
            } else {
                self.walk(dependency, base, value, path, out);
            }
        }
        if self.compiler.draft != Draft::Draft7 {
            for (key, schema) in entries(node, "dependentSchemas") {
                if object.contains_key(key) {
                    self.walk(schema, base, value, path, out);
                }
            }
        }
    }

    fn walk_array(
        &mut self,
        node: &'schema Value,
        base: &str,
        value: &Value,
        items: &[Value],
        path: &str,
        out: &mut Vec<ValidationError>,
    ) {
        let (prefix, rest) = array_members(node, self.compiler.draft, false);
        for (index, item) in items.iter().enumerate() {
            if let Some(schema) = prefix.get(index).or(rest) {
                self.walk(schema, base, item, &format!("{path}/{index}"), out);
            }
        }
        limits(
            node,
            items.len(),
            ["minItems", "maxItems"],
            "items",
            path,
            out,
        );
        if matches!(get(node, "uniqueItems"), Some(Value::Bool(true)))
            && matches!(unique_check(value), Ok(false))
        {
            push(out, path, "uniqueItems", "expected unique items");
        }
        if let Some(contains) = get(node, "contains")
            && let Ok(check) = self.compiler.check(contains, base)
        {
            let (min, max) = contains_bounds(node, self.compiler.draft);
            if !contains_check(check, min, max).test(value) {
                push(out, path, "contains", contains_message(min, max));
            }
        }
    }

    fn walk_union(
        &mut self,
        branches: &'schema [Value],
        base: &str,
        value: &Value,
        path: &str,
        out: &mut Vec<ValidationError>,
        exactly_one: bool,
    ) {
        let matches = branches
            .iter()
            .filter(|node| self.ok(node, base, value))
            .count();
        if matches == 1 || (!exactly_one && matches > 0) {
            return;
        }
        let key = if exactly_one { "oneOf" } else { "anyOf" };
        if matches > 1 {
            push(out, path, key, "matches more than one alternative");
            return;
        }
        let resolved: Vec<_> = branches
            .iter()
            .map(|branch| self.resolve_branch(branch, base))
            .collect();
        if let Some((tag, values)) = tags(&resolved, false)
            && let Some(object) = value.as_object()
        {
            if let Some(index) = object
                .get(&tag)
                .and_then(|value| values.iter().position(|tag| tag.same_value(value, false)))
            {
                self.walk(&branches[index], base, value, path, out);
            } else {
                push(
                    out,
                    &pointer(path, &tag),
                    key,
                    format!("expected one of {}", list_values(&values)),
                );
            }
            return;
        }
        let mut best = None;
        for (branch, resolved) in branches.iter().zip(resolved) {
            let mut errors = Vec::new();
            self.walk(branch, base, value, path, &mut errors);
            let Some(first) = errors.first() else {
                continue;
            };
            let declared = value
                .as_object()
                .zip(get(&resolved, "properties").and_then(Value::as_object))
                .map_or(0, |(value, props)| {
                    value.keys().filter(|key| props.contains_key(*key)).count()
                });
            let score = (declared, first.path.encode_utf16().count());
            if best.as_ref().is_none_or(|(previous, _)| score > *previous) {
                best = Some((score, errors));
            }
        }
        if let Some((_, errors)) = best {
            out.extend(errors);
        } else {
            push(out, path, key, "matches no alternative");
        }
    }

    fn resolve_branch(&mut self, branch: &'schema Value, base: &str) -> Cow<'schema, Value> {
        let Some(reference) = keyword(branch, "$ref") else {
            return Cow::Borrowed(branch);
        };
        let base = self.compiler.resolver.base_for(branch, base);
        self.compiler
            .resolver
            .resolve(reference, &base)
            .map_or(Cow::Borrowed(branch), |target| target.node)
    }

    fn walk_unevaluated(
        &mut self,
        node: &'schema Value,
        base: &str,
        value: &Value,
        path: &str,
        out: &mut Vec<ValidationError>,
    ) {
        let mut annotations = new_annotations();
        if let Ok(check) = self.compiler.annotation_body(node, base, false) {
            self.compiler.finish_dynamic();
            check.test(value, &mut annotations);
        }
        if let Some(object) = value.as_object()
            && let Some(schema) = get(node, "unevaluatedProperties")
            && !annotations.all_props
        {
            for (key, value) in object {
                if annotations
                    .props
                    .as_ref()
                    .is_some_and(|props| props.contains(key))
                {
                    continue;
                }
                let at = pointer(path, key);
                if matches!(schema, Value::Bool(false)) {
                    push(out, &at, "unevaluatedProperties", "unknown field");
                } else {
                    self.walk(schema, base, value, &at, out);
                }
            }
        }
        if let Some(items) = value.as_array()
            && let Some(schema) = get(node, "unevaluatedItems")
            && !annotations.all_items
        {
            for (index, item) in items.iter().enumerate().skip(annotations.items) {
                if annotations
                    .indexes
                    .as_ref()
                    .is_some_and(|indexes| indexes.contains(&index))
                {
                    continue;
                }
                let at = format!("{path}/{index}");
                if matches!(schema, Value::Bool(false)) {
                    push(out, &at, "unevaluatedItems", "unexpected item");
                } else {
                    self.walk(schema, base, item, &at, out);
                }
            }
        }
    }
}

fn walk_number(node: &Value, value: &Value, path: &str, out: &mut Vec<ValidationError>) {
    let Some(value) = bound(value) else {
        return;
    };
    for (key, expected, bad, inclusive) in [
        ("minimum", ">=", Less, false),
        ("maximum", "<=", Greater, false),
        ("exclusiveMinimum", ">", Less, true),
        ("exclusiveMaximum", "<", Greater, true),
    ] {
        if let Some(limit) = get(node, key)
            && let Some(bound) = bound(limit)
            && value
                .compare(&bound)
                .is_some_and(|order| order == bad || (inclusive && order == Equal))
        {
            push(
                out,
                path,
                key,
                format!(
                    "expected {expected} {}",
                    limit.js_string().unwrap_or_default()
                ),
            );
        }
    }
    if let Some(divisor) = get(node, "multipleOf")
        && let Some(bound) = bound(divisor)
        && !value.is_multiple_of(&bound)
    {
        push(
            out,
            path,
            "multipleOf",
            format!(
                "expected a multiple of {}",
                divisor.js_string().unwrap_or_default()
            ),
        );
    }
}

fn limits(
    node: &Value,
    count: usize,
    [min, max]: [&str; 2],
    noun: &str,
    path: &str,
    out: &mut Vec<ValidationError>,
) {
    if let Some(minimum) = number(node, min).filter(|minimum| (count as f64) < *minimum) {
        push(
            out,
            path,
            min,
            format!("expected at least {} {noun}", number_to_string(minimum)),
        );
    }
    if let Some(maximum) = number(node, max).filter(|maximum| (count as f64) > *maximum) {
        push(
            out,
            path,
            max,
            format!("expected at most {} {noun}", number_to_string(maximum)),
        );
    }
}

fn push(out: &mut Vec<ValidationError>, path: &str, keyword: &str, message: impl Into<String>) {
    out.push(ValidationError {
        path: path.to_owned(),
        keyword: keyword.to_owned(),
        message: message.into(),
    });
}

fn pointer(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn list_values(values: &[Value]) -> String {
    const LIMIT: usize = 20;
    let mut listed = Value::array(values[..values.len().min(LIMIT)].to_vec()).json_string();
    if values.len() > LIMIT {
        listed.pop();
        listed.push_str(&format!(", ... and {} more]", values.len() - LIMIT));
    }
    listed
}

fn contains_message(min: f64, max: f64) -> String {
    let amount = |number| {
        let items = if number == 1.0 { "item" } else { "items" };
        format!("{} matching {items}", number_to_string(number))
    };
    if max == f64::INFINITY {
        format!("expected at least {}", amount(min))
    } else if min == 0.0 {
        format!("expected at most {}", amount(max))
    } else {
        format!(
            "expected between {} and {} matching items",
            number_to_string(min),
            number_to_string(max)
        )
    }
}

fn type_name(value: &Value) -> &str {
    match value {
        Value::Undefined => "undefined",
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(value) if value.is_nan() => "NaN",
        Value::Number(value) if *value == f64::INFINITY => "Infinity",
        Value::Number(value) if *value == f64::NEG_INFINITY => "-Infinity",
        Value::Number(value) if value.fract() == 0.0 => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Bytes(_) => "bytes",
        Value::BigInt(_) => "bigint",
        Value::Array(_) => "array",
        _ => "object",
    }
}
