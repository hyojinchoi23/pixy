use serde_json::{Map, Number, Value, json};

use crate::utils::{
    json_parse::parse_streaming_json,
    streaming_json::{JsonChange, PathSegment, StreamingJsonParser, ToolCallArgumentsStream},
};

struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 = (self.0.wrapping_mul(1_103_515_245).wrapping_add(12345)) & 0x7fff_ffff;
        self.0 as f64 / 2_147_483_647.0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() * items.len() as f64).floor() as usize % items.len()]
    }
}

const STRING_PIECES: [&str; 17] = [
    "a", "b", "x y", " ", "\n", "\t", "\\", "\"", "/", "é", "😀", "\u{1}", "\u{1f}", "\u{2028}",
    "{", "]", ",",
];

fn random_string(rand: &mut Random) -> String {
    let length = (rand.next() * 6.0).floor() as usize;
    (0..length).map(|_| *rand.pick(&STRING_PIECES)).collect()
}

fn random_scalar(rand: &mut Random) -> Value {
    match (rand.next() * 10.0).floor() as usize {
        0 => Value::String(random_string(rand)),
        1 => json!((rand.next() * 2000.0).floor() as i64 - 1000),
        2 => Number::from_f64(rand.next() * 100.0).map_or(Value::Null, Value::Number),
        3 => json!(1e21),
        4 => json!(-5e-8),
        5 => json!(-0.0),
        6 => json!(0),
        7 => json!(true),
        8 => json!(false),
        _ => Value::Null,
    }
}

fn random_value(rand: &mut Random, depth: usize) -> Value {
    let roll = rand.next();
    if depth > 3 || roll < 0.3 {
        return random_scalar(rand);
    }
    if roll < 0.65 {
        let mut members = Map::new();
        for _ in 0..(rand.next() * 4.0).floor() as usize {
            let key = random_string(rand);
            members.insert(key, random_value(rand, depth + 1));
        }
        return Value::Object(members);
    }
    Value::Array(
        (0..(rand.next() * 4.0).floor() as usize)
            .map(|_| random_value(rand, depth + 1))
            .collect(),
    )
}

fn render(value: &Value, rand: &mut Random, spaced: bool) -> String {
    let space = |rand: &mut Random| {
        if spaced {
            (*rand.pick(&["", "", " ", "\n  ", "\t", "\r\n"])).to_owned()
        } else {
            String::new()
        }
    };
    match value {
        Value::Array(items) => {
            let mut text = format!("[{}", space(rand));
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    let (before, after) = (space(rand), space(rand));
                    text.push_str(&format!("{before},{after}"));
                }
                text.push_str(&render(item, rand, spaced));
            }
            text.push_str(&space(rand));
            text.push(']');
            text
        }
        Value::Object(members) => {
            let mut text = format!("{{{}", space(rand));
            for (index, (key, item)) in members.iter().enumerate() {
                if index > 0 {
                    let (before, after) = (space(rand), space(rand));
                    text.push_str(&format!("{before},{after}"));
                }
                let (before, after) = (space(rand), space(rand));
                text.push_str(&format!(
                    "{}{before}:{after}{}",
                    serde_json::to_string(key).unwrap_or_default(),
                    render(item, rand, spaced)
                ));
            }
            text.push_str(&space(rand));
            text.push('}');
            text
        }
        Value::Number(number)
            if number
                .as_f64()
                .is_some_and(|float| float == 0.0 && float.is_sign_negative()) =>
        {
            "-0".into()
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn random_documents(seed: u64, count: usize, spaced: bool) -> Vec<String> {
    let mut rand = Random(seed);
    (0..count)
        .map(|_| {
            let value = if rand.next() < 0.8 {
                let mut object = Map::new();
                object.insert("path".into(), Value::String(random_string(&mut rand)));
                object.insert("args".into(), random_value(&mut rand, 0));
                Value::Object(object)
            } else {
                random_value(&mut rand, 0)
            };
            render(&value, &mut rand, spaced)
        })
        .collect()
}

#[derive(Debug)]
struct Read {
    value: Value,
    complete: bool,
    end: usize,
}

fn skip_space(text: &[char], start: usize) -> usize {
    let mut index = start;
    while index < text.len() && " \t\n\r".contains(text[index]) {
        index += 1;
    }
    index
}

fn read_value(text: &[char], start: usize, pending: bool) -> Option<Read> {
    match text.get(start)? {
        '"' => Some(read_string(text, start)),
        '{' => Some(read_object(text, start, pending)),
        '[' => Some(read_array(text, start, pending)),
        _ => read_scalar(text, start, pending),
    }
}

fn simple_escape(ch: char) -> Option<char> {
    Some(match ch {
        '"' => '"',
        '\\' => '\\',
        '/' => '/',
        'b' => '\u{8}',
        'f' => '\u{c}',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        _ => return None,
    })
}

fn read_string(text: &[char], start: usize) -> Read {
    let mut value = String::new();
    let mut index = start + 1;
    while index < text.len() {
        let ch = text[index];
        if ch == '"' {
            return Read {
                value: Value::String(value),
                complete: true,
                end: index + 1,
            };
        }
        if ch != '\\' {
            value.push(ch);
            index += 1;
            continue;
        }
        let Some(&next) = text.get(index + 1) else {
            return Read {
                value: Value::String(value),
                complete: false,
                end: text.len(),
            };
        };
        if let Some(decoded) = simple_escape(next) {
            value.push(decoded);
            index += 2;
            continue;
        }
        if next == 'u' {
            let mut end = index + 2;
            while end < index + 6 && end < text.len() && text[end].is_ascii_hexdigit() {
                end += 1;
            }
            if end == index + 6 {
                let code =
                    u32::from_str_radix(&text[index + 2..end].iter().collect::<String>(), 16)
                        .unwrap_or(0xFFFD);
                value.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                index = end;
                continue;
            }
            if end == text.len() {
                return Read {
                    value: Value::String(value),
                    complete: false,
                    end,
                };
            }
            value.extend(&text[index..end]);
            index = end;
            continue;
        }
        value.push('\\');
        index += 1;
    }
    Read {
        value: Value::String(value),
        complete: false,
        end: text.len(),
    }
}

fn read_object(text: &[char], start: usize, pending: bool) -> Read {
    let mut members = Map::new();
    let partial = |members: Map<String, Value>| Read {
        value: Value::Object(members),
        complete: false,
        end: text.len(),
    };
    let mut index = skip_space(text, start + 1);
    if index >= text.len() {
        return partial(members);
    }
    if text[index] == '}' {
        return Read {
            value: Value::Object(members),
            complete: true,
            end: index + 1,
        };
    }
    loop {
        assert!(text[index] == '"', "reference reads valid JSON only");
        let key = read_string(text, index);
        if !key.complete {
            return partial(members);
        }
        index = skip_space(text, key.end);
        if index >= text.len() {
            return partial(members);
        }
        index = skip_space(text, index + 1);
        let Some(member) = read_value(text, index, pending) else {
            return partial(members);
        };
        let Value::String(name) = key.value else {
            unreachable!()
        };
        members.insert(name, member.value);
        if !member.complete {
            return partial(members);
        }
        index = skip_space(text, member.end);
        if index >= text.len() {
            return partial(members);
        }
        if text[index] == '}' {
            return Read {
                value: Value::Object(members),
                complete: true,
                end: index + 1,
            };
        }
        index = skip_space(text, index + 1);
        if index >= text.len() {
            return partial(members);
        }
    }
}

fn read_array(text: &[char], start: usize, pending: bool) -> Read {
    let mut elements = Vec::new();
    let mut index = skip_space(text, start + 1);
    if index >= text.len() {
        return Read {
            value: Value::Array(elements),
            complete: false,
            end: text.len(),
        };
    }
    if text[index] == ']' {
        return Read {
            value: Value::Array(elements),
            complete: true,
            end: index + 1,
        };
    }
    loop {
        let Some(element) = read_value(text, index, pending) else {
            return Read {
                value: Value::Array(elements),
                complete: false,
                end: text.len(),
            };
        };
        elements.push(element.value);
        if !element.complete {
            return Read {
                value: Value::Array(elements),
                complete: false,
                end: text.len(),
            };
        }
        index = skip_space(text, element.end);
        if index >= text.len() {
            return Read {
                value: Value::Array(elements),
                complete: false,
                end: text.len(),
            };
        }
        if text[index] == ']' {
            return Read {
                value: Value::Array(elements),
                complete: true,
                end: index + 1,
            };
        }
        index = skip_space(text, index + 1);
        if index >= text.len() {
            return Read {
                value: Value::Array(elements),
                complete: false,
                end: text.len(),
            };
        }
    }
}

fn is_number(token: &str) -> bool {
    let bytes = token.as_bytes();
    let mut index = 0;
    if bytes.get(index) == Some(&b'-') {
        index += 1;
    }
    match bytes.get(index) {
        Some(b'0') => index += 1,
        Some(b'1'..=b'9') => {
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
        }
        _ => return false,
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let digits = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == digits {
            return false;
        }
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let digits = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == digits {
            return false;
        }
    }
    index == bytes.len()
}

fn number_value(token: &str) -> Option<Value> {
    token.parse::<Number>().ok().map(Value::Number)
}

fn read_scalar(text: &[char], start: usize, pending: bool) -> Option<Read> {
    let mut end = start;
    while end < text.len() && !" \t\n\r,:{}[]\"".contains(text[end]) {
        end += 1;
    }
    let token: String = text[start..end].iter().collect();
    if end < text.len() {
        let value = serde_json::from_str::<Value>(&token).ok()?;
        return Some(Read {
            value,
            complete: true,
            end,
        });
    }
    if !pending {
        return None;
    }
    for (literal, value) in [
        ("true", json!(true)),
        ("false", json!(false)),
        ("null", Value::Null),
    ] {
        if literal.starts_with(&token) {
            return Some(Read {
                value,
                complete: false,
                end,
            });
        }
    }
    if is_number(&token) {
        return number_value(&token).map(|value| Read {
            value,
            complete: false,
            end,
        });
    }
    let trimmed = token.trim_end_matches(['+', '-']);
    let mantissa = trimmed.strip_suffix(['e', 'E'])?;
    if trimmed.len() == token.len() && !token.ends_with(['e', 'E']) {
        return None;
    }
    if !is_number(mantissa) {
        return None;
    }
    number_value(mantissa).map(|value| Read {
        value,
        complete: false,
        end,
    })
}

fn reference_snapshot(text: &str, pending: bool) -> Option<Value> {
    let chars: Vec<char> = text.chars().collect();
    read_value(&chars, skip_space(&chars, 0), pending).map(|read| read.value)
}

fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.keys().zip(right.keys()).all(|(a, b)| a == b)
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| same(value, other)))
        }
        _ => left == right,
    }
}

fn same_option(left: &Option<Value>, right: &Option<Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => same(left, right),
        (None, None) => true,
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum Chunk {
    Fixed(usize),
    Random,
}

const CHUNKS: [Chunk; 5] = [
    Chunk::Fixed(1),
    Chunk::Fixed(2),
    Chunk::Fixed(3),
    Chunk::Fixed(7),
    Chunk::Random,
];

fn read32(text: &str) -> u64 {
    let mut hash: i32 = 7;
    for unit in text.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    u64::from(hash.unsigned_abs()) + 1
}

fn chunk_len(chunk: Chunk, rand: &mut Random) -> usize {
    match chunk {
        Chunk::Fixed(size) => size,
        Chunk::Random => 1 + (rand.next() * 12.0).floor() as usize,
    }
}

struct Step {
    read: String,
    snapshot: Option<Value>,
}

fn stream(text: &str, chunk: Chunk) -> Vec<Step> {
    let chars: Vec<char> = text.chars().collect();
    let mut rand = Random(read32(text));
    let mut parser = StreamingJsonParser::default();
    let mut steps = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let size = chunk_len(chunk, &mut rand);
        let end = (index + size).min(chars.len());
        parser.append(&chars[index..end].iter().collect::<String>());
        index = end;
        steps.push(Step {
            read: chars[..index].iter().collect(),
            snapshot: parser.snapshot_value(),
        });
    }
    steps
}

fn final_snapshot(text: &str, size: usize) -> Option<Value> {
    stream(text, Chunk::Fixed(size))
        .pop()
        .and_then(|step| step.snapshot)
}

#[test]
fn matches_the_reference_after_every_piece_at_every_chunk_size_with_insignificant_whitespace() {
    for text in random_documents(1, 250, true) {
        for chunk in CHUNKS {
            for step in stream(&text, chunk) {
                let expected = reference_snapshot(&step.read, true);
                assert!(
                    same_option(&step.snapshot, &expected),
                    "{:?}: {:?} != {:?}",
                    step.read,
                    step.snapshot,
                    expected
                );
            }
        }
    }
}

#[test]
fn matches_today_s_parse_streaming_json_at_every_prefix_of_compact_documents() {
    for text in random_documents(2, 400, false) {
        for step in stream(&text, Chunk::Fixed(1)) {
            if step.read.ends_with(char::is_whitespace) {
                continue;
            }
            let expected = parse_streaming_json(&step.read);
            if step.snapshot == Some(Value::Null) && "null".starts_with(&step.read) {
                continue;
            }
            let shown = step.snapshot.unwrap_or_else(|| json!({}));
            assert!(
                same(&shown, &expected),
                "{:?}: {shown:?} != {expected:?}",
                step.read
            );
        }
    }
}

#[test]
fn reads_complete_documents_exactly_like_json_parse() {
    for text in random_documents(3, 300, true)
        .into_iter()
        .chain(random_documents(4, 300, false))
    {
        let expected: Value = serde_json::from_str(&text).expect("valid");
        for chunk in CHUNKS {
            let size = match chunk {
                Chunk::Fixed(size) => size,
                Chunk::Random => 5,
            };
            let shown = final_snapshot(&text, size);
            assert!(same_option(&shown, &Some(expected.clone())), "{text}");
        }
    }
}

#[test]
fn never_changes_a_snapshot_once_it_is_returned() {
    for text in random_documents(5, 150, true) {
        let mut parser = StreamingJsonParser::default();
        let mut rand = Random(read32(&text));
        let chars: Vec<char> = text.chars().collect();
        let mut kept = Vec::new();
        let mut index = 0;
        while index < chars.len() {
            let end = (index + chunk_len(Chunk::Random, &mut rand)).min(chars.len());
            parser.append(&chars[index..end].iter().collect::<String>());
            index = end;
            let snapshot = parser.snapshot();
            let copy = snapshot.as_ref().and_then(|node| node.value_within_depth());
            kept.push((snapshot, copy));
        }
        for (snapshot, copy) in kept {
            let now = snapshot.as_ref().and_then(|node| node.value_within_depth());
            assert_eq!(now, copy);
        }
    }
}

#[test]
fn repairs_raw_control_characters_and_invalid_escapes_like_parse_streaming_json_and_shows_them_while_streaming()
 {
    let mut rand = Random(6);
    let malformed = [
        "\n", "\t", "\u{0}", "\\d", "\\x41", "\\u12", "\\uZZZZ", "\\u00e9", "\\\\", "\\q", "a",
        " ", "é",
    ];
    for round in 0..300 {
        let mut content = String::new();
        for _ in 0..6 {
            content.push_str(rand.pick(&malformed));
        }
        let text = format!("{{\"path\":\"p\",\"content\":\"{content}\",\"n\":{round}}}");
        assert!(
            same_option(
                &final_snapshot(&text, 1),
                &Some(parse_streaming_json(&text))
            ),
            "{text:?}"
        );
        for step in stream(&text, Chunk::Fixed(1)) {
            let expected = reference_snapshot(&step.read, true);
            assert!(
                same_option(&step.snapshot, &expected),
                "{:?}: {:?} != {:?}",
                step.read,
                step.snapshot,
                expected
            );
        }
    }
}

#[derive(Default)]
struct Mirror {
    value: Option<Value>,
}

impl Mirror {
    fn slot<'a>(root: &'a mut Option<Value>, path: &[PathSegment]) -> &'a mut Value {
        let mut current = root.get_or_insert(Value::Null);
        for segment in path {
            current = match segment {
                PathSegment::Key(key) => current.get_mut(key.as_str()).expect("object member"),
                PathSegment::Index(index) => current.get_mut(*index).expect("array element"),
            };
        }
        current
    }

    fn apply(&mut self, changes: &[JsonChange]) {
        for change in changes {
            match change {
                JsonChange::Set { path, value } => match path.split_last() {
                    None => self.value = Some(value.clone()),
                    Some((last, parents)) => {
                        let parent = Self::slot(&mut self.value, parents);
                        match (last, parent) {
                            (PathSegment::Key(key), Value::Object(members)) => {
                                members.insert(key.clone(), value.clone());
                            }
                            (PathSegment::Index(index), Value::Array(items)) => {
                                if *index == items.len() {
                                    items.push(value.clone());
                                } else {
                                    items[*index] = value.clone();
                                }
                            }
                            _ => panic!("bad set target"),
                        }
                    }
                },
                JsonChange::Append { path, text } => {
                    if let Value::String(current) = Self::slot(&mut self.value, path) {
                        current.push_str(text);
                    } else {
                        panic!("append to a non-string");
                    }
                }
            }
        }
    }
}

fn mirror_stream(text: &str, chunk: Chunk) -> Mirror {
    let chars: Vec<char> = text.chars().collect();
    let mut rand = Random(read32(text));
    let mut parser = StreamingJsonParser::default();
    let mut mirror = Mirror::default();
    let mut index = 0;
    while index < chars.len() {
        let end = (index + chunk_len(chunk, &mut rand)).min(chars.len());
        mirror.apply(&parser.append_changes(&chars[index..end].iter().collect::<String>()));
        index = end;
        let prefix: String = chars[..index].iter().collect();
        let expected = reference_snapshot(&prefix, false);
        assert!(
            same_option(&mirror.value, &expected),
            "{prefix:?}: {:?} != {expected:?}",
            mirror.value
        );
    }
    mirror
}

fn key(name: &str) -> PathSegment {
    PathSegment::Key(name.into())
}

#[test]
fn changes_keep_a_copy_equal_to_the_value_read_so_far_at_every_chunk_size_and_to_json_parse_at_the_end()
 {
    for text in random_documents(9, 200, true) {
        for chunk in CHUNKS {
            let mirror = mirror_stream(&text, chunk);
            let expected: Value = serde_json::from_str(&text).expect("valid");
            let pending_root = matches!(expected, Value::Number(_) | Value::Bool(_) | Value::Null);
            if !pending_root {
                assert!(same_option(&mirror.value, &Some(expected)), "{text}");
            }
        }
    }
}

#[test]
fn changes_report_a_number_that_ends_and_a_string_that_starts_in_one_piece_in_order() {
    let mut parser = StreamingJsonParser::default();
    let set = |path: Vec<PathSegment>, value: Value| JsonChange::Set { path, value };
    assert_eq!(
        parser.append_changes("{\"n\":1"),
        vec![set(vec![], json!({}))]
    );
    assert_eq!(
        parser.append_changes("2,\"s\":\"ab"),
        vec![
            set(vec![key("n")], json!(12)),
            set(vec![key("s")], json!("ab"))
        ]
    );
    assert_eq!(
        parser.append_changes("c\",\"t\":tru"),
        vec![JsonChange::Append {
            path: vec![key("s")],
            text: "c".into()
        }]
    );
    assert_eq!(
        parser.append_changes("e}"),
        vec![set(vec![key("t")], json!(true))]
    );
    assert_eq!(parser.append_changes(" {\"ignored\":1}"), vec![]);
}

#[test]
fn changes_report_nested_objects_and_arrays_as_empty_containers_then_their_members_and_items() {
    let mut parser = StreamingJsonParser::default();
    let set = |path: Vec<PathSegment>, value: Value| JsonChange::Set { path, value };
    let index = PathSegment::Index;
    assert_eq!(
        parser.append_changes("{\"a\":[1,{\"b\":[\"x\""),
        vec![
            set(vec![], json!({})),
            set(vec![key("a")], json!([])),
            set(vec![key("a"), index(0)], json!(1)),
            set(vec![key("a"), index(1)], json!({})),
            set(vec![key("a"), index(1), key("b")], json!([])),
            set(vec![key("a"), index(1), key("b"), index(0)], json!("x")),
        ]
    );
    assert_eq!(
        parser.append_changes(",\"y"),
        vec![set(
            vec![key("a"), index(1), key("b"), index(1)],
            json!("y")
        )]
    );
    assert_eq!(
        parser.append_changes("z\"]}],\"a\":\"again\"}"),
        vec![
            JsonChange::Append {
                path: vec![key("a"), index(1), key("b"), index(1)],
                text: "z".into()
            },
            set(vec![key("a")], json!("again")),
        ]
    );
}

#[test]
fn changes_hold_split_escapes_back_and_report_their_decoded_text_once_complete() {
    let text: Vec<char> = r#"{"a":"xé\n\\\"😀\q"}"#.chars().collect();
    let expected = serde_json::from_str::<Value>(r#"{"a":"xé\n\\\"😀\\q"}"#).expect("expected");
    for first in 1..text.len() {
        for second in first..text.len() {
            let mut parser = StreamingJsonParser::default();
            let mut mirror = Mirror::default();
            for piece in [&text[..first], &text[first..second], &text[second..]] {
                mirror.apply(&parser.append_changes(&piece.iter().collect::<String>()));
            }
            assert_eq!(mirror.value, Some(expected.clone()), "{first} {second}");
        }
    }
    let mut parser = StreamingJsonParser::default();
    parser.append_changes("{\"a\":\"x");
    assert_eq!(parser.append_changes("\\u00"), vec![]);
    assert_eq!(
        parser.append_changes("e9"),
        vec![JsonChange::Append {
            path: vec![key("a")],
            text: "é".into()
        }]
    );
}

#[test]
fn changes_report_a_container_nested_deeper_than_32_levels_once_whole_when_it_closes() {
    let depth = 40;
    let text = format!("{}\"deep\"{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    let chars: Vec<char> = text.chars().collect();
    let mut parser = StreamingJsonParser::default();
    let mut mirror = Mirror::default();
    for piece in chars.chunks(3) {
        mirror.apply(&parser.append_changes(&piece.iter().collect::<String>()));
    }
    assert_eq!(
        mirror.value,
        Some(serde_json::from_str::<Value>(&text).expect("json"))
    );
    let changes = StreamingJsonParser::default().append_changes(&text);
    assert_eq!(changes.len(), 34);
    let Some(JsonChange::Set { path, value }) = changes.last() else {
        panic!("last change is a set");
    };
    assert_eq!(path.len(), 32);
    let inner: String = chars[32 * 5..chars.len() - 32].iter().collect();
    assert_eq!(
        value,
        &serde_json::from_str::<Value>(&inner).expect("inner")
    );
}

#[test]
fn changes_report_nothing_for_values_in_invalid_positions_and_text_after_the_root() {
    let mut parser = StreamingJsonParser::default();
    let set = |path: Vec<PathSegment>, value: Value| JsonChange::Set { path, value };
    assert_eq!(
        parser.append_changes("{\"a\":1 2, \"b\" \"x\"}"),
        vec![
            set(vec![], json!({})),
            set(vec![key("a")], json!(1)),
            set(vec![key("b")], json!("x")),
        ]
    );
    assert_eq!(parser.append_changes("{\"c\":3}"), vec![]);
}

#[test]
fn survives_random_corruption_of_valid_documents() {
    let mut rand = Random(7);
    let noise = [
        "\"", "\\", "{", "}", "[", "]", ",", ":", "x", "1", "-", "\n", "t",
    ];
    for text in random_documents(8, 300, true) {
        let mut characters: Vec<String> = text.chars().map(String::from).collect();
        for _ in 0..3 {
            let at = (rand.next() * (characters.len() + 1) as f64).floor() as usize;
            if rand.next() < 0.5 {
                if at < characters.len() {
                    characters.remove(at);
                }
            } else {
                characters.insert(at.min(characters.len()), (*rand.pick(&noise)).to_owned());
            }
        }
        let corrupted = characters.concat();
        for step in stream(&corrupted, Chunk::Random) {
            if let Some(value) = &step.snapshot {
                assert_plain(value);
            }
        }
        let mut parser = StreamingJsonParser::default();
        let mut mirror = Mirror::default();
        let chars: Vec<char> = corrupted.chars().collect();
        for piece in chars.chunks(4) {
            mirror.apply(&parser.append_changes(&piece.iter().collect::<String>()));
        }
        mirror.apply(&parser.append_changes(" "));
        assert!(
            same_option(&mirror.value, &parser.snapshot_value()),
            "{corrupted:?}"
        );
    }
}

fn assert_plain(value: &Value) {
    match value {
        Value::Number(number) => assert!(number.as_f64().is_some_and(f64::is_finite)),
        Value::Array(items) => items.iter().for_each(assert_plain),
        Value::Object(members) => members.values().for_each(assert_plain),
        _ => {}
    }
}

#[test]
fn allocates_linearly_in_the_streamed_text_never_per_accumulated_text() {
    let content: String = (0..20_000)
        .map(|line| format!("const line{line} = \"value {line}\"; // \\ done\n"))
        .collect();
    let arguments = |size: usize| {
        serde_json::to_string(&json!({"path": "/src/file.ts", "content": content.chars().take(size).collect::<String>()})).expect("json")
    };
    let cost = |text: &str| {
        let chars: Vec<char> = text.chars().collect();
        let mut parsed = 0usize;
        let mut stream = ToolCallArgumentsStream::default();
        for piece in chars.chunks(32) {
            let shown = stream.append(&piece.iter().collect::<String>());
            parsed += shown.as_object().map_or(0, Map::len);
        }
        parsed
    };
    let small = arguments(50_000);
    let large = arguments(500_000);
    let fastest = |text: &str| {
        (0..3)
            .map(|_| {
                let started = std::time::Instant::now();
                cost(text);
                started.elapsed()
            })
            .min()
            .unwrap_or_default()
    };
    let small_time = fastest(&small);
    let large_time = fastest(&large);
    assert!(
        large_time.as_secs_f64() / small_time.as_secs_f64().max(1e-6) < 40.0,
        "ten times the text must cost far less than the 100x of re-parsing: {small_time:?} -> {large_time:?}"
    );
}

#[test]
fn is_collected_with_its_snapshots_once_the_stream_is_dropped() {
    let mut parser = StreamingJsonParser::default();
    let mut weak = Vec::new();
    for index in 0..100 {
        parser.append(&format!("{{\"a{index}\":\"{index}"));
        if let Some(snapshot) = parser.snapshot() {
            weak.push(std::sync::Arc::downgrade(&snapshot));
        }
    }
    assert_eq!(weak.len(), 100);
    let alive = weak
        .iter()
        .filter(|reference| reference.upgrade().is_some())
        .count();
    assert!(
        alive <= 1,
        "only the cached snapshot stays alive, found {alive}"
    );
    drop(parser);
    assert!(weak.iter().all(|reference| reference.upgrade().is_none()));
}
