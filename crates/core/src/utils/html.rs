#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedHtmlEntity {
    pub text: String,
    pub length: usize,
}

fn decode_code_point(code_point: Option<u32>) -> Option<String> {
    char::from_u32(code_point?).map(String::from).or_else(|| {
        code_point
            .filter(|value| (0xd800..=0xdfff).contains(value))
            .map(|_| "\u{fffd}".to_owned())
    })
}

fn parse_int(text: &str, radix: u32) -> Option<u32> {
    let text = super::text::trim_js(text);
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits = if radix == 16 {
        digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits)
    } else {
        digits
    };
    let end = digits
        .char_indices()
        .find(|(_, ch)| !ch.is_digit(radix))
        .map_or(digits.len(), |(index, _)| index);
    let digits = &digits[..end];
    if digits.is_empty() {
        return None;
    }
    let value = u64::from_str_radix(digits, radix).ok().or(Some(u64::MAX))?;
    if negative {
        return (value == 0).then_some(0);
    }
    u32::try_from(value).ok().filter(|value| *value <= 0x10ffff)
}

pub fn decode_html_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => return Some("&".into()),
        "lt" => return Some("<".into()),
        "gt" => return Some(">".into()),
        "quot" => return Some("\"".into()),
        "apos" => return Some("'".into()),
        _ => {}
    }
    if let Some(rest) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return decode_code_point(parse_int(rest, 16));
    }
    entity
        .strip_prefix('#')
        .and_then(|rest| decode_code_point(parse_int(rest, 10)))
}

/// Decode the entity that starts at the byte offset `index` of `html`, which must point at `&`.
pub fn decode_html_entity_at(html: &str, index: usize) -> Option<DecodedHtmlEntity> {
    let after = html.get(index + 1..)?;
    let semicolon = after.find(';')? + index + 1;
    let distance = html[index..semicolon].encode_utf16().count();
    if distance > 16 {
        return None;
    }
    let decoded = decode_html_entity(&html[index + 1..semicolon])?;
    Some(DecodedHtmlEntity {
        text: decoded,
        length: semicolon - index + 1,
    })
}
