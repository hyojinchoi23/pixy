use std::{path::Path, sync::Arc};

use pixy_agent::types::AgentToolResult;
use pixy_core::core::{
    session_environment::SessionEnvironment,
    tools::{
        grep::{GrepOperations, GrepToolOptions, create_grep_tool_definition},
        path_utils::FileFuture,
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::tool_support::{ToolHarness, run_tool, run_tool_error, text_output};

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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn dir_text(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }

    async fn grep(&self, args: Value) -> AgentToolResult {
        let tool = self.harness.tool(create_grep_tool_definition(None));
        run_tool(&tool, args, None).await.unwrap()
    }

    async fn grep_text(&self, args: Value) -> String {
        text_output(&self.grep(args).await)
    }

    async fn grep_error(&self, args: Value) -> String {
        let tool = self.harness.tool(create_grep_tool_definition(None));
        run_tool_error(&tool, args).await
    }
}

fn sorted_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn includes_filename_when_searching_a_single_file() {
    let fixture = fixture();
    let file = fixture.file("example.txt", "first line\nmatch line\nlast line");

    let output = fixture
        .grep_text(json!({"pattern": "match", "path": file}))
        .await;

    assert!(output.contains("example.txt:2: match line"));
}

#[tokio::test]
async fn respects_global_limit_and_includes_context_lines() {
    let fixture = fixture();
    let file = fixture.file(
        "context.txt",
        [
            "before",
            "match one",
            "after",
            "middle",
            "match two",
            "after two",
        ]
        .join("\n"),
    );

    let output = fixture
        .grep_text(json!({"pattern": "match", "path": file, "limit": 1, "context": 1}))
        .await;

    assert!(output.contains("context.txt-1- before"));
    assert!(output.contains("context.txt:2: match one"));
    assert!(output.contains("context.txt-3- after"));
    assert!(output.contains("[1 matches limit reached. Use limit=2 for more, or refine pattern]"));
    assert!(!output.contains("match two"));
}

#[tokio::test]
async fn keeps_context_line_numbers_aligned_when_a_file_contains_a_lone_cr() {
    let fixture = fixture();
    let file = fixture.file("lone-cr.txt", "before\rprogress\nneedle\nafter");

    let output = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1}))
        .await;

    assert!(output.contains("lone-cr.txt-1- before\rprogress"));
    assert!(output.contains("lone-cr.txt:2: needle"));
    assert!(output.contains("lone-cr.txt-3- after"));
}

#[tokio::test]
async fn prints_overlapping_context_once_and_keeps_the_last_matchs_trailing_context() {
    let fixture = fixture();
    let file = fixture.file(
        "rg-context.txt",
        [
            "a",
            "match one",
            "b",
            "match two",
            "match three",
            "c",
            "match four",
        ]
        .join("\n"),
    );

    let output = fixture
        .grep_text(json!({"pattern": "match", "path": file, "context": 1, "limit": 2}))
        .await;

    assert_eq!(
        output.split("\n\n").next().unwrap(),
        [
            "rg-context.txt-1- a",
            "rg-context.txt:2: match one",
            "rg-context.txt-3- b",
            "rg-context.txt:4: match two",
            "rg-context.txt-5- match three",
        ]
        .join("\n")
    );
}

#[tokio::test]
async fn keeps_counting_matches_past_the_byte_cap() {
    let fixture = fixture();
    let line = format!("match {}", "x".repeat(400));
    let file = fixture.file("byte-cap.txt", vec![line; 200].join("\n"));

    let result = fixture
        .grep(json!({"pattern": "match", "path": file, "limit": 150}))
        .await;

    let output = text_output(&result);
    assert!(output.contains("150 matches limit reached"));
    assert!(output.contains("50.0KB limit reached"));
    let details = result.details.unwrap();
    assert_eq!(details["matchLimitReached"], json!(150));
    assert_eq!(details["truncation"]["totalLines"], json!(150));
}

#[tokio::test]
async fn reports_truncation_when_stored_output_ends_exactly_at_the_byte_cap() {
    let fixture = fixture();
    let mut rows = vec!["x".repeat(490); 103];
    rows.push("x".repeat(7));
    rows.push("extra x".to_owned());
    let file = fixture.file("x", rows.join("\n"));

    let result = fixture
        .grep(json!({"pattern": "x", "path": file, "limit": 1000}))
        .await;

    assert!(text_output(&result).contains("[50.0KB limit reached]"));
    assert_eq!(
        result.details.unwrap()["truncation"]["totalLines"],
        json!(105)
    );
}

#[tokio::test]
async fn accepts_a_huge_context_value() {
    let fixture = fixture();
    let file = fixture.file("huge-context.txt", "before\nneedle\nafter");

    let output = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1e30}))
        .await;

    assert_eq!(
        output,
        [
            "huge-context.txt-1- before",
            "huge-context.txt:2: needle",
            "huge-context.txt-3- after"
        ]
        .join("\n")
    );
}

#[tokio::test]
async fn decodes_utf16_files_with_context() {
    let fixture = fixture();
    let bytes: Vec<u8> = "\u{feff}before\nneedle 中文\nafter\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let file = fixture.file("utf16.txt", bytes);

    let output = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1}))
        .await;

    assert_eq!(
        output,
        [
            "utf16.txt-1- before",
            "utf16.txt:2: needle 中文",
            "utf16.txt-3- after"
        ]
        .join("\n")
    );
}

#[tokio::test]
async fn keeps_a_lone_cr_inside_a_line_and_strips_crlf_terminators() {
    let fixture = fixture();
    let file = fixture.file("mixed-cr.txt", "one\rtwo needle\r\nnext\r\n");

    let plain = fixture
        .grep_text(json!({"pattern": "needle", "path": file}))
        .await;
    assert_eq!(plain, "mixed-cr.txt:1: one\rtwo needle");

    let with_context = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1}))
        .await;
    assert_eq!(
        with_context,
        ["mixed-cr.txt:1: one\rtwo needle", "mixed-cr.txt-2- next"].join("\n")
    );
}

#[tokio::test]
async fn does_not_report_the_match_limit_when_exactly_limit_matches_exist() {
    let fixture = fixture();
    let file = fixture.file(
        "exact-limit.txt",
        ["match one", "x", "match two", "y"].join("\n"),
    );

    for context in [0, 1] {
        let exact = fixture
            .grep(json!({"pattern": "match", "path": file, "limit": 2, "context": context}))
            .await;
        assert!(!text_output(&exact).contains("limit reached"));
        assert!(exact.details.is_none());

        let over = fixture
            .grep(json!({"pattern": "match", "path": file, "limit": 1, "context": context}))
            .await;
        assert!(
            text_output(&over)
                .contains("[1 matches limit reached. Use limit=2 for more, or refine pattern]")
        );
        assert_eq!(over.details.unwrap()["matchLimitReached"], json!(1));
    }

    let fractional = fixture
        .grep_text(json!({"pattern": "match", "path": file, "limit": 1.5}))
        .await;
    assert!(
        fractional.contains("[1 matches limit reached. Use limit=2 for more, or refine pattern]")
    );
}

#[tokio::test]
async fn ignores_ripgrep_config_from_the_environment() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("rg-config");
    std::fs::write(&config, "--fixed-strings\n").unwrap();
    let file = dir.path().join("fixture.txt");
    std::fs::write(&file, "aXb\na.b\n").unwrap();
    let config_text = config.to_string_lossy().into_owned();
    let harness = ToolHarness::with_environment(SessionEnvironment::new(
        dir.path(),
        "/home/user",
        move |name| (name == "RIPGREP_CONFIG_PATH").then(|| config_text.clone()),
    ));
    let tool = harness.tool(create_grep_tool_definition(None));

    let result = run_tool(
        &tool,
        json!({"pattern": "a.b", "path": file.to_string_lossy(), "literal": false}),
        None,
    )
    .await
    .unwrap();

    let output = text_output(&result);
    assert!(output.contains("fixture.txt:1: aXb"));
    assert!(output.contains("fixture.txt:2: a.b"));
}

#[tokio::test]
async fn resolves_folder_globs_relative_to_path() {
    let fixture = fixture();
    let repo = fixture.dir.path().join("repo");
    fixture.file("repo/migrations/main/a.js", "hello\n");
    fixture.file("repo/nested/migrations/main/b.js", "hello\n");
    #[cfg(unix)]
    let mut search_paths = vec![repo.to_string_lossy().into_owned()];
    #[cfg(not(unix))]
    let search_paths = vec![repo.to_string_lossy().into_owned()];
    #[cfg(unix)]
    {
        let link = fixture.dir.path().join("repo-link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        search_paths.push(link.to_string_lossy().into_owned());
    }

    for search_path in search_paths {
        let anchored = fixture
            .grep_text(
                json!({"pattern": "hello", "path": search_path, "glob": "migrations/main/*.js"}),
            )
            .await;
        assert_eq!(anchored, "migrations/main/a.js:1: hello");

        let any_depth = fixture
            .grep_text(
                json!({"pattern": "hello", "path": search_path, "glob": "**/migrations/main/*.js"}),
            )
            .await;
        assert_eq!(
            sorted_lines(&any_depth),
            [
                "migrations/main/a.js:1: hello",
                "nested/migrations/main/b.js:1: hello"
            ]
        );

        let dot_slash = fixture
            .grep_text(
                json!({"pattern": "hello", "path": search_path, "glob": "./migrations/main/*.js"}),
            )
            .await;
        assert_eq!(dot_slash, "migrations/main/a.js:1: hello");

        let negated = fixture
            .grep_text(json!({"pattern": "hello", "path": search_path, "glob": "!./migrations/**"}))
            .await;
        assert_eq!(negated, "nested/migrations/main/b.js:1: hello");
    }
}

#[tokio::test]
async fn treats_flag_like_patterns_as_search_text() {
    let fixture = fixture();
    let marker = fixture.dir.path().join("grep-injection-marker");
    let payload = fixture.file(
        "payload.sh",
        format!(
            "#!/bin/sh\necho executed > {}\ncat \"$1\"\n",
            marker.display()
        ),
    );
    fixture.file("target.txt", "target\n");

    let output = fixture
        .grep_text(json!({"pattern": format!("--pre={}", regex::escape(&payload)), "path": fixture.dir_text()}))
        .await;

    assert!(output.contains("No matches found"));
    assert!(!marker.exists());
}

#[tokio::test]
async fn grep_uses_the_session_cwd() {
    let fixture = fixture();
    fixture.file("ctx-cwd-grep.txt", "match in ctx.cwd");

    let output = fixture.grep_text(json!({"pattern": "match"})).await;

    assert!(output.contains("ctx-cwd-grep.txt"));
}

struct AlwaysDirectory;

impl GrepOperations for AlwaysDirectory {
    fn is_directory<'a>(&'a self, _path: &'a Path) -> FileFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn allows_custom_operations_without_a_read_file_hook() {
    let fixture = fixture();
    fixture.file("file.txt", "before\nneedle\nafter\n");
    let tool = fixture
        .harness
        .tool(create_grep_tool_definition(Some(&GrepToolOptions {
            operations: Some(Arc::new(AlwaysDirectory)),
        })));

    let result = run_tool(&tool, json!({"pattern": "needle", "context": 1}), None)
        .await
        .unwrap();

    assert_eq!(
        text_output(&result),
        "file.txt-1- before\nfile.txt:2: needle\nfile.txt-3- after"
    );
}

#[tokio::test]
async fn searches_hidden_files_and_respects_gitignore_inside_a_git_repository() {
    let fixture = fixture();
    std::fs::create_dir(fixture.dir.path().join(".git")).unwrap();
    fixture.file(".gitignore", "ignored.txt\n");
    fixture.file("ignored.txt", "needle ignored\n");
    fixture.file(".hidden/inside.txt", "needle hidden\n");
    fixture.file("src/kept.ts", "needle kept\n");

    let output = fixture.grep_text(json!({"pattern": "needle"})).await;

    assert_eq!(
        sorted_lines(&output),
        [
            ".hidden/inside.txt:1: needle hidden",
            "src/kept.ts:1: needle kept"
        ]
    );
}

#[tokio::test]
async fn filters_by_name_glob_at_any_depth_and_supports_ignore_case_and_literal() {
    let fixture = fixture();
    fixture.file("top.ts", "Needle (1)\n");
    fixture.file("deep/er/inner.ts", "needle (1)\n");
    fixture.file("deep/er/other.js", "needle (1)\n");

    let any_depth = fixture
        .grep_text(json!({"pattern": "needle", "glob": "*.ts", "ignoreCase": true}))
        .await;
    assert_eq!(
        sorted_lines(&any_depth),
        ["deep/er/inner.ts:1: needle (1)", "top.ts:1: Needle (1)"]
    );

    let literal = fixture
        .grep_text(json!({"pattern": "needle (1)", "glob": "*.ts", "literal": true}))
        .await;
    assert_eq!(literal, "deep/er/inner.ts:1: needle (1)");
}

#[tokio::test]
async fn skips_binary_files_found_by_traversal_but_searches_an_explicit_binary_file() {
    let fixture = fixture();
    let binary = fixture.file("binary.bin", b"needle\0more\n");
    fixture.file("text.txt", "needle\n");

    let walked = fixture.grep_text(json!({"pattern": "needle"})).await;
    assert!(walked.contains("text.txt:1: needle"));

    let explicit = fixture
        .grep_text(json!({"pattern": "needle", "path": binary}))
        .await;
    assert!(explicit.contains("binary.bin:1: needle"));
}

#[tokio::test]
async fn truncates_long_lines_and_reports_them() {
    let fixture = fixture();
    fixture.file("long.txt", format!("needle {}\n", "y".repeat(600)));

    let result = fixture.grep(json!({"pattern": "needle"})).await;

    let output = text_output(&result);
    assert!(output.contains("... [truncated]"));
    assert!(
        output.contains("[Some lines truncated to 500 chars. Use read tool to see full lines]")
    );
    assert_eq!(result.details, Some(json!({"linesTruncated": true})));
}

#[tokio::test]
async fn reports_missing_paths_and_invalid_patterns() {
    let fixture = fixture();
    fixture.file("a.txt", "x\n");

    let missing = fixture
        .grep_error(json!({"pattern": "x", "path": "missing-dir"}))
        .await;
    assert_eq!(
        missing,
        format!(
            "Path not found: {}",
            fixture.dir.path().join("missing-dir").display()
        )
    );

    let invalid = fixture.grep_error(json!({"pattern": "(unclosed"})).await;
    assert!(invalid.starts_with("regex parse error"));
}

#[tokio::test]
async fn rejects_when_already_aborted() {
    let fixture = fixture();
    fixture.file("a.txt", "x\n");
    let tool = fixture.harness.tool(create_grep_tool_definition(None));
    let token = CancellationToken::new();
    token.cancel();

    let error = run_tool(&tool, json!({"pattern": "x"}), Some(token))
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(error, "Operation aborted");
}

#[cfg(unix)]
#[tokio::test]
async fn fails_with_ripgrep_style_messages_when_a_file_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    fixture.file("ok.txt", "needle\nneedle\n");
    let bad = fixture.file("sub/bad.txt", "needle\n");
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&bad).is_ok() {
        return;
    }

    let error = fixture.grep_error(json!({"pattern": "needle"})).await;
    let limited = fixture
        .grep_text(json!({"pattern": "needle", "limit": 1}))
        .await;

    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(error, "rg: ./sub/bad.txt: Permission denied (os error 13)");
    assert!(limited.starts_with("ok.txt:1: needle"));
}

#[tokio::test]
async fn honors_core_excludes_file_of_the_session_git_configuration() {
    let dir = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("keep.txt"), "needle\n").unwrap();
    std::fs::write(project.join("drop.tmp"), "needle\n").unwrap();
    std::fs::write(home.path().join("my-excludes"), "*.tmp\n").unwrap();
    std::fs::write(
        home.path().join(".gitconfig"),
        "[user]\n\tname = Someone\n[core]\n\texcludesFile = ~/my-excludes\n",
    )
    .unwrap();
    let harness =
        ToolHarness::with_environment(SessionEnvironment::new(&project, home.path(), |_| None));
    let tool = harness.tool(create_grep_tool_definition(None));

    let result = run_tool(&tool, json!({"pattern": "needle"}), None)
        .await
        .unwrap();

    assert_eq!(text_output(&result), "keep.txt:1: needle");
}

#[cfg(unix)]
fn make_fifo(path: &std::path::Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(unix)]
#[tokio::test]
async fn searches_a_named_pipe_until_its_writer_closes() {
    use std::io::Write;

    let fixture = fixture();
    let fifo = fixture.dir.path().join("pipe");
    make_fifo(&fifo);
    let writer = fifo.clone();
    let feeding = std::thread::spawn(move || {
        let mut pipe = std::fs::OpenOptions::new()
            .write(true)
            .open(writer)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        pipe.write_all(b"first\nneedle here\n").unwrap();
    });

    let output = fixture
        .grep_text(json!({"pattern": "needle", "path": fifo.to_string_lossy()}))
        .await;

    feeding.join().unwrap();
    assert_eq!(output, "pipe:2: needle here");
}

#[cfg(unix)]
async fn wait_until_no_reader_has_the_pipe_open(fifo: &std::path::Path) {
    use std::os::unix::fs::OpenOptionsExt;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let reopened = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo);
        if reopened
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(libc::ENXIO))
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "a reader still has the pipe open: {reopened:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_writer_that_closes_without_data_ends_the_search_at_end_of_file() {
    let fixture = fixture();
    let fifo = fixture.dir.path().join("pipe");
    make_fifo(&fifo);
    let writer = fifo.clone();
    let opening = std::thread::spawn(move || {
        drop(
            std::fs::OpenOptions::new()
                .write(true)
                .open(writer)
                .unwrap(),
        );
    });
    let tool = fixture.harness.tool(create_grep_tool_definition(None));

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_tool(
            &tool,
            json!({"pattern": "needle", "path": fifo.to_string_lossy()}),
            None,
        ),
    )
    .await
    .expect("end of file must end the search")
    .unwrap();

    opening.join().unwrap();
    assert_eq!(text_output(&result), "No matches found");
}

#[cfg(unix)]
#[tokio::test]
async fn aborting_stops_a_search_while_a_writer_holds_the_pipe_open_without_writing() {
    let fixture = fixture();
    let fifo = fixture.dir.path().join("pipe");
    make_fifo(&fifo);
    let writer = fifo.clone();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let (connected, writer_open) = tokio::sync::oneshot::channel::<()>();
    let holding = std::thread::spawn(move || {
        let _pipe = std::fs::OpenOptions::new()
            .write(true)
            .open(writer)
            .unwrap();
        let _ = connected.send(());
        let _ = hold.recv();
    });
    let tool = fixture.harness.tool(create_grep_tool_definition(None));
    let signal = tokio_util::sync::CancellationToken::new();
    let cancel = signal.clone();
    tokio::spawn(async move {
        let _ = writer_open.await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel.cancel();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_tool(
            &tool,
            json!({"pattern": "needle", "path": fifo.to_string_lossy()}),
            Some(signal),
        ),
    )
    .await
    .expect("aborting must end the search");

    assert_eq!(result.unwrap_err().to_string(), "Operation aborted");
    wait_until_no_reader_has_the_pipe_open(&fifo).await;
    release.send(()).unwrap();
    holding.join().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn aborting_releases_a_search_still_waiting_for_a_writer() {
    let fixture = fixture();
    let fifo = fixture.dir.path().join("pipe");
    make_fifo(&fifo);
    let tool = fixture.harness.tool(create_grep_tool_definition(None));
    let signal = tokio_util::sync::CancellationToken::new();
    let cancel = signal.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel.cancel();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_tool(
            &tool,
            json!({"pattern": "needle", "path": fifo.to_string_lossy()}),
            Some(signal),
        ),
    )
    .await
    .expect("aborting must end the search");

    assert_eq!(result.unwrap_err().to_string(), "Operation aborted");
    wait_until_no_reader_has_the_pipe_open(&fifo).await;
}

#[tokio::test]
async fn resolves_a_relative_core_excludes_file_against_the_tool_directory() {
    let dir = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("keep.txt"), "needle\n").unwrap();
    std::fs::write(project.join("drop.tmp"), "needle\n").unwrap();
    std::fs::write(project.join("relative-excludes"), "*.tmp\n").unwrap();
    std::fs::write(
        home.path().join(".gitconfig"),
        "[core]\n\texcludesFile = relative-excludes\n",
    )
    .unwrap();
    let harness =
        ToolHarness::with_environment(SessionEnvironment::new(&project, home.path(), |_| None));
    let tool = harness.tool(create_grep_tool_definition(None));

    let result = run_tool(&tool, json!({"pattern": "needle"}), None)
        .await
        .unwrap();

    assert_eq!(text_output(&result), "keep.txt:1: needle");
}
