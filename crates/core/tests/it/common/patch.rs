pub fn apply_patch(old: &str, patch: &str) -> Option<String> {
    let old_lines: Vec<(&str, bool)> = old
        .split_inclusive('\n')
        .map(|line| match line.strip_suffix('\n') {
            Some(text) => (text, true),
            None => (line, false),
        })
        .collect();
    let patch_lines: Vec<&str> = patch.split('\n').collect();
    let mut index = 0;
    let mut output: Vec<(String, bool)> = Vec::new();
    let mut old_position = 0usize;
    while index < patch_lines.len() {
        let line = patch_lines[index];
        if !line.starts_with("@@ -") {
            index += 1;
            continue;
        }
        let header = line.strip_prefix("@@ -")?.strip_suffix(" @@")?;
        let (old_range, _) = header.split_once(" +")?;
        let (start, count) = old_range.split_once(',')?;
        let start: usize = start.parse().ok()?;
        let count: usize = count.parse().ok()?;
        let hunk_start = if count == 0 { start } else { start - 1 };
        while old_position < hunk_start {
            let (text, newline) = *old_lines.get(old_position)?;
            output.push((text.to_owned(), newline));
            old_position += 1;
        }
        index += 1;
        while index < patch_lines.len() && !patch_lines[index].starts_with("@@ -") {
            let body = patch_lines[index];
            let next_is_marker = patch_lines
                .get(index + 1)
                .is_some_and(|next| next.starts_with("\\ No newline"));
            let (kind, text) = match body.chars().next() {
                Some(kind @ (' ' | '+' | '-')) => (kind, &body[1..]),
                _ => {
                    index += 1;
                    continue;
                }
            };
            match kind {
                ' ' | '-' => {
                    let (old_text, _) = *old_lines.get(old_position)?;
                    if old_text != text {
                        return None;
                    }
                    old_position += 1;
                    if kind == ' ' {
                        output.push((text.to_owned(), !next_is_marker));
                    }
                }
                _ => output.push((text.to_owned(), !next_is_marker)),
            }
            index += 1;
        }
    }
    while old_position < old_lines.len() {
        let (text, newline) = old_lines[old_position];
        output.push((text.to_owned(), newline));
        old_position += 1;
    }
    Some(
        output
            .into_iter()
            .map(|(text, newline)| if newline { format!("{text}\n") } else { text })
            .collect(),
    )
}
