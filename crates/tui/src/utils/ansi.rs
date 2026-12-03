use crate::js;

pub(super) fn code_at(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let end = match *bytes.first_chunk::<2>()? {
        [27, b'['] => bytes[2..].iter().position(|byte| b"mGKHJ".contains(byte))? + 3,
        [27, b']' | b'_'] => {
            let mut end = None;
            for (index, &byte) in bytes.iter().enumerate().skip(2) {
                if byte == 7 {
                    end = Some(index + 1);
                    break;
                }
                if byte == 27 && bytes.get(index + 1) == Some(&b'\\') {
                    end = Some(index + 2);
                    break;
                }
            }
            end?
        }
        _ => return None,
    };
    text.get(..end)
}

#[derive(Clone, Copy)]
pub(super) enum Part<'a> {
    Text(&'a str),
    Code(&'a str),
}

pub(super) fn parts(text: &str) -> impl Iterator<Item = Part<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        if let Some(code) = code_at(rest) {
            rest = &rest[code.len()..];
            return Some(Part::Code(code));
        }
        let next = rest
            .match_indices('\x1b')
            .find_map(|(index, _)| {
                (index > 0 && code_at(&rest[index..]).is_some()).then_some(index)
            })
            .unwrap_or(rest.len());
        let (text, remaining) = rest.split_at(next);
        rest = remaining;
        Some(Part::Text(text))
    })
}

pub(super) fn codes(text: &str) -> impl Iterator<Item = &str> {
    parts(text).filter_map(|part| match part {
        Part::Code(code) => Some(code),
        Part::Text(_) => None,
    })
}

#[derive(Clone, Copy)]
struct Hyperlink<'a> {
    url: &'a str,
    code: &'a str,
    terminator: &'a str,
}

fn hyperlink(code: &str) -> Option<Hyperlink<'_>> {
    let body = code.strip_prefix("\x1b]8;")?;
    let terminator = if body.ends_with('\x07') {
        "\x07"
    } else {
        "\x1b\\"
    };
    let (_, url) = body.strip_suffix(terminator)?.split_once(';')?;
    Some(Hyperlink {
        url,
        code,
        terminator,
    })
}

pub(super) fn active_hyperlink_close(prefix: &str) -> String {
    codes(prefix)
        .filter_map(hyperlink)
        .last()
        .filter(|link| !link.url.is_empty())
        .map_or_else(String::new, |link| close_link(link.terminator))
}

fn close_link(terminator: &str) -> String {
    format!("\x1b]8;;{terminator}")
}

#[derive(Default)]
pub(super) struct Tracker<'a> {
    flags: u16,
    fg: Option<&'a str>,
    bg: Option<&'a str>,
    link: Option<Hyperlink<'a>>,
}

impl<'a> Tracker<'a> {
    pub fn process(&mut self, ansi: &'a str) {
        if let Some(link) = hyperlink(ansi) {
            self.link = (!link.url.is_empty()).then_some(link);
            return;
        }
        if !ansi.ends_with('m') {
            return;
        }
        let Some(parameter_range) = js::regex!(r"\x1b\[([\d;]*)m", "")
            .find(ansi)
            .and_then(|matched| matched.group(1))
        else {
            return;
        };
        let params = &ansi[parameter_range.clone()];
        if params.is_empty() {
            self.reset();
            return;
        }
        let mut offset = parameter_range.start;
        let mut items = params.split(';');
        while let Some(item) = items.next() {
            let start = offset;
            offset += item.len() + 1;
            let Ok(code) = item.parse::<u16>() else {
                continue;
            };
            if matches!(code, 38 | 48) {
                let count = match items.clone().next() {
                    Some("5") => 2,
                    Some("2") => 4,
                    _ => 0,
                };
                if count != 0 && items.clone().count() >= count {
                    for channel in items.by_ref().take(count) {
                        offset += channel.len() + 1;
                    }
                    let color = Some(&ansi[start..offset - 1]);
                    if code == 38 {
                        self.fg = color;
                    } else {
                        self.bg = color;
                    }
                    continue;
                }
            }
            match code {
                0 => self.reset(),
                1..=5 | 7..=9 => self.flags |= 1 << code,
                21 => self.flags &= !(1 << 1),
                22 => self.flags &= !((1 << 1) | (1 << 2)),
                23..=25 | 27..=29 => self.flags &= !(1 << (code - 20)),
                30..=37 | 90..=97 => self.fg = Some(item.trim_start_matches('0')),
                40..=47 | 100..=107 => self.bg = Some(item.trim_start_matches('0')),
                39 => self.fg = None,
                49 => self.bg = None,
                _ => {}
            }
        }
    }

    fn reset(&mut self) {
        self.flags = 0;
        self.fg = None;
        self.bg = None;
    }

    pub fn update(&mut self, text: &'a str) {
        for code in codes(text) {
            self.process(code);
        }
    }

    pub fn active_codes(&self) -> String {
        let flags = [
            (1, "1"),
            (2, "2"),
            (3, "3"),
            (4, "4"),
            (5, "5"),
            (7, "7"),
            (8, "8"),
            (9, "9"),
        ];
        let mut codes: Vec<_> = flags
            .into_iter()
            .filter_map(|(bit, code)| (self.flags & (1 << bit) != 0).then_some(code))
            .collect();
        codes.extend(self.fg);
        codes.extend(self.bg);
        let mut result = if codes.is_empty() {
            String::new()
        } else {
            format!("\x1b[{}m", codes.join(";"))
        };
        if let Some(link) = self.link {
            result.push_str(link.code);
        }
        result
    }

    pub fn line_end_reset(&self) -> String {
        let mut result = String::new();
        if self.flags & (1 << 4) != 0 {
            result.push_str("\x1b[24m");
        }
        if self.flags & (1 << 9) != 0 {
            result.push_str("\x1b[29m");
        }
        if let Some(link) = self.link {
            result.push_str(&close_link(link.terminator));
        }
        result
    }

    pub fn active_background_code(&self) -> String {
        self.bg
            .map_or_else(String::new, |code| format!("\x1b[{code}m"))
    }
}
