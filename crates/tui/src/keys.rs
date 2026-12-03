use crate::js;

const LEGACY_KEY_SEQUENCES: &[(&str, &[&str])] = &[
    ("up", &["\x1b[A", "\x1bOA"]),
    ("down", &["\x1b[B", "\x1bOB"]),
    ("right", &["\x1b[C", "\x1bOC"]),
    ("left", &["\x1b[D", "\x1bOD"]),
    ("home", &["\x1b[H", "\x1bOH", "\x1b[1~", "\x1b[7~"]),
    ("end", &["\x1b[F", "\x1bOF", "\x1b[4~", "\x1b[8~"]),
    ("insert", &["\x1b[2~"]),
    ("delete", &["\x1b[3~"]),
    ("pageup", &["\x1b[5~", "\x1b[[5~"]),
    ("pagedown", &["\x1b[6~", "\x1b[[6~"]),
    ("clear", &["\x1b[E", "\x1bOE"]),
    ("f1", &["\x1bOP", "\x1b[11~", "\x1b[[A"]),
    ("f2", &["\x1bOQ", "\x1b[12~", "\x1b[[B"]),
    ("f3", &["\x1bOR", "\x1b[13~", "\x1b[[C"]),
    ("f4", &["\x1bOS", "\x1b[14~", "\x1b[[D"]),
    ("f5", &["\x1b[15~", "\x1b[[E"]),
    ("f6", &["\x1b[17~"]),
    ("f7", &["\x1b[18~"]),
    ("f8", &["\x1b[19~"]),
    ("f9", &["\x1b[20~"]),
    ("f10", &["\x1b[21~"]),
    ("f11", &["\x1b[23~"]),
    ("f12", &["\x1b[24~"]),
];

const LEGACY_SHIFT_SEQUENCES: &[(&str, &[&str])] = &[
    ("up", &["\x1b[a"]),
    ("down", &["\x1b[b"]),
    ("right", &["\x1b[c"]),
    ("left", &["\x1b[d"]),
    ("clear", &["\x1b[e"]),
    ("insert", &["\x1b[2$"]),
    ("delete", &["\x1b[3$"]),
    ("pageup", &["\x1b[5$"]),
    ("pagedown", &["\x1b[6$"]),
    ("home", &["\x1b[7$"]),
    ("end", &["\x1b[8$"]),
];

const LEGACY_CTRL_SEQUENCES: &[(&str, &[&str])] = &[
    ("up", &["\x1bOa"]),
    ("down", &["\x1bOb"]),
    ("right", &["\x1bOc"]),
    ("left", &["\x1bOd"]),
    ("clear", &["\x1bOe"]),
    ("insert", &["\x1b[2^"]),
    ("delete", &["\x1b[3^"]),
    ("pageup", &["\x1b[5^"]),
    ("pagedown", &["\x1b[6^"]),
    ("home", &["\x1b[7^"]),
    ("end", &["\x1b[8^"]),
];

fn legacy_key_id(data: &str) -> Option<&'static str> {
    Some(match data {
        "\x1bOA" => "up",
        "\x1bOB" => "down",
        "\x1bOC" => "right",
        "\x1bOD" => "left",
        "\x1bOH" => "home",
        "\x1bOF" => "end",
        "\x1b[E" => "clear",
        "\x1bOE" => "clear",
        "\x1bOe" => "ctrl+clear",
        "\x1b[e" => "shift+clear",
        "\x1b[2~" => "insert",
        "\x1b[2$" => "shift+insert",
        "\x1b[2^" => "ctrl+insert",
        "\x1b[3$" => "shift+delete",
        "\x1b[3^" => "ctrl+delete",
        "\x1b[[5~" => "pageUp",
        "\x1b[[6~" => "pageDown",
        "\x1b[a" => "shift+up",
        "\x1b[b" => "shift+down",
        "\x1b[c" => "shift+right",
        "\x1b[d" => "shift+left",
        "\x1bOa" => "ctrl+up",
        "\x1bOb" => "ctrl+down",
        "\x1bOc" => "ctrl+right",
        "\x1bOd" => "ctrl+left",
        "\x1b[5$" => "shift+pageUp",
        "\x1b[6$" => "shift+pageDown",
        "\x1b[7$" => "shift+home",
        "\x1b[8$" => "shift+end",
        "\x1b[5^" => "ctrl+pageUp",
        "\x1b[6^" => "ctrl+pageDown",
        "\x1b[7^" => "ctrl+home",
        "\x1b[8^" => "ctrl+end",
        "\x1bOP" => "f1",
        "\x1bOQ" => "f2",
        "\x1bOR" => "f3",
        "\x1bOS" => "f4",
        "\x1b[11~" => "f1",
        "\x1b[12~" => "f2",
        "\x1b[13~" => "f3",
        "\x1b[14~" => "f4",
        "\x1b[[A" => "f1",
        "\x1b[[B" => "f2",
        "\x1b[[C" => "f3",
        "\x1b[[D" => "f4",
        "\x1b[[E" => "f5",
        "\x1b[15~" => "f5",
        "\x1b[17~" => "f6",
        "\x1b[18~" => "f7",
        "\x1b[19~" => "f8",
        "\x1b[20~" => "f9",
        "\x1b[21~" => "f10",
        "\x1b[23~" => "f11",
        "\x1b[24~" => "f12",
        "\x1bb" => "alt+left",
        "\x1bf" => "alt+right",
        "\x1bp" => "alt+up",
        "\x1bn" => "alt+down",
        _ => return None,
    })
}

const SHIFT: i32 = 1;
const ALT: i32 = 2;
const CTRL: i32 = 4;
const SUPER: i32 = 8;
const LOCK_MASK: i32 = 64 | 128;
const MODIFIERS: [(&str, i32); 4] = [
    ("shift", SHIFT),
    ("ctrl", CTRL),
    ("alt", ALT),
    ("super", SUPER),
];
const SYMBOLS: &str = "`-=[]\\;',./!@#$%^&*()_+|~{}:<>?";
const SHIFTED_SYMBOLS: &str = "~!@#$%^&*()_+|{}:<>?";
const FUNCTIONAL: [(i32, &str); 22] = [
    (-1, "up"),
    (-2, "down"),
    (-3, "right"),
    (-4, "left"),
    (-10, "delete"),
    (-11, "insert"),
    (-12, "pageUp"),
    (-13, "pageDown"),
    (-14, "home"),
    (-15, "end"),
    (-21, "f1"),
    (-22, "f2"),
    (-23, "f3"),
    (-24, "f4"),
    (-25, "f5"),
    (-26, "f6"),
    (-27, "f7"),
    (-28, "f8"),
    (-29, "f9"),
    (-30, "f10"),
    (-31, "f11"),
    (-32, "f12"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyEventType {
    #[default]
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalEnvironment<'a> {
    pub wt_session: Option<&'a str>,
    pub ssh_connection: Option<&'a str>,
    pub ssh_client: Option<&'a str>,
    pub ssh_tty: Option<&'a str>,
}

impl TerminalEnvironment<'_> {
    fn is_windows_terminal(self) -> bool {
        let present = |value: Option<&str>| value.is_some_and(|value| !value.is_empty());
        present(self.wt_session)
            && !present(self.ssh_connection)
            && !present(self.ssh_client)
            && !present(self.ssh_tty)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Keyboard {
    kitty_protocol_active: bool,
    last_event_type: KeyEventType,
}

impl Keyboard {
    pub fn set_kitty_protocol_active(&mut self, active: bool) {
        self.kitty_protocol_active = active;
    }

    pub fn is_kitty_protocol_active(&self) -> bool {
        self.kitty_protocol_active
    }

    pub fn last_event_type(&self) -> KeyEventType {
        self.last_event_type
    }

    fn parse_kitty(&mut self, data: &str) -> Option<Sequence> {
        let sequence = parse_kitty(data)?;
        self.last_event_type = sequence.event;
        Some(sequence)
    }

    pub fn parse_key(&mut self, data: &str, env: TerminalEnvironment<'_>) -> Option<String> {
        if let Some(sequence) = self.parse_kitty(data) {
            return sequence.key_name(SYMBOLS);
        }
        if let Some(sequence) = parse_modify_other_keys(data) {
            return sequence.key_name(SHIFTED_SYMBOLS);
        }
        if self.kitty_protocol_active && matches!(data, "\x1b\r" | "\n") {
            return Some("shift+enter".into());
        }
        if let Some(id) = legacy_key_id(data) {
            return Some(id.into());
        }
        let name = match data {
            "\x1b" => "escape",
            "\x1c" => "ctrl+\\",
            "\x1d" => "ctrl+]",
            "\x1f" => "ctrl+-",
            "\x1b\x1b" => "ctrl+alt+[",
            "\x1b\x1c" => "ctrl+alt+\\",
            "\x1b\x1d" => "ctrl+alt+]",
            "\x1b\x1f" => "ctrl+alt+-",
            "\t" => "tab",
            "\r" | "\n" | "\x1bOM" => "enter",
            "\x00" => "ctrl+space",
            " " => "space",
            "\x7f" => "backspace",
            "\x08" if env.is_windows_terminal() => "ctrl+backspace",
            "\x08" => "backspace",
            "\x1b[Z" => "shift+tab",
            "\x1b\x7f" | "\x1b\x08" => "alt+backspace",
            "\x1b\r" => "alt+enter",
            "\x1b " if !self.kitty_protocol_active => "alt+space",
            "\x1bB" if !self.kitty_protocol_active => "alt+left",
            "\x1bF" if !self.kitty_protocol_active => "alt+right",
            "\x1b[A" => "up",
            "\x1b[B" => "down",
            "\x1b[C" => "right",
            "\x1b[D" => "left",
            "\x1b[H" => "home",
            "\x1b[F" => "end",
            "\x1b[3~" => "delete",
            "\x1b[5~" => "pageUp",
            "\x1b[6~" => "pageDown",
            _ => return parse_legacy_character(data, self.kitty_protocol_active),
        };
        Some(name.into())
    }

    pub fn matches_key(&mut self, data: &str, key_id: &str, env: TerminalEnvironment<'_>) -> bool {
        let key_id = key_id.to_lowercase();
        let Some((key, modifier)) = parse_key_id(&key_id) else {
            return false;
        };
        let legacy = !self.kitty_protocol_active;
        let direct = match key {
            "escape" | "esc" => {
                if modifier != 0 {
                    return false;
                }
                data == "\x1b"
            }
            "space" => {
                matches!((modifier, data), (0, " "))
                    || legacy && matches!((modifier, data), (CTRL, "\x00") | (ALT, "\x1b "))
            }
            "tab" => matches!((modifier, data), (0, "\t") | (SHIFT, "\x1b[Z")),
            "enter" | "return" => match modifier {
                0 => matches!(data, "\r" | "\x1bOM") || legacy && data == "\n",
                SHIFT => !legacy && matches!(data, "\x1b\r" | "\n"),
                ALT => legacy && data == "\x1b\r",
                _ => false,
            },
            "backspace" => match data {
                "\x7f" => modifier == 0,
                "\x08" => modifier == if env.is_windows_terminal() { CTRL } else { 0 },
                "\x1b\x7f" | "\x1b\x08" => modifier == ALT,
                _ => false,
            },
            "left" | "right" | "up" | "down" if modifier == ALT => {
                matches!(
                    (key, data),
                    ("left", "\x1bb") | ("right", "\x1bf") | ("up", "\x1bp") | ("down", "\x1bn")
                ) || legacy && matches!((key, data), ("left", "\x1bB") | ("right", "\x1bF"))
            }
            _ => match key.as_bytes() {
                [ch] if is_printable_identity(*ch) => match (modifier, data.as_bytes()) {
                    (0, [raw]) => raw == ch,
                    (SHIFT, [raw]) => ch.is_ascii_lowercase() && *raw == ch.to_ascii_uppercase(),
                    (CTRL, [raw]) => raw_ctrl(*ch) == Some(*raw),
                    (ALT, [27, raw]) => legacy && raw == ch,
                    (6, [27, raw]) => legacy && raw_ctrl(*ch) == Some(*raw),
                    _ => false,
                },
                _ => matches_legacy_sequence(key, modifier, data),
            },
        };
        if direct {
            return true;
        }
        let (codepoint, modify_other_keys, printable) = match key {
            "escape" | "esc" => (27, true, false),
            "space" => (32, true, false),
            "tab" => (9, modifier != 0, false),
            "enter" | "return" => (13, modifier != 0, false),
            "backspace" => (127, true, false),
            _ => {
                if let Some((code, _)) = FUNCTIONAL
                    .iter()
                    .find(|(_, name)| name.eq_ignore_ascii_case(key))
                {
                    (*code, false, false)
                } else if let [byte] = key.as_bytes()
                    && is_printable_identity(*byte)
                {
                    (i32::from(*byte), true, true)
                } else {
                    return false;
                }
            }
        };
        if let Some(sequence) = self.parse_kitty(data)
            && (sequence.matches(codepoint, modifier, SYMBOLS, true)
                || codepoint == 13 && sequence.matches(57414, modifier, SYMBOLS, true))
        {
            return true;
        }
        modify_other_keys
            && parse_modify_other_keys(data).is_some_and(|sequence| {
                if printable {
                    sequence.matches(codepoint, modifier, SHIFTED_SYMBOLS, false)
                } else {
                    sequence.codepoint == f64::from(codepoint)
                        && sequence.modifier == f64::from(modifier)
                }
            })
    }
}

fn raw_ctrl(byte: u8) -> Option<u8> {
    match byte {
        b'a'..=b'z' | b'[' | b'\\' | b']' | b'_' => Some(byte & 0x1f),
        b'-' => Some(31),
        _ => None,
    }
}

fn parse_key_id(mut key: &str) -> Option<(&str, i32)> {
    let mut modifiers = 0;
    while let Some((prefix, rest)) = key.split_once('+') {
        let Some((_, bit)) = MODIFIERS.iter().find(|(name, _)| *name == prefix) else {
            break;
        };
        if modifiers & bit != 0 {
            return None;
        }
        modifiers |= bit;
        key = rest;
    }
    (!key.is_empty() && (!key.contains('+') || key == "+")).then_some((key, modifiers))
}

fn matches_legacy_sequence(key: &str, modifier: i32, data: &str) -> bool {
    let table = match modifier {
        0 => LEGACY_KEY_SEQUENCES,
        SHIFT => LEGACY_SHIFT_SEQUENCES,
        CTRL => LEGACY_CTRL_SEQUENCES,
        _ => return false,
    };
    table
        .iter()
        .any(|(name, sequences)| *name == key && sequences.contains(&data))
}

fn parse_legacy_character(data: &str, kitty: bool) -> Option<String> {
    match data.as_bytes() {
        [code @ 1..=26] => Some(format!("ctrl+{}", char::from(code + 96))),
        [27, code @ 1..=26] if !kitty => Some(format!("ctrl+alt+{}", char::from(code + 96))),
        [27, code] if !kitty && is_printable_identity(*code) => {
            Some(format!("alt+{}", char::from(*code)))
        }
        [32..=126] => Some(data.into()),
        _ => None,
    }
}

fn is_printable_identity(code: u8) -> bool {
    code.is_ascii_lowercase() || code.is_ascii_digit() || SYMBOLS.contains(char::from(code))
}

fn event_hint(data: &str, event: &str) -> bool {
    !data.contains("\x1b[200~")
        && data.match_indices(event).any(|(pos, _)| {
            data.as_bytes()
                .get(pos + 2)
                .is_some_and(|byte| b"u~ABCDHFPQS".contains(byte))
        })
}

pub fn is_key_release(data: &str) -> bool {
    event_hint(data, ":3")
}

pub fn is_key_repeat(data: &str) -> bool {
    event_hint(data, ":2")
}

fn wrap_bits(value: f64, modulus: f64) -> f64 {
    if value.is_finite() {
        value.trunc().rem_euclid(modulus)
    } else {
        0.0
    }
}

fn bits(modifier: f64) -> i32 {
    wrap_bits(modifier, 4_294_967_296.0) as u32 as i32
}

fn symbol(codepoint: f64, symbols: &str) -> Option<char> {
    char::from_u32(wrap_bits(codepoint, 65_536.0) as u32).filter(|&ch| symbols.contains(ch))
}

fn normalize_functional(codepoint: f64) -> f64 {
    match codepoint {
        57399.0..=57408.0 => codepoint - 57399.0 + 48.0,
        57409.0 => 46.0,
        57410.0 => 47.0,
        57411.0 => 42.0,
        57412.0 => 45.0,
        57413.0 => 43.0,
        57415.0 => 61.0,
        57416.0 => 44.0,
        57417.0 => -4.0,
        57418.0 => -3.0,
        57419.0 => -1.0,
        57420.0 => -2.0,
        57421.0 => -12.0,
        57422.0 => -13.0,
        57423.0 => -14.0,
        57424.0 => -15.0,
        57425.0 => -11.0,
        57426.0 => -10.0,
        _ => codepoint,
    }
}

fn normalize_shifted_letter(codepoint: f64, modifier: i32) -> f64 {
    if modifier & SHIFT != 0 && (65.0..=90.0).contains(&codepoint) {
        codepoint + 32.0
    } else {
        codepoint
    }
}

#[derive(Clone, Copy)]
struct Sequence {
    codepoint: f64,
    shifted: Option<f64>,
    base: Option<f64>,
    modifier: f64,
    event: KeyEventType,
}

impl Sequence {
    fn new(codepoint: f64, modifier: f64, event: Option<f64>) -> Self {
        let event = match event {
            Some(2.0) => KeyEventType::Repeat,
            Some(3.0) => KeyEventType::Release,
            _ => KeyEventType::Press,
        };
        Self {
            codepoint,
            modifier: modifier - 1.0,
            event,
            shifted: None,
            base: None,
        }
    }

    fn logical_symbol(self, symbols: &str, shifted: Option<f64>) -> Option<(f64, i32)> {
        let modifier = bits(self.modifier);
        let codepoint = normalize_functional(shifted?);
        (modifier & SHIFT != 0 && symbol(codepoint, symbols).is_some())
            .then_some((codepoint, modifier & !SHIFT))
    }

    fn matches(self, expected: i32, modifier: i32, symbols: &str, kitty: bool) -> bool {
        let expected = f64::from(expected);
        let actual_mod = if kitty {
            bits(self.modifier) & !LOCK_MASK
        } else {
            bits(self.modifier)
        };
        let expected_point = if kitty {
            normalize_functional(expected)
        } else {
            expected
        };
        let actual_point = if kitty {
            normalize_functional(self.codepoint)
        } else {
            self.codepoint
        };
        let normalized = normalize_shifted_letter(actual_point, actual_mod);
        let shifted = if kitty {
            self.shifted
        } else {
            Some(self.codepoint)
        };
        let modifier_matches = if kitty {
            actual_mod == modifier
        } else {
            self.modifier == f64::from(modifier)
        };
        let physical =
            modifier_matches && normalized == normalize_shifted_letter(expected_point, modifier);
        let logical = self
            .logical_symbol(symbols, shifted)
            .is_some_and(|(code, actual)| {
                code == expected_point
                    && (if kitty { actual & !LOCK_MASK } else { actual }) == modifier
            });
        let alternate = kitty
            && modifier_matches
            && self.base == Some(expected)
            && !(97.0..=122.0).contains(&normalized)
            && symbol(normalized, SYMBOLS).is_none();
        physical || logical || alternate
    }

    fn key_name(self, symbols: &str) -> Option<String> {
        let shifted = if symbols == SYMBOLS {
            self.shifted
        } else {
            Some(self.codepoint)
        };
        let (codepoint, modifier) = self
            .logical_symbol(symbols, shifted)
            .unwrap_or((self.codepoint, bits(self.modifier)));
        let identity = normalize_shifted_letter(normalize_functional(codepoint), modifier);
        let codepoint = if (97.0..=122.0).contains(&identity)
            || (48.0..=57.0).contains(&identity)
            || symbol(identity, SYMBOLS).is_some()
        {
            identity
        } else {
            self.base.unwrap_or(identity)
        };
        let modifier = modifier & !LOCK_MASK;
        if modifier & !(SHIFT | CTRL | ALT | SUPER) != 0 {
            return None;
        }
        let mut name = String::new();
        for (label, bit) in MODIFIERS {
            if modifier & bit != 0 {
                name.push_str(label);
                name.push('+');
            }
        }
        name.push_str(match codepoint {
            27.0 => "escape",
            9.0 => "tab",
            13.0 | 57414.0 => "enter",
            32.0 => "space",
            127.0 => "backspace",
            _ => {
                if let Some((_, label)) = FUNCTIONAL
                    .iter()
                    .find(|(code, _)| f64::from(*code) == codepoint)
                {
                    label
                } else {
                    let ch = if (97.0..=122.0).contains(&codepoint)
                        || (48.0..=57.0).contains(&codepoint)
                    {
                        char::from_u32(codepoint as u32)?
                    } else {
                        symbol(codepoint, SYMBOLS)?
                    };
                    name.push(ch);
                    return Some(name);
                }
            }
        });
        Some(name)
    }
}

fn csi_u(data: &str) -> Option<Sequence> {
    let matched = js::regex!(
        r"^\x1b\[(\d+)(?::(\d*))?(?::(\d+))?(?:;(\d+))?(?::(\d+))?u$",
        ""
    )
    .find(data)?;
    let number = |i| {
        matched
            .group(i)
            .and_then(|range| data[range].parse::<f64>().ok())
    };
    let mut sequence = Sequence::new(number(1)?, number(4).unwrap_or(1.0), number(5));
    sequence.shifted = number(2);
    sequence.base = number(3);
    Some(sequence)
}

fn parse_kitty(data: &str) -> Option<Sequence> {
    if let Some(sequence) = csi_u(data) {
        return Some(sequence);
    }
    if let Some(found) = js::regex!(r"^\x1b\[(\d+)(?:;(\d+))?(?::(\d+))?~$", "").find(data) {
        let number = |i| {
            found
                .group(i)
                .and_then(|range| data[range].parse::<f64>().ok())
        };
        let code = match number(1)? {
            2.0 => -11.0,
            3.0 => -10.0,
            5.0 => -12.0,
            6.0 => -13.0,
            7.0 => -14.0,
            8.0 => -15.0,
            11.0 => -21.0,
            12.0 => -22.0,
            13.0 => -23.0,
            14.0 => -24.0,
            15.0 => -25.0,
            17.0 => -26.0,
            18.0 => -27.0,
            19.0 => -28.0,
            20.0 => -29.0,
            21.0 => -30.0,
            23.0 => -31.0,
            24.0 => -32.0,
            _ => return None,
        };
        return Some(Sequence::new(code, number(2).unwrap_or(1.0), number(3)));
    }
    let found = js::regex!(r"^\x1b\[(?:1;(\d+)(?::(\d+))?)?([ABCDHFPQS])$", "").find(data)?;
    let number = |i| {
        found
            .group(i)
            .and_then(|range| data[range].parse::<f64>().ok())
    };
    let letter = &data[found.group(3)?];
    if !matches!(letter, "P" | "Q" | "S") && found.group(1).is_none() {
        return None;
    }
    let code = match letter {
        "A" => -1.0,
        "B" => -2.0,
        "C" => -3.0,
        "D" => -4.0,
        "H" => -14.0,
        "F" => -15.0,
        "P" => -21.0,
        "Q" => -22.0,
        "S" => -24.0,
        _ => return None,
    };
    Some(Sequence::new(code, number(1).unwrap_or(1.0), number(2)))
}

fn parse_modify_other_keys(data: &str) -> Option<Sequence> {
    let found = js::regex!(r"^\x1b\[27;(\d+);(\d+)~$", "").find(data)?;
    let number = |i| {
        found
            .group(i)
            .and_then(|range| data[range].parse::<f64>().ok())
    };
    Some(Sequence::new(number(2)?, number(1)?, None))
}

fn printable(codepoint: f64) -> Option<u32> {
    (codepoint.is_finite()
        && (32.0..=1_114_111.0).contains(&codepoint)
        && !(127.0..=159.0).contains(&codepoint))
    .then_some(codepoint as u32)
}

pub fn decode_kitty_printable_codepoint(data: &str) -> Option<u32> {
    let sequence = csi_u(data)?;
    let modifier = bits(sequence.modifier);
    if !sequence.codepoint.is_finite() || modifier & !(SHIFT | LOCK_MASK) != 0 {
        return None;
    }
    let codepoint = if modifier & SHIFT != 0 {
        sequence.shifted.unwrap_or(sequence.codepoint)
    } else {
        sequence.codepoint
    };
    let codepoint = printable(normalize_functional(codepoint))?;
    (!(57344..=63743).contains(&codepoint)).then_some(codepoint)
}

pub fn decode_printable_key_codepoint(data: &str) -> Option<u32> {
    decode_kitty_printable_codepoint(data).or_else(|| {
        let sequence = parse_modify_other_keys(data)?;
        if bits(sequence.modifier) & !(SHIFT | LOCK_MASK) != 0 {
            return None;
        }
        printable(sequence.codepoint)
    })
}

pub fn decode_kitty_printable(data: &str) -> Option<char> {
    char::from_u32(decode_kitty_printable_codepoint(data)?)
}

pub fn decode_printable_key(data: &str) -> Option<char> {
    char::from_u32(decode_printable_key_codepoint(data)?)
}

pub struct Key;

impl Key {
    pub fn with_modifiers(key: &str, modifiers: &[&str]) -> String {
        modifiers
            .iter()
            .copied()
            .chain(std::iter::once(key))
            .collect::<Vec<_>>()
            .join("+")
    }
}
