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

#[tokio::test]
async fn includes_filename_when_searching_a_single_file() {
    let fixture = fixture();
    let file = fixture.file("example.txt", "first line\nmatch line\nlast line");

    let output = fixture
        .grep_text(json!({"pattern": "match", "path": file}))
        .await;

    assert_eq!(output, "example.txt\n2: match line");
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

    assert!(output.starts_with("context.txt\n1- before\n2: match one\n3- after\n\n["));
    assert!(output.contains("Match limit reached (1). Use limit=2"));
    assert!(!output.contains("match two"));
}

#[tokio::test]
async fn keeps_context_line_numbers_aligned_when_a_file_contains_a_lone_cr() {
    let fixture = fixture();
    let file = fixture.file("lone-cr.txt", "before\rprogress\nneedle\nafter");

    let output = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1}))
        .await;

    assert_eq!(
        output,
        "lone-cr.txt\n1- before\rprogress\n2: needle\n3- after"
    );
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
            "trailing",
            "match three",
            "c",
            "match four",
        ]
        .join("\n"),
    );

    for context in [2.0, 1e30] {
        let output = fixture
            .grep_text(json!({"pattern": "match", "path": file, "context": context, "limit": 2}))
            .await;

        assert_eq!(
            output.split("\n\n").next().unwrap(),
            [
                "rg-context.txt",
                "1- a",
                "2: match one",
                "3- b",
                "4: match two",
                "5- trailing",
            ]
            .join("\n")
        );
    }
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
    assert_eq!(
        output.rsplit_once("\n\n").unwrap().1,
        "[Match limit reached (150). Use limit=300 for more, or refine pattern. 26 matching lines omitted (output size); narrow the pattern or use read with a line range. 50.0KB limit reached: 1 partial file, 0 dropped files]"
    );
    let details = result.details.unwrap();
    assert_eq!(details["matchLimitReached"], json!(150));
    assert_eq!(details["truncation"]["totalLines"], json!(150));
}

#[tokio::test]
async fn does_not_estimate_bytes_when_earlier_context_sizes_are_lost() {
    let fixture = fixture();
    let file = fixture.file(
        "a",
        format!("{}needle", format!("{}\n", "a".repeat(500)).repeat(300)),
    );
    let result = fixture
        .grep(json!({"pattern": "needle", "path": file, "context": 200}))
        .await;
    assert_eq!(
        text_output(&result).rsplit_once("\n\n").unwrap().1,
        "[50.0KB limit reached: 1 partial file, 0 dropped files]"
    );
    let truncation = &result.details.unwrap()["truncation"];
    assert_eq!(truncation["totalLines"], 201);
    assert!(truncation.get("totalBytes").is_none());
}

#[tokio::test]
async fn reports_the_file_limit_only_after_another_matching_file() {
    let fixture = fixture();
    fixture.file("a", "needle");
    fixture.file("b", "nonmatching");
    fixture.file("c", format!("needle\n{}\0\n", "no\n".repeat(100_000)));

    let exact = fixture.grep(json!({"pattern": "needle", "limit": 1})).await;
    assert_eq!(text_output(&exact), "a\n1: needle");
    assert!(exact.details.is_none());

    fixture.file("d", "needle");
    let overflow = fixture.grep(json!({"pattern": "needle", "limit": 1})).await;
    assert_eq!(
        text_output(&overflow),
        "a\n1: needle\n\n[Stopped after 1 matching files; more files may match. Narrow path/glob or use limit=2]"
    );
    assert_eq!(overflow.details.unwrap(), json!({"matchLimitReached": 1}));
}

#[tokio::test]
async fn reports_truncation_when_stored_output_ends_exactly_at_the_byte_cap() {
    let fixture = fixture();
    let mut rows = vec!["x".repeat(490); 103];
    rows.push("x".repeat(213));
    let file = fixture.file("x", rows.join("\n"));
    let exact = fixture
        .grep(json!({"pattern": "x", "path": file, "limit": 1000}))
        .await;
    assert_eq!(text_output(&exact).len(), 50 * 1024);
    assert!(exact.details.is_none());

    rows.push("extra x".to_owned());
    let file = fixture.file("x", rows.join("\n"));

    let result = fixture
        .grep(json!({"pattern": "x", "path": file, "limit": 1000}))
        .await;

    let output = text_output(&result);
    assert_eq!(output.split("\n\n").next().unwrap(), text_output(&exact));
    assert!(output.contains("1 partial file, 0 dropped files"));
    let details = result.details.unwrap();
    assert_eq!(details["truncation"]["totalLines"], json!(105));
    assert_eq!(details["truncation"]["outputLines"], json!(104));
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
        ["huge-context.txt", "1- before", "2: needle", "3- after"].join("\n")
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
        ["utf16.txt", "1- before", "2: needle 中文", "3- after"].join("\n")
    );
}

#[tokio::test]
async fn keeps_a_lone_cr_inside_a_line_and_strips_crlf_terminators() {
    let fixture = fixture();
    let file = fixture.file("mixed-cr.txt", "one\rtwo needle\r\nnext\r\n");

    let plain = fixture
        .grep_text(json!({"pattern": "needle", "path": file}))
        .await;
    assert_eq!(plain, "mixed-cr.txt\n1: one\rtwo needle");

    let with_context = fixture
        .grep_text(json!({"pattern": "needle", "path": file, "context": 1}))
        .await;
    assert_eq!(with_context, "mixed-cr.txt\n1: one\rtwo needle\n2- next");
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
        assert!(!text_output(&exact).contains("\n\n["));
        assert!(exact.details.is_none());

        let over = fixture
            .grep(json!({"pattern": "match", "path": file, "limit": 1, "context": context}))
            .await;
        assert!(
            text_output(&over)
                .contains("[Match limit reached (1). Use limit=2 for more, or refine pattern]")
        );
        assert_eq!(over.details.unwrap()["matchLimitReached"], json!(1));
    }

    let fractional = fixture
        .grep_text(json!({"pattern": "match", "path": file, "limit": 1.5}))
        .await;
    assert!(
        fractional.contains("[Match limit reached (1). Use limit=2 for more, or refine pattern]")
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
    assert_eq!(output, "fixture.txt\n1: aXb\n2: a.b");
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
        assert_eq!(anchored, "migrations/main/a.js\n1: hello");

        let any_depth = fixture
            .grep_text(
                json!({"pattern": "hello", "path": search_path, "glob": "**/migrations/main/*.js"}),
            )
            .await;
        assert_eq!(
            any_depth,
            "migrations/main/a.js\n1: hello\n\nnested/migrations/main/b.js\n1: hello"
        );

        let dot_slash = fixture
            .grep_text(
                json!({"pattern": "hello", "path": search_path, "glob": "./migrations/main/*.js"}),
            )
            .await;
        assert_eq!(dot_slash, "migrations/main/a.js\n1: hello");

        let negated = fixture
            .grep_text(json!({"pattern": "hello", "path": search_path, "glob": "!./migrations/**"}))
            .await;
        assert_eq!(negated, "nested/migrations/main/b.js\n1: hello");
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
        "file.txt\n1- before\n2: needle\n3- after"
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
        output,
        ".hidden/inside.txt\n1: needle hidden\n\nsrc/kept.ts\n1: needle kept"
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
        any_depth,
        "deep/er/inner.ts\n1: needle (1)\n\ntop.ts\n1: Needle (1)"
    );

    let literal = fixture
        .grep_text(json!({"pattern": "needle (1)", "glob": "*.ts", "literal": true}))
        .await;
    assert_eq!(literal, "deep/er/inner.ts\n1: needle (1)");
}

#[tokio::test]
async fn skips_binary_files_found_by_traversal_but_searches_an_explicit_binary_file() {
    let fixture = fixture();
    let binary = fixture.file("binary.bin", b"needle\0more\n");
    fixture.file("text.txt", "needle\n");

    let walked = fixture.grep_text(json!({"pattern": "needle"})).await;
    assert_eq!(walked, "text.txt\n1: needle");

    let explicit = fixture
        .grep_text(json!({"pattern": "needle", "path": binary}))
        .await;
    assert!(explicit.starts_with("binary.bin\n1: needle"));
}

#[tokio::test]
async fn truncates_long_lines_and_reports_them() {
    let fixture = fixture();
    fixture.file("long.txt", format!("needle {}\n", "y".repeat(600)));

    let result = fixture.grep(json!({"pattern": "needle"})).await;

    let output = text_output(&result);
    assert!(output.lines().nth(1).unwrap().ends_with('…'));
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
    let bad = fixture.file("early/bad.txt", "needle\n");
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&bad).is_ok() {
        return;
    }

    let all = fixture.grep_text(json!({"pattern": "needle"})).await;
    let limited = fixture
        .grep_text(json!({"pattern": "needle", "limit": 1}))
        .await;
    let error = fixture
        .grep_error(json!({"pattern": "needle", "path": bad}))
        .await;

    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(error.starts_with(&format!("rg: {bad}:")));
    assert!(all.starts_with("ok.txt\n1: needle\n2: needle\n\n["));
    assert!(limited.starts_with("ok.txt\n1: needle\n[+1 more]\n\n["));
    for output in [all, limited] {
        assert!(output.contains("Could not read 1 path (permission denied): early/bad.txt"));
    }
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

    assert_eq!(text_output(&result), "keep.txt\n1: needle");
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
    assert_eq!(output, "pipe\n2: needle here");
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

    assert_eq!(text_output(&result), "keep.txt\n1: needle");
}

#[tokio::test]
async fn allocates_one_match_to_each_file_and_counts_both_kinds_of_omissions() {
    let fixture = fixture();
    fixture.file("a", "needle a1\nneedle a2\nneedle a3\n");
    fixture.file("b", "needle b1\nneedle b2\n");

    let result = fixture.grep(json!({"pattern": "needle", "limit": 3})).await;
    let output = text_output(&result);
    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(
        body,
        "a\n1: needle a1\n2: needle a2\n[+1 more]\n\nb\n1: needle b1\n[+1 more]"
    );
    assert!(notice.contains("2 matching lines omitted (overall limit)"));
    assert_eq!(result.details.unwrap()["matchLimitReached"], 3);
}

#[tokio::test]
async fn reallocation_keeps_shared_context_and_drops_the_evicted_matchs_exclusive_context() {
    let fixture = fixture();
    fixture.file(
        "a",
        "before\nneedle kept\nshared\nneedle evicted\nexclusive\nneedle hidden\nbeyond\n",
    );
    fixture.file(
        "b",
        format!("{}before b\nneedle b\nafter b\n", "skip\n".repeat(20_000)),
    );

    let output = fixture
        .grep_text(json!({"pattern": "needle", "limit": 2, "context": 1}))
        .await;

    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(
        body,
        "a\n1- before\n2: needle kept\n3- shared\n[+2 more]\n\nb\n20001- before b\n20002: needle b\n20003- after b"
    );
    assert!(notice.contains("2 matching lines omitted (overall limit)"));
}

#[tokio::test]
async fn merges_context_of_visible_matches_and_separates_non_contiguous_runs() {
    let fixture = fixture();
    fixture.file(
        "a",
        "before\nneedle one\nbetween\nneedle two\nafter\nskip\nlater\nneedle three\n",
    );

    let output = fixture
        .grep_text(json!({"pattern": "needle", "context": 1}))
        .await;
    assert_eq!(
        output,
        "a\n1- before\n2: needle one\n3- between\n4: needle two\n5- after\n--\n7- later\n8: needle three"
    );
}

#[tokio::test]
async fn centers_the_window_after_invalid_utf8_and_an_emoji() {
    let fixture = fixture();
    let mut line = b"x".repeat(300);
    line.extend_from_slice(b"\xe2\x82");
    line.extend_from_slice("😀".as_bytes());
    line.extend_from_slice(&b"y".repeat(80));
    line.extend_from_slice(b"needle");
    line.extend_from_slice(&b"z".repeat(400));
    fixture.file("a", line);

    let output = fixture.grep_text(json!({"pattern": "needle"})).await;
    assert_eq!(
        output.lines().nth(1).unwrap(),
        format!(
            "1: …{}�😀{}needle{}…",
            "x".repeat(164),
            "y".repeat(80),
            "z".repeat(247)
        )
    );
}

#[tokio::test]
async fn centers_end_anchored_matches_with_and_without_a_final_lf() {
    let fixture = fixture();
    for ending in ["\n", ""] {
        let file = fixture.file("a", format!("{}needle{ending}", "x".repeat(600)));
        let output = fixture
            .grep_text(json!({"pattern": "needle$", "path": file, "context": 1}))
            .await;
        assert_eq!(
            output.lines().nth(1).unwrap(),
            format!("1: …{}needle", "x".repeat(494))
        );
    }
}

#[tokio::test]
async fn reclaims_an_allocation_before_deciding_whether_new_before_context_fits() {
    let fixture = fixture();
    let context = "中".repeat(500);
    fixture.file(
        "a",
        format!(
            "needle\n{}needle\n{}",
            "\n".repeat(250),
            format!("{context}\n").repeat(100)
        ),
    );
    fixture.file("b", format!("{context}\nneedle\n"));

    let result = fixture
        .grep(json!({"pattern": "needle", "context": 100, "limit": 2}))
        .await;
    assert!(text_output(&result).contains(&format!("\n\nb\n1- {context}\n2: needle")));
    assert!(result.details.unwrap().get("truncation").is_none());
}

#[tokio::test]
async fn late_binary_match_does_not_take_the_only_slot() {
    let fixture = fixture();
    let binary = format!("needle\n{}\0\n", "no\n".repeat(100_000));
    fixture.file("a.bin", &binary);
    fixture.file("b.txt", "needle\n");

    let output = fixture
        .grep_text(json!({"pattern": "needle", "limit": 1}))
        .await;
    assert_eq!(output, "b.txt\n1: needle");

    let output = fixture
        .grep_text(json!({"pattern": "needle", "glob": "*.bin", "limit": 1}))
        .await;
    assert_eq!(
        output,
        "No matches found in readable files\n\n[Skipped 1 binary file]"
    );
}

#[tokio::test]
async fn late_binary_file_restores_the_earlier_files_reclaimed_match_and_context() {
    let fixture = fixture();
    fixture.file("a.txt", "needle one\nshared\nneedle two\ntrailing\n");
    fixture.file(
        "b.bin",
        format!("needle binary\n{}\0\n", "no\n".repeat(100_000)),
    );

    let result = fixture
        .grep(json!({"pattern": "needle", "limit": 2, "context": 1}))
        .await;
    assert_eq!(
        text_output(&result),
        "a.txt\n1: needle one\n2- shared\n3: needle two\n4- trailing"
    );
    assert!(result.details.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn reports_unreadable_subdirectories_with_and_without_matches() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    fixture.file("locked\nsub/hidden", "hidden needle\n");
    fixture.file("ok", "needle\n");
    let locked = fixture.dir.path().join("locked\nsub");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let found = fixture.grep_text(json!({"pattern": "needle"})).await;
    let empty = fixture.grep_text(json!({"pattern": "absent"})).await;
    let root = fixture
        .grep_error(json!({"pattern": "needle", "path": locked}))
        .await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        found,
        "ok\n1: needle\n\n[Could not read 1 path (permission denied): \"locked\\nsub\"]"
    );
    assert_eq!(
        empty,
        "No matches found in readable files\n\n[Could not read 1 path (permission denied): \"locked\\nsub\"]"
    );
    assert!(root.starts_with("rg: "));
}

#[tokio::test]
async fn counts_binary_skips_only_when_no_matches_are_found() {
    let fixture = fixture();
    fixture.file("only.bin", b"needle\0\n");
    let output = fixture.grep_text(json!({"pattern": "needle"})).await;
    assert_eq!(
        output,
        "No matches found in readable files\n\n[Skipped 1 binary file]"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_follow_symlink_loops_during_directory_search() {
    let fixture = fixture();
    fixture.file("sub/a", "needle");
    std::os::unix::fs::symlink(fixture.dir.path(), fixture.dir.path().join("sub/loop")).unwrap();

    let result = fixture.grep(json!({"pattern": "needle"})).await;
    assert_eq!(text_output(&result), "sub/a\n1: needle");
    assert!(result.details.is_none());
}

#[tokio::test]
async fn keeps_first_matches_with_large_limit_and_context() {
    let fixture = fixture();
    let mut rows = vec!["中".repeat(500); 1500];
    rows.push("needle a".to_owned());
    rows.extend(vec!["中".repeat(500); 1500]);
    fixture.file("a", rows.join("\n"));
    fixture.file("b", "needle b");

    let result = fixture
        .grep(json!({"pattern": "needle", "limit": 1e30, "context": 1e30}))
        .await;
    let output = text_output(&result);
    assert!(output.contains("1501: needle a"));
    assert!(output.contains("\n\nb\n1: needle b"));
    let details = result.details.unwrap();
    assert_eq!(details["truncation"]["totalLines"], 3002);
    assert_eq!(details["truncation"]["outputLines"], 35);
    assert_eq!(
        output.lines().nth(1).unwrap(),
        format!("1458- {}", "中".repeat(500))
    );
    assert!(details["truncation"]["outputBytes"].as_u64().unwrap() <= 50 * 1024);
}

#[cfg(unix)]
#[tokio::test]
async fn quotes_ambiguous_paths_without_changing_posix_backslashes() {
    let fixture = fixture();
    for path in [
        "\"--\"",
        "--",
        "12- context",
        "2: match",
        "line\nbreak",
        r"sub/a\b",
        "u\u{9b}",
    ] {
        fixture.file(path, "needle");
    }
    let output = fixture.grep_text(json!({"pattern": "needle"})).await;
    assert_eq!(
        output,
        "\"\\\"--\\\"\"\n1: needle\n\n\"--\"\n1: needle\n\n\"12- context\"\n1: needle\n\n\"2: match\"\n1: needle\n\n\"line\\nbreak\"\n1: needle\n\nsub/a\\b\n1: needle\n\n\"u\\u009b\"\n1: needle"
    );
}

#[tokio::test]
async fn caps_per_file_omissions_and_does_not_relabel_hidden_matches_as_context() {
    let fixture = fixture();
    fixture.file(
        "a",
        format!(
            "{}needle\n{}\n",
            "needle\n".repeat(20),
            "needle\n".repeat(1000)
        ),
    );
    fixture.file("b", "needle\n");

    let result = fixture
        .grep(json!({"pattern": "needle", "context": 2}))
        .await;
    let output = text_output(&result);
    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(
        body,
        format!(
            "a\n{}\n[+1000+ more]\n\nb\n1: needle",
            (1..=20)
                .map(|n| format!("{n}: needle"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    );
    assert!(notice.contains("1000+ matching lines omitted (per-file cap)"));
    assert!(result.details.is_none());
}

#[tokio::test]
async fn stops_reading_after_the_omission_count_saturates() {
    let fixture = fixture();
    fixture.file(
        "a",
        format!("{}{}\0\n", "needle\n".repeat(1021), "no\n".repeat(100_000)),
    );

    let result = fixture.grep(json!({"pattern": "needle"})).await;
    let output = text_output(&result);
    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(
        body,
        format!(
            "a\n{}\n[+1000+ more]",
            (1..=20)
                .map(|n| format!("{n}: needle"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    );
    assert_eq!(
        notice,
        "[1000+ matching lines omitted (per-file cap); search one file with path=<file> to see more (limit still applies)]"
    );
}

#[tokio::test]
async fn distinguishes_partial_and_dropped_files_at_the_output_cap() {
    let fixture = fixture();
    let line = format!("needle {}", "中".repeat(493));
    fixture.file("a", format!("{line}\n{line}\n"));
    for index in 0..40 {
        fixture.file(&format!("b{index:02}"), &line);
    }

    let result = fixture.grep(json!({"pattern": "needle"})).await;
    let output = text_output(&result);
    assert!(output.contains("1 partial file, 7 dropped files"));
    assert!(output.contains("\n\nb32\n1: needle"));
    assert!(!output.contains("\n\nb33\n"));
    let details = result.details.unwrap();
    assert_eq!(details["truncation"]["totalLines"], 42);
    assert_eq!(details["truncation"]["outputLines"], 34);
}

#[tokio::test]
async fn output_size_omissions_include_trimmed_matches_files_and_marker_bytes() {
    let fixture = fixture();
    let line = format!("needle {}", "中".repeat(493));
    fixture.file("a", format!("{line}\n").repeat(21));
    for index in 0..40 {
        fixture.file(&format!("b{index:02}"), &line);
    }

    let result = fixture.grep(json!({"pattern": "needle"})).await;
    let output = text_output(&result);
    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(body.lines().nth(2), Some("[+20 more]"));
    assert!(notice.contains("27 matching lines omitted (per-file cap and output size)"));
    assert_eq!(
        body.lines()
            .filter(|line| line.contains(": needle"))
            .count(),
        34
    );
    assert!(body.len() <= 50 * 1024);
    assert_eq!(
        result.details.unwrap()["truncation"]["outputBytes"],
        body.len()
    );
}

#[tokio::test]
async fn a_new_omission_marker_can_push_the_last_file_past_the_output_cap() {
    let fixture = fixture();
    let line = format!("needle {}", "中".repeat(493));
    fixture.file("a", format!("{line}\nneedle\n"));
    for index in 0..33 {
        let suffix = "x".repeat(if index < 2 { 187 } else { 0 });
        fixture.file(&format!("b{index:02}{suffix}"), &line);
    }

    let result = fixture.grep(json!({"pattern": "needle"})).await;
    let output = text_output(&result);
    let (body, _) = output.rsplit_once("\n\n").unwrap();
    assert!(body.contains("\n[+1 more]\n\n"));
    assert!(body.contains("\n\nb31\n"));
    assert!(!body.contains("\n\nb32\n"));
    assert_eq!(body.len(), 50 * 1024 - 1495 + "\n[+1 more]".len());
}

#[tokio::test]
async fn counts_thousands_of_single_match_files_past_the_retained_budget() {
    let fixture = fixture();
    let line = format!("needle {}", "x".repeat(400));
    for index in 0..3000 {
        fixture.file(&format!("a{index:04}"), &line);
    }

    let result = fixture
        .grep(json!({"pattern": "needle", "limit": 4000}))
        .await;
    let output = text_output(&result);
    let (body, notice) = output.rsplit_once("\n\n").unwrap();
    assert_eq!(
        body.lines()
            .filter(|line| line.contains(": needle"))
            .count(),
        122
    );
    assert_eq!(
        notice,
        "[2878 matching lines omitted (output size); search one file with path=<file> to see more (limit still applies). 50.0KB limit reached: 0 partial files, 2878 dropped files]"
    );
    let details = result.details.unwrap();
    assert_eq!(details["truncation"]["totalLines"], 3000);
    assert_eq!(details["truncation"]["outputLines"], 122);
}

#[tokio::test]
async fn unshowable_files_consume_only_one_slot_and_count_all_their_matches() {
    let fixture = fixture();
    let line = format!("needle {}", "x".repeat(400));
    for index in 0..3000 {
        fixture.file(&format!("a{index:04}"), format!("{line}\nneedle"));
    }

    for limit in [3122, 10000] {
        let result = fixture
            .grep(json!({"pattern": "needle", "limit": limit}))
            .await;
        let output = text_output(&result);
        let (body, notice) = output.rsplit_once("\n\n").unwrap();
        assert_eq!(
            body.lines().filter(|line| line.starts_with("1: ")).count(),
            119
        );
        assert_eq!(
            notice,
            "[5881 matching lines omitted (output size); search one file with path=<file> to see more (limit still applies). 50.0KB limit reached: 119 partial files, 2881 dropped files]"
        );
        let details = result.details.unwrap();
        assert!(details.get("matchLimitReached").is_none());
        let truncation = &details["truncation"];
        assert_eq!(truncation["totalLines"], 3122);
        assert_eq!(truncation["outputLines"], 119);
        assert_eq!(truncation["totalBytes"], 1_283_998);
    }
}
