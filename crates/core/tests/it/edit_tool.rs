use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use pixy_agent::types::AgentToolResult;
use pixy_core::core::tools::{
    edit::{EditOperations, EditToolOptions, create_edit_tool_definition, prepare_edit_arguments},
    edit_diff::{Edit, compute_edits_diff},
    path_utils::{FileError, FileFuture},
    write::create_write_tool_definition,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    patch_support::apply_patch,
    tool_support::{ToolHarness, run_tool, run_tool_error, text_output},
};

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn details(result: &AgentToolResult) -> &Value {
    result.details.as_ref().unwrap()
}

fn detail_text<'a>(result: &'a AgentToolResult, key: &str) -> &'a str {
    details(result)[key].as_str().unwrap()
}

struct Fixture {
    dir: TempDir,
    harness: ToolHarness,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let harness = ToolHarness::new(dir.path());
    Fixture { dir, harness }
}

impl Fixture {
    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> String {
        let path = self.dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path_text(&path)
    }

    fn edit(&self) -> pixy_agent::types::AgentTool {
        self.harness.tool(create_edit_tool_definition(None))
    }

    fn write(&self) -> pixy_agent::types::AgentTool {
        self.harness.tool(create_write_tool_definition(None))
    }

    async fn run_edit(&self, args: Value) -> AgentToolResult {
        run_tool(&self.edit(), args, None).await.unwrap()
    }

    async fn edit_error(&self, args: Value) -> String {
        run_tool_error(&self.edit(), args).await
    }

    fn read(&self, path: &str) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }
}

#[tokio::test]
async fn writes_file_contents() {
    let fixture = fixture();
    let file = path_text(&fixture.dir.path().join("write-test.txt"));

    let result = run_tool(
        &fixture.write(),
        json!({"path": file, "content": "Test content"}),
        None,
    )
    .await
    .unwrap();

    assert_eq!(
        text_output(&result),
        format!("Successfully wrote to {file}")
    );
    assert!(result.details.is_none());
    assert_eq!(fixture.read(&file), b"Test content");
}

#[tokio::test]
async fn creates_parent_directories() {
    let fixture = fixture();
    let file = path_text(
        &fixture
            .dir
            .path()
            .join("nested")
            .join("dir")
            .join("test.txt"),
    );

    let result = run_tool(
        &fixture.write(),
        json!({"path": file, "content": "Nested content"}),
        None,
    )
    .await
    .unwrap();

    assert!(text_output(&result).contains("Successfully wrote"));
    assert_eq!(fixture.read(&file), b"Nested content");
}

#[tokio::test]
async fn replaces_text_in_a_file() {
    let fixture = fixture();
    let original = "Hello, world!";
    let file = fixture.file("edit-test.txt", original);

    let result = fixture
        .run_edit(json!({"path": file, "edits": [{"oldText": "world", "newText": "testing"}]}))
        .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert!(detail_text(&result, "diff").contains("testing"));
    let patch = detail_text(&result, "patch");
    assert!(patch.contains("--- "));
    assert!(patch.contains("+++ "));
    assert!(patch.contains("@@"));
    assert!(patch.contains("-Hello, world!"));
    assert!(patch.contains("+Hello, testing!"));
    assert_eq!(
        apply_patch(original, patch).as_deref(),
        Some("Hello, testing!")
    );
}

#[tokio::test]
async fn fails_if_text_is_not_found() {
    let fixture = fixture();
    let file = fixture.file("edit-test.txt", "Hello, world!");

    let error = fixture
        .edit_error(
            json!({"path": file, "edits": [{"oldText": "nonexistent", "newText": "testing"}]}),
        )
        .await;

    assert!(error.contains("Could not find the exact text"));
}

#[tokio::test]
async fn includes_enoent_when_the_edit_target_does_not_exist() {
    let fixture = fixture();
    let missing = path_text(&fixture.dir.path().join("missing.txt"));

    let error = fixture
        .edit_error(json!({"path": missing, "edits": [{"oldText": "hello", "newText": "world"}]}))
        .await;

    assert!(error.contains(&format!(
        "Could not edit file: {missing}. Error code: ENOENT."
    )));
}

#[tokio::test]
async fn fails_if_text_appears_multiple_times() {
    let fixture = fixture();
    let file = fixture.file("edit-test.txt", "foo foo foo");

    let error = fixture
        .edit_error(json!({"path": file, "edits": [{"oldText": "foo", "newText": "bar"}]}))
        .await;

    assert!(error.contains("Found 3 occurrences"));
}

#[tokio::test]
async fn replaces_multiple_disjoint_regions_in_one_call() {
    let fixture = fixture();
    let file = fixture.file("edit-multi.txt", "alpha\nbeta\ngamma\ndelta\n");

    let result = fixture
        .run_edit(json!({"path": file, "edits": [
            {"oldText": "alpha\n", "newText": "ALPHA\n"},
            {"oldText": "gamma\n", "newText": "GAMMA\n"}
        ]}))
        .await;

    assert!(text_output(&result).contains("Successfully replaced 2 block(s)"));
    assert_eq!(fixture.read(&file), b"ALPHA\nbeta\nGAMMA\ndelta\n");
    assert!(detail_text(&result, "diff").contains("ALPHA"));
    assert!(detail_text(&result, "diff").contains("GAMMA"));
}

#[tokio::test]
async fn collapses_large_unchanged_gaps_in_multi_edit_diffs() {
    let fixture = fixture();
    let lines: Vec<String> = (1..=600).map(|index| format!("line {index:03}")).collect();
    let file = fixture.file(
        "edit-multi-large-gap.txt",
        format!("{}\n", lines.join("\n")),
    );

    let result = fixture
        .run_edit(json!({"path": file, "edits": [
            {"oldText": "line 100\n", "newText": "LINE 100\n"},
            {"oldText": "line 300\n", "newText": "LINE 300\n"},
            {"oldText": "line 500\n", "newText": "LINE 500\n"}
        ]}))
        .await;

    let diff = detail_text(&result, "diff");
    assert!(diff.contains("LINE 100"));
    assert!(diff.contains("LINE 300"));
    assert!(diff.contains("LINE 500"));
    assert!(diff.contains("..."));
    assert!(!diff.contains("line 250"));
    assert!(diff.split('\n').count() < 50);
}

#[tokio::test]
async fn matches_edits_against_the_original_file_not_incrementally() {
    let fixture = fixture();
    let file = fixture.file("edit-multi-original.txt", "foo\nbar\nbaz\n");

    fixture
        .run_edit(json!({"path": file, "edits": [
            {"oldText": "foo\n", "newText": "foo bar\n"},
            {"oldText": "bar\n", "newText": "BAR\n"}
        ]}))
        .await;

    assert_eq!(fixture.read(&file), b"foo bar\nBAR\nbaz\n");
}

#[tokio::test]
async fn fails_when_edits_is_empty() {
    let fixture = fixture();
    let file = fixture.file("edit-empty-edits.txt", "hello\nworld\n");

    let error = fixture.edit_error(json!({"path": file, "edits": []})).await;

    assert!(error.contains("edits must contain at least one replacement"));
}

#[tokio::test]
async fn fails_when_multi_edit_regions_overlap() {
    let fixture = fixture();
    let file = fixture.file("edit-overlap.txt", "one\ntwo\nthree\n");

    let error = fixture
        .edit_error(json!({"path": file, "edits": [
            {"oldText": "one\ntwo\n", "newText": "ONE\nTWO\n"},
            {"oldText": "two\nthree\n", "newText": "TWO\nTHREE\n"}
        ]}))
        .await;

    assert!(error.contains("overlap"));
}

#[tokio::test]
async fn does_not_partially_apply_edits_when_one_edit_fails() {
    let fixture = fixture();
    let original = "alpha\nbeta\ngamma\n";
    let file = fixture.file("edit-no-partial.txt", original);

    let error = fixture
        .edit_error(json!({"path": file, "edits": [
            {"oldText": "alpha\n", "newText": "ALPHA\n"},
            {"oldText": "missing\n", "newText": "MISSING\n"}
        ]}))
        .await;

    assert!(error.contains("Could not find"));
    assert_eq!(fixture.read(&file), original.as_bytes());
}

#[cfg(unix)]
#[tokio::test]
async fn includes_eacces_for_read_only_files() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    let file = fixture.file("edit-readonly.txt", "hello\n");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();

    let error = fixture
        .edit_error(json!({"path": file, "edits": [{"oldText": "hello", "newText": "world"}]}))
        .await;

    assert!(error.contains(&format!("Could not edit file: {file}. Error code: EACCES.")));
}

struct FailingAccess;

impl EditOperations for FailingAccess {
    fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async { Ok(b"hello\n".to_vec()) })
    }

    fn write_file<'a>(&'a self, _path: &'a Path, _content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async { Err(FileError::new("disk offline")) })
    }
}

#[tokio::test]
async fn includes_the_original_error_message_for_unknown_edit_access_errors() {
    let fixture = fixture();
    let tool = fixture
        .harness
        .tool(create_edit_tool_definition(Some(&EditToolOptions {
            operations: Some(Arc::new(FailingAccess)),
            file_mutation_queue: None,
        })));

    let error = run_tool_error(
        &tool,
        json!({"path": "broken.txt", "edits": [{"oldText": "hello", "newText": "world"}]}),
    )
    .await;

    assert!(error.contains("Could not edit file: broken.txt. Error: disk offline."));
}

#[tokio::test]
async fn includes_enoent_in_the_diff_preview_for_missing_files() {
    let fixture = fixture();
    let missing = path_text(&fixture.dir.path().join("missing-preview.txt"));

    let result = compute_edits_diff(
        &missing,
        &[Edit {
            old_text: "hello".to_owned(),
            new_text: "world".to_owned(),
        }],
        fixture.dir.path(),
        Path::new("/home/user"),
    )
    .await;

    assert_eq!(
        result.unwrap_err().error,
        format!("Could not edit file: {missing}. Error code: ENOENT.")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn includes_eacces_in_the_diff_preview_for_unreadable_files() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    let file = fixture.file("unreadable-preview.txt", "hello\n");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o222)).unwrap();

    let result = compute_edits_diff(
        &file,
        &[Edit {
            old_text: "hello".to_owned(),
            new_text: "world".to_owned(),
        }],
        fixture.dir.path(),
        Path::new("/home/user"),
    )
    .await;

    assert_eq!(
        result.unwrap_err().error,
        format!("Could not edit file: {file}. Error code: EACCES.")
    );
}

#[tokio::test]
async fn uses_the_session_cwd_for_write() {
    let fixture = fixture();

    run_tool(
        &fixture.write(),
        json!({"path": "ctx-cwd-write.txt", "content": "written via ctx.cwd"}),
        None,
    )
    .await
    .unwrap();

    assert_eq!(
        std::fs::read(fixture.dir.path().join("ctx-cwd-write.txt")).unwrap(),
        b"written via ctx.cwd"
    );
}

#[tokio::test]
async fn uses_the_session_cwd_for_edit() {
    let fixture = fixture();
    let file = fixture.file("ctx-cwd-edit.txt", "old text");

    fixture
        .run_edit(json!({"path": "ctx-cwd-edit.txt", "edits": [{"oldText": "old text", "newText": "new text"}]}))
        .await;

    assert_eq!(fixture.read(&file), b"new text");
}

async fn fuzzy_edit(
    name: &str,
    content: &str,
    old_text: &str,
    new_text: &str,
) -> (Fixture, String, AgentToolResult) {
    let fixture = fixture();
    let file = fixture.file(name, content);
    let result = fixture
        .run_edit(json!({"path": file, "edits": [{"oldText": old_text, "newText": new_text}]}))
        .await;
    (fixture, file, result)
}

#[tokio::test]
async fn fuzzy_matches_text_with_trailing_whitespace_stripped() {
    let (fixture, file, result) = fuzzy_edit(
        "trailing-ws.txt",
        "line one   \nline two  \nline three\n",
        "line one\nline two\n",
        "replaced\n",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert_eq!(fixture.read(&file), b"replaced\nline three\n");
}

#[tokio::test]
async fn fuzzy_matches_fullwidth_punctuation_in_chinese_text() {
    let (fixture, file, result) = fuzzy_edit(
        "chinese-punctuation.txt",
        "你好，世界\n你好（世界）\n",
        "你好,世界\n你好(世界)\n",
        "你好，pi\n你好(pi)\n",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert_eq!(fixture.read(&file), "你好，pi\n你好(pi)\n".as_bytes());
}

#[tokio::test]
async fn fuzzy_matches_compatibility_equivalent_unicode_forms() {
    let (fixture, file, result) = fuzzy_edit(
        "unicode-compatibility.txt",
        "ＡＢＣ１２３\ncafe\u{0301}\n",
        "ABC123\ncafé\n",
        "XYZ789\ncoffee\n",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert_eq!(fixture.read(&file), b"XYZ789\ncoffee\n");
}

#[tokio::test]
async fn fuzzy_matches_smart_single_quotes_to_ascii_quotes() {
    let (fixture, file, result) = fuzzy_edit(
        "smart-quotes.txt",
        "console.log(\u{2018}hello\u{2019});\n",
        "console.log('hello');",
        "console.log('world');",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert!(
        String::from_utf8(fixture.read(&file))
            .unwrap()
            .contains("world")
    );
}

#[tokio::test]
async fn fuzzy_matches_smart_double_quotes_to_ascii_quotes() {
    let (fixture, file, result) = fuzzy_edit(
        "smart-double-quotes.txt",
        "const msg = \u{201c}Hello World\u{201d};\n",
        "const msg = \"Hello World\";",
        "const msg = \"Goodbye\";",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert!(
        String::from_utf8(fixture.read(&file))
            .unwrap()
            .contains("Goodbye")
    );
}

#[tokio::test]
async fn fuzzy_matches_unicode_dashes_to_ascii_hyphen() {
    let (fixture, file, result) = fuzzy_edit(
        "unicode-dashes.txt",
        "range: 1\u{2013}5\nbreak\u{2014}here\n",
        "range: 1-5\nbreak-here",
        "range: 10-50\nbreak--here",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert!(
        String::from_utf8(fixture.read(&file))
            .unwrap()
            .contains("10-50")
    );
}

#[tokio::test]
async fn fuzzy_matches_non_breaking_space_to_regular_space() {
    let (fixture, file, result) = fuzzy_edit(
        "nbsp.txt",
        "hello\u{00a0}world\n",
        "hello world",
        "hello universe",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert!(
        String::from_utf8(fixture.read(&file))
            .unwrap()
            .contains("universe")
    );
}

#[tokio::test]
async fn prefers_exact_match_over_fuzzy_match() {
    let (fixture, file, result) = fuzzy_edit(
        "exact-preferred.txt",
        "const x = 'exact';\nconst y = 'other';\n",
        "const x = 'exact';",
        "const x = 'changed';",
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
    assert_eq!(
        fixture.read(&file),
        b"const x = 'changed';\nconst y = 'other';\n"
    );
}

#[tokio::test]
async fn still_fails_when_text_is_not_found_even_with_fuzzy_matching() {
    let fixture = fixture();
    let file = fixture.file("no-match.txt", "completely different content\n");

    let error = fixture
        .edit_error(json!({"path": file, "edits": [{"oldText": "this does not exist", "newText": "replacement"}]}))
        .await;

    assert!(error.contains("Could not find the exact text"));
}

#[tokio::test]
async fn detects_duplicates_after_fuzzy_normalization() {
    let fixture = fixture();
    let file = fixture.file("fuzzy-dups.txt", "hello world   \nhello world\n");

    let error = fixture
        .edit_error(
            json!({"path": file, "edits": [{"oldText": "hello world", "newText": "replaced"}]}),
        )
        .await;

    assert!(error.contains("Found 2 occurrences"));
}

#[tokio::test]
async fn supports_fuzzy_matching_in_multi_edit_mode() {
    let fixture = fixture();
    let file = fixture.file(
        "fuzzy-multi.txt",
        "console.log(\u{2018}hello\u{2019});\nhello\u{00a0}world\n",
    );

    fixture
        .run_edit(json!({"path": file, "edits": [
            {"oldText": "console.log('hello');\n", "newText": "console.log('world');\n"},
            {"oldText": "hello world\n", "newText": "hello universe\n"}
        ]}))
        .await;

    assert_eq!(
        fixture.read(&file),
        b"console.log('world');\nhello universe\n"
    );
}

#[tokio::test]
async fn preserves_the_correct_occurrence_when_fuzzy_replacement_equals_a_nearby_line() {
    let fixture = fixture();
    let original = "replace me   \nafter   \n";
    let file = fixture.file("fuzzy-preserve-duplicate-line.txt", original);

    let result = fixture
        .run_edit(
            json!({"path": file, "edits": [{"oldText": "replace me\n", "newText": "after\n"}]}),
        )
        .await;

    let expected = "after\nafter   \n";
    assert_eq!(fixture.read(&file), expected.as_bytes());
    assert_eq!(
        apply_patch(original, detail_text(&result, "patch")).as_deref(),
        Some(expected)
    );
}

#[tokio::test]
async fn preserves_untouched_lines_and_produces_an_applicable_patch_for_fuzzy_multi_edits() {
    let fixture = fixture();
    let original = [
        "keep before  ",
        "first target  ",
        "first after",
        "keep middle   ",
        "second target  ",
        "second after",
        "keep after  ",
        "",
    ]
    .join("\n");
    let file = fixture.file("fuzzy-preserve-multi.txt", &original);

    let result = fixture
        .run_edit(json!({"path": file, "edits": [
            {"oldText": "first target\nfirst after", "newText": "FIRST\nFIRST2"},
            {"oldText": "second target\nsecond after", "newText": "SECOND\nSECOND2"}
        ]}))
        .await;

    let expected = [
        "keep before  ",
        "FIRST",
        "FIRST2",
        "keep middle   ",
        "SECOND",
        "SECOND2",
        "keep after  ",
        "",
    ]
    .join("\n");
    assert_eq!(fixture.read(&file), expected.as_bytes());
    assert_eq!(
        apply_patch(&original, detail_text(&result, "patch")).as_deref(),
        Some(expected.as_str())
    );
}

async fn edit_bytes(
    name: &str,
    content: &[u8],
    edits: Value,
) -> (Fixture, String, AgentToolResult) {
    let fixture = fixture();
    let file = fixture.file(name, content);
    let result = fixture
        .run_edit(json!({"path": file, "edits": edits}))
        .await;
    (fixture, file, result)
}

#[tokio::test]
async fn matches_lf_old_text_against_crlf_file_content() {
    let (_, _, result) = edit_bytes(
        "crlf-test.txt",
        b"line one\r\nline two\r\nline three\r\n",
        json!([{"oldText": "line two\n", "newText": "replaced line\n"}]),
    )
    .await;

    assert!(text_output(&result).contains("Successfully replaced"));
}

#[tokio::test]
async fn preserves_crlf_line_endings_after_edit() {
    let (fixture, file, _) = edit_bytes(
        "crlf-preserve.txt",
        b"first\r\nsecond\r\nthird\r\n",
        json!([{"oldText": "second\n", "newText": "REPLACED\n"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"first\r\nREPLACED\r\nthird\r\n");
}

#[tokio::test]
async fn preserves_lf_line_endings_for_lf_files() {
    let (fixture, file, _) = edit_bytes(
        "lf-preserve.txt",
        b"first\nsecond\nthird\n",
        json!([{"oldText": "second\n", "newText": "REPLACED\n"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"first\nREPLACED\nthird\n");
}

#[tokio::test]
async fn detects_duplicates_across_crlf_and_lf_variants() {
    let fixture = fixture();
    let file = fixture.file(
        "mixed-endings.txt",
        "hello\r\nworld\r\n---\r\nhello\nworld\n",
    );

    let error = fixture
        .edit_error(json!({"path": file, "edits": [{"oldText": "hello\nworld\n", "newText": "replaced\n"}]}))
        .await;

    assert!(error.contains("Found 2 occurrences"));
}

#[tokio::test]
async fn preserves_utf8_bom_after_edit() {
    let (fixture, file, _) = edit_bytes(
        "bom-test.txt",
        "\u{feff}first\r\nsecond\r\nthird\r\n".as_bytes(),
        json!([{"oldText": "second\n", "newText": "REPLACED\n"}]),
    )
    .await;

    assert_eq!(
        fixture.read(&file),
        "\u{feff}first\r\nREPLACED\r\nthird\r\n".as_bytes()
    );
}

#[tokio::test]
async fn preserves_crlf_line_endings_and_bom_in_multi_edit_mode() {
    let (fixture, file, _) = edit_bytes(
        "bom-crlf-multi.txt",
        "\u{feff}first\r\nsecond\r\nthird\r\nfourth\r\n".as_bytes(),
        json!([
            {"oldText": "second\n", "newText": "SECOND\n"},
            {"oldText": "fourth\n", "newText": "FOURTH\n"}
        ]),
    )
    .await;

    assert_eq!(
        fixture.read(&file),
        "\u{feff}first\r\nSECOND\r\nthird\r\nFOURTH\r\n".as_bytes()
    );
}

#[tokio::test]
async fn writes_crlf_for_inserted_lines_in_crlf_files() {
    let (fixture, file, _) = edit_bytes(
        "crlf-bytes.txt",
        b"first\r\nsecond\r\nthird",
        json!([{"oldText": "second\nthird", "newText": "2a\r\n2b\nthird!"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"first\r\n2a\r\n2b\r\nthird!");
}

#[tokio::test]
async fn writes_lf_for_inserted_lines_in_lf_files() {
    let (fixture, file, _) = edit_bytes(
        "lf-bytes.txt",
        b"first\nsecond\nthird",
        json!([{"oldText": "second\nthird", "newText": "2a\r\n2b\nthird!"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"first\n2a\n2b\nthird!");
}

#[tokio::test]
async fn keeps_crlf_lines_when_the_first_line_ends_with_lf() {
    let (fixture, file, _) = edit_bytes(
        "mixed-lf-first.txt",
        b"a\nb\r\nX = 1\r\n",
        json!([{"oldText": "X = 1", "newText": "X = 2"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"a\nb\r\nX = 2\r\n");
}

#[tokio::test]
async fn keeps_lf_lines_when_the_first_line_ends_with_crlf() {
    let (fixture, file, _) = edit_bytes(
        "mixed-crlf-first.txt",
        b"a\r\nb\nc",
        json!([{"oldText": "c", "newText": "C"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"a\r\nb\nC");
}

#[tokio::test]
async fn keeps_a_lone_cr_in_an_untouched_line() {
    let (fixture, file, _) = edit_bytes(
        "lone-cr.txt",
        b"a\rb\nX = 1\n",
        json!([{"oldText": "X = 1", "newText": "X = 2"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"a\rb\nX = 2\n");
}

#[tokio::test]
async fn gives_inserted_lines_the_line_ending_of_the_line_they_replace_in_multi_edit_mode() {
    let (fixture, file, _) = edit_bytes(
        "mixed-multi.txt",
        b"lf1\nlf2\ncr1\r\ncr2\r\n",
        json!([
            {"oldText": "lf1\n", "newText": "A\nB\n"},
            {"oldText": "cr1\n", "newText": "C\nD\n"}
        ]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"A\nB\nlf2\nC\r\nD\r\ncr2\r\n");
}

#[tokio::test]
async fn keeps_untouched_line_endings_when_fuzzy_matching_widens_the_edit_to_whole_lines() {
    let (fixture, file, _) = edit_bytes(
        "mixed-fuzzy.txt",
        b"a\r\nfoo   \r\nb\n",
        json!([{"oldText": "foo\n", "newText": "FOO\n"}]),
    )
    .await;

    assert_eq!(fixture.read(&file), b"a\r\nFOO\r\nb\n");
}

#[tokio::test]
async fn does_not_merge_a_kept_lone_cr_with_a_line_feed_after_it() {
    let cases = [
        (("b", "\nB"), "a\r\n\nB\nc", "a\n\nB\nc"),
        (("b", ""), "a\r\n\nc", "a\n\nc"),
    ];
    for (index, ((old_text, new_text), written, diffed)) in cases.into_iter().enumerate() {
        let (fixture, file, result) = edit_bytes(
            &format!("cr-seam-{index}.txt"),
            b"a\rb\nc",
            json!([{"oldText": old_text, "newText": new_text}]),
        )
        .await;

        assert_eq!(fixture.read(&file), written.as_bytes());
        assert_eq!(
            apply_patch("a\nb\nc", detail_text(&result, "patch")).as_deref(),
            Some(diffed)
        );
    }
}

#[test]
fn does_not_merge_an_inserted_cr_line_ending_with_a_kept_line_feed_after_it() {
    use pixy_core::core::tools::edit_diff::{
        TextReplacement, apply_replacements_to_original, normalize_to_lf,
    };

    let written = apply_replacements_to_original(
        "a\rb\nc",
        &[TextReplacement {
            match_index: 2,
            match_length: 1,
            new_text: "\r".to_owned(),
        }],
    );

    assert_eq!(normalize_to_lf(&written), "a\n\n\nc");
}

#[test]
fn writes_content_that_normalizes_to_the_diffed_content_for_random_mixed_line_endings() {
    use pixy_core::core::tools::edit_diff::{
        apply_edits_to_normalized_content, apply_replacements_to_original, normalize_to_lf,
    };

    let mut seed: i64 = 1;
    let mut random = |n: usize| -> usize {
        seed = (seed * 1_103_515_245 + 12345) & 0x7fff_ffff;
        ((seed as f64 / 2_147_483_648.0) * n as f64).floor() as usize
    };
    let endings = ["\n", "\r\n", "\r", ""];
    let new_texts = ["", "\n", "X\n", "\nY", "\r", "Z"];
    for _ in 0..3000 {
        let mut original = String::new();
        for _ in 0..random(12) + 1 {
            let word = random(100);
            let padding = if random(5) == 0 { "  " } else { "" };
            original.push_str(&format!("w{word}{padding}{}", endings[random(4)]));
        }
        let normalized = normalize_to_lf(&original);
        let start = random(normalized.len());
        let end = (start + 1 + random(12)).min(normalized.len());
        let old_text = normalized[start..end].to_owned();
        let new_text = new_texts[random(6)].to_owned();
        let Ok(applied) =
            apply_edits_to_normalized_content(&normalized, &[Edit { old_text, new_text }], "f.txt")
        else {
            continue;
        };

        assert_eq!(
            normalize_to_lf(&apply_replacements_to_original(
                &original,
                &applied.replacements
            )),
            applied.new_content
        );
    }
}

#[test]
fn keeps_legacy_fields_out_of_the_public_schema() {
    let definition = create_edit_tool_definition(None);
    let properties = &definition.declaration.parameters["properties"];

    assert!(properties.get("oldText").is_none());
    assert!(properties.get("newText").is_none());
}

#[test]
fn passes_through_valid_edit_input_unchanged() {
    let input = json!({"path": "file.txt", "edits": [{"oldText": "a", "newText": "b"}]});

    assert_eq!(prepare_edit_arguments(input.clone()), input);
}

#[tokio::test]
async fn executes_prepared_legacy_arguments_correctly() {
    let fixture = fixture();
    let file = fixture.file("legacy.txt", "before\n");
    let prepared = prepare_edit_arguments(json!({
        "path": "legacy.txt",
        "oldText": "before",
        "newText": "after"
    }));

    let result = fixture.run_edit(prepared).await;

    assert_eq!(
        text_output(&result),
        "Successfully replaced 1 block(s) in legacy.txt."
    );
    assert_eq!(fixture.read(&file), b"after\n");
}

struct CountingOperations {
    writes: AtomicUsize,
}

impl EditOperations for CountingOperations {
    fn read_file<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async { Ok(b"a\nb\n".to_vec()) })
    }

    fn write_file<'a>(&'a self, _path: &'a Path, _content: &'a str) -> FileFuture<'a, ()> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }

    fn access<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn does_not_write_when_the_edits_cannot_be_applied() {
    let fixture = fixture();
    let operations = Arc::new(CountingOperations {
        writes: AtomicUsize::new(0),
    });
    let tool = fixture
        .harness
        .tool(create_edit_tool_definition(Some(&EditToolOptions {
            operations: Some(operations.clone()),
            file_mutation_queue: None,
        })));

    let error = run_tool_error(
        &tool,
        json!({"path": "f.txt", "edits": [{"oldText": "missing", "newText": "x"}]}),
    )
    .await;

    assert!(error.contains("Could not find the exact text"));
    assert_eq!(operations.writes.load(Ordering::SeqCst), 0);
}
