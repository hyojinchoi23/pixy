const TEMPLATE: &str = include_str!("oauth_page.html");

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_page(heading: &str, message: &str, details: Option<&str>) -> String {
    let template = TEMPLATE.trim_end();
    let details = match details {
        Some(details) if !details.is_empty() => {
            format!("<div class=\"details\">{}</div>", escape_html(details))
        }
        _ => String::new(),
    };
    let (head, tail) = template
        .split_once("<p>{message}</p>")
        .unwrap_or((template, ""));
    let mut body = String::with_capacity(template.len() + message.len() + details.len());
    body.push_str(&head.replace("{heading}", &escape_html(heading)));
    body.push_str("<p>");
    body.push_str(&escape_html(message));
    body.push_str("</p>");
    body.push_str(&tail.replace("{details}", &details));
    body
}

pub fn oauth_success_html(message: &str) -> String {
    render_page("Authentication successful", message, None)
}

pub fn oauth_error_html(message: &str, details: Option<&str>) -> String {
    render_page("Authentication failed", message, details)
}
