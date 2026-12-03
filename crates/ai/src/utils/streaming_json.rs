use serde_json::{Map, Number, Value, json};

use super::json_parse::parse_tool_call_arguments;

#[derive(Default)]
pub(crate) struct ToolCallArgumentsStream {
    text: String,
    parser: StreamingJsonParser,
}

impl ToolCallArgumentsStream {
    pub(crate) fn append(&mut self, delta: &str) -> Value {
        self.text.push_str(delta);
        self.parser.append(delta);
        self.partial()
    }

    pub(crate) fn replace(&mut self, text: &str) -> (Value, Option<String>) {
        if let Some(delta) = text.strip_prefix(&self.text) {
            if delta.is_empty() {
                return (self.partial(), None);
            }
            return (self.append(delta), Some(delta.into()));
        }
        *self = Self::default();
        (self.append(text), None)
    }

    fn partial(&self) -> Value {
        self.parser
            .snapshot()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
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
                .snapshot()
                .filter(Value::is_object)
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
    value: Value,
    slot: Option<Slot>,
    phase: Phase,
    key: Option<String>,
}

#[derive(Default)]
struct OpenString {
    units: Vec<u16>,
    escape: String,
    key: bool,
    slot: Option<Slot>,
}

#[derive(Default)]
pub(crate) struct StreamingJsonParser {
    frames: Vec<Frame>,
    root: Option<Value>,
    string: Option<OpenString>,
    scalar: String,
    scalar_slot: Option<Slot>,
    done: bool,
}

impl StreamingJsonParser {
    pub(crate) fn append(&mut self, text: &str) -> bool {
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
                    self.place(slot, value);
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
                    self.string = Some(OpenString {
                        key,
                        slot,
                        ..OpenString::default()
                    });
                }
                '{' | '[' => {
                    let slot = self.value_slot();
                    let (value, phase) = if ch == '{' {
                        (json!({}), Phase::Key)
                    } else {
                        (json!([]), Phase::Value)
                    };
                    self.frames.push(Frame {
                        value,
                        phase,
                        slot,
                        key: None,
                    });
                }
                '}' | ']' => {
                    if let Some(frame) = self.frames.pop() {
                        self.place(frame.slot, frame.value);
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
                Slot::Element => preview.get_mut(frame.value.as_array()?.len())?,
                Slot::Root => return None,
            };
        }
        match preview {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn snapshot(&self) -> Option<Value> {
        let mut pending = if let Some(string) = &self.string {
            string
                .slot
                .clone()
                .map(|slot| (slot, Value::String(String::from_utf16_lossy(&string.units))))
        } else if self.scalar.len() <= 128 {
            self.scalar_slot
                .clone()
                .zip(scalar_value(&self.scalar, true))
        } else {
            None
        };

        for frame in self.frames.iter().rev() {
            let mut value = frame.value.clone();
            if let Some((slot, pending_value)) = pending.take() {
                place_in_frame(&mut value, slot, pending_value);
            }
            pending = frame.slot.clone().map(|slot| (slot, value));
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
            return;
        }
        match ch {
            '\\' => string.escape.push('\\'),
            '"' => {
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
                    self.place(string.slot, Value::String(text));
                    self.value_ended();
                }
            }
            ch => string.units.extend_from_slice(ch.encode_utf16(&mut [0; 2])),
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

    fn place(&mut self, slot: Option<Slot>, value: Value) {
        match slot {
            Some(Slot::Root) => self.root = Some(value),
            Some(slot) => {
                if let Some(frame) = self.frames.last_mut() {
                    place_in_frame(&mut frame.value, slot, value);
                }
            }
            None => {}
        }
    }
}

impl OpenString {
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
                self.units.push(decoded as u16);
                self.escape.clear();
                return true;
            }
        } else if ch.is_ascii_hexdigit() {
            self.escape.push(ch);
            if self.escape.len() == 6 {
                if let Ok(code) = u16::from_str_radix(&self.escape[2..], 16) {
                    self.units.push(code);
                }
                self.escape.clear();
            }
            return true;
        }

        self.units.extend(self.escape.encode_utf16());
        self.escape.clear();
        false
    }
}

fn place_in_frame(frame: &mut Value, slot: Slot, value: Value) {
    match (slot, frame) {
        (Slot::Member(key), Value::Object(members)) => {
            members.insert(key, value);
        }
        (Slot::Element, Value::Array(elements)) => elements.push(value),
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
