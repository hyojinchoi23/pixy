use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use url::{ParseError, Url};

const HOST_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'.').remove(b'-');

pub fn is_url(value: &str) -> bool {
    can_parse(value, None)
}

pub(super) fn can_parse(value: &str, base: Option<&Url>) -> bool {
    let options = Url::options().base_url(base);
    match options.parse(value) {
        Ok(_) => true,
        Err(ParseError::IdnaError) => ascii_ace_url(value, base.is_some())
            .is_some_and(|normalized| options.parse(&normalized).is_ok()),
        Err(_) => false,
    }
}

fn ascii_ace_url(value: &str, with_base: bool) -> Option<String> {
    let mut url = value
        .trim_matches(|c| c <= ' ')
        .replace(['\t', '\r', '\n'], "");
    let authority_input = if with_base && url.starts_with("//") {
        url.trim_start_matches('/')
    } else {
        let (scheme, rest) = url.split_once(':')?;
        if scheme.eq_ignore_ascii_case("file") {
            rest.strip_prefix(['/', '\\'])?.strip_prefix(['/', '\\'])?
        } else {
            rest.trim_start_matches(['/', '\\'])
        }
    };

    let authority = authority_input.split(['/', '\\', '?', '#']).next()?;
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host_and_port.split(':').next()?;
    let authority_start = url.len() - authority_input.len();
    let host_start = authority_start + authority.len() - host_and_port.len();

    let mut decoded: Vec<u8> = percent_decode_str(host).collect();
    if !decoded.is_ascii() {
        return None;
    }
    let mut replaced = false;
    for label in decoded.split_mut(|byte| *byte == b'.') {
        if let Some(prefix) = label.get_mut(..4)
            && prefix.eq_ignore_ascii_case(b"xn--")
        {
            prefix.copy_from_slice(b"px--");
            replaced = true;
        }
    }
    if !replaced {
        return None;
    }

    let encoded = percent_encode(&decoded, HOST_ENCODE_SET);
    url.replace_range(host_start..host_start + host.len(), &encoded.to_string());
    Some(url)
}
