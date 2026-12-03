use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{Map, Number, Value};

use super::json_parse::parse_tool_call_arguments;

#[derive(Default)]
pub(crate) struct ToolCallArgumentsStream {
    text: String,
    parser: StreamingJsonParser,
    shown: Option<Arc<Node>>,
    emitted: bool,
    last: Option<Value>,
    projection_credit: usize,
}

impl ToolCallArgumentsStream {
    fn projection_allowed(&mut self, delta: &str) -> bool {
        self.projection_credit = self
            .projection_credit
            .saturating_add(delta.len().saturating_mul(8).saturating_add(256));
        let cost = self.text.len();
        if self.emitted && self.projection_credit < cost {
            return false;
        }
        self.projection_credit = self.projection_credit.saturating_sub(cost);
        true
    }

    pub(crate) fn append(&mut self, delta: &str) -> Value {
        self.text.push_str(delta);
        self.parser.append(delta);
        if !self.projection_allowed(delta) {
            return self.last.clone().unwrap_or_else(empty_arguments);
        }
        self.partial()
    }

    pub(crate) fn append_changed(&mut self, delta: &str) -> Option<Value> {
        self.text.push_str(delta);
        self.parser.append(delta);
        if !self.projection_allowed(delta) {
            return None;
        }
        self.refreshed()
    }

    pub(crate) fn append_to(&mut self, delta: &str, arguments: &mut Value) {
        if let Some(value) = self.append_changed(delta) {
            *arguments = value;
        }
    }

    pub(crate) fn replace(&mut self, text: &str) -> (Value, Option<String>) {
        let (changed, delta) = self.replace_changed(text);
        if let Some(value) = changed {
            self.last = Some(value);
        }
        (self.last.clone().unwrap_or_else(empty_arguments), delta)
    }

    pub(crate) fn replace_changed(&mut self, text: &str) -> (Option<Value>, Option<String>) {
        if let Some(delta) = text.strip_prefix(&self.text) {
            if delta.is_empty() {
                return (self.refreshed(), None);
            }
            return (self.append_changed(delta), Some(delta.into()));
        }
        *self = Self::default();
        (self.append_changed(text), None)
    }

    fn partial(&mut self) -> Value {
        if let Some(value) = self.refreshed() {
            self.last = Some(value);
        }
        self.last.clone().unwrap_or_else(empty_arguments)
    }

    fn refreshed(&mut self) -> Option<Value> {
        let snapshot = self.parser.snapshot();
        let unchanged = match (&self.shown, &snapshot) {
            (Some(shown), Some(current)) => Arc::ptr_eq(shown, current),
            (None, None) => true,
            _ => false,
        };
        if unchanged && self.emitted {
            return None;
        }
        self.emitted = true;
        self.shown = snapshot.clone();
        Some(
            snapshot
                .as_deref()
                .and_then(Node::object_value)
                .unwrap_or_else(empty_arguments),
        )
    }

    pub(crate) fn finish(&self) -> (Value, Option<String>) {
        parse_tool_call_arguments(&self.text)
    }
}

#[derive(Default)]
pub struct ToolCallArgumentsPreview {
    parser: StreamingJsonParser,
    bytes_seen: usize,
    projection_credit: usize,
    projection_current: bool,
}

impl ToolCallArgumentsPreview {
    /// Append to the argument preview owned by the caller. Use the same preview for each delta.
    pub fn append_to(&mut self, delta: &str, preview: &mut Value) {
        if self.projection_current && self.parser.done {
            return;
        }
        let previous_units = self
            .parser
            .string
            .as_ref()
            .map_or(0, |string| string.units.len());
        self.bytes_seen = self.bytes_seen.saturating_add(delta.len());
        let stayed_in_string = self.parser.append(delta);
        self.projection_credit = self
            .projection_credit
            .saturating_add(delta.len().saturating_mul(8).saturating_add(256));

        if self.projection_current
            && stayed_in_string
            && let Some(string) = &self.parser.string
            && let Some(text) = self.parser.projected_string(preview, string)
        {
            let mut start = previous_units;
            if start > 0
                && (0xd800..=0xdbff).contains(&string.units[start - 1])
                && string
                    .units
                    .get(start)
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
            {
                text.pop();
                start -= 1;
            }
            text.push_str(&String::from_utf16_lossy(&string.units[start..]));
            return;
        }

        let cost = self.bytes_seen;
        self.projection_current = self.projection_credit >= cost;
        if self.projection_current {
            self.projection_credit -= cost;
            *preview = self
                .parser
                .snapshot_object_value()
                .unwrap_or_else(empty_arguments);
        }
    }
}

#[derive(Clone)]
enum Slot {
    Root,
    Member(String),
    Element,
}

#[derive(PartialEq)]
enum Phase {
    Key,
    Colon,
    Value,
    Comma,
}

struct Frame {
    value: Node,
    slot: Option<Slot>,
    phase: Phase,
    key: Option<String>,
    path: Option<Vec<PathSegment>>,
    reports_inside: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonChange {
    Set {
        path: Vec<PathSegment>,
        value: Value,
    },
    Append {
        path: Vec<PathSegment>,
        text: String,
    },
}

enum OpenChange {
    Set(Vec<PathSegment>, Value),
    SetText(Vec<PathSegment>, Vec<u16>),
    Append(Vec<PathSegment>, Vec<u16>),
}

const MAX_REPORTED_DEPTH: usize = 32;

#[derive(Default)]
struct OpenString {
    units: Vec<u16>,
    escape: String,
    key: bool,
    slot: Option<Slot>,
    path: Option<Vec<PathSegment>>,
    change: Option<usize>,
    delta: Vec<u16>,
    held_high: Option<u16>,
}

#[derive(Default)]
pub struct StreamingJsonParser {
    frames: Vec<Frame>,
    root: Option<Arc<Node>>,
    string: Option<OpenString>,
    scalar: String,
    scalar_slot: Option<Slot>,
    done: bool,
    path_cost: usize,
    credit: usize,
    dirty: bool,
    cache: Option<Arc<Node>>,
    changes: Vec<OpenChange>,
}

const CREDIT_PER_APPEND: usize = 256;
const CREDIT_PER_CHARACTER: usize = 8;
const MAX_PENDING_SCALAR_LENGTH: usize = 64;
const MAX_VALUE_DEPTH: usize = 128;

impl StreamingJsonParser {
    pub fn append_changes(&mut self, text: &str) -> Vec<JsonChange> {
        self.append(text);
        self.changes
            .iter()
            .map(|change| match change {
                OpenChange::Set(path, value) => JsonChange::Set {
                    path: path.clone(),
                    value: value.clone(),
                },
                OpenChange::SetText(path, units) => JsonChange::Set {
                    path: path.clone(),
                    value: Value::String(String::from_utf16_lossy(units)),
                },
                OpenChange::Append(path, units) => JsonChange::Append {
                    path: path.clone(),
                    text: String::from_utf16_lossy(units),
                },
            })
            .collect()
    }

    fn reported_path(&self, slot: Option<&Slot>) -> Option<Vec<PathSegment>> {
        let slot = slot?;
        if matches!(slot, Slot::Root) {
            return Some(Vec::new());
        }
        let frame = self.frames.last()?;
        if !frame.reports_inside {
            return None;
        }
        let mut path = frame.path.clone()?;
        path.push(match slot {
            Slot::Member(key) => PathSegment::Key(key.clone()),
            _ => PathSegment::Index(frame.value.array_len().unwrap_or(0)),
        });
        Some(path)
    }

    fn flush_delta(&mut self, ending: bool) {
        let Some(string) = &mut self.string else {
            return;
        };
        if ending && let Some(high) = string.held_high.take() {
            let _ = high;
            string.delta.push(0xFFFD);
        }
        if string.delta.is_empty() {
            return;
        }
        let delta = std::mem::take(&mut string.delta);
        let Some(path) = string.path.clone() else {
            string.held_high = None;
            return;
        };
        let mut text = Vec::with_capacity(delta.len());
        for unit in delta {
            if let Some(high) = string.held_high.take() {
                if (0xDC00..=0xDFFF).contains(&unit) {
                    text.push(high);
                    text.push(unit);
                    continue;
                }
                text.push(0xFFFD);
            }
            if (0xD800..=0xDBFF).contains(&unit) {
                string.held_high = Some(unit);
            } else {
                text.push(unit);
            }
        }
        if text.is_empty() {
            return;
        }
        let newest = self.changes.len().checked_sub(1);
        if let Some(index) = string.change.filter(|index| Some(*index) == newest) {
            match &mut self.changes[index] {
                OpenChange::SetText(_, units) | OpenChange::Append(_, units) => {
                    units.extend(text);
                }
                OpenChange::Set(..) => {}
            }
            return;
        }
        self.changes.push(OpenChange::Append(path, text));
        string.change = Some(self.changes.len() - 1);
    }

    pub(crate) fn append(&mut self, text: &str) -> bool {
        self.changes.clear();
        if let Some(string) = &mut self.string {
            string.change = None;
        }
        self.credit = self
            .credit
            .saturating_add(CREDIT_PER_APPEND + CREDIT_PER_CHARACTER * text.len());
        self.dirty = true;
        let mut stayed_in_string = self.string.is_some();
        for ch in text.chars() {
            if self.done {
                break;
            }
            if self.string.is_some() {
                self.read_string(ch);
                stayed_in_string &= self.string.is_some();
                continue;
            }

            if !self.scalar.is_empty() {
                if !matches!(
                    ch,
                    ' ' | '\n' | '\r' | '\t' | ',' | ':' | '{' | '}' | '[' | ']' | '"'
                ) {
                    self.scalar.push(ch);
                    continue;
                }
                let slot = self.scalar_slot.take();
                if let Some(value) = scalar_value(&self.scalar, false) {
                    if let Some(path) = self.reported_path(slot.as_ref()) {
                        self.changes.push(OpenChange::Set(path, value.clone()));
                    }
                    self.place(slot, Arc::new(Node::Leaf(Box::new(value))));
                }
                self.scalar.clear();
                self.value_ended();
                if self.done {
                    break;
                }
            }

            match ch {
                ' ' | '\t' | '\n' | '\r' => {}
                '"' => {
                    let key = self.frames.last().is_some_and(|frame| {
                        frame.value.is_object() && matches!(frame.phase, Phase::Key | Phase::Comma)
                    });
                    let slot = if key { None } else { self.value_slot() };
                    let path = self.reported_path(slot.as_ref());
                    let mut change = None;
                    if let Some(path) = &path {
                        self.changes
                            .push(OpenChange::SetText(path.clone(), Vec::new()));
                        change = Some(self.changes.len() - 1);
                    }
                    self.string = Some(OpenString {
                        key,
                        slot,
                        path,
                        change,
                        ..OpenString::default()
                    });
                }
                '{' | '[' => {
                    let slot = self.value_slot();
                    let path = self.reported_path(slot.as_ref());
                    let (value, phase) = if ch == '{' {
                        (Node::Object(Box::default()), Phase::Key)
                    } else {
                        (Node::Array(Vec::new()), Phase::Value)
                    };
                    if let Some(path) = &path {
                        self.changes.push(OpenChange::Set(
                            path.clone(),
                            if ch == '{' {
                                Value::Object(Map::new())
                            } else {
                                Value::Array(Vec::new())
                            },
                        ));
                    }
                    let reports_inside = path
                        .as_ref()
                        .is_some_and(|path| path.len() < MAX_REPORTED_DEPTH);
                    self.path_cost += 1;
                    self.frames.push(Frame {
                        value,
                        phase,
                        slot,
                        key: None,
                        path,
                        reports_inside,
                    });
                }
                '}' | ']' => {
                    if let Some(frame) = self.frames.pop() {
                        self.path_cost -= frame.value.len() + 1;
                        let node = Arc::new(frame.value);
                        if let (Some(path), false) = (frame.path, frame.reports_inside)
                            && let Some(value) = node.build_value(MAX_VALUE_DEPTH)
                        {
                            self.changes.push(OpenChange::Set(path, value));
                        }
                        self.place(frame.slot, node);
                        self.value_ended();
                    }
                }
                ':' => {
                    if let Some(frame) = self.frames.last_mut()
                        && frame.phase == Phase::Colon
                    {
                        frame.phase = Phase::Value;
                    }
                }
                ',' => {
                    if let Some(frame) = self.frames.last_mut() {
                        frame.phase = if frame.value.is_array() {
                            Phase::Value
                        } else {
                            Phase::Key
                        };
                    }
                }
                ch => {
                    self.scalar.push(ch);
                    self.scalar_slot = self.value_slot();
                }
            }
        }
        stayed_in_string
    }

    fn projected_string<'a>(
        &self,
        mut preview: &'a mut Value,
        string: &OpenString,
    ) -> Option<&'a mut String> {
        if self.frames.is_empty() || self.frames.len() > 32 {
            return None;
        }
        let parents = self.frames.iter();
        let children = self
            .frames
            .iter()
            .skip(1)
            .map(|frame| frame.slot.as_ref())
            .chain(std::iter::once(string.slot.as_ref()));
        for (frame, slot) in parents.zip(children) {
            preview = match slot? {
                Slot::Member(key) => preview.get_mut(key)?,
                Slot::Element => preview.get_mut(frame.value.array_len()?)?,
                Slot::Root => return None,
            };
        }
        match preview {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn snapshot_value(&mut self) -> Option<Value> {
        self.snapshot()
            .and_then(|shared| shared.value_within_depth())
    }

    pub(crate) fn snapshot_object_value(&mut self) -> Option<Value> {
        self.snapshot().and_then(|shared| shared.object_value())
    }

    pub(crate) fn snapshot(&mut self) -> Option<Arc<Node>> {
        if !self.dirty {
            return self.cache.clone();
        }
        let pending_cost =
            usize::from(self.string.is_some() || self.scalar.len() <= MAX_PENDING_SCALAR_LENGTH);
        if self.path_cost + pending_cost > self.credit {
            return self.cache.clone();
        }
        self.credit -= self.path_cost + pending_cost;
        self.dirty = false;
        self.cache = self.fresh_snapshot();
        self.cache.clone()
    }

    fn fresh_snapshot(&self) -> Option<Arc<Node>> {
        let mut pending = if let Some(string) = &self.string {
            string.slot.clone().map(|slot| {
                let text = Value::String(String::from_utf16_lossy(&string.units));
                (slot, Arc::new(Node::Leaf(Box::new(text))))
            })
        } else if self.scalar.len() <= MAX_PENDING_SCALAR_LENGTH {
            self.scalar_slot.clone().zip(
                scalar_value(&self.scalar, true).map(|value| Arc::new(Node::Leaf(Box::new(value)))),
            )
        } else {
            None
        };

        for frame in self.frames.iter().rev() {
            let value = frame.value.copy_with(pending.take());
            pending = frame.slot.clone().map(|slot| (slot, Arc::new(value)));
        }
        match pending {
            Some((Slot::Root, value)) => Some(value),
            _ => self.root.clone(),
        }
    }

    fn read_string(&mut self, ch: char) {
        let Some(string) = &mut self.string else {
            return;
        };
        if !string.escape.is_empty() && string.continue_escape(ch) {
            self.flush_delta(false);
            return;
        }
        match ch {
            '\\' => {
                string.escape.push('\\');
                self.flush_delta(false);
            }
            '"' => {
                self.flush_delta(true);
                let Some(string) = self.string.take() else {
                    return;
                };
                let text = String::from_utf16_lossy(&string.units);
                if string.key {
                    if let Some(frame) = self.frames.last_mut() {
                        frame.key = Some(text);
                        frame.phase = Phase::Colon;
                    }
                } else {
                    self.place(
                        string.slot,
                        Arc::new(Node::Leaf(Box::new(Value::String(text)))),
                    );
                    self.value_ended();
                }
            }
            ch => {
                string.push_units(ch.encode_utf16(&mut [0; 2]));
                self.flush_delta(false);
            }
        }
    }

    fn value_slot(&self) -> Option<Slot> {
        match self.frames.last() {
            None if self.root.is_none() => Some(Slot::Root),
            Some(frame) if frame.value.is_array() => Some(Slot::Element),
            Some(frame) if matches!(frame.phase, Phase::Value | Phase::Colon) => {
                frame.key.clone().map(Slot::Member)
            }
            _ => None,
        }
    }

    fn value_ended(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            frame.phase = Phase::Comma;
        } else {
            self.done = self.root.is_some();
        }
    }

    fn place(&mut self, slot: Option<Slot>, value: Arc<Node>) {
        match slot {
            Some(Slot::Root) => self.root = Some(value),
            Some(slot) => {
                if let Some(frame) = self.frames.last_mut() {
                    let before = frame.value.len();
                    place_in_frame(&mut frame.value, slot, value);
                    self.path_cost += frame.value.len() - before;
                }
            }
            None => {}
        }
    }
}

impl OpenString {
    fn push_units(&mut self, units: &[u16]) {
        self.units.extend_from_slice(units);
        self.delta.extend_from_slice(units);
    }

    fn continue_escape(&mut self, ch: char) -> bool {
        if self.escape.len() == 1 {
            let decoded = match ch {
                '"' | '\\' | '/' => Some(ch),
                'b' => Some('\u{0008}'),
                'f' => Some('\u{000c}'),
                'n' => Some('\n'),
                'r' => Some('\r'),
                't' => Some('\t'),
                'u' => {
                    self.escape.push('u');
                    return true;
                }
                _ => None,
            };
            if let Some(decoded) = decoded {
                self.push_units(&[decoded as u16]);
                self.escape.clear();
                return true;
            }
        } else if ch.is_ascii_hexdigit() {
            self.escape.push(ch);
            if self.escape.len() == 6 {
                if let Ok(code) = u16::from_str_radix(&self.escape[2..], 16) {
                    self.push_units(&[code]);
                }
                self.escape.clear();
            }
            return true;
        }

        let literal: Vec<u16> = self.escape.encode_utf16().collect();
        self.push_units(&literal);
        self.escape.clear();
        false
    }
}

fn place_in_frame(frame: &mut Node, slot: Slot, value: Arc<Node>) {
    match (slot, frame) {
        (Slot::Member(key), Node::Object(members)) => {
            members.insert(key, value);
        }
        (Slot::Element, Node::Array(elements)) => elements.push(value),
        _ => {}
    }
}

fn scalar_value(token: &str, partial: bool) -> Option<Value> {
    if token.is_empty() {
        return None;
    }
    for (literal, value) in [
        ("true", Value::Bool(true)),
        ("false", Value::Bool(false)),
        ("null", Value::Null),
    ] {
        if token == literal || (partial && literal.starts_with(token)) {
            return Some(value);
        }
    }
    let number = if partial {
        token
            .strip_suffix(
                ["e+", "E+", "e-", "E-"]
                    .into_iter()
                    .find(|suffix| token.ends_with(suffix))
                    .unwrap_or("~"),
            )
            .or_else(|| token.strip_suffix(['e', 'E']))
            .unwrap_or(token)
    } else {
        token
    };
    number.parse::<Number>().ok().map(Value::Number)
}

pub(crate) fn empty_arguments() -> Value {
    Value::Object(Map::new())
}

/// A parsed JSON tree whose finished children are shared between snapshots, so a snapshot copies only the open path.
/// Clone, drop and conversion walk the tree with an explicit stack, so nesting depth never grows the call stack.
#[derive(Clone)]
pub(crate) enum Node {
    Leaf(Box<Value>),
    Array(Vec<Arc<Node>>),
    Object(Box<IndexMap<String, Arc<Node>>>),
}

impl Node {
    fn is_array(&self) -> bool {
        matches!(self, Node::Array(_))
    }

    fn is_object(&self) -> bool {
        matches!(self, Node::Object(_))
    }

    fn array_len(&self) -> Option<usize> {
        match self {
            Node::Array(items) => Some(items.len()),
            _ => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Node::Array(items) => items.len(),
            Node::Object(members) => members.len(),
            Node::Leaf(_) => 0,
        }
    }

    fn copy_with(&self, child: Option<(Slot, Arc<Node>)>) -> Node {
        match (self, child) {
            (Node::Array(items), Some((Slot::Element, child))) => {
                let mut copy = Vec::with_capacity(items.len() + 1);
                copy.extend(items.iter().cloned());
                copy.push(child);
                Node::Array(copy)
            }
            (Node::Object(members), Some((Slot::Member(key), child))) => {
                let mut copy = IndexMap::with_capacity(members.len() + 1);
                copy.extend(
                    members
                        .iter()
                        .map(|(name, item)| (name.clone(), item.clone())),
                );
                copy.insert(key, child);
                Node::Object(Box::new(copy))
            }
            _ => self.clone(),
        }
    }

    pub(crate) fn object_value(&self) -> Option<Value> {
        match self {
            Node::Object(_) => self.value_within_depth(),
            _ => None,
        }
    }

    pub(crate) fn value_within_depth(&self) -> Option<Value> {
        self.build_value(MAX_VALUE_DEPTH)
    }

    fn build_value(&self, max_depth: usize) -> Option<Value> {
        enum Build<'a> {
            Items(std::slice::Iter<'a, Arc<Node>>, Vec<Value>),
            Members(
                indexmap::map::Iter<'a, String, Arc<Node>>,
                Map<String, Value>,
                Option<String>,
            ),
        }
        let mut stack: Vec<Build> = Vec::new();
        let mut next: Option<&Node> = Some(self);
        loop {
            let mut finished: Option<Value> = None;
            if let Some(source) = next.take() {
                match source {
                    Node::Leaf(value) => finished = Some(Value::clone(value)),
                    Node::Array(items) => {
                        if stack.len() >= max_depth {
                            return None;
                        }
                        stack.push(Build::Items(items.iter(), Vec::with_capacity(items.len())));
                    }
                    Node::Object(members) => {
                        if stack.len() >= max_depth {
                            return None;
                        }
                        stack.push(Build::Members(members.iter(), Map::new(), None));
                    }
                }
            }
            if finished.is_none() {
                match stack.last_mut() {
                    Some(Build::Items(iter, _)) => match iter.next() {
                        Some(item) => {
                            next = Some(item);
                            continue;
                        }
                        None => {
                            if let Some(Build::Items(_, out)) = stack.pop() {
                                finished = Some(Value::Array(out));
                            }
                        }
                    },
                    Some(Build::Members(iter, _, key)) => match iter.next() {
                        Some((name, item)) => {
                            *key = Some(name.clone());
                            next = Some(item);
                            continue;
                        }
                        None => {
                            if let Some(Build::Members(_, out, _)) = stack.pop() {
                                finished = Some(Value::Object(out));
                            }
                        }
                    },
                    None => return Some(Value::Null),
                }
            }
            let Some(value) = finished else {
                return Some(Value::Null);
            };
            match stack.last_mut() {
                None => return Some(value),
                Some(Build::Items(_, out)) => out.push(value),
                Some(Build::Members(_, out, key)) => {
                    if let Some(key) = key.take() {
                        out.insert(key, value);
                    }
                }
            }
        }
    }
}

fn take_children(node: &mut Node, out: &mut Vec<Arc<Node>>) {
    match node {
        Node::Array(items) => out.append(items),
        Node::Object(members) => out.extend(std::mem::take(&mut **members).into_values()),
        Node::Leaf(_) => {}
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let mut pending = Vec::new();
        take_children(self, &mut pending);
        while let Some(child) = pending.pop() {
            if let Ok(mut node) = Arc::try_unwrap(child) {
                take_children(&mut node, &mut pending);
            }
        }
    }
}
