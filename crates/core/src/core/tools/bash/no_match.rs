pub(super) fn is_single_search(command: &str, power_shell: bool) -> bool {
    if command.contains("\\\n")
        || command.contains("\\\r\n")
        || (power_shell && (command.contains("`\n") || command.contains("`\r")))
    {
        return false;
    }
    let command = command.trim();
    let mut words = command.split_ascii_whitespace();
    let search = match words.next() {
        Some("rg" | "grep" | "egrep" | "fgrep") => true,
        Some("git") => words.next() == Some("grep"),
        _ => false,
    };
    if !search {
        return false;
    }

    let escape = if power_shell { '`' } else { '\\' };
    let mut chars = command.chars();
    let mut quote = None;
    let mut word_start = true;
    while let Some(ch) = chars.next() {
        let next = chars.clone().next();
        if let Some(mark) = quote {
            if ch == mark {
                quote = None;
            } else if mark == '"' && ch == escape {
                chars.next();
            } else if mark == '"'
                && ((!power_shell && ch == '`')
                    || (ch == '$' && matches!(next, Some('(' | '{' | '['))))
            {
                return false;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '$' if !power_shell && matches!(next, Some('\'' | '"' | '{' | '[')) => return false,
            '@' if power_shell && matches!(next, Some('\'' | '"')) => return false,
            ch if ch == escape => {
                if chars.next().is_none() {
                    return false;
                }
            }
            '(' | ')' | '`' | '<' | '>' | ';' | '|' | '&' | '\n' | '\r' => return false,
            '#' if word_start => {
                return chars.as_str().lines().skip(1).all(|line| {
                    let line = line.trim_start();
                    line.is_empty() || line.starts_with('#')
                });
            }
            _ => {}
        }
        word_start = matches!(ch, ' ' | '\t');
    }
    quote.is_none()
}
