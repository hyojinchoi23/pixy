use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::annotations::*;
use crate::checks::*;
use crate::resolver::{
    Resolved, Resolver, ResolverOptions, document_of, is_schema_object, resolve_uri,
};
use crate::shared::RegexCache;
use crate::{CompileOptions, Draft, Formats, StringValue, Value, equal};

type DynamicChecks<T> = HashMap<String, Result<T, String>>;
type DynamicTargets<T> = Arc<OnceLock<DynamicChecks<T>>>;

#[derive(Clone, Default)]
pub(crate) struct Slots {
    tracks_scope: bool,
    scoped_uris: HashSet<String>,
    checks: HashMap<usize, CheckSlot>,
    annotations: HashMap<usize, AnnotatingSlot>,
    dynamic_checks: HashMap<String, DynamicTargets<Check>>,
    dynamic_annotations: HashMap<String, DynamicTargets<AnnotatingCheck>>,
}

impl Slots {
    pub(crate) fn is_empty(&self) -> bool {
        self.checks.is_empty()
            && self.annotations.is_empty()
            && self.dynamic_checks.is_empty()
            && self.dynamic_annotations.is_empty()
    }
}

pub(crate) struct Compiler<'schema, 'cache> {
    pub(crate) resolver: Resolver<'schema>,
    pub(crate) draft: Draft,
    pub(crate) formats: &'schema Formats,
    schema: &'schema Value,
    pub(crate) patterns: &'cache mut RegexCache,
    pub(crate) slots: Slots,
    compiled: Option<&'schema Slots>,
}

impl<'schema, 'cache> Compiler<'schema, 'cache> {
    pub(crate) fn new(
        schema: &'schema Value,
        options: &'schema CompileOptions,
        patterns: &'cache mut RegexCache,
    ) -> Self {
        let resolver = Resolver::new(
            schema,
            ResolverOptions {
                draft: options.draft,
                unresolved_refs: options.unresolved_refs,
                schemas: options
                    .schemas
                    .iter()
                    .map(|(uri, node)| (uri.as_str(), node))
                    .collect(),
            },
        );
        Self {
            resolver,
            draft: options.draft,
            formats: &options.formats,
            schema,
            patterns,
            slots: Slots::default(),
            compiled: None,
        }
    }

    pub(crate) fn reuse(&mut self, compiled: &'schema Slots) {
        self.slots.tracks_scope = compiled.tracks_scope;
        self.compiled = Some(compiled);
    }

    pub(crate) fn root(&mut self) -> Result<Check, String> {
        let base = self.resolver.root_base;
        let root = self.check(self.schema, base)?;
        if self.slots.dynamic_checks.is_empty() && self.slots.dynamic_annotations.is_empty() {
            return Ok(root);
        }
        self.slots = Slots {
            tracks_scope: true,
            ..Slots::default()
        };
        let root = self.check(self.schema, base)?;
        self.finish_dynamic();
        Ok(root)
    }

    pub(crate) fn check(&mut self, node: &'schema Value, base: &str) -> Result<Check, String> {
        let node = self
            .resolver
            .follow_link(node)
            .ok_or_else(|| "Unresolved schema link".to_owned())?;
        match node {
            Value::Bool(true) => return Ok(ALWAYS),
            Value::Bool(false) => return Ok(NEVER),
            _ if !is_schema_object(node) => return Err(invalid_schema(node)),
            _ => {}
        }

        let key = identity(node);
        if let Some(slot) = self
            .slots
            .checks
            .get(&key)
            .or_else(|| self.compiled?.checks.get(&key))
        {
            return Ok(slot.get().cloned().unwrap_or_else(|| indirect(slot)));
        }
        if let Some(check) = bare_type(node) {
            return Ok(check);
        }

        let slot = Arc::new(OnceLock::new());
        self.slots.checks.insert(key, Arc::clone(&slot));
        let base = self.resolver.base_for(node, base);
        let result = self.build(node, &base);
        if let Ok(check) = &result {
            let _ = slot.set(check.clone());
        } else {
            self.slots.checks.remove(&key);
        }
        result
    }

    fn build(&mut self, node: &'schema Value, base: &str) -> Result<Check, String> {
        if self.draft == Draft::Draft7 {
            if let Some(reference) = keyword(node, "$ref") {
                return self.reference(reference, base);
            }
        } else if has_unevaluated(node) {
            return self.annotating(node, base).map(with_fresh_annotations);
        }

        let check = self.plain(node, base, false)?;
        Ok(
            if self.slots.tracks_scope && self.resolver.is_resource(node, base) {
                self.slots.scoped_uris.insert(base.to_owned());
                scoped_check(base.to_owned(), check)
            } else {
                check
            },
        )
    }

    fn plain(
        &mut self,
        node: &'schema Value,
        base: &str,
        annotating: bool,
    ) -> Result<Check, String> {
        let types = get(node, "type").map(type_list);
        let single = types.and_then(|types| match types {
            [single] => single.as_str(),
            _ => None,
        });
        let mut parts = Vec::new();
        let type_in_group = if single == Some("bytes") {
            parts.push(bytes_check(
                number(node, "minLength").unwrap_or(0.0),
                number(node, "maxLength").unwrap_or(f64::INFINITY),
            ));
            true
        } else {
            let string = self.string_group(node, single == Some("string"))?;
            let mode = match single {
                Some("number") => NumberMode::Number,
                Some("integer") => NumberMode::Integer,
                Some("bigint") => NumberMode::BigInt,
                _ => NumberMode::Loose,
            };
            let numeric = number_group(node, mode);
            let object = self.object_group(node, base, single == Some("object"), annotating)?;
            let array = if annotating {
                self.array_tail(node, single == Some("array"))
            } else {
                self.array_group(node, base, single == Some("array"))?
            };
            let in_group = match single {
                Some("string") => string.is_some(),
                Some("number" | "integer" | "bigint") => numeric.is_some(),
                Some("object") => object.is_some(),
                Some("array") => array.is_some(),
                _ => false,
            };
            parts.extend([string, numeric, object, array].into_iter().flatten());
            in_group
        };
        if !type_in_group && let Some(types) = types {
            parts.insert(0, type_check(types.iter().filter_map(Value::as_str)));
        }
        if let Some(list) = array(node, "enum") {
            parts.push(enum_check(list.to_vec()));
        }
        if let Some(value) = node.own("const") {
            parts.push(const_check(value.clone()));
        }
        if !annotating {
            if let Some(branches) = array(node, "allOf") {
                parts.push(and(self.checks(branches, base)?));
            }
            for (key, exactly_one) in [("anyOf", false), ("oneOf", true)] {
                if let Some(branches) = array(node, key) {
                    parts.push(self.union(branches, base, exactly_one)?);
                }
            }
        }
        if let Some(not) = get(node, "not") {
            parts.push(not_check(self.check(not, base)?));
        }
        if !annotating {
            if let Some(condition) = get(node, "if") {
                let then = self.optional(get(node, "then"), base)?;
                let otherwise = self.optional(get(node, "else"), base)?;
                if then.is_some() || otherwise.is_some() {
                    parts.push(if_check(
                        self.check(condition, base)?,
                        then.unwrap_or(ALWAYS),
                        otherwise.unwrap_or(ALWAYS),
                    ));
                }
            }
            if let Some(reference) = keyword(node, "$ref") {
                parts.push(self.reference(reference, base)?);
            }
            if self.draft != Draft::Draft7
                && let Some(reference) = keyword(node, "$dynamicRef")
            {
                parts.push(self.dynamic_ref(reference, base)?);
            }
        }
        Ok(and(parts))
    }

    pub(crate) fn checks(
        &mut self,
        nodes: &'schema [Value],
        base: &str,
    ) -> Result<Vec<Check>, String> {
        nodes.iter().map(|node| self.check(node, base)).collect()
    }

    fn optional(
        &mut self,
        node: Option<&'schema Value>,
        base: &str,
    ) -> Result<Option<Check>, String> {
        node.map(|node| self.check(node, base)).transpose()
    }

    fn union(
        &mut self,
        branches: &'schema [Value],
        base: &str,
        exactly_one: bool,
    ) -> Result<Check, String> {
        if let Some(values) = const_union(branches, exactly_one) {
            return Ok(enum_check(values));
        }
        let resolved = branches
            .iter()
            .map(|node| {
                if node.as_object().is_some_and(|object| object.len() == 1)
                    && let Some(reference) = keyword(node, "$ref")
                {
                    let base = self.resolver.base_for(node, base);
                    return self
                        .resolver
                        .resolve(reference, &base)
                        .map(|target| target.node);
                }
                Ok(Cow::Borrowed(node))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if let Some((key, tags)) = tags(&resolved, true) {
            return Ok(tagged_check(key, tags, self.checks(branches, base)?));
        }
        let checks = self.checks(branches, base)?;
        if exactly_one {
            return Ok(one_check(checks));
        }
        let mut mask = 0;
        let rest = checks
            .into_iter()
            .filter(|check| {
                if let Some(Leaf::Types(types)) = leaf_of(check) {
                    mask |= types;
                    false
                } else {
                    true
                }
            })
            .collect();
        Ok(if mask == 0 {
            any_check(rest)
        } else {
            masked_any_check(mask, rest)
        })
    }

    fn resolved_check(&mut self, target: Resolved<'schema>, base: &str) -> Result<Check, String> {
        let node = borrowed(target.node)?;
        let check = self.check(node, &target.base)?;
        Ok(if self.slots.tracks_scope && target.base != base {
            self.slots.scoped_uris.insert(target.base.clone());
            scoped_check(target.base, check)
        } else {
            check
        })
    }

    fn reference(&mut self, reference: &str, base: &str) -> Result<Check, String> {
        let target = self.resolver.resolve(reference, base)?;
        self.resolved_check(target, base)
    }

    fn bookended(
        &mut self,
        reference: &str,
        base: &str,
    ) -> Result<(Resolved<'schema>, Option<String>), String> {
        let target = self.resolver.resolve(reference, base)?;
        let uri = resolve_uri(reference, base);
        let name = uri.get(document_of(&uri).len() + 1..).filter(|name| {
            !name.is_empty()
                && !name.starts_with('/')
                && keyword(&target.node, "$dynamicAnchor") == Some(name)
        });
        Ok((target, name.map(str::to_owned)))
    }

    fn dynamic_ref(&mut self, reference: &str, base: &str) -> Result<Check, String> {
        let (target, name) = self.bookended(reference, base)?;
        let Some(name) = name else {
            return self.resolved_check(target, base);
        };
        let fallback = self.check(borrowed(target.node)?, &target.base)?;
        let targets = Arc::downgrade(
            if let Some(targets) = self
                .compiled
                .and_then(|compiled| compiled.dynamic_checks.get(&name))
            {
                targets
            } else {
                self.slots.dynamic_checks.entry(name).or_default()
            },
        );
        Ok(Check::new(move |value, scope| {
            let target = targets
                .upgrade()
                .and_then(|targets| find_dynamic(&targets, scope));
            target.as_ref().unwrap_or(&fallback).run(value, scope)
        }))
    }

    fn string_group(&mut self, node: &Value, strict: bool) -> Result<Option<Check>, String> {
        let min = number(node, "minLength").unwrap_or(0.0);
        let max = number(node, "maxLength").unwrap_or(f64::INFINITY);
        let pattern = get(node, "pattern")
            .and_then(Value::as_string)
            .map(|source| self.string_pattern(source))
            .transpose()?;
        let format = keyword(node, "format")
            .and_then(|name| self.formats.get(name))
            .cloned();
        Ok(
            (min != 0.0 || max != f64::INFINITY || pattern.is_some() || format.is_some())
                .then(|| string_check(strict, min, max, pattern, format)),
        )
    }

    pub(crate) fn string_pattern(&mut self, source: &StringValue) -> Result<Regex, String> {
        self.patterns
            .get_for(source)
            .map_err(|error| format!("Invalid regular expression: /{}/: {error}", source.lossy()))
    }

    pub(crate) fn pattern(&mut self, source: &str) -> Result<Regex, String> {
        self.patterns
            .get(source)
            .map_err(|error| format!("Invalid regular expression: /{source}/: {error}"))
    }

    fn object_group(
        &mut self,
        node: &'schema Value,
        base: &str,
        strict: bool,
        annotating: bool,
    ) -> Result<Option<Check>, String> {
        let only_core = [
            "propertyNames",
            "minProperties",
            "maxProperties",
            "dependentRequired",
            "dependentSchemas",
            "dependencies",
        ]
        .into_iter()
        .all(|key| (annotating && key == "dependentSchemas") || get(node, key).is_none());
        let guard = match (only_core, strict) {
            (false, _) => Guard::None,
            (true, true) => Guard::Strict,
            (true, false) => Guard::Loose,
        };
        let core = self.object_core(node, base, guard, annotating)?;
        if only_core && core.is_some() {
            return Ok(core);
        }
        let mut parts: Vec<_> = core.into_iter().collect();
        if let Some(names) = get(node, "propertyNames") {
            parts.push(property_names_check(self.check(names, base)?));
        }
        let min = number(node, "minProperties");
        let max = number(node, "maxProperties");
        if min.is_some() || max.is_some() {
            parts.push(property_count_check(
                min.unwrap_or(0.0),
                max.unwrap_or(f64::INFINITY),
            ));
        }
        let mut required = Vec::new();
        let mut schemas = Vec::new();
        if self.draft != Draft::Draft7 {
            for (key, list) in entries(node, "dependentRequired") {
                if let Some(list) = list.as_array() {
                    required.push((key.clone(), dependency_keys(list)));
                }
            }
            if !annotating {
                for (key, schema) in entries(node, "dependentSchemas") {
                    schemas.push((key.clone(), self.check(schema, base)?));
                }
            }
        }
        for (key, schema) in entries(node, "dependencies") {
            if let Some(list) = schema.as_array() {
                required.push((key.clone(), dependency_keys(list)));
            } else {
                schemas.push((key.clone(), self.check(schema, base)?));
            }
        }
        if !required.is_empty() {
            parts.push(dependent_required_check(required));
        }
        if !schemas.is_empty() {
            parts.push(dependent_schemas_check(schemas));
        }
        Ok(if parts.is_empty() {
            strict.then_some(IS_OBJECT)
        } else {
            Some(guard_object(and(parts), strict))
        })
    }

    fn object_core(
        &mut self,
        node: &'schema Value,
        base: &str,
        guard: Guard,
        annotating: bool,
    ) -> Result<Option<Check>, String> {
        let required = array(node, "required").map_or_else(Vec::new, required_keys);
        let mut properties = Vec::new();
        let mut patterns = Vec::new();
        let extra = if annotating {
            None
        } else {
            for (key, child) in entries(node, "properties") {
                properties.push(Property {
                    key: key.clone(),
                    check: self.check(child, base)?,
                    required: required.contains(key),
                });
            }
            patterns = self.patterns(node, base)?;
            self.optional(
                get(node, "additionalProperties")
                    .filter(|value| !matches!(value, Value::Bool(true))),
                base,
            )?
        };
        if properties.is_empty() && required.is_empty() && patterns.is_empty() && extra.is_none() {
            return Ok(None);
        }
        let keys: Vec<_> = properties.iter().map(|p| p.key.clone()).collect();
        let extra_required: Vec<_> = required
            .into_iter()
            .filter(|key| !keys.contains(key))
            .collect();
        let closed =
            !annotating && matches!(get(node, "additionalProperties"), Some(Value::Bool(false)));
        Ok(Some(
            if patterns.is_empty() && extra_required.is_empty() && (extra.is_none() || closed) {
                let count = properties.iter().filter(|p| p.required).count();
                declared_object(properties, count, closed, guard)
            } else {
                open_object(properties, keys, extra_required, patterns, extra, guard)
            },
        ))
    }

    fn patterns(
        &mut self,
        node: &'schema Value,
        base: &str,
    ) -> Result<Vec<PropertyPattern>, String> {
        entries(node, "patternProperties")
            .map(|(source, child)| Ok((self.pattern(source)?, self.check(child, base)?)))
            .collect()
    }

    fn array_group(
        &mut self,
        node: &'schema Value,
        base: &str,
        strict: bool,
    ) -> Result<Option<Check>, String> {
        let (prefix, rest) = array_members(node, self.draft, false);
        let prefix = self.checks(prefix, base)?;
        let rest = self.optional(
            rest.filter(|value| !matches!(value, Value::Bool(true))),
            base,
        )?;
        let contains = get(node, "contains");
        let unique = matches!(get(node, "uniqueItems"), Some(Value::Bool(true)));
        let min = number(node, "minItems");
        let max = number(node, "maxItems");
        let has_items = !prefix.is_empty() || rest.is_some();
        if contains.is_none() && !unique && has_items {
            let guard = if strict { Guard::Strict } else { Guard::Loose };
            return Ok(Some(list_check(
                guard,
                min.unwrap_or(0.0),
                max.unwrap_or(f64::INFINITY),
                prefix,
                rest,
            )));
        }
        let mut parts = Vec::new();
        if has_items {
            parts.push(items_check(prefix, rest));
        }
        parts.extend(array_limits(node));
        if let Some(contains) = contains {
            let (min, max) = contains_bounds(node, self.draft);
            parts.push(contains_check(self.check(contains, base)?, min, max));
        }
        Ok(array_guard(parts, strict))
    }

    fn array_tail(&self, node: &Value, strict: bool) -> Option<Check> {
        array_guard(array_limits(node).collect(), strict)
    }

    pub(crate) fn annotating(
        &mut self,
        node: &'schema Value,
        base: &str,
    ) -> Result<AnnotatingCheck, String> {
        let node = self
            .resolver
            .follow_link(node)
            .ok_or_else(|| "Unresolved schema link".to_owned())?;
        match node {
            Value::Bool(true) => return Ok(ANNOTATING_TRUE),
            Value::Bool(false) => return Ok(ANNOTATING_FALSE),
            _ if !is_schema_object(node) => return Err(invalid_schema(node)),
            _ => {}
        }
        let key = identity(node);
        if let Some(slot) = self
            .slots
            .annotations
            .get(&key)
            .or_else(|| self.compiled?.annotations.get(&key))
        {
            return Ok(slot
                .get()
                .cloned()
                .unwrap_or_else(|| indirect_annotating(slot)));
        }
        let slot = Arc::new(OnceLock::new());
        self.slots.annotations.insert(key, Arc::clone(&slot));
        let base = self.resolver.base_for(node, base);
        let result = self.build_annotating(node, &base);
        if let Ok(check) = &result {
            let _ = slot.set(check.clone());
        } else {
            self.slots.annotations.remove(&key);
        }
        result
    }

    fn build_annotating(
        &mut self,
        node: &'schema Value,
        base: &str,
    ) -> Result<AnnotatingCheck, String> {
        self.annotation_body(node, base, true)
    }

    pub(crate) fn annotation_body(
        &mut self,
        node: &'schema Value,
        base: &str,
        include_unevaluated: bool,
    ) -> Result<AnnotatingCheck, String> {
        let plain = self.plain(node, base, true)?;
        let mut parts = Vec::new();
        if ["properties", "patternProperties", "additionalProperties"]
            .into_iter()
            .any(|key| get(node, key).is_some())
        {
            let properties = entries(node, "properties")
                .map(|(key, child)| Ok((key.clone(), self.check(child, base)?)))
                .collect::<Result<Vec<_>, String>>()?;
            let patterns = self.patterns(node, base)?;
            let additional = self.optional(get(node, "additionalProperties"), base)?;
            parts.push(annotate_object(properties, patterns, additional));
        }
        if ["prefixItems", "items", "contains"]
            .into_iter()
            .any(|key| get(node, key).is_some())
        {
            let (prefix, rest) = array_members(node, self.draft, true);
            let (min, max) = contains_bounds(node, self.draft);
            parts.push(annotate_array(
                self.checks(prefix, base)?,
                self.optional(rest, base)?,
                self.optional(get(node, "contains"), base)?,
                min,
                max,
            ));
        }
        if let Some(branches) = array(node, "allOf") {
            parts.extend(self.annotating_branches(branches, base)?);
        }
        for (key, exactly_one) in [("anyOf", false), ("oneOf", true)] {
            if let Some(branches) = array(node, key) {
                parts.push(annotate_any(
                    self.annotating_branches(branches, base)?,
                    exactly_one,
                ));
            }
        }
        if let Some(condition) = get(node, "if") {
            let then = get(node, "then")
                .map(|s| self.annotating(s, base))
                .transpose()?;
            let otherwise = get(node, "else")
                .map(|s| self.annotating(s, base))
                .transpose()?;
            parts.push(annotate_if(
                self.annotating(condition, base)?,
                then,
                otherwise,
            ));
        }
        if let Some(reference) = keyword(node, "$ref") {
            let target = self.resolver.resolve(reference, base)?;
            parts.push(self.resolved_annotating(target, base)?);
        }
        if let Some(reference) = keyword(node, "$dynamicRef") {
            parts.push(self.annotating_dynamic_ref(reference, base)?);
        }
        for (key, child) in entries(node, "dependentSchemas") {
            parts.push(annotate_dependent(
                key.clone(),
                self.annotating(child, base)?,
            ));
        }
        if include_unevaluated && let Some(child) = get(node, "unevaluatedProperties") {
            parts.push(unevaluated_properties(self.check(child, base)?));
        }
        if include_unevaluated && let Some(child) = get(node, "unevaluatedItems") {
            parts.push(unevaluated_items(self.check(child, base)?));
        }

        let all = if parts.is_empty() {
            ignore_annotations(plain)
        } else {
            annotate_all(plain, parts)
        };
        let own = if include_unevaluated && has_unevaluated(node) {
            isolate_annotations(all)
        } else {
            all
        };
        Ok(
            if include_unevaluated
                && self.slots.tracks_scope
                && self.resolver.is_resource(node, base)
            {
                self.slots.scoped_uris.insert(base.to_owned());
                scoped_annotating(base.to_owned(), own)
            } else {
                own
            },
        )
    }

    fn annotating_branches(
        &mut self,
        branches: &'schema [Value],
        base: &str,
    ) -> Result<Vec<AnnotatingCheck>, String> {
        branches
            .iter()
            .map(|node| self.annotating(node, base))
            .collect()
    }

    fn resolved_annotating(
        &mut self,
        target: Resolved<'schema>,
        base: &str,
    ) -> Result<AnnotatingCheck, String> {
        let check = self.annotating(borrowed(target.node)?, &target.base)?;
        Ok(if self.slots.tracks_scope && target.base != base {
            self.slots.scoped_uris.insert(target.base.clone());
            scoped_annotating(target.base, check)
        } else {
            check
        })
    }

    fn annotating_dynamic_ref(
        &mut self,
        reference: &str,
        base: &str,
    ) -> Result<AnnotatingCheck, String> {
        let (target, name) = self.bookended(reference, base)?;
        let Some(name) = name else {
            return self.resolved_annotating(target, base);
        };
        let fallback = self.annotating(borrowed(target.node)?, &target.base)?;
        let targets = Arc::downgrade(
            if let Some(targets) = self
                .compiled
                .and_then(|compiled| compiled.dynamic_annotations.get(&name))
            {
                targets
            } else {
                self.slots.dynamic_annotations.entry(name).or_default()
            },
        );
        Ok(AnnotatingCheck::new(move |value, annotations, scope| {
            let target = targets
                .upgrade()
                .and_then(|targets| find_dynamic(&targets, scope));
            target
                .as_ref()
                .unwrap_or(&fallback)
                .run(value, annotations, scope)
        }))
    }

    pub(crate) fn finish_dynamic(&mut self) {
        let mut checks = HashMap::<String, DynamicChecks<Check>>::new();
        let mut annotations = HashMap::<String, DynamicChecks<AnnotatingCheck>>::new();
        loop {
            let mut changed = false;
            let anchors = self.resolver.dynamic_anchors().clone();
            for (uri, node) in anchors {
                let Some((doc, name)) = uri.split_once('#') else {
                    continue;
                };
                if !self.slots.scoped_uris.contains(doc)
                    && !self
                        .compiled
                        .is_some_and(|compiled| compiled.scoped_uris.contains(doc))
                {
                    continue;
                }
                let base = self.resolver.base_of(node).unwrap_or(doc).to_owned();
                if self
                    .slots
                    .dynamic_checks
                    .get(name)
                    .is_some_and(|slot| slot.get().is_none())
                {
                    let map = checks.entry(name.to_owned()).or_default();
                    if !map.contains_key(doc) {
                        let saved = self.slots.clone();
                        let result = self.check(node, &base);
                        if result.is_err() {
                            self.slots = saved;
                        }
                        map.insert(doc.to_owned(), result);
                        changed = true;
                    }
                }
                if self
                    .slots
                    .dynamic_annotations
                    .get(name)
                    .is_some_and(|slot| slot.get().is_none())
                {
                    let map = annotations.entry(name.to_owned()).or_default();
                    if !map.contains_key(doc) {
                        let saved = self.slots.clone();
                        let result = self.annotating(node, &base);
                        if result.is_err() {
                            self.slots = saved;
                        }
                        map.insert(doc.to_owned(), result);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for (name, slot) in &self.slots.dynamic_checks {
            let _ = slot.set(checks.remove(name).unwrap_or_default());
        }
        for (name, slot) in &self.slots.dynamic_annotations {
            let _ = slot.set(annotations.remove(name).unwrap_or_default());
        }
    }
}

pub(crate) fn get<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    node.own(key)
        .filter(|value| !matches!(value, Value::Undefined))
}

pub(crate) fn keyword<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    get(node, key)?.as_str()
}

pub(crate) fn array<'a>(node: &'a Value, key: &str) -> Option<&'a [Value]> {
    get(node, key)?.as_array()
}

pub(crate) fn entries<'a>(
    node: &'a Value,
    key: &str,
) -> impl Iterator<Item = (&'a String, &'a Value)> {
    get(node, key)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

pub(crate) fn number(node: &Value, key: &str) -> Option<f64> {
    match get(node, key)? {
        Value::Number(number) => Some(*number),
        _ => None,
    }
}

pub(crate) fn bound(value: &Value) -> Option<Bound> {
    match value {
        Value::Number(number) => Some(Bound::Number(*number)),
        Value::BigInt(number) => Some(Bound::BigInt(number.clone())),
        _ => None,
    }
}

fn number_group(node: &Value, mode: NumberMode) -> Option<Check> {
    let mut bounds = Bounds::default();
    let mut constrained = false;
    for (key, target) in [
        ("minimum", &mut bounds.min),
        ("maximum", &mut bounds.max),
        ("exclusiveMinimum", &mut bounds.exclusive_min),
        ("exclusiveMaximum", &mut bounds.exclusive_max),
    ] {
        if let Some(limit) = get(node, key).and_then(bound) {
            *target = limit;
            constrained = true;
        }
    }
    let divisor = get(node, "multipleOf").and_then(bound);
    (constrained || divisor.is_some()).then(|| number_check(mode, bounds, divisor))
}

pub(crate) fn contains_bounds(node: &Value, draft: Draft) -> (f64, f64) {
    if draft == Draft::Draft7 {
        (1.0, f64::INFINITY)
    } else {
        (
            number(node, "minContains").unwrap_or(1.0),
            number(node, "maxContains").unwrap_or(f64::INFINITY),
        )
    }
}

pub(crate) fn type_list(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| std::slice::from_ref(value))
}

fn array_limits(node: &Value) -> impl Iterator<Item = Check> + use<> {
    let min = number(node, "minItems");
    let max = number(node, "maxItems");
    (min.is_some() || max.is_some())
        .then(|| length_check(min.unwrap_or(0.0), max.unwrap_or(f64::INFINITY)))
        .into_iter()
        .chain(
            matches!(get(node, "uniqueItems"), Some(Value::Bool(true)))
                .then(|| Check::new(|value, _| unique_check(value).unwrap_or(false))),
        )
}

fn array_guard(parts: Vec<Check>, strict: bool) -> Option<Check> {
    if parts.is_empty() {
        strict.then_some(IS_ARRAY)
    } else {
        Some(guard_array(and(parts), strict))
    }
}

pub(crate) fn array_members(
    node: &Value,
    draft: Draft,
    annotating: bool,
) -> (&[Value], Option<&Value>) {
    let modern_prefix = (draft != Draft::Draft7)
        .then(|| array(node, "prefixItems"))
        .flatten();
    if let Some(legacy_prefix) = array(node, "items") {
        (
            if annotating {
                modern_prefix.unwrap_or(legacy_prefix)
            } else {
                legacy_prefix
            },
            get(node, "additionalItems"),
        )
    } else {
        (modern_prefix.unwrap_or_default(), get(node, "items"))
    }
}

fn dependency_keys(list: &[Value]) -> Vec<String> {
    list.iter()
        .filter_map(|key| key.js_string().ok().map(Cow::into_owned))
        .collect()
}

fn required_keys(list: &[Value]) -> Vec<String> {
    list.iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn has_unevaluated(node: &Value) -> bool {
    get(node, "unevaluatedProperties").is_some() || get(node, "unevaluatedItems").is_some()
}

fn borrowed(node: Cow<'_, Value>) -> Result<&Value, String> {
    match node {
        Cow::Borrowed(node) => Ok(node),
        Cow::Owned(node) => Err(invalid_schema(&node)),
    }
}

fn invalid_schema(node: &Value) -> String {
    format!(
        "A schema must be an object or a boolean, got {}",
        node.json_string()
    )
}

fn identity(node: &Value) -> usize {
    node.identity()
}

fn find_dynamic<T: Clone>(targets: &OnceLock<DynamicChecks<T>>, scope: &Scope) -> Option<T> {
    let targets = targets.get()?;
    match scope.uris().iter().find_map(|uri| targets.get(uri))? {
        Ok(check) => Some(check.clone()),
        Err(error) => panic!("{error}"),
    }
}

pub(crate) const NEUTRAL_KEYWORDS: &[&str] = &[
    "$schema",
    "$comment",
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$defs",
    "definitions",
    "contentEncoding",
    "contentMediaType",
    "minContains",
    "maxContains",
    "$vocabulary",
];

fn bare_type(node: &Value) -> Option<Check> {
    if node.as_object().is_some_and(|props| {
        props
            .keys()
            .any(|key| key != "type" && !NEUTRAL_KEYWORDS.contains(&key.as_str()))
    }) {
        return None;
    }
    match get(node, "type") {
        None => Some(ALWAYS),
        Some(value) => value
            .as_str()
            .filter(|name| type_bit(name) != 0)
            .map(|name| type_check([name])),
    }
}

fn const_union(branches: &[Value], exactly_one: bool) -> Option<Vec<Value>> {
    let mut values = Vec::new();
    for branch in branches {
        let object = branch.as_object()?;
        let constant = object.get("const")?;
        if !primitive(constant)
            || object
                .keys()
                .any(|key| key != "const" && !NEUTRAL_KEYWORDS.contains(&key.as_str()))
            || (exactly_one && values.iter().any(|value| equal(value, constant)))
        {
            return None;
        }
        values.push(constant.clone());
    }
    Some(values)
}

fn primitive(value: &Value) -> bool {
    matches!(
        value,
        Value::Undefined
            | Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::BigInt(_)
    )
}

pub(crate) fn tags(
    branches: &[Cow<'_, Value>],
    require_object_tag: bool,
) -> Option<(String, Vec<Value>)> {
    if require_object_tag && branches.len() < 2 {
        return None;
    }
    entries(branches.first()?, "properties").find_map(|(key, _)| {
        let mut tags = Vec::new();
        for branch in branches {
            if require_object_tag
                && (keyword(branch, "type") != Some("object")
                    || !array(branch, "required")?
                        .iter()
                        .any(|name| name.as_str() == Some(key)))
            {
                return None;
            }
            let tag = get(branch, "properties")?.own(key)?.own("const")?;
            if !primitive(tag)
                || matches!(tag, Value::Undefined)
                || tags.iter().any(|other| equal(tag, other))
            {
                return None;
            }
            tags.push(tag.clone());
        }
        Some((key.clone(), tags))
    })
}
