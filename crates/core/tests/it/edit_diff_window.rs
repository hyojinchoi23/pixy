use pixy_core::core::tools::edit_diff::{
    DEFAULT_CONTEXT_LINES, TextReplacement, generate_diff_string, generate_edit_diff,
    generate_unified_patch,
    jsdiff::{Change, diff_lines},
};
use serde::Deserialize;
use serde_json::Value;

use crate::patch_support::apply_patch;

struct Random {
    state: i32,
}

impl Random {
    fn new(seed: i32) -> Self {
        Self { state: seed }
    }

    fn next(&mut self, max: usize) -> usize {
        self.state = self.state.wrapping_add(0x6d2b_79f5);
        let state = self.state as u32;
        let mut t = ((state ^ (state >> 15)) as i32).wrapping_mul((1 | state) as i32);
        let unsigned = t as u32;
        let mixed = ((unsigned ^ (unsigned >> 7)) as i32).wrapping_mul((61 | unsigned) as i32);
        t = t.wrapping_add(mixed) ^ t;
        let unsigned = t as u32;
        let high = f64::from(unsigned ^ (unsigned >> 14)) / 4_294_967_296.0;
        (high * max as f64).floor() as usize
    }
}

fn apply_replacements(content: &str, replacements: &[TextReplacement]) -> String {
    let mut result = String::new();
    let mut position = 0;
    for replacement in replacements {
        result.push_str(&content[position..replacement.match_index]);
        result.push_str(&replacement.new_text);
        position = replacement.match_index + replacement.match_length;
    }
    result.push_str(&content[position..]);
    result
}

struct RandomCase {
    content: String,
    replacements: Vec<TextReplacement>,
    new_content: String,
}

fn random_case(random: &mut Random, distinct: bool) -> RandomCase {
    let line_count = random.next(400);
    let lines: Vec<String> = (0..line_count)
        .map(|index| {
            if distinct {
                format!("line {index}")
            } else {
                ["a", "b", "", "}"][random.next(4)].to_owned()
            }
        })
        .collect();
    let mut content = lines.join("\n");
    if random.next(2) == 0 {
        content.push('\n');
    }
    let mut replacements = Vec::new();
    let mut position = 0;
    let count = 1 + random.next(4);
    for index in 0..count {
        if position >= content.len() {
            break;
        }
        let match_index = position + random.next((content.len() - position).min(300));
        if match_index >= content.len() {
            break;
        }
        let match_length = 1 + random.next((content.len() - match_index).min(120));
        let new_lines: Vec<String> = (0..random.next(4))
            .map(|line| format!("new {index} {line}"))
            .collect();
        let new_text = if random.next(3) == 0 {
            String::new()
        } else {
            let mut text = new_lines.join("\n");
            if random.next(2) == 0 {
                text.push('\n');
            }
            text
        };
        replacements.push(TextReplacement {
            match_index,
            match_length,
            new_text,
        });
        position = match_index + match_length;
    }
    let new_content = apply_replacements(&content, &replacements);
    RandomCase {
        content,
        replacements,
        new_content,
    }
}

#[test]
fn matches_the_whole_file_diff_and_patch_when_lines_are_distinct() {
    let mut random = Random::new(1);
    for run in 0..2000 {
        let case = random_case(&mut random, true);
        if case.content == case.new_content {
            continue;
        }
        let windowed = generate_edit_diff(
            "f.txt",
            &case.content,
            &case.new_content,
            &case.replacements,
            DEFAULT_CONTEXT_LINES,
        );
        let whole = generate_diff_string(&case.content, &case.new_content, DEFAULT_CONTEXT_LINES);
        assert_eq!(windowed.diff, whole.diff, "run {run}");
        assert_eq!(
            windowed.patch,
            generate_unified_patch(
                "f.txt",
                &case.content,
                &case.new_content,
                DEFAULT_CONTEXT_LINES
            ),
            "run {run}"
        );
        assert_eq!(
            windowed.first_changed_line, whole.first_changed_line,
            "run {run}"
        );
    }
}

#[test]
fn produces_a_patch_that_applies_when_lines_repeat() {
    let mut random = Random::new(2);
    for run in 0..2000 {
        let case = random_case(&mut random, false);
        if case.content == case.new_content {
            continue;
        }
        let diff = generate_edit_diff(
            "f.txt",
            &case.content,
            &case.new_content,
            &case.replacements,
            DEFAULT_CONTEXT_LINES,
        );
        assert_eq!(
            apply_patch(&case.content, &diff.patch).as_deref(),
            Some(case.new_content.as_str()),
            "run {run}"
        );
    }
}

#[test]
fn handles_a_replacement_of_many_lines() {
    let new_text = "x\n".repeat(150_000);
    let replacements = [TextReplacement {
        match_index: 0,
        match_length: 2,
        new_text: new_text.clone(),
    }];
    let changed = format!("{new_text}b\n");
    let diff = generate_edit_diff(
        "f.txt",
        "a\nb\n",
        &changed,
        &replacements,
        DEFAULT_CONTEXT_LINES,
    );
    assert_eq!(
        apply_patch("a\nb\n", &diff.patch).as_deref(),
        Some(changed.as_str())
    );
}

#[test]
fn diffs_a_small_change_in_a_20_mb_file_by_windowing_around_the_replacement() {
    let filler = format!("{}\n", "x".repeat(99));
    let half = filler.repeat(100_000);
    let base = format!("{half}TARGET = 1\n{half}");
    let changed = format!("{half}TARGET = 2\n{half}");
    let replacements = [TextReplacement {
        match_index: half.len(),
        match_length: 10,
        new_text: "TARGET = 2".to_owned(),
    }];
    let diff = generate_edit_diff(
        "big.txt",
        &base,
        &changed,
        &replacements,
        DEFAULT_CONTEXT_LINES,
    );
    let changes: Vec<&str> = diff
        .diff
        .split('\n')
        .filter(|line| line.starts_with(['+', '-']))
        .collect();
    assert_eq!(changes.join("\n"), "-100001 TARGET = 1\n+100001 TARGET = 2");
    assert!(diff.diff.len() < 2000);
}

#[derive(Deserialize)]
struct ExpectedChange {
    value: String,
    added: bool,
    removed: bool,
    count: usize,
}

#[derive(Deserialize)]
struct ExpectedDiff {
    diff: String,
    #[serde(rename = "firstChangedLine")]
    first_changed_line: Option<usize>,
}

#[derive(Deserialize)]
struct ExpectedEditDiff {
    diff: String,
    patch: String,
    #[serde(rename = "firstChangedLine")]
    first_changed_line: Option<usize>,
}

#[derive(Deserialize)]
struct ExpectedReplacement {
    #[serde(rename = "matchIndex")]
    match_index: usize,
    #[serde(rename = "matchLength")]
    match_length: usize,
    #[serde(rename = "newText")]
    new_text: String,
}

#[derive(Deserialize)]
struct WindowCase {
    content: String,
    #[serde(rename = "newContent")]
    new_content: String,
    replacements: Vec<ExpectedReplacement>,
    #[serde(rename = "editDiff")]
    edit_diff: ExpectedEditDiff,
    #[serde(rename = "wholeDiff")]
    whole_diff: ExpectedDiff,
    #[serde(rename = "unifiedPatch")]
    unified_patch: String,
    #[serde(rename = "diffLines")]
    diff_lines: Vec<ExpectedChange>,
}

#[derive(Deserialize)]
struct SmallCase {
    content: String,
    #[serde(rename = "newContent")]
    new_content: String,
    #[serde(rename = "unifiedPatch")]
    unified_patch: String,
    whole: ExpectedDiff,
    #[serde(rename = "diffLines")]
    diff_lines: Vec<ExpectedChange>,
}

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<WindowCase>,
    small: Vec<SmallCase>,
}

fn load_fixture() -> Fixture {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/edit_diff_jsdiff.json"
    ))
    .unwrap();
    serde_json::from_str::<Value>(&text)
        .and_then(serde_json::from_value)
        .unwrap()
}

fn assert_same_changes(actual: &[Change], expected: &[ExpectedChange], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}");
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.value, expected.value, "{label}");
        assert_eq!(actual.added, expected.added, "{label}");
        assert_eq!(actual.removed, expected.removed, "{label}");
        assert_eq!(actual.count, expected.count, "{label}");
    }
}

#[test]
fn matches_the_diff_package_line_diff_display_diff_and_patch_on_recorded_cases() {
    let fixture = load_fixture();
    for (index, case) in fixture.cases.iter().enumerate() {
        let label = format!("case {index}");
        assert_same_changes(
            &diff_lines(&case.content, &case.new_content),
            &case.diff_lines,
            &label,
        );
        let replacements: Vec<TextReplacement> = case
            .replacements
            .iter()
            .map(|replacement| TextReplacement {
                match_index: replacement.match_index,
                match_length: replacement.match_length,
                new_text: replacement.new_text.clone(),
            })
            .collect();
        let windowed = generate_edit_diff(
            "f.txt",
            &case.content,
            &case.new_content,
            &replacements,
            DEFAULT_CONTEXT_LINES,
        );
        assert_eq!(windowed.diff, case.edit_diff.diff, "{label}");
        assert_eq!(windowed.patch, case.edit_diff.patch, "{label}");
        assert_eq!(
            windowed.first_changed_line, case.edit_diff.first_changed_line,
            "{label}"
        );
        let whole = generate_diff_string(&case.content, &case.new_content, DEFAULT_CONTEXT_LINES);
        assert_eq!(whole.diff, case.whole_diff.diff, "{label}");
        assert_eq!(
            whole.first_changed_line, case.whole_diff.first_changed_line,
            "{label}"
        );
        assert_eq!(
            generate_unified_patch(
                "f.txt",
                &case.content,
                &case.new_content,
                DEFAULT_CONTEXT_LINES
            ),
            case.unified_patch,
            "{label}"
        );
    }
}

#[test]
fn matches_the_diff_package_on_edge_inputs() {
    let fixture = load_fixture();
    for (index, case) in fixture.small.iter().enumerate() {
        let label = format!("small case {index}");
        assert_same_changes(
            &diff_lines(&case.content, &case.new_content),
            &case.diff_lines,
            &label,
        );
        assert_eq!(
            generate_unified_patch(
                "f.txt",
                &case.content,
                &case.new_content,
                DEFAULT_CONTEXT_LINES
            ),
            case.unified_patch,
            "{label}"
        );
        let whole = generate_diff_string(&case.content, &case.new_content, DEFAULT_CONTEXT_LINES);
        assert_eq!(whole.diff, case.whole.diff, "{label}");
        assert_eq!(
            whole.first_changed_line, case.whole.first_changed_line,
            "{label}"
        );
    }
}
