use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::checks::{Regex, type_check};
use crate::compiler::{Compiler, array, entries, get, keyword, type_list};
use crate::number::{js_whitespace, parse_number};
use crate::resolver::is_schema_object;
use crate::{BigInt, Value};

pub(crate) struct Coercer<'schema, 'cache> {
    compiler: Compiler<'schema, 'cache>,
    entered: Vec<(usize, Value)>,
    memo: HashMap<(usize, usize), (Value, Value)>,
    cuts: usize,
}

impl<'schema, 'cache> Coercer<'schema, 'cache> {
    pub(crate) fn new(compiler: Compiler<'schema, 'cache>) -> Self {
        Self {
            compiler,
            entered: Vec::new(),
            memo: HashMap::new(),
            cuts: 0,
        }
    }

    pub(crate) fn coerce(&mut self, schema: &'schema Value, value: Value) -> Value {
        let base = self.compiler.resolver.root_base;
        let value = self.drop_optional_nulls(schema, base, value);
        let value = self.convert_only(schema, value);
        self.coerce_types(schema, base, value)
    }

    pub(crate) fn convert_only(&mut self, schema: &'schema Value, value: Value) -> Value {
        let result = self.convert(schema, self.compiler.resolver.root_base, value);
        self.memo.clear();
        self.cuts = 0;
        result
    }

    fn reenter(&mut self, node: &'schema Value, base: &str, value: Value, memoize: bool) -> Value {
        let Some(node) = self.compiler.resolver.follow_link(node) else {
            return value;
        };
        let id = node.identity();
        if self
            .entered
            .iter()
            .any(|(previous, input)| *previous == id && value.same_value(input, true))
        {
            self.cuts += 1;
            return value;
        }
        let key = (memoize && matches!(value, Value::Array(_) | Value::Object(_)))
            .then(|| (id, value.identity()));
        if let Some(result) = key.and_then(|key| self.memo.get(&key)) {
            return result.1.clone();
        }
        let cuts = self.cuts;
        self.entered.push((id, value.clone()));
        let result = self.convert(node, base, value);
        if let Some((_, input)) = self.entered.pop()
            && self.cuts == cuts
            && let Some(key) = key
        {
            self.memo.insert(key, (input, result.clone()));
        }
        result
    }

    fn passes(&mut self, node: &'schema Value, base: &str, value: &Value) -> Option<bool> {
        self.compiler
            .check(node, base)
            .ok()
            .map(|check| check.test(value))
    }

    fn drop_optional_nulls(&mut self, node: &'schema Value, base: &str, value: Value) -> Value {
        let Some(node) = self
            .compiler
            .resolver
            .follow_link(node)
            .filter(|node| is_schema_object(node))
        else {
            return value;
        };
        let base = self.compiler.resolver.base_for(node, base);
        match value {
            Value::Array(items) => map_items(items, |item, index| {
                item_schema(node, index).map_or_else(
                    || item.clone(),
                    |schema| self.drop_optional_nulls(schema, &base, item.clone()),
                )
            }),
            Value::Object(mut object) => {
                let original = Arc::clone(&object);
                let required = array(node, "required").unwrap_or_default();
                for (key, schema) in entries(node, "properties") {
                    let Some(value) = original.get(key) else {
                        continue;
                    };
                    if matches!(value, Value::Null)
                        && !required.iter().any(|name| name.as_str() == Some(key))
                        && keyword(schema, "$ref").is_none()
                        && self.passes(schema, &base, value) == Some(false)
                    {
                        Arc::make_mut(&mut object).shift_remove(key);
                    } else {
                        let next = self.drop_optional_nulls(schema, &base, value.clone());
                        set(&mut object, key, next);
                    }
                }
                self.map_members(node, object, |this, schema, value| {
                    this.drop_optional_nulls(schema, &base, value)
                })
            }
            _ => value,
        }
    }

    fn convert(&mut self, node: &'schema Value, base: &str, value: Value) -> Value {
        let Some(node) = self
            .compiler
            .resolver
            .follow_link(node)
            .filter(|node| is_schema_object(node))
        else {
            return value;
        };
        let base = self.compiler.resolver.base_for(node, base);
        let base = base.as_str();
        if let Some(reference) = keyword(node, "$ref") {
            if let Ok(target) = self.compiler.resolver.resolve(reference, base)
                && let Cow::Borrowed(node) = target.node
                && is_schema_object(node)
            {
                return self.reenter(node, &target.base, value, true);
            }
            return value;
        }
        if let Some(literal) = node.own("const") {
            return convert_literal(literal, &value).unwrap_or(value);
        }
        if let Some(values) = array(node, "enum") {
            return self.convert_enum(node, values, base, value);
        }
        if let Some(branches) = array(node, "anyOf").or_else(|| array(node, "oneOf")) {
            return self.convert_union(node, branches, base, value);
        }
        if let Some(branches) = array(node, "allOf") {
            let next = branches
                .iter()
                .fold(value, |next, branch| self.convert(branch, base, next));
            return self.convert_object(node, base, next);
        }
        match get(node, "type") {
            Some(kind) => match kind.as_str() {
                Some("array") => self.convert_array(node, base, value),
                Some("object") => self.convert_object(node, base, value),
                Some(kind) => try_convert(&value, kind).unwrap_or(value),
                None => value,
            },
            None if ["properties", "patternProperties"]
                .into_iter()
                .any(|key| get(node, key).is_some()) =>
            {
                self.convert_object(node, base, value)
            }
            None if ["items", "prefixItems"]
                .into_iter()
                .any(|key| get(node, key).is_some()) =>
            {
                self.convert_array(node, base, value)
            }
            None => value,
        }
    }

    fn convert_enum(
        &mut self,
        node: &'schema Value,
        values: &[Value],
        base: &str,
        value: Value,
    ) -> Value {
        if values.iter().any(|member| member.same_value(&value, false)) {
            return value;
        }
        values
            .iter()
            .filter_map(|literal| convert_literal(literal, &value))
            .find(|candidate| self.passes(node, base, candidate) == Some(true))
            .unwrap_or(value)
    }

    fn convert_union(
        &mut self,
        node: &'schema Value,
        branches: &'schema [Value],
        base: &str,
        value: Value,
    ) -> Value {
        if !branches
            .iter()
            .any(|branch| self.passes(branch, base, &value) == Some(true))
        {
            for branch in branches {
                let candidate = self.convert(branch, base, value.clone());
                let candidate = self.convert_object(node, base, candidate);
                if self.passes(node, base, &candidate) == Some(true) {
                    return candidate;
                }
            }
        }
        self.convert_object(node, base, value)
    }

    fn convert_array(&mut self, node: &'schema Value, base: &str, value: Value) -> Value {
        if let Value::Array(items) = value {
            return map_items(items, |item, index| {
                if let Some(schema) = item_schema(node, index) {
                    self.convert(schema, base, item.clone())
                } else {
                    item.clone()
                }
            });
        }
        if array(node, "items").is_some() || array(node, "prefixItems").is_some() {
            return value;
        }
        let item = if let Some(item) = get(node, "items")
            .filter(|item| is_schema_object(item) || matches!(item, Value::SchemaLink(_)))
        {
            self.reenter(item, base, value, false)
        } else {
            value
        };
        Value::array(vec![item])
    }

    fn convert_object(&mut self, node: &'schema Value, base: &str, value: Value) -> Value {
        let Value::Object(mut object) = value else {
            return value;
        };
        let patterns = self.patterns(node);
        let additional =
            get(node, "additionalProperties").filter(|schema| is_schema_object(schema));
        let original = Arc::clone(&object);
        let properties = get(node, "properties");
        for (key, value) in original
            .iter()
            .filter(|(_, value)| !matches!(value, Value::Undefined))
        {
            let mut next = value.clone();
            let mut matched = false;
            if let Some(schema) = properties.and_then(|props| props.own(key)) {
                matched = true;
                next = self.convert(schema, base, next);
            }
            for (pattern, schema) in &patterns {
                if pattern.test_str(key) {
                    matched = true;
                    next = self.convert(schema, base, next);
                }
            }
            if !matched && let Some(schema) = additional {
                next = self.convert(schema, base, next);
            }
            set(&mut object, key, next);
        }
        Value::Object(object)
    }

    fn coerce_types(&mut self, node: &'schema Value, base: &str, mut value: Value) -> Value {
        let Some(node) = self
            .compiler
            .resolver
            .follow_link(node)
            .filter(|node| is_schema_object(node))
        else {
            return value;
        };
        let base = self.compiler.resolver.base_for(node, base);
        let base = base.as_str();
        if let Some(branches) = array(node, "allOf") {
            for branch in branches {
                value = self.coerce_types(branch, base, value);
            }
        }
        for key in ["anyOf", "oneOf"] {
            if let Some(branches) = array(node, key) {
                value = self.coerce_union_types(branches, base, value);
            }
        }
        let types: Vec<_> = get(node, "type")
            .into_iter()
            .flat_map(type_list)
            .filter_map(Value::as_str)
            .collect();
        if !(types.len() > 1
            && type_check(types.iter().copied().filter(|kind| *kind != "bytes")).test(&value))
            && let Some(next) = types.iter().find_map(|kind| coerce_primitive(&value, kind))
        {
            value = next;
        }
        match value {
            Value::Object(mut object) if types.contains(&"object") => {
                for (key, schema) in entries(node, "properties") {
                    if let Some(value) = object.get(key) {
                        let next = self.coerce_types(schema, base, value.clone());
                        set(&mut object, key, next);
                    }
                }
                self.map_members(node, object, |this, schema, value| {
                    this.coerce_types(schema, base, value)
                })
            }
            Value::Array(items) if types.contains(&"array") => map_items(items, |item, index| {
                if let Some(schema) = item_schema(node, index) {
                    self.coerce_types(schema, base, item.clone())
                } else {
                    item.clone()
                }
            }),
            _ => value,
        }
    }

    fn coerce_union_types(
        &mut self,
        branches: &'schema [Value],
        base: &str,
        value: Value,
    ) -> Value {
        if !branches
            .iter()
            .any(|branch| self.passes(branch, base, &value) == Some(true))
        {
            for branch in branches {
                let candidate = self.coerce_types(branch, base, value.clone());
                if self.passes(branch, base, &candidate) == Some(true) {
                    return candidate;
                }
            }
        }
        value
    }

    fn patterns(&mut self, node: &'schema Value) -> Vec<(Regex, &'schema Value)> {
        entries(node, "patternProperties")
            .filter_map(|(pattern, schema)| Some((self.compiler.pattern(pattern).ok()?, schema)))
            .collect()
    }

    fn map_members(
        &mut self,
        node: &'schema Value,
        mut object: Arc<crate::Object>,
        mut run: impl FnMut(&mut Self, &'schema Value, Value) -> Value,
    ) -> Value {
        let patterns = self.patterns(node);
        let additional =
            get(node, "additionalProperties").filter(|schema| is_schema_object(schema));
        if patterns.is_empty() && additional.is_none() {
            return Value::Object(object);
        }
        let original = Arc::clone(&object);
        let properties = get(node, "properties");
        for (key, value) in original.iter() {
            let mut matched = properties.is_some_and(|props| props.own(key).is_some());
            let mut next = value.clone();
            for (pattern, schema) in &patterns {
                if pattern.test_str(key) {
                    matched = true;
                    next = run(self, schema, next);
                }
            }
            if !matched && let Some(schema) = additional {
                next = run(self, schema, next);
            }
            set(&mut object, key, next);
        }
        Value::Object(object)
    }
}

fn set(object: &mut Arc<crate::Object>, key: &str, next: Value) {
    if object
        .get(key)
        .is_none_or(|value| !next.same_value(value, true))
    {
        Arc::make_mut(object).insert(key.to_owned(), next);
    }
}

fn map_items(mut items: Arc<Vec<Value>>, mut map: impl FnMut(&Value, usize) -> Value) -> Value {
    let original = Arc::clone(&items);
    for (index, item) in original.iter().enumerate() {
        let next = map(item, index);
        if !next.same_value(item, true) {
            Arc::make_mut(&mut items)[index] = next;
        }
    }
    Value::Array(items)
}

fn item_schema(node: &Value, index: usize) -> Option<&Value> {
    if let Some(tuple) = array(node, "items") {
        tuple.get(index)
    } else {
        array(node, "prefixItems")
            .and_then(|tuple| tuple.get(index))
            .or_else(|| get(node, "items"))
    }
}

fn convert_literal(literal: &Value, input: &Value) -> Option<Value> {
    if literal.same_value(input, false) {
        return None;
    }
    let kind = match literal {
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::BigInt(_) => "bigint",
        _ => return None,
    };
    try_convert(input, kind).filter(|value| value.same_value(literal, false))
}

fn try_convert(value: &Value, kind: &str) -> Option<Value> {
    match kind {
        "string" => match value {
            Value::Undefined => Some(Value::from("")),
            Value::String(_) => None,
            Value::Null | Value::Bool(_) | Value::BigInt(_) => {
                Some(Value::from(value.js_string().ok()?.as_ref()))
            }
            Value::Number(number) if number.is_finite() => {
                Some(Value::from(value.js_string().ok()?.as_ref()))
            }
            _ => None,
        },
        "number" => try_number(value).map(Value::Number),
        "integer" => try_number(value).map(|number| Value::Number(number.trunc())),
        "boolean" => try_boolean(value).map(Value::Bool),
        "bigint" => try_bigint(value).map(Value::BigInt),
        "null" | "undefined" if nullish(value) => Some(if kind == "null" {
            Value::Null
        } else {
            Value::Undefined
        }),
        _ => None,
    }
}

fn try_number(value: &Value) -> Option<f64> {
    let from_bigint = |value: &BigInt| {
        let number: f64 = value.to_string().parse().ok()?;
        (number.abs() <= 9_007_199_254_740_991.0).then_some(number)
    };
    match value {
        Value::BigInt(value) => from_bigint(value),
        Value::Bool(value) => Some(f64::from(u8::from(*value))),
        Value::Number(value) if value.is_finite() => Some(*value),
        Value::Null | Value::Undefined => Some(0.0),
        Value::String(value) => {
            let text = value.as_str()?;
            let number = parse_number(text);
            if number.is_finite() {
                Some(number)
            } else if text.eq_ignore_ascii_case("false") {
                Some(0.0)
            } else if text.eq_ignore_ascii_case("true") {
                Some(1.0)
            } else {
                bigint_of_string(text).as_ref().and_then(from_bigint)
            }
        }
        _ => None,
    }
}

fn try_bigint(value: &Value) -> Option<BigInt> {
    match value {
        Value::BigInt(value) => Some(value.clone()),
        Value::Bool(value) => BigInt::from_integer(f64::from(u8::from(*value))),
        Value::Number(value) if value.is_finite() => BigInt::from_integer(value.trunc()),
        Value::Null | Value::Undefined => BigInt::parse("0"),
        Value::String(value) => {
            let text = value.as_str()?;
            bigint_of_string(text).or_else(|| {
                if text.eq_ignore_ascii_case("false") {
                    BigInt::parse("0")
                } else if text.eq_ignore_ascii_case("true") {
                    BigInt::parse("1")
                } else {
                    None
                }
            })
        }
        _ => None,
    }
}

fn bigint_of_string(text: &str) -> Option<BigInt> {
    let integer = if let Some(integer) = text.strip_suffix('n') {
        integer
    } else if let Some((integer, fraction)) = text.split_once('.') {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        integer
    } else {
        text
    };
    let digits = integer.strip_prefix('-').unwrap_or(integer);
    if digits.is_empty()
        || (digits.len() > 1 && digits.starts_with('0'))
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    BigInt::parse(integer)
}

fn try_boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Null | Value::Undefined | Value::Number(0.0) => Some(false),
        Value::Number(1.0) => Some(true),
        Value::Bool(value) => Some(*value),
        Value::BigInt(value) => match value.to_string().as_str() {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        },
        Value::String(value) => match value.as_str()?.to_ascii_lowercase().as_str() {
            "0" | "false" => Some(false),
            "1" | "true" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn nullish(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null | Value::Bool(false) | Value::Number(0.0) => true,
        Value::BigInt(value) => value.to_string() == "0",
        Value::String(value) => value.as_str().is_some_and(|text| {
            matches!(text, "" | "0")
                || text.eq_ignore_ascii_case("undefined")
                || text.eq_ignore_ascii_case("null")
        }),
        _ => false,
    }
}

fn coerce_primitive(value: &Value, kind: &str) -> Option<Value> {
    match (kind, value) {
        ("number" | "integer", Value::Null) => Some(Value::Number(0.0)),
        ("number" | "integer", Value::Bool(value)) => {
            Some(Value::Number(f64::from(u8::from(*value))))
        }
        ("number" | "integer", Value::String(text)) => {
            let text = text.as_str()?.trim_matches(js_whitespace);
            if text.is_empty() {
                return None;
            }
            let parsed = parse_number(text);
            (parsed.is_finite() && (kind == "number" || parsed.fract() == 0.0))
                .then_some(Value::Number(parsed))
        }
        ("boolean", Value::Null | Value::Number(0.0)) => Some(Value::Bool(false)),
        ("boolean", Value::Number(1.0)) => Some(Value::Bool(true)),
        ("boolean", Value::String(text)) => match text.as_str()? {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        ("string", Value::Null) => Some(Value::from("")),
        ("string", Value::Number(_) | Value::Bool(_)) => {
            Some(Value::from(value.js_string().ok()?.as_ref()))
        }
        ("null", Value::Number(0.0) | Value::Bool(false)) => Some(Value::Null),
        ("null", Value::String(text)) if text.as_str() == Some("") => Some(Value::Null),
        _ => None,
    }
}
