use crate::js;
use crate::utils::visible_width;

const NEGATIVE_SPACE: &str = "\u{0}";
const NAMED_OPERATOR_START: char = '\u{f0004}';
const NAMED_OPERATOR_END: char = '\u{f0005}';
const NAMED_OPERATOR_LEFT_SPACING_PATTERN: &str = r"(?<=[\p{L}\p{N})\]}\u{f0001}])\u{f0004}";
const NAMED_OPERATOR_RIGHT_SPACING_PATTERN: &str = r"\u{f0005}(?=[\p{L}\p{N}√\u{f0000}])";
const LAYOUT_MARKER_START: char = '\u{f0000}';
const LAYOUT_MARKER_END: char = '\u{f0001}';
const LAYOUT_MARKER_PATTERN: &str = r"\u{f0000}(\d+)\u{f0001}";
const PROTECTED_SPACE: char = '\u{f0002}';

fn replace_characters(
    value: &str,
    replacements: fn(&str) -> Option<&'static str>,
) -> Option<String> {
    let mut result = String::new();
    for character in value.chars() {
        let mut buffer = [0; 4];
        result.push_str(replacements(character.encode_utf8(&mut buffer))?);
    }
    Some(result)
}

fn trim(value: &str) -> &str {
    value.trim_matches(js::whitespace)
}

fn normalize_script_value(value: &str) -> String {
    let mut result = String::new();
    let mut pending_space = String::new();
    let mut after_operator = false;
    for character in trim(value).chars() {
        if js::whitespace(character) {
            pending_space.push(character);
            continue;
        }
        if matches!(character, '=' | '+' | '-') {
            pending_space.clear();
            result.push(character);
            after_operator = true;
        } else {
            if !after_operator {
                result.push_str(&pending_space);
            }
            pending_space.clear();
            result.push(character);
            after_operator = false;
        }
    }
    result.push_str(&pending_space);
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptKind {
    Sub,
    Sup,
}

fn format_unicode_script(value: &str, kind: ScriptKind) -> Option<String> {
    replace_characters(
        &normalize_script_value(value),
        if kind == ScriptKind::Sub {
            subscript
        } else {
            superscript
        },
    )
}

fn format_script(value: &str, kind: ScriptKind) -> String {
    let value = normalize_script_value(value);
    if let Some(unicode) = format_unicode_script(&value, kind) {
        return unicode;
    }

    let prefix = if kind == ScriptKind::Sub { "_" } else { "^" };
    if value.chars().count() == 1
        || (kind == ScriptKind::Sub
            && !value.is_empty()
            && value.chars().all(|c| c.is_ascii_alphabetic()))
    {
        return format!("{prefix}{value}");
    }
    format!("{prefix}({value})")
}

fn is_simple_numerator(value: &str) -> bool {
    js::regex!(r"^[\p{L}\p{N}.]+$", "u").find(value).is_some()
}

fn is_simple_denominator(value: &str) -> bool {
    js::regex!(r"^[\p{N}.]+$", "u").find(value).is_some() || value.chars().count() == 1
}

fn format_fraction(numerator: &str, denominator: &str) -> String {
    let numerator = trim(numerator);
    let denominator = trim(denominator);
    let numerator = if is_simple_numerator(numerator) {
        numerator.to_string()
    } else {
        format!("({numerator})")
    };
    let denominator = if is_simple_denominator(denominator) {
        denominator.to_string()
    } else {
        format!("({denominator})")
    };
    format!("{numerator}/{denominator}")
}

fn format_root(value: &str, symbol: &str) -> String {
    let value = trim(value);
    if is_simple_numerator(value) {
        format!("{symbol}{value}")
    } else {
        format!("{symbol}({value})")
    }
}

fn replace_all_regex(value: &str, pattern: &'static regress::Regex, replacement: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut last = 0;
    for found in pattern.find_iter(value) {
        result.push_str(&value[last..found.start()]);
        result.push_str(replacement);
        last = found.end();
    }
    result.push_str(&value[last..]);
    result
}

fn normalize_output(value: &str) -> String {
    let value = replace_all_regex(
        value,
        js::regex!(NAMED_OPERATOR_LEFT_SPACING_PATTERN, "u"),
        " ",
    );
    let value = value.replace(NAMED_OPERATOR_START, "");
    let value = replace_all_regex(
        &value,
        js::regex!(NAMED_OPERATOR_RIGHT_SPACING_PATTERN, "u"),
        " ",
    );
    let value = value.replace(NAMED_OPERATOR_END, "");
    let lines: Vec<String> = value
        .split('\n')
        .map(|line| {
            let mut collapsed = String::new();
            let mut in_run = false;
            for character in line.chars() {
                if character == ' ' || character == '\t' {
                    if !in_run {
                        collapsed.push(' ');
                    }
                    in_run = true;
                } else {
                    collapsed.push(character);
                    in_run = false;
                }
            }
            trim(&collapsed).to_string()
        })
        .collect();
    let last = lines.len().saturating_sub(1);
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(index, line)| !line.is_empty() || (*index > 0 && *index < last))
        .map(|(_, line)| line.as_str())
        .collect();
    trim(&kept.join("\n")).to_string()
}

enum LayoutNode {
    Fraction {
        numerator: String,
        denominator: String,
    },
    Operator {
        operator: String,
        lower: Option<String>,
        upper: Option<String>,
    },
    Script {
        lower: Option<String>,
        upper: Option<String>,
    },
    Matrix {
        lines: Vec<String>,
        baseline: usize,
    },
}

struct Layout {
    lines: Vec<String>,
    width: usize,
    baseline: usize,
}

fn width_of(text: &str) -> usize {
    visible_width(text) as usize
}

fn pad_layout_line(line: &str, width: usize, centered: bool) -> String {
    let padding = width.saturating_sub(width_of(line));
    let left = if centered { padding / 2 } else { 0 };
    format!("{}{line}{}", " ".repeat(left), " ".repeat(padding - left))
}

fn join_layouts(layouts: &[Layout]) -> Layout {
    if layouts.is_empty() {
        return Layout {
            lines: vec![String::new()],
            width: 0,
            baseline: 0,
        };
    }
    let baseline = layouts
        .iter()
        .map(|layout| layout.baseline)
        .max()
        .unwrap_or(0);
    let below = layouts
        .iter()
        .map(|layout| layout.lines.len() - layout.baseline - 1)
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for row in 0..=baseline + below {
        let mut line = String::new();
        for layout in layouts {
            let source_row = (row + layout.baseline).checked_sub(baseline);
            match source_row.and_then(|source_row| layout.lines.get(source_row)) {
                Some(source) => line.push_str(&pad_layout_line(source, layout.width, false)),
                None => line.push_str(&" ".repeat(layout.width)),
            }
        }
        lines.push(line.trim_end_matches(js::whitespace).to_string());
    }
    Layout {
        lines,
        width: layouts.iter().map(|layout| layout.width).sum(),
        baseline,
    }
}

fn starts_with_whitespace(text: &str) -> bool {
    text.chars().next().is_some_and(js::whitespace)
}

fn ends_with_whitespace(text: &str) -> bool {
    text.chars().next_back().is_some_and(js::whitespace)
}

fn text_layout(text: String) -> Layout {
    Layout {
        width: width_of(&text),
        lines: vec![text],
        baseline: 0,
    }
}

fn render_layout(source: &str, nodes: &[LayoutNode]) -> Layout {
    let mut rendered_lines: Vec<String> = Vec::new();
    let mut first_baseline = 0;
    for source_line in source.split('\n') {
        let mut layouts: Vec<Layout> = Vec::new();
        let mut position = 0;
        let mut previous_node: Option<&LayoutNode> = None;
        for found in js::regex!(LAYOUT_MARKER_PATTERN, "u").find_iter(source_line) {
            let index = found.start();
            let node = found
                .group(1)
                .and_then(|group| source_line[group].parse::<usize>().ok())
                .and_then(|node_index| nodes.get(node_index));
            let Some(node) = node else {
                continue;
            };
            if index > position {
                let sliced = &source_line[position..index];
                let trimmed = if previous_node.is_some() {
                    sliced.trim_start_matches(js::whitespace)
                } else {
                    sliced
                }
                .trim_end_matches(js::whitespace);
                let preserve_leading_space =
                    matches!(previous_node, Some(LayoutNode::Matrix { .. }))
                        && starts_with_whitespace(sliced);
                let preserve_trailing_space =
                    matches!(node, LayoutNode::Matrix { .. }) && ends_with_whitespace(sliced);
                let text = if !trimmed.is_empty() {
                    format!(
                        "{}{trimmed}{}",
                        if preserve_leading_space { " " } else { "" },
                        if preserve_trailing_space { " " } else { "" }
                    )
                } else if preserve_leading_space || preserve_trailing_space {
                    " ".to_string()
                } else {
                    String::new()
                };
                layouts.push(text_layout(text));
            }
            match node {
                LayoutNode::Fraction {
                    numerator,
                    denominator,
                } => {
                    let numerator = render_layout(numerator, nodes);
                    let denominator = render_layout(denominator, nodes);
                    let content_width = numerator.width.max(denominator.width).max(1);
                    let width = content_width + 2;
                    let mut lines: Vec<String> = numerator
                        .lines
                        .iter()
                        .map(|line| pad_layout_line(line, width, true))
                        .collect();
                    lines.push(format!(" {} ", "─".repeat(content_width)));
                    lines.extend(
                        denominator
                            .lines
                            .iter()
                            .map(|line| pad_layout_line(line, width, true)),
                    );
                    layouts.push(Layout {
                        lines,
                        width,
                        baseline: numerator.lines.len(),
                    });
                }
                LayoutNode::Operator {
                    operator,
                    lower,
                    upper,
                } => {
                    let content_width = width_of(operator)
                        .max(lower.as_deref().map_or(0, width_of))
                        .max(upper.as_deref().map_or(0, width_of));
                    let mut lines = Vec::new();
                    if let Some(upper) = upper {
                        lines.push(format!("{} ", pad_layout_line(upper, content_width, true)));
                    }
                    lines.push(format!(
                        "{} ",
                        pad_layout_line(operator, content_width, true)
                    ));
                    if let Some(lower) = lower {
                        lines.push(format!("{} ", pad_layout_line(lower, content_width, true)));
                    }
                    layouts.push(Layout {
                        lines,
                        width: content_width + 1,
                        baseline: usize::from(upper.is_some()),
                    });
                }
                LayoutNode::Script { lower, upper } => {
                    let upper = upper.as_deref().map(|upper| render_layout(upper, nodes));
                    let lower = lower.as_deref().map(|lower| render_layout(lower, nodes));
                    let width = upper
                        .as_ref()
                        .map_or(0, |layout| layout.width)
                        .max(lower.as_ref().map_or(0, |layout| layout.width));
                    let mut lines = Vec::new();
                    if let Some(upper) = &upper {
                        lines.extend(
                            upper
                                .lines
                                .iter()
                                .map(|line| pad_layout_line(line, width, false)),
                        );
                    }
                    lines.push(" ".repeat(width));
                    if let Some(lower) = &lower {
                        lines.extend(
                            lower
                                .lines
                                .iter()
                                .map(|line| pad_layout_line(line, width, false)),
                        );
                    }
                    layouts.push(Layout {
                        lines,
                        width,
                        baseline: upper.as_ref().map_or(0, |layout| layout.lines.len()),
                    });
                }
                LayoutNode::Matrix { lines, baseline } => {
                    let width = lines.iter().map(|line| width_of(line)).max().unwrap_or(0);
                    layouts.push(Layout {
                        lines: lines
                            .iter()
                            .map(|line| pad_layout_line(line, width, false))
                            .collect(),
                        width,
                        baseline: *baseline,
                    });
                }
            }
            position = found.end();
            previous_node = Some(node);
        }
        if position < source_line.len() {
            let sliced = &source_line[position..];
            let trimmed = if previous_node.is_some() {
                sliced.trim_start_matches(js::whitespace)
            } else {
                sliced
            };
            let text = if matches!(previous_node, Some(LayoutNode::Matrix { .. }))
                && starts_with_whitespace(sliced)
            {
                format!(" {trimmed}")
            } else {
                trimmed.to_string()
            };
            layouts.push(text_layout(text));
        }
        let line_layout = join_layouts(&layouts);
        if rendered_lines.is_empty() {
            first_baseline = line_layout.baseline;
        }
        rendered_lines.extend(line_layout.lines);
    }
    Layout {
        width: rendered_lines
            .iter()
            .map(|line| width_of(line))
            .max()
            .unwrap_or(0),
        lines: rendered_lines,
        baseline: first_baseline,
    }
}

fn trailing_layout_marker(text: &str) -> Option<usize> {
    let body = text.strip_suffix(LAYOUT_MARKER_END)?;
    let digits = body.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = &body[digits.len()..];
    if number.is_empty() || !digits.ends_with(LAYOUT_MARKER_START) {
        return None;
    }
    number.parse().ok()
}

fn is_letter(character: char) -> bool {
    character.is_ascii_alphabetic()
}

struct LatexParser<'a> {
    source: Vec<char>,
    layout_nodes: &'a mut Vec<LayoutNode>,
    display: bool,
    position: usize,
    supported: bool,
    stack_fractions: bool,
    script_depth: usize,
}

impl<'a> LatexParser<'a> {
    fn new(source: &str, layout_nodes: &'a mut Vec<LayoutNode>, display: bool) -> Self {
        Self {
            source: source.chars().collect(),
            layout_nodes,
            display,
            position: 0,
            supported: true,
            stack_fractions: true,
            script_depth: 0,
        }
    }

    fn at(&self, position: usize) -> Option<char> {
        self.source.get(position).copied()
    }

    fn current(&self) -> Option<char> {
        self.at(self.position)
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.source[start..end].iter().collect()
    }

    fn skip_while(&mut self, predicate: impl Fn(char) -> bool) {
        while self.current().is_some_and(&predicate) {
            self.position += 1;
        }
    }

    fn push_node(&mut self, node: LayoutNode) -> String {
        self.layout_nodes.push(node);
        format!(
            "{LAYOUT_MARKER_START}{}{LAYOUT_MARKER_END}",
            self.layout_nodes.len() - 1
        )
    }

    fn render(&mut self) -> Option<String> {
        let rendered = self.parse_sequence(None);
        if !self.supported || self.position != self.source.len() {
            return None;
        }
        Some(normalize_output(&rendered))
    }

    fn parse_sequence(&mut self, end_character: Option<char>) -> String {
        let mut result = String::new();
        while self.position < self.source.len() {
            let character = self.source[self.position];
            if end_character == Some(character) {
                self.position += 1;
                return result;
            }

            if character == '}' {
                self.supported = false;
                return result;
            }

            if character == '{' {
                self.position += 1;
                result.push_str(&self.parse_sequence(Some('}')));
                continue;
            }

            if character == '\\' {
                let command = self.parse_command();
                if command == NEGATIVE_SPACE {
                    result = result.trim_end_matches(js::whitespace).to_string();
                    if result.ends_with(NAMED_OPERATOR_END) {
                        result.pop();
                    }
                } else {
                    result.push_str(&command);
                }
                continue;
            }

            if character == '^' || character == '_' {
                self.position += 1;
                result = result.trim_end_matches(js::whitespace).to_string();
                let script = self.parse_scripts(character);
                if result.ends_with(NAMED_OPERATOR_END) {
                    result.pop();
                    result.push_str(&script);
                    result.push(NAMED_OPERATOR_END);
                } else {
                    result.push_str(&script);
                }
                continue;
            }

            if js::whitespace(character) {
                result.push_str(&self.parse_whitespace());
                continue;
            }

            if matches!(character, '=' | '<' | '>') {
                result = format!("{} {character} ", result.trim_end_matches(js::whitespace));
                self.position += 1;
                continue;
            }

            if character == '&' {
                self.position += 1;
                continue;
            }

            if character == '~' {
                self.position += 1;
                result.push(' ');
                continue;
            }

            if character == '.'
                && let Some(node_index) = trailing_layout_marker(&result)
                && let Some(LayoutNode::Matrix { lines, .. }) =
                    self.layout_nodes.get_mut(node_index)
                && let Some(last) = lines.last_mut()
            {
                last.push(character);
                self.position += 1;
                continue;
            }

            result.push(character);
            self.position += 1;
        }

        if end_character.is_some() {
            self.supported = false;
        }
        result
    }

    fn parse_scripts(&mut self, initial_marker: char) -> String {
        let mut sub: Option<String> = None;
        let mut sup: Option<String> = None;
        let mut order: Vec<ScriptKind> = Vec::new();

        let kind_of = |marker: char| {
            if marker == '_' {
                ScriptKind::Sub
            } else {
                ScriptKind::Sup
            }
        };
        let mut parse = |parser: &mut Self, marker: char| {
            let kind = kind_of(marker);
            parser.script_depth += 1;
            let value = parser.parse_required_argument(false);
            parser.script_depth -= 1;
            match kind {
                ScriptKind::Sub => sub = Some(value),
                ScriptKind::Sup => sup = Some(value),
            }
            order.push(kind);
        };

        parse(self, initial_marker);
        let mut next_position = self.position;
        while self.at(next_position).is_some_and(js::whitespace) {
            next_position += 1;
        }
        if let Some(next_marker) = self.at(next_position)
            && (next_marker == '^' || next_marker == '_')
            && next_marker != initial_marker
        {
            self.position = next_position + 1;
            parse(self, next_marker);
        }

        let sub_unicode = sub
            .as_deref()
            .and_then(|value| format_unicode_script(value, ScriptKind::Sub));
        let sup_unicode = sup
            .as_deref()
            .and_then(|value| format_unicode_script(value, ScriptKind::Sup));
        let blocks_layout = |value: &Option<String>| {
            value.as_deref().is_some_and(|value| {
                value.contains('/')
                    || (!value.contains(LAYOUT_MARKER_START)
                        && value.chars().count() > 1
                        && !value
                            .chars()
                            .any(|c| c.is_ascii_uppercase() || c == '*' || c == '∗'))
            })
        };
        let can_use_layout = !blocks_layout(&sub) && !blocks_layout(&sup);
        let needs_layout = self.display
            && can_use_layout
            && (self.script_depth > 0
                || (sub.is_some() && sub_unicode.is_none())
                || (sup.is_some() && sup_unicode.is_none()));
        if !needs_layout {
            return order
                .iter()
                .map(|kind| match kind {
                    ScriptKind::Sub => sub_unicode.clone().unwrap_or_else(|| {
                        format_script(sub.as_deref().unwrap_or(""), ScriptKind::Sub)
                    }),
                    ScriptKind::Sup => sup_unicode.clone().unwrap_or_else(|| {
                        format_script(sup.as_deref().unwrap_or(""), ScriptKind::Sup)
                    }),
                })
                .collect();
        }

        self.push_node(LayoutNode::Script {
            lower: sub.as_deref().map(normalize_output),
            upper: sup.as_deref().map(normalize_output),
        })
    }

    fn parse_whitespace(&mut self) -> String {
        self.skip_while(js::whitespace);
        " ".to_string()
    }

    fn parse_command(&mut self) -> String {
        self.position += 1;
        if self.position >= self.source.len() {
            self.supported = false;
            return String::new();
        }

        let first = self.source[self.position];
        if first == '\n' || first == '\r' {
            self.position += 1;
            if first == '\r' && self.current() == Some('\n') {
                self.position += 1;
            }
            return " ".to_string();
        }
        let command = if is_letter(first) {
            let start = self.position;
            self.skip_while(is_letter);
            self.slice(start, self.position)
        } else {
            self.position += 1;
            first.to_string()
        };
        let command = command.as_str();

        if command == "\\" {
            return "\n".to_string();
        }
        if is_spacing_command(command) {
            return " ".to_string();
        }
        if is_negative_spacing_command(command) {
            return NEGATIVE_SPACE.to_string();
        }
        if is_font_switch_command(command) {
            self.skip_while(js::whitespace);
            return String::new();
        }
        if is_ignored_command(command) {
            return String::new();
        }
        if matches!(command, "{" | "}" | "$" | "%" | "#" | "_" | "&") {
            return command.to_string();
        }
        if command == "|" {
            return "‖".to_string();
        }
        if command == "not" {
            let value = self.parse_required_argument(false);
            let value = trim(&value);
            if let Some(negated) = negated_symbol(value) {
                return format!(" {negated} ");
            }
            let mut characters = value.chars();
            let Some(first) = characters.next() else {
                self.supported = false;
                return String::new();
            };
            return format!(" {first}\u{338}{} ", characters.as_str());
        }
        if is_limit_operator(command) {
            return self.parse_operator(command, false, true, true);
        }

        if let Some(symbol) = symbol(command) {
            if is_display_limit_symbol(command) {
                return self.parse_operator(symbol, true, true, false);
            }
            return if command == "cdot" || command == "times" || is_relation_command(command) {
                format!(" {symbol} ")
            } else {
                symbol.to_string()
            };
        }
        if is_named_operator(command) {
            return format!("{NAMED_OPERATOR_START}{command}{NAMED_OPERATOR_END}");
        }
        if is_size_command(command) {
            return String::new();
        }
        if command == "left" || command == "middle" || command == "right" {
            if self.current() == Some('.') {
                self.position += 1;
            }
            return String::new();
        }
        if command == "frac" || command == "dfrac" || command == "tfrac" {
            let should_stack = self.display && self.stack_fractions && command != "tfrac";
            let numerator = self.parse_required_argument(!should_stack);
            let denominator = self.parse_required_argument(!should_stack);
            if should_stack {
                return self.push_node(LayoutNode::Fraction {
                    numerator: normalize_output(&numerator),
                    denominator: normalize_output(&denominator),
                });
            }
            return format_fraction(&numerator, &denominator);
        }
        if command == "sqrt" {
            let degree = self.parse_optional_argument();
            let degree = degree.as_deref().map(trim);
            let value = self.parse_required_argument(true);
            return match degree {
                None | Some("2") => format_root(&value, "√"),
                Some("3") => format_root(&value, "∛"),
                Some("4") => format_root(&value, "∜"),
                Some(degree) => {
                    format!(
                        "{}{}",
                        format_script(degree, ScriptKind::Sup),
                        format_root(&value, "√")
                    )
                }
            };
        }
        if command == "boxed" || command == "fbox" {
            return format!("[{}]", trim(&self.parse_required_argument(true)));
        }
        if command == "binom" || command == "dbinom" || command == "tbinom" {
            let top = self.parse_required_argument(true);
            let bottom = self.parse_required_argument(true);
            return format!("({top} choose {bottom})");
        }
        if let Some(accent) = accent(command) {
            let value = self.parse_required_argument(true);
            return if value.chars().count() == 1 {
                format!("{value}{accent}")
            } else {
                format!("{command}({value})")
            };
        }
        if command == "mathbb" {
            let value = self.parse_required_argument(true);
            return value
                .chars()
                .map(|character| {
                    let mut buffer = [0; 4];
                    blackboard(character.encode_utf8(&mut buffer))
                        .map_or_else(|| character.to_string(), str::to_string)
                })
                .collect();
        }
        if command == "operatorname" {
            let starred = self.current() == Some('*');
            if starred {
                self.position += 1;
            }
            let argument = self.parse_required_argument(true);
            let operator = normalize_output(&argument);
            return self.parse_operator(trim(&operator), false, starred, true);
        }
        if command == "mod" || command == "bmod" {
            return " mod ".to_string();
        }
        if command == "pmod" || command == "pod" {
            let value = self.parse_required_argument(true);
            let value = trim(&value);
            return if command == "pmod" {
                format!(" (mod {value})")
            } else {
                format!(" ({value})")
            };
        }
        if command == "overset" || command == "stackrel" {
            let upper = self.parse_required_argument(true);
            let value = self.parse_required_argument(true);
            return format!("{}{}", trim(&value), format_script(&upper, ScriptKind::Sup));
        }
        if command == "underset" {
            let lower = self.parse_required_argument(true);
            let value = self.parse_required_argument(true);
            return format!("{}{}", trim(&value), format_script(&lower, ScriptKind::Sub));
        }
        if is_plain_wrapper(command) {
            let value = self.parse_required_argument(true);
            return if command.starts_with("text") || command == "mbox" {
                value
            } else {
                trim(&value).to_string()
            };
        }
        if command == "begin" {
            return self.parse_environment();
        }
        if command == "end" {
            self.supported = false;
            return String::new();
        }

        self.supported = false;
        format!("\\{command}")
    }

    fn parse_limits_modifier(&self, position: usize) -> Option<(bool, usize)> {
        for (name, limits) in [("limits", true), ("nolimits", false)] {
            let needle: Vec<char> = format!("\\{name}").chars().collect();
            if self.source[position..].starts_with(&needle)
                && !self.at(position + needle.len()).is_some_and(is_letter)
            {
                return Some((limits, position + needle.len()));
            }
        }
        None
    }

    fn parse_operator(
        &mut self,
        operator: &str,
        script_lower_style: bool,
        display_limits: bool,
        spaced: bool,
    ) -> String {
        let mut use_display_limits = display_limits;
        let mut modifier_position = self.position;
        while self
            .at(modifier_position)
            .is_some_and(|c| c == ' ' || c == '\t')
        {
            modifier_position += 1;
        }
        if let Some((limits, end)) = self.parse_limits_modifier(modifier_position) {
            use_display_limits = limits;
            self.position = end;
        }

        let mut lower: Option<String> = None;
        let mut upper: Option<String> = None;
        loop {
            let mut script_position = self.position;
            while self
                .at(script_position)
                .is_some_and(|c| c == ' ' || c == '\t')
            {
                script_position += 1;
            }
            let kind = self.at(script_position);
            if kind != Some('_') && kind != Some('^') {
                break;
            }
            self.position = script_position + 1;
            let argument = self.parse_required_argument(false);
            let value = normalize_output(&argument).replace(' ', "");
            if kind == Some('_') {
                if lower.is_some() {
                    self.supported = false;
                }
                lower = Some(value);
            } else {
                if upper.is_some() {
                    self.supported = false;
                }
                upper = Some(value);
            }
        }

        if self.display && use_display_limits && (lower.is_some() || upper.is_some()) {
            return self.push_node(LayoutNode::Operator {
                operator: operator.to_string(),
                lower,
                upper,
            });
        }

        let mut rendered = operator.to_string();
        if let Some(lower) = &lower {
            if script_lower_style {
                rendered.push_str(&format_script(lower, ScriptKind::Sub));
            } else {
                rendered.push_str(&format!("[{lower}]"));
            }
        }
        if let Some(upper) = &upper {
            rendered.push_str(&format_script(upper, ScriptKind::Sup));
        }
        if spaced {
            format!(" {rendered} ")
        } else {
            rendered
        }
    }

    fn parse_required_argument(&mut self, stack_fractions: bool) -> String {
        let previous = self.stack_fractions;
        self.stack_fractions = previous && stack_fractions;
        let value = self.parse_required_argument_value();
        self.stack_fractions = previous;
        value
    }

    fn parse_required_argument_value(&mut self) -> String {
        self.skip_while(js::whitespace);
        if self.position >= self.source.len() {
            self.supported = false;
            return String::new();
        }
        match self.source[self.position] {
            '{' => {
                self.position += 1;
                self.parse_sequence(Some('}'))
            }
            '\\' => self.parse_command(),
            value => {
                self.position += 1;
                value.to_string()
            }
        }
    }

    fn parse_optional_argument(&mut self) -> Option<String> {
        self.skip_while(|c| c == ' ' || c == '\t');
        if self.current() != Some('[') {
            return None;
        }
        let Some(end) = self.source[self.position + 1..]
            .iter()
            .position(|c| *c == ']')
            .map(|offset| self.position + 1 + offset)
        else {
            self.supported = false;
            return None;
        };
        let value = self.slice(self.position + 1, end);
        self.position = end + 1;
        Some(self.render_nested(&value, true))
    }

    fn read_raw_group(&mut self) -> Option<String> {
        self.skip_while(|c| c == ' ' || c == '\t');
        if self.current() != Some('{') {
            self.supported = false;
            return None;
        }

        self.position += 1;
        let start = self.position;
        let mut depth = 1;
        while self.position < self.source.len() {
            let character = self.source[self.position];
            if character == '\\' {
                self.position += 2;
                continue;
            }
            if character == '{' {
                depth += 1;
            }
            if character == '}' {
                depth -= 1;
            }
            if depth == 0 {
                let value = self.slice(start, self.position);
                self.position += 1;
                return Some(value);
            }
            self.position += 1;
        }
        self.supported = false;
        None
    }

    fn split_environment_rows(body: &str) -> Vec<String> {
        let mut rows = Vec::new();
        let mut last = 0;
        for found in js::regex!(r"\\\\(?:\[[^\]\n]*\])?", "").find_iter(body) {
            rows.push(body[last..found.start()].to_string());
            last = found.end();
        }
        rows.push(body[last..].to_string());
        rows
    }

    fn strip_leading_group(body: &str) -> String {
        match js::regex!(r"^\s*\{[^}]*\}", "").find(body) {
            Some(found) => body[found.end()..].to_string(),
            None => body.to_string(),
        }
    }

    fn find_end_marker(&self, marker: &str) -> Option<usize> {
        let needle: Vec<char> = marker.chars().collect();
        (self.position..self.source.len()).find(|start| self.source[*start..].starts_with(&needle))
    }

    fn parse_environment(&mut self) -> String {
        let Some(environment) = self.read_raw_group().filter(|name| !name.is_empty()) else {
            return String::new();
        };
        let end_marker = format!("\\end{{{environment}}}");
        let Some(end) = self.find_end_marker(&end_marker) else {
            self.supported = false;
            return String::new();
        };
        let body = self.slice(self.position, end);
        self.position = end + end_marker.chars().count();
        let environment = environment.as_str();

        if matches!(environment, "equation" | "equation*" | "displaymath") {
            return trim(&self.render_nested(&body, true)).to_string();
        }

        if matches!(
            environment,
            "aligned"
                | "align"
                | "align*"
                | "alignedat"
                | "alignat"
                | "alignat*"
                | "gather"
                | "gathered"
                | "multline"
                | "multline*"
                | "split"
        ) {
            let aligned_at = matches!(environment, "alignedat" | "alignat" | "alignat*");
            let aligned_body = if aligned_at {
                Self::strip_leading_group(&body)
            } else {
                body.clone()
            };
            let mut rendered_rows = Vec::new();
            for row in Self::split_environment_rows(&aligned_body) {
                let cells: Vec<&str> = row.split('&').collect();
                let source = if aligned_at {
                    cells
                        .chunks(2)
                        .map(|pair| pair.concat())
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    cells.concat()
                };
                let rendered = self.render_nested(&source, true);
                let rendered = trim(&rendered);
                if !rendered.is_empty() {
                    rendered_rows.push(rendered.to_string());
                }
            }
            return rendered_rows.join("\n");
        }

        if environment == "cases" || environment == "cases*" {
            return self.render_cases(&body);
        }

        if matches!(
            environment,
            "array"
                | "matrix"
                | "smallmatrix"
                | "pmatrix"
                | "bmatrix"
                | "Bmatrix"
                | "vmatrix"
                | "Vmatrix"
        ) {
            let matrix_body = if environment == "array" {
                Self::strip_leading_group(&body)
            } else {
                body
            };
            return self.render_matrix(environment, &matrix_body);
        }

        self.supported = false;
        body
    }

    fn render_cells(&mut self, body: &str) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        for row in Self::split_environment_rows(body) {
            let cells: Vec<String> = row
                .split('&')
                .map(|cell| trim(&self.render_nested(cell, false)).to_string())
                .collect();
            if cells.iter().any(|cell| !cell.is_empty()) {
                rows.push(cells);
            }
        }
        rows
    }

    fn render_cases(&mut self, body: &str) -> String {
        let rows = self.render_cells(body);
        let strip_trailing_comma = |value: &str| -> String {
            let trimmed = value.trim_end_matches(js::whitespace);
            match trimmed.strip_suffix(',') {
                Some(stripped) => stripped.to_string(),
                None => value.to_string(),
            }
        };
        let value_width = rows
            .iter()
            .map(|row| {
                width_of(&strip_trailing_comma(
                    row.first().map_or("", String::as_str),
                ))
            })
            .max()
            .unwrap_or(0);
        let contents: Vec<String> = rows
            .iter()
            .map(|row| {
                let value = strip_trailing_comma(row.first().map_or("", String::as_str));
                let condition = row.get(1).map_or("", String::as_str);
                if condition.is_empty() {
                    return value;
                }
                let condition_prefix = if starts_with_condition_word(condition) {
                    " "
                } else {
                    " if "
                };
                format!(
                    "{value}{}{condition_prefix}{condition}",
                    PROTECTED_SPACE
                        .to_string()
                        .repeat(value_width.saturating_sub(width_of(&value)))
                )
            })
            .collect();
        if contents.len() <= 1 {
            return match contents.first() {
                None => String::new(),
                Some(content) => format!("⎧ {content}"),
            };
        }

        let middle = contents.len() / 2;
        let mut visual_rows: Vec<Option<String>> = contents.into_iter().map(Some).collect();
        if visual_rows.len().is_multiple_of(2) {
            visual_rows.insert(middle, None);
        }
        let last = visual_rows.len() - 1;
        let lines: Vec<String> = visual_rows
            .iter()
            .enumerate()
            .map(|(index, content)| {
                let delimiter = if index == 0 {
                    "⎧"
                } else if index == last {
                    "⎩"
                } else {
                    "⎨"
                };
                match content {
                    None => delimiter.to_string(),
                    Some(content) => format!("{delimiter} {content}"),
                }
            })
            .collect();
        self.push_node(LayoutNode::Matrix {
            lines,
            baseline: middle,
        })
    }

    fn render_matrix(&mut self, environment: &str, body: &str) -> String {
        let matrix = self.render_cells(body);
        let column_count = matrix.iter().map(Vec::len).max().unwrap_or(0);
        let column_widths: Vec<usize> = (0..column_count)
            .map(|column| {
                matrix
                    .iter()
                    .map(|row| width_of(row.get(column).map_or("", String::as_str)))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let rows: Vec<String> = matrix
            .iter()
            .map(|row| {
                (0..column_count)
                    .map(|column| {
                        let cell = row.get(column).map_or("", String::as_str);
                        format!(
                            "{cell}{}",
                            PROTECTED_SPACE
                                .to_string()
                                .repeat(column_widths[column].saturating_sub(width_of(cell)))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" │ ")
            })
            .collect();

        let lines: Vec<String> = if matches!(environment, "array" | "matrix" | "smallmatrix") {
            rows
        } else {
            let delimiter: [&str; 6] = match environment {
                "pmatrix" => ["⎛", "⎞", "⎜", "⎟", "⎝", "⎠"],
                "bmatrix" => ["⎡", "⎤", "⎢", "⎥", "⎣", "⎦"],
                "Bmatrix" => ["⎧", "⎫", "⎨", "⎬", "⎩", "⎭"],
                "vmatrix" => ["│", "│", "│", "│", "│", "│"],
                "Vmatrix" => ["║", "║", "║", "║", "║", "║"],
                _ => {
                    self.supported = false;
                    return rows.join("\n");
                }
            };
            let last = rows.len().saturating_sub(1);
            rows.iter()
                .enumerate()
                .map(|(index, row)| {
                    let left = if index == 0 {
                        delimiter[0]
                    } else if index == last {
                        delimiter[4]
                    } else {
                        delimiter[2]
                    };
                    let right = if index == 0 {
                        delimiter[1]
                    } else if index == last {
                        delimiter[5]
                    } else {
                        delimiter[3]
                    };
                    format!("{left} {row} {right}")
                })
                .collect()
        };

        if lines.len() <= 1 {
            return lines.into_iter().next().unwrap_or_default();
        }
        self.push_node(LayoutNode::Matrix { lines, baseline: 0 })
    }

    fn render_nested(&mut self, source: &str, stack_fractions: bool) -> String {
        let display = self.display && stack_fractions;
        let rendered = LatexParser::new(source, &mut *self.layout_nodes, display).render();
        match rendered {
            Some(rendered) => rendered,
            None => {
                self.supported = false;
                source.to_string()
            }
        }
    }
}

fn starts_with_condition_word(condition: &str) -> bool {
    let lowered = condition.to_lowercase();
    ["if", "when", "for", "otherwise"].iter().any(|word| {
        lowered.starts_with(word)
            && !lowered[word.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RenderLatexOptions {
    pub display: bool,
}

pub fn render_latex(source: &str, options: RenderLatexOptions) -> Option<String> {
    let mut layout_nodes: Vec<LayoutNode> = Vec::new();
    let rendered = LatexParser::new(source, &mut layout_nodes, options.display).render()?;
    let protected = PROTECTED_SPACE.to_string();
    if layout_nodes.is_empty() {
        return Some(rendered.replace(&protected, " "));
    }
    let lines = render_layout(&rendered, &layout_nodes).lines;
    let indentation = lines
        .iter()
        .filter(|line| !trim(line).is_empty())
        .map(|line| line.chars().count() - line.trim_start_matches(js::whitespace).chars().count())
        .min();
    let joined = lines
        .iter()
        .map(|line| {
            let sliced: String = match indentation {
                Some(indentation) => line.chars().skip(indentation).collect(),
                None => String::new(),
            };
            sliced.trim_end_matches(js::whitespace).to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(
        joined
            .trim_end_matches(js::whitespace)
            .replace(&protected, " "),
    )
}

fn symbol(key: &str) -> Option<&'static str> {
    Some(match key {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ϵ",
        "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "varkappa" => "ϰ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "varpi" => "ϖ",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "ϕ",
        "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "div" => "÷",
        "cdot" => "·",
        "ast" => "∗",
        "star" => "⋆",
        "circ" => "∘",
        "bullet" => "•",
        "oplus" => "⊕",
        "ominus" => "⊖",
        "otimes" => "⊗",
        "oslash" => "⊘",
        "odot" => "⊙",
        "bigcirc" => "○",
        "dagger" => "†",
        "ddagger" => "‡",
        "amalg" => "⨿",
        "uplus" => "⊎",
        "sqcap" => "⊓",
        "sqcup" => "⊔",
        "bowtie" => "⋈",
        "Join" => "⋈",
        "ltimes" => "⋉",
        "rtimes" => "⋊",
        "leftouterjoin" => "⟕",
        "rightouterjoin" => "⟖",
        "fullouterjoin" => "⟗",
        "triangleleft" => "◁",
        "triangleright" => "▷",
        "wr" => "≀",
        "cap" => "∩",
        "cup" => "∪",
        "bigcap" => "⋂",
        "bigcup" => "⋃",
        "bigwedge" => "⋀",
        "bigvee" => "⋁",
        "bigsqcup" => "⨆",
        "biguplus" => "⨄",
        "bigoplus" => "⨁",
        "bigotimes" => "⨂",
        "bigodot" => "⨀",
        "setminus" => "∖",
        "in" => "∈",
        "notin" => "∉",
        "ni" => "∋",
        "subset" => "⊂",
        "supset" => "⊃",
        "subseteq" => "⊆",
        "supseteq" => "⊇",
        "sqsubset" => "⊏",
        "sqsupset" => "⊐",
        "sqsubseteq" => "⊑",
        "sqsupseteq" => "⊒",
        "prec" => "≺",
        "preceq" => "≼",
        "succ" => "≻",
        "succeq" => "≽",
        "ll" => "≪",
        "gg" => "≫",
        "le" => "≤",
        "leq" => "≤",
        "leqslant" => "≤",
        "ge" => "≥",
        "geq" => "≥",
        "geqslant" => "≥",
        "ne" => "≠",
        "neq" => "≠",
        "equiv" => "≡",
        "approx" => "≈",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "asymp" => "≍",
        "doteq" => "≐",
        "propto" => "∝",
        "parallel" => "∥",
        "perp" => "⊥",
        "mid" => "∣",
        "vdash" => "⊢",
        "dashv" => "⊣",
        "models" => "⊨",
        "Vdash" => "⊩",
        "Vvdash" => "⊪",
        "nvdash" => "⊬",
        "nvDash" => "⊭",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "neg" => "¬",
        "land" => "∧",
        "wedge" => "∧",
        "lor" => "∨",
        "vee" => "∨",
        "to" => "→",
        "rightarrow" => "→",
        "longrightarrow" => "→",
        "leftarrow" => "←",
        "longleftarrow" => "←",
        "gets" => "←",
        "leftrightarrow" => "↔",
        "longleftrightarrow" => "↔",
        "hookleftarrow" => "↩",
        "hookrightarrow" => "↪",
        "twoheadleftarrow" => "↞",
        "twoheadrightarrow" => "↠",
        "leftharpoonup" => "↼",
        "leftharpoondown" => "↽",
        "rightharpoonup" => "⇀",
        "rightharpoondown" => "⇁",
        "rightleftharpoons" => "⇌",
        "leftrightharpoons" => "⇋",
        "nearrow" => "↗",
        "searrow" => "↘",
        "swarrow" => "↙",
        "nwarrow" => "↖",
        "rightsquigarrow" => "⇝",
        "leadsto" => "⇝",
        "Rightarrow" => "⇒",
        "Longrightarrow" => "⇒",
        "Leftarrow" => "⇐",
        "Longleftarrow" => "⇐",
        "Leftrightarrow" => "⇔",
        "Longleftrightarrow" => "⇔",
        "implies" => "⇒",
        "iff" => "⇔",
        "mapsto" => "↦",
        "longmapsto" => "↦",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "partial" => "∂",
        "nabla" => "∇",
        "int" => "∫",
        "iint" => "∬",
        "iiint" => "∭",
        "oint" => "∮",
        "sum" => "∑",
        "prod" => "∏",
        "coprod" => "∐",
        "infty" => "∞",
        "emptyset" => "∅",
        "varnothing" => "∅",
        "angle" => "∠",
        "therefore" => "∴",
        "because" => "∵",
        "aleph" => "ℵ",
        "beth" => "ℶ",
        "gimel" => "ℷ",
        "daleth" => "ℸ",
        "top" => "⊤",
        "bot" => "⊥",
        "triangle" => "△",
        "square" => "□",
        "lozenge" => "◊",
        "checkmark" => "✓",
        "complement" => "∁",
        "wp" => "℘",
        "prime" => "′",
        "ldots" => "…",
        "dots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "ell" => "ℓ",
        "hbar" => "ℏ",
        "Im" => "ℑ",
        "Re" => "ℜ",
        "langle" => "⟨",
        "rangle" => "⟩",
        "vert" => "|",
        "lvert" => "|",
        "rvert" => "|",
        "Vert" => "‖",
        "lVert" => "‖",
        "rVert" => "‖",
        "lbrace" => "{",
        "rbrace" => "}",
        "backslash" => "\\",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "colon" => ":",
        _ => return None,
    })
}

fn is_named_operator(key: &str) -> bool {
    matches!(
        key,
        "arccos"
            | "arcsin"
            | "arctan"
            | "arg"
            | "cos"
            | "cosh"
            | "cot"
            | "coth"
            | "csc"
            | "deg"
            | "det"
            | "dim"
            | "exp"
            | "gcd"
            | "hom"
            | "inf"
            | "ker"
            | "lg"
            | "lim"
            | "liminf"
            | "limsup"
            | "ln"
            | "log"
            | "max"
            | "min"
            | "Pr"
            | "sec"
            | "sin"
            | "sinh"
            | "sup"
            | "tan"
            | "tanh"
    )
}

fn is_limit_operator(key: &str) -> bool {
    matches!(
        key,
        "argmax"
            | "argmin"
            | "inf"
            | "injlim"
            | "lim"
            | "liminf"
            | "limsup"
            | "max"
            | "min"
            | "projlim"
            | "sup"
    )
}

fn is_display_limit_symbol(key: &str) -> bool {
    matches!(
        key,
        "bigcap"
            | "bigcup"
            | "bigodot"
            | "bigoplus"
            | "bigotimes"
            | "bigsqcup"
            | "biguplus"
            | "bigvee"
            | "bigwedge"
            | "coprod"
            | "int"
            | "iint"
            | "iiint"
            | "oint"
            | "prod"
            | "sum"
    )
}

fn is_relation_command(key: &str) -> bool {
    matches!(
        key,
        "Leftarrow"
            | "Leftrightarrow"
            | "Longleftarrow"
            | "Longleftrightarrow"
            | "Longrightarrow"
            | "Rightarrow"
            | "Join"
            | "Vdash"
            | "Vvdash"
            | "approx"
            | "asymp"
            | "bowtie"
            | "cong"
            | "dashv"
            | "fullouterjoin"
            | "doteq"
            | "downarrow"
            | "equiv"
            | "ge"
            | "geq"
            | "geqslant"
            | "gets"
            | "gg"
            | "hookleftarrow"
            | "hookrightarrow"
            | "iff"
            | "implies"
            | "in"
            | "leadsto"
            | "le"
            | "leftarrow"
            | "leftharpoondown"
            | "leftharpoonup"
            | "leftrightarrow"
            | "leftrightharpoons"
            | "leftouterjoin"
            | "leq"
            | "leqslant"
            | "ll"
            | "longleftarrow"
            | "longleftrightarrow"
            | "longmapsto"
            | "longrightarrow"
            | "ltimes"
            | "mapsto"
            | "mid"
            | "models"
            | "ne"
            | "nearrow"
            | "neq"
            | "ni"
            | "notin"
            | "nvdash"
            | "nvDash"
            | "nwarrow"
            | "parallel"
            | "perp"
            | "prec"
            | "preceq"
            | "propto"
            | "rightharpoondown"
            | "rightharpoonup"
            | "rightleftharpoons"
            | "rightouterjoin"
            | "rightarrow"
            | "rightsquigarrow"
            | "rtimes"
            | "searrow"
            | "sim"
            | "simeq"
            | "sqsubset"
            | "sqsubseteq"
            | "sqsupset"
            | "sqsupseteq"
            | "subset"
            | "subseteq"
            | "succ"
            | "succeq"
            | "supset"
            | "supseteq"
            | "swarrow"
            | "to"
            | "triangleleft"
            | "triangleright"
            | "twoheadleftarrow"
            | "twoheadrightarrow"
            | "uparrow"
            | "vdash"
    )
}

fn negated_symbol(key: &str) -> Option<&'static str> {
    Some(match key {
        "<" => "≮",
        ">" => "≯",
        "=" => "≠",
        "∈" => "∉",
        "∋" => "∌",
        "∣" => "∤",
        "∥" => "∦",
        "∼" => "≁",
        "≃" => "≄",
        "≅" => "≇",
        "≈" => "≉",
        "≡" => "≢",
        "≤" => "≰",
        "≥" => "≱",
        "≺" => "⊀",
        "≻" => "⊁",
        "⊂" => "⊄",
        "⊃" => "⊅",
        "⊆" => "⊈",
        "⊇" => "⊉",
        "⊢" => "⊬",
        "⊨" => "⊭",
        "↔" => "↮",
        "←" => "↚",
        "→" => "↛",
        "⇒" => "⇏",
        "⇐" => "⇍",
        "⇔" => "⇎",
        "≼" => "⋠",
        "≽" => "⋡",
        _ => return None,
    })
}

fn blackboard(key: &str) -> Option<&'static str> {
    Some(match key {
        "C" => "ℂ",
        "H" => "ℍ",
        "N" => "ℕ",
        "P" => "ℙ",
        "Q" => "ℚ",
        "R" => "ℝ",
        "Z" => "ℤ",
        _ => return None,
    })
}

fn superscript(key: &str) -> Option<&'static str> {
    Some(match key {
        "0" => "⁰",
        "1" => "¹",
        "2" => "²",
        "3" => "³",
        "4" => "⁴",
        "5" => "⁵",
        "6" => "⁶",
        "7" => "⁷",
        "8" => "⁸",
        "9" => "⁹",
        "+" => "⁺",
        "-" => "⁻",
        "=" => "⁼",
        "(" => "⁽",
        ")" => "⁾",
        "a" => "ᵃ",
        "b" => "ᵇ",
        "c" => "ᶜ",
        "d" => "ᵈ",
        "e" => "ᵉ",
        "f" => "ᶠ",
        "g" => "ᵍ",
        "h" => "ʰ",
        "i" => "ⁱ",
        "j" => "ʲ",
        "k" => "ᵏ",
        "l" => "ˡ",
        "m" => "ᵐ",
        "n" => "ⁿ",
        "o" => "ᵒ",
        "p" => "ᵖ",
        "r" => "ʳ",
        "s" => "ˢ",
        "t" => "ᵗ",
        "u" => "ᵘ",
        "v" => "ᵛ",
        "w" => "ʷ",
        "x" => "ˣ",
        "y" => "ʸ",
        "z" => "ᶻ",
        _ => return None,
    })
}

fn subscript(key: &str) -> Option<&'static str> {
    Some(match key {
        "0" => "₀",
        "1" => "₁",
        "2" => "₂",
        "3" => "₃",
        "4" => "₄",
        "5" => "₅",
        "6" => "₆",
        "7" => "₇",
        "8" => "₈",
        "9" => "₉",
        "+" => "₊",
        "-" => "₋",
        "=" => "₌",
        "(" => "₍",
        ")" => "₎",
        "a" => "ₐ",
        "e" => "ₑ",
        "h" => "ₕ",
        "i" => "ᵢ",
        "j" => "ⱼ",
        "k" => "ₖ",
        "l" => "ₗ",
        "m" => "ₘ",
        "n" => "ₙ",
        "o" => "ₒ",
        "p" => "ₚ",
        "r" => "ᵣ",
        "s" => "ₛ",
        "t" => "ₜ",
        "u" => "ᵤ",
        "v" => "ᵥ",
        "x" => "ₓ",
        _ => return None,
    })
}

fn is_spacing_command(key: &str) -> bool {
    matches!(
        key,
        "," | ":"
            | ";"
            | " "
            | ">"
            | "enspace"
            | "enskip"
            | "medspace"
            | "quad"
            | "qquad"
            | "thickspace"
            | "thinspace"
    )
}

fn is_negative_spacing_command(key: &str) -> bool {
    matches!(key, "!" | "negmedspace" | "negthickspace" | "negthinspace")
}

fn is_font_switch_command(key: &str) -> bool {
    matches!(key, "bf" | "cal" | "it" | "rm" | "sf" | "sl" | "tt")
}

fn is_ignored_command(key: &str) -> bool {
    matches!(
        key,
        "displaystyle" | "limits" | "nolimits" | "scriptstyle" | "scriptscriptstyle" | "textstyle"
    )
}

fn is_size_command(key: &str) -> bool {
    matches!(
        key,
        "big"
            | "Big"
            | "bigg"
            | "Bigg"
            | "bigl"
            | "Bigl"
            | "biggl"
            | "Biggl"
            | "bigr"
            | "Bigr"
            | "biggr"
            | "Biggr"
    )
}

fn is_plain_wrapper(key: &str) -> bool {
    matches!(
        key,
        "emph"
            | "mathcal"
            | "mathbf"
            | "mathfrak"
            | "mathit"
            | "mathrm"
            | "mathnormal"
            | "mathscr"
            | "mathsf"
            | "mathtt"
            | "mathup"
            | "mbox"
            | "overbrace"
            | "pmb"
            | "smash"
            | "substack"
            | "text"
            | "textbf"
            | "textit"
            | "textmd"
            | "textnormal"
            | "textrm"
            | "textsc"
            | "textsf"
            | "textsl"
            | "texttt"
            | "textup"
            | "underbrace"
            | "bm"
            | "boldsymbol"
    )
}

fn accent(key: &str) -> Option<&'static str> {
    Some(match key {
        "acute" => "\u{301}",
        "bar" => "\u{305}",
        "breve" => "\u{306}",
        "check" => "\u{30c}",
        "ddot" => "\u{308}",
        "dot" => "\u{307}",
        "grave" => "\u{300}",
        "hat" => "\u{302}",
        "mathring" => "\u{30a}",
        "overleftarrow" => "\u{20d6}",
        "overleftrightarrow" => "\u{20e1}",
        "overline" => "\u{305}",
        "overrightarrow" => "\u{20d7}",
        "tilde" => "\u{303}",
        "underline" => "\u{332}",
        "vec" => "\u{20d7}",
        "widehat" => "\u{302}",
        "widetilde" => "\u{303}",
        _ => return None,
    })
}
