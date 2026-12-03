#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub value: String,
    pub added: bool,
    pub removed: bool,
    pub count: usize,
}

impl Change {
    pub fn is_change(&self) -> bool {
        self.added || self.removed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuredHunk {
    pub old_start: i64,
    pub old_lines: usize,
    pub new_start: i64,
    pub new_lines: usize,
    pub lines: Vec<String>,
}

#[derive(Clone, Copy)]
struct Component {
    count: usize,
    added: bool,
    removed: bool,
    previous: Option<usize>,
}

#[derive(Clone, Copy)]
struct Path {
    old_pos: isize,
    last: Option<usize>,
}

pub fn tokenize_lines(value: &str) -> Vec<&str> {
    value.split_inclusive('\n').collect()
}

fn add_to_path(
    components: &mut Vec<Component>,
    path: Path,
    added: bool,
    removed: bool,
    old_pos_inc: isize,
) -> Path {
    let component = match path.last.map(|last| (last, components[last])) {
        Some((_, last)) if last.added == added && last.removed == removed => Component {
            count: last.count + 1,
            added,
            removed,
            previous: last.previous,
        },
        last => Component {
            count: 1,
            added,
            removed,
            previous: last.map(|(index, _)| index),
        },
    };
    components.push(component);
    Path {
        old_pos: path.old_pos + old_pos_inc,
        last: Some(components.len() - 1),
    }
}

fn extract_common(
    components: &mut Vec<Component>,
    base: &mut Path,
    new_tokens: &[&str],
    old_tokens: &[&str],
    diagonal: isize,
) -> isize {
    let new_len = new_tokens.len() as isize;
    let old_len = old_tokens.len() as isize;
    let mut old_pos = base.old_pos;
    let mut new_pos = old_pos - diagonal;
    let mut common = 0;
    while new_pos + 1 >= 0
        && new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && old_tokens[(old_pos + 1) as usize] == new_tokens[(new_pos + 1) as usize]
    {
        new_pos += 1;
        old_pos += 1;
        common += 1;
    }
    if common > 0 {
        components.push(Component {
            count: common,
            added: false,
            removed: false,
            previous: base.last,
        });
        base.last = Some(components.len() - 1);
    }
    base.old_pos = old_pos;
    new_pos
}

fn build_values(
    components: &[Component],
    last: Option<usize>,
    new_tokens: &[&str],
    old_tokens: &[&str],
) -> Vec<Change> {
    let mut chain = Vec::new();
    let mut next = last;
    while let Some(index) = next {
        chain.push(components[index]);
        next = components[index].previous;
    }
    chain.reverse();
    let mut new_pos = 0;
    let mut old_pos = 0;
    chain
        .into_iter()
        .map(|component| {
            let value = if component.removed {
                let value = old_tokens[old_pos..old_pos + component.count].concat();
                old_pos += component.count;
                value
            } else {
                let value = new_tokens[new_pos..new_pos + component.count].concat();
                new_pos += component.count;
                if !component.added {
                    old_pos += component.count;
                }
                value
            };
            Change {
                value,
                added: component.added,
                removed: component.removed,
                count: component.count,
            }
        })
        .collect()
}

pub fn diff_lines(old: &str, new: &str) -> Vec<Change> {
    let old_tokens = tokenize_lines(old);
    let new_tokens = tokenize_lines(new);
    let new_len = new_tokens.len() as isize;
    let old_len = old_tokens.len() as isize;
    let max_edit_length = new_len + old_len;
    let offset = max_edit_length + 2;
    let mut best_path: Vec<Option<Path>> = vec![None; (2 * offset + 1) as usize];
    let slot = |diagonal: isize| (diagonal + offset) as usize;
    let mut components: Vec<Component> = Vec::new();

    let mut seed = Path {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut components, &mut seed, &new_tokens, &old_tokens, 0);
    if seed.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return build_values(&components, seed.last, &new_tokens, &old_tokens);
    }
    best_path[slot(0)] = Some(seed);

    let mut min_diagonal = isize::MIN;
    let mut max_diagonal = isize::MAX;
    let mut edit_length: isize = 1;
    while edit_length <= max_edit_length {
        let mut diagonal = min_diagonal.max(-edit_length);
        let upper = max_diagonal.min(edit_length);
        while diagonal <= upper {
            let remove_path = best_path[slot(diagonal - 1)].take();
            let add_path = best_path[slot(diagonal + 1)];
            let can_add = add_path.is_some_and(|add| {
                let add_new_pos = add.old_pos - diagonal;
                0 <= add_new_pos && add_new_pos < new_len
            });
            let can_remove = remove_path.is_some_and(|remove| remove.old_pos + 1 < old_len);
            if !can_add && !can_remove {
                best_path[slot(diagonal)] = None;
                diagonal += 2;
                continue;
            }
            let prefer_remove = |remove: Path| {
                can_remove && !(can_add && add_path.is_some_and(|add| remove.old_pos < add.old_pos))
            };
            let mut base = match (remove_path, add_path) {
                (Some(remove), _) if prefer_remove(remove) => {
                    add_to_path(&mut components, remove, false, true, 1)
                }
                (_, Some(add)) => add_to_path(&mut components, add, true, false, 0),
                _ => {
                    diagonal += 2;
                    continue;
                }
            };
            let new_pos = extract_common(
                &mut components,
                &mut base,
                &new_tokens,
                &old_tokens,
                diagonal,
            );
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return build_values(&components, base.last, &new_tokens, &old_tokens);
            }
            best_path[slot(diagonal)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_diagonal = max_diagonal.min(diagonal - 1);
            }
            if new_pos + 1 >= new_len {
                min_diagonal = min_diagonal.max(diagonal + 1);
            }
            diagonal += 2;
        }
        edit_length += 1;
    }
    Vec::new()
}

fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_owned).collect()
}

pub fn structured_patch_hunks(diff: &[Change], context: usize) -> Vec<StructuredHunk> {
    let mut parts: Vec<(bool, bool, Vec<String>)> = diff
        .iter()
        .map(|change| (change.added, change.removed, split_lines(&change.value)))
        .collect();
    parts.push((false, false, Vec::new()));

    let context_lines =
        |lines: &[String]| -> Vec<String> { lines.iter().map(|line| format!(" {line}")).collect() };
    let mut hunks: Vec<StructuredHunk> = Vec::new();
    let mut old_range_start: i64 = 0;
    let mut new_range_start: i64 = 0;
    let mut current_range: Vec<String> = Vec::new();
    let mut old_line: i64 = 1;
    let mut new_line: i64 = 1;
    for index in 0..parts.len() {
        let (added, removed, lines) = &parts[index];
        if *added || *removed {
            if old_range_start == 0 {
                old_range_start = old_line;
                new_range_start = new_line;
                if index > 0 {
                    let previous = &parts[index - 1].2;
                    current_range = if context > 0 {
                        context_lines(&previous[previous.len().saturating_sub(context)..])
                    } else {
                        Vec::new()
                    };
                    old_range_start -= current_range.len() as i64;
                    new_range_start -= current_range.len() as i64;
                }
            }
            let marker = if *added { '+' } else { '-' };
            for line in lines {
                current_range.push(format!("{marker}{line}"));
            }
            if *added {
                new_line += lines.len() as i64;
            } else {
                old_line += lines.len() as i64;
            }
        } else {
            if old_range_start != 0 {
                if lines.len() <= context * 2 && index + 2 < parts.len() {
                    current_range.extend(context_lines(lines));
                } else {
                    let context_size = lines.len().min(context);
                    current_range.extend(context_lines(&lines[..context_size]));
                    hunks.push(StructuredHunk {
                        old_start: old_range_start,
                        old_lines: (old_line - old_range_start + context_size as i64) as usize,
                        new_start: new_range_start,
                        new_lines: (new_line - new_range_start + context_size as i64) as usize,
                        lines: std::mem::take(&mut current_range),
                    });
                    old_range_start = 0;
                    new_range_start = 0;
                }
            }
            old_line += lines.len() as i64;
            new_line += lines.len() as i64;
        }
    }

    for hunk in &mut hunks {
        let mut tidy = Vec::with_capacity(hunk.lines.len());
        for line in std::mem::take(&mut hunk.lines) {
            match line.strip_suffix('\n') {
                Some(stripped) => tidy.push(stripped.to_owned()),
                None => {
                    tidy.push(line);
                    tidy.push("\\ No newline at end of file".to_owned());
                }
            }
        }
        hunk.lines = tidy;
    }
    hunks
}

pub fn format_patch(old_file_name: &str, new_file_name: &str, hunks: &[StructuredHunk]) -> String {
    let mut lines: Vec<String> = vec![
        format!("--- {old_file_name}"),
        format!("+++ {new_file_name}"),
    ];
    for hunk in hunks {
        let old_start = if hunk.old_lines == 0 {
            hunk.old_start - 1
        } else {
            hunk.old_start
        };
        let new_start = if hunk.new_lines == 0 {
            hunk.new_start - 1
        } else {
            hunk.new_start
        };
        lines.push(format!(
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.old_lines, hunk.new_lines
        ));
        lines.extend(hunk.lines.iter().cloned());
    }
    let mut patch = lines.join("\n");
    patch.push('\n');
    patch
}

pub fn create_two_files_patch(
    old_file_name: &str,
    new_file_name: &str,
    old: &str,
    new: &str,
    context: usize,
) -> String {
    let hunks = structured_patch_hunks(&diff_lines(old, new), context);
    format_patch(old_file_name, new_file_name, &hunks)
}
