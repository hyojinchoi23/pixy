use url::Url;

/// The `http:` or `https:` URL `value` names, normalized, or `None`.
pub fn web_url(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.as_str().to_owned())
}

fn replace_control_characters(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut previous_control = false;
    for ch in text.chars() {
        let is_control = ch.is_control();
        if !is_control {
            output.push(ch);
        } else if !previous_control {
            output.push(' ');
        }
        previous_control = is_control;
    }
    output
}

/// `value` normalized as a web URL, else with control characters replaced.
pub fn display_url(value: &str) -> String {
    web_url(value).unwrap_or_else(|| replace_control_characters(value))
}
