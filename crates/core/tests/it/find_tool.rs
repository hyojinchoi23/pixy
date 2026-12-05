use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_agent::types::AgentToolResult;
use pixy_core::{
    core::tools::{
        find::{
            FindGlobOptions, FindOperations, FindToolOptions, create_find_tool_definition,
            relativize_find_result_path,
        },
        path_utils::FileFuture,
        truncate::{TruncationOptions, truncate_head},
    },
    utils::{paths::strip_verbatim_prefix, platform::HostPlatform},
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
    let dir_path = std::fs::canonicalize(dir.path()).unwrap();
    let harness = ToolHarness::new(&dir_path);
    Fixture { dir, harness }
}

impl Fixture {
    fn root(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap()
    }

    fn file(&self, name: &str, content: &str) {
        let path = self.root().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    async fn find(&self, args: Value) -> AgentToolResult {
        let tool = self.harness.tool(create_find_tool_definition(None));
        run_tool(&tool, args, None).await.unwrap()
    }

    async fn find_error(&self, args: Value) -> String {
        let tool = self.harness.tool(create_find_tool_definition(None));
        run_tool_error(&tool, args).await
    }

    async fn find_paths(&self, pattern: &str) -> Vec<String> {
        let text = text_output(&self.find(json!({"pattern": pattern})).await);
        if text == "No files found matching pattern" {
            return Vec::new();
        }
        let mut lines: Vec<String> = text
            .split('\n')
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty() && !line.starts_with('['))
            .collect();
        lines.sort();
        lines
    }
}

fn sorted(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn includes_hidden_files_that_are_not_gitignored() {
    let fixture = fixture();
    fixture.file(".secret/hidden.txt", "hidden");
    fixture.file("visible.txt", "visible");

    let output = text_output(&fixture.find(json!({"pattern": "**/*.txt"})).await);

    let lines: Vec<&str> = output
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(lines.contains(&"visible.txt"));
    assert!(lines.contains(&".secret/hidden.txt"));
}

#[tokio::test]
async fn respects_gitignore() {
    let fixture = fixture();
    fixture.file(".gitignore", "ignored.txt\n");
    fixture.file("ignored.txt", "ignored");
    fixture.file("kept.txt", "kept");

    let output = text_output(&fixture.find(json!({"pattern": "**/*.txt"})).await);

    assert!(output.contains("kept.txt"));
    assert!(!output.contains("ignored.txt"));
}

#[tokio::test]
async fn surfaces_glob_parse_errors() {
    let fixture = fixture();

    let error = fixture.find_error(json!({"pattern": "["})).await;

    assert!(error.to_lowercase().contains("error parsing glob"));
}

#[tokio::test]
async fn treats_flag_like_patterns_as_search_text() {
    let fixture = fixture();

    let output = text_output(&fixture.find(json!({"pattern": "--help"})).await);

    assert!(output.contains("No files found matching pattern"));
}

#[tokio::test]
async fn ignores_a_leading_dot_slash_in_the_pattern() {
    let fixture = fixture();
    fixture.file("src/a.ts", "a");
    fixture.file("package.json", "{}");

    for pattern in ["./src/*.ts", "./src/**/*.ts", "././src/*.ts"] {
        let output = text_output(&fixture.find(json!({"pattern": pattern})).await);
        assert_eq!(output, "src/a.ts");
    }
    fixture.file("src/b.json", "{}");
    let json_files = text_output(&fixture.find(json!({"pattern": "./*.json"})).await);
    assert_eq!(sorted(&json_files), ["package.json", "src/b.json"]);
}

#[tokio::test]
async fn reports_the_result_limit_only_when_more_results_exist() {
    let fixture = fixture();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fixture.file(name, name);
    }

    let exact = fixture.find(json!({"pattern": "*.txt", "limit": 3})).await;
    assert_eq!(sorted(&text_output(&exact)), ["a.txt", "b.txt", "c.txt"]);
    assert!(exact.details.is_none());

    let over = fixture.find(json!({"pattern": "*.txt", "limit": 2})).await;
    let output = text_output(&over);
    let mut parts = output.split("\n\n");
    assert_eq!(parts.next().unwrap().split('\n').count(), 2);
    assert_eq!(
        parts.next().unwrap(),
        "[2 results limit reached. Use limit=4 for more, or refine pattern]"
    );
    assert_eq!(over.details, Some(json!({"resultLimitReached": 2})));
}

#[tokio::test]
async fn treats_limits_below_1_as_1_and_floors_fractional_limits() {
    let fixture = fixture();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fixture.file(name, name);
    }

    for limit in [json!(0), json!(-5), json!(0.5), json!(1.9)] {
        let result = fixture
            .find(json!({"pattern": "*.txt", "limit": limit}))
            .await;
        let output = text_output(&result);
        let mut parts = output.split("\n\n");
        assert_eq!(parts.next().unwrap().split('\n').count(), 1);
        assert_eq!(
            parts.next().unwrap(),
            "[1 results limit reached. Use limit=2 for more, or refine pattern]"
        );
        assert_eq!(result.details, Some(json!({"resultLimitReached": 1})));
    }
}

#[tokio::test]
async fn reports_full_output_totals_past_the_byte_cap() {
    let fixture = fixture();
    let names: Vec<String> = (0..300)
        .map(|index| format!("{index:03}{}.txt", "x".repeat(193)))
        .collect();
    for name in &names {
        fixture.file(name, "");
    }

    let result = fixture.find(json!({"pattern": "*.txt"})).await;

    let expected = truncate_head(
        &names.join("\n"),
        TruncationOptions {
            max_lines: Some(9_007_199_254_740_991),
            max_bytes: None,
        },
    );
    let details = result.details.clone().unwrap();
    let truncation = details["truncation"].clone();
    let content = truncation["content"].as_str().unwrap();
    let mut expected_value = serde_json::to_value(&expected).unwrap();
    expected_value["content"] = json!(content);
    assert_eq!(truncation, expected_value);
    assert_eq!(content.split('\n').count(), expected.output_lines);
    assert!(details.get("resultLimitReached").is_none());
    assert!(text_output(&result).ends_with("\n\n[50.0KB limit reached]"));
}

struct RecordingGlob {
    results: Vec<String>,
    requested: Arc<Mutex<Vec<usize>>>,
}

impl FindOperations for RecordingGlob {
    fn exists<'a>(&'a self, _path: &'a Path) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }

    fn glob<'a>(
        &'a self,
        _pattern: &'a str,
        _cwd: &'a Path,
        options: &'a FindGlobOptions,
    ) -> Option<FileFuture<'a, Vec<String>>> {
        self.requested.lock().unwrap().push(options.limit);
        let results: Vec<String> = self.results.iter().take(options.limit).cloned().collect();
        Some(Box::pin(async move { Ok(results) }))
    }
}

#[tokio::test]
async fn asks_custom_glob_operations_for_one_result_past_the_limit() {
    let fixture = fixture();
    let requested = Arc::new(Mutex::new(Vec::new()));
    let tool = |results: &[&str]| {
        fixture
            .harness
            .tool(create_find_tool_definition(Some(&FindToolOptions {
                operations: Some(Arc::new(RecordingGlob {
                    results: results.iter().map(|r| (*r).to_owned()).collect(),
                    requested: requested.clone(),
                })),
            })))
    };

    let exact = run_tool(
        &tool(&["a.txt", "b.txt"]),
        json!({"pattern": "*.txt", "limit": 2}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(text_output(&exact), "a.txt\nb.txt");
    assert!(exact.details.is_none());

    let over = run_tool(
        &tool(&["a.txt", "b.txt", "c.txt"]),
        json!({"pattern": "*.txt", "limit": 0}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(text_output(&over), "a.txt\n\n[1 results limit reached]");
    assert_eq!(over.details, Some(json!({"resultLimitReached": 1})));
    assert_eq!(*requested.lock().unwrap(), [3, 2]);
}

#[tokio::test]
async fn find_uses_the_session_cwd() {
    let fixture = fixture();
    fixture.file("ctx-cwd-find.txt", "find me");

    let output = text_output(&fixture.find(json!({"pattern": "ctx-cwd-find.txt"})).await);

    assert!(output.contains("ctx-cwd-find.txt"));
}

struct AbortDuringGitLookup {
    token: CancellationToken,
}

impl FindOperations for AbortDuringGitLookup {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if path.ends_with(".git") {
                self.token.cancel();
                return false;
            }
            true
        })
    }
}

#[tokio::test]
async fn does_not_start_the_search_after_an_abort_during_the_git_lookup() {
    let fixture = fixture();
    fixture.file("a.ts", "a");
    let token = CancellationToken::new();
    let tool = fixture
        .harness
        .tool(create_find_tool_definition(Some(&FindToolOptions {
            operations: Some(Arc::new(AbortDuringGitLookup {
                token: token.clone(),
            })),
        })));

    let error = run_tool(&tool, json!({"pattern": "*.ts"}), Some(token))
        .await
        .unwrap_err()
        .to_string();

    assert_eq!(error, "Operation aborted");
}

#[tokio::test]
async fn lists_directories_with_a_trailing_slash_and_reports_missing_search_paths() {
    let fixture = fixture();
    fixture.file("pkg/inner/file.txt", "x");

    let output = text_output(&fixture.find(json!({"pattern": "in*"})).await);
    assert_eq!(output, "pkg/inner/");

    let error = fixture
        .find_error(json!({"pattern": "*", "path": "missing"}))
        .await;
    assert_eq!(
        error,
        format!(
            "[fd error]: Search path '{}' is not a directory.",
            strip_verbatim_prefix(&fixture.root().join("missing")).display()
        )
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reports_unreadable_subdirectories_with_and_without_results() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    fixture.file("locked/hidden.txt", "x");
    fixture.file("ok.txt", "x");
    let locked = fixture.root().join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let found = text_output(&fixture.find(json!({"pattern": "*.txt"})).await);
    let empty = text_output(&fixture.find(json!({"pattern": "*.absent"})).await);
    let root = fixture
        .find_error(json!({"pattern": "*", "path": "locked"}))
        .await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        found,
        "ok.txt\n\n[Could not read 1 path (permission denied): locked]"
    );
    assert_eq!(
        empty,
        "No files found matching pattern in readable paths\n\n[Could not read 1 path (permission denied): locked]"
    );
    assert!(root.to_lowercase().contains("permission denied"), "{root}");
}

mod issue_3302_path_globs {
    use super::*;

    fn project() -> Fixture {
        let fixture = fixture();
        fixture.file("some/parent/child/file.ext", "");
        fixture.file("some/parent/child/test.spec.ts", "");
        fixture.file("src/foo/bar/example.spec.ts", "");
        fixture.file("src/direct.spec.ts", "");
        fixture
    }

    #[tokio::test]
    async fn basename_pattern_still_matches() {
        let fixture = project();
        assert_eq!(
            fixture.find_paths("*.spec.ts").await,
            [
                "some/parent/child/test.spec.ts",
                "src/direct.spec.ts",
                "src/foo/bar/example.spec.ts"
            ]
        );
    }

    #[tokio::test]
    async fn directory_prefixed_pattern_with_a_double_star_tail_matches_the_subtree() {
        let fixture = project();
        let files = fixture.find_paths("some/parent/child/**").await;
        assert!(files.contains(&"some/parent/child/file.ext".to_owned()));
        assert!(files.contains(&"some/parent/child/test.spec.ts".to_owned()));
        assert!(!files.contains(&"some/parent/child/".to_owned()));
    }

    #[tokio::test]
    async fn leading_double_star_wildcard_with_path_segments_matches() {
        let fixture = project();
        let files = fixture.find_paths("**/parent/child/*").await;
        assert!(files.contains(&"some/parent/child/file.ext".to_owned()));
        assert!(files.contains(&"some/parent/child/test.spec.ts".to_owned()));
    }

    #[tokio::test]
    async fn src_double_star_spec_matches_direct_and_nested_spec_files() {
        let fixture = project();
        assert_eq!(
            fixture.find_paths("src/**/*.spec.ts").await,
            ["src/direct.spec.ts", "src/foo/bar/example.spec.ts"]
        );
    }

    #[tokio::test]
    async fn src_star_spec_does_not_cross_directories() {
        let fixture = project();
        assert_eq!(
            fixture.find_paths("src/*.spec.ts").await,
            ["src/direct.spec.ts"]
        );
    }

    #[tokio::test]
    async fn path_patterns_support_braces_classes_and_literal_regex_characters() {
        let fixture = project();
        fixture.file("src/a&b (1).ts", "");
        assert_eq!(
            fixture.find_paths("{src,some}/**/[et]*.spec.ts").await,
            [
                "some/parent/child/test.spec.ts",
                "src/foo/bar/example.spec.ts"
            ]
        );
        assert_eq!(
            fixture.find_paths("src/[!x]&b (1).ts").await,
            ["src/a&b (1).ts"]
        );
    }

    #[tokio::test]
    async fn path_patterns_stop_at_the_result_limit() {
        let fixture = project();
        let result = fixture
            .find(json!({"pattern": "src/**/*.spec.ts", "limit": 1}))
            .await;
        assert_eq!(
            result.details.as_ref().unwrap()["resultLimitReached"],
            json!(1)
        );
        let first = text_output(&result);
        let first = first.split('\n').next().unwrap();
        assert!(
            first == "src/direct.spec.ts" || first == "src/foo/bar/example.spec.ts",
            "{first}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn posix_backslash_still_escapes_glob_characters() {
        let fixture = project();
        fixture.file("src/*.ts", "");
        fixture.file("src/other.ts", "");
        assert_eq!(fixture.find_paths(r"src/\*.ts").await, ["src/*.ts"]);
    }
}

mod issue_3303_nested_gitignore {
    use super::*;

    #[tokio::test]
    async fn applies_a_gitignore_only_inside_its_directory_and_leaves_siblings_untouched() {
        let fixture = fixture();
        fixture.file("a/.gitignore", "ignored.txt\n");
        for name in [
            "a/ignored.txt",
            "a/kept.txt",
            "b/ignored.txt",
            "b/kept.txt",
            "root.txt",
        ] {
            fixture.file(name, "");
        }
        assert_eq!(
            fixture.find_paths("**/*.txt").await,
            ["a/kept.txt", "b/ignored.txt", "b/kept.txt", "root.txt"]
        );
    }

    #[tokio::test]
    async fn scopes_each_gitignore_to_its_own_subtree() {
        let fixture = fixture();
        fixture.file("a/.gitignore", "ignored.txt\n");
        fixture.file("a/deep/.gitignore", "secret.txt\n");
        for name in [
            "a/ignored.txt",
            "a/kept.txt",
            "a/deep/ignored.txt",
            "a/deep/secret.txt",
            "a/deep/kept.txt",
            "b/ignored.txt",
            "b/kept.txt",
            "root.txt",
        ] {
            fixture.file(name, "");
        }
        assert_eq!(
            fixture.find_paths("**/*.txt").await,
            [
                "a/deep/kept.txt",
                "a/kept.txt",
                "b/ignored.txt",
                "b/kept.txt",
                "root.txt"
            ]
        );
    }
}

mod issue_6104_root_relativization {
    use super::*;

    const WINDOWS: HostPlatform = HostPlatform::Win32;
    const POSIX: HostPlatform = HostPlatform::Linux;

    #[test]
    fn preserves_the_first_segment_and_emits_one_trailing_slash_for_fd_directory_output() {
        assert_eq!(
            relativize_find_result_path("I:\\AI\\Models\\TextGen\\gemma4\\", "I:\\", WINDOWS),
            "AI/Models/TextGen/gemma4/"
        );
    }

    #[test]
    fn handles_fd_output_that_uses_forward_slashes_under_a_drive_root() {
        assert_eq!(
            relativize_find_result_path("I:/AI/Models/TextGen/gemma4/", "I:\\", WINDOWS),
            "AI/Models/TextGen/gemma4/"
        );
    }

    #[test]
    fn keeps_deeper_search_paths_unchanged() {
        assert_eq!(
            relativize_find_result_path("I:\\AI\\Models\\", "I:\\AI", WINDOWS),
            "Models/"
        );
    }

    #[test]
    fn does_not_relativize_a_sibling_directory_that_shares_a_name_prefix() {
        assert_eq!(
            relativize_find_result_path("I:\\AI\\Models2\\file.txt", "I:\\AI\\Models", WINDOWS),
            "../Models2/file.txt"
        );
    }

    #[test]
    fn normalizes_relative_custom_glob_results_without_corrupting_them() {
        assert_eq!(
            relativize_find_result_path("AI\\Models\\TextGen\\gemma4\\", "I:\\", WINDOWS),
            "AI/Models/TextGen/gemma4/"
        );
    }

    #[test]
    fn preserves_the_first_segment_for_files_under_the_posix_root() {
        assert_eq!(
            relativize_find_result_path("/home/user/file.txt", "/", POSIX),
            "home/user/file.txt"
        );
    }

    #[test]
    fn preserves_the_first_segment_and_one_trailing_slash_for_directories_under_the_posix_root() {
        assert_eq!(
            relativize_find_result_path("/home/user/project/", "/", POSIX),
            "home/user/project/"
        );
    }

    #[test]
    fn preserves_backslashes_in_posix_filenames() {
        assert_eq!(
            relativize_find_result_path("/home/user/file\\", "/home/user", POSIX),
            "file\\"
        );
    }

    #[test]
    fn falls_back_to_a_relative_path_when_the_absolute_paths_do_not_share_a_prefix() {
        assert_eq!(
            relativize_find_result_path("/tmp/results/file.txt", "/workspace/project", POSIX),
            "../../tmp/results/file.txt"
        );
    }

    #[test]
    fn keeps_a_trailing_slash_on_directories_resolved_through_a_relative_path() {
        assert_eq!(
            relativize_find_result_path("/tmp/results/dir/", "/workspace/project", POSIX),
            "../../tmp/results/dir/"
        );
    }

    #[cfg(unix)]
    struct FixedGlob;

    #[cfg(unix)]
    impl FindOperations for FixedGlob {
        fn exists<'a>(&'a self, _path: &'a Path) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }

        fn glob<'a>(
            &'a self,
            _pattern: &'a str,
            _cwd: &'a Path,
            _options: &'a FindGlobOptions,
        ) -> Option<FileFuture<'a, Vec<String>>> {
            Some(Box::pin(async {
                Ok(vec![
                    "/home/user/project/".to_owned(),
                    "/home/user/project/file.txt".to_owned(),
                ])
            }))
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn relativizes_custom_glob_results_against_a_root_search_path() {
        let harness = ToolHarness::new(Path::new("/"));
        let tool = harness.tool(create_find_tool_definition(Some(&FindToolOptions {
            operations: Some(Arc::new(FixedGlob)),
        })));

        let result = run_tool(&tool, json!({"pattern": "**"}), None)
            .await
            .unwrap();

        assert_eq!(
            text_output(&result),
            "home/user/project/\nhome/user/project/file.txt"
        );
    }
}

mod issue_12066_ancestor_glob {
    use super::*;

    fn create_project(root: &Path) {
        for dir in ["src", "lib", "test", "pkg/src"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["src/a.ts", "lib/b.ts", "test/c.ts", "pkg/src/d.ts"] {
            std::fs::write(root.join(file), "").unwrap();
        }
    }

    async fn run_find(search_path: &Path, pattern: &str) -> Vec<String> {
        let harness = ToolHarness::new(search_path);
        let tool = harness.tool(create_find_tool_definition(None));
        let result = run_tool(&tool, json!({"pattern": pattern}), None)
            .await
            .unwrap();
        let text = text_output(&result);
        if text == "No files found matching pattern" {
            return Vec::new();
        }
        sorted(&text)
    }

    fn root() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        (dir, root)
    }

    #[tokio::test]
    async fn does_not_match_through_an_ancestor_folder_with_the_same_name() {
        let (_guard, root) = root();
        let project = root.join("src").join("app");
        create_project(&project);

        assert_eq!(run_find(&project, "src/**/*.ts").await, ["src/a.ts"]);
        assert!(run_find(&project, "app/**/*.ts").await.is_empty());
    }

    #[tokio::test]
    async fn anchors_path_patterns_at_the_search_path_and_a_leading_double_star_matches_at_any_depth()
     {
        let (_guard, root) = root();
        let project = root.join("src").join("app");
        create_project(&project);

        assert_eq!(run_find(&project, "src/*.ts").await, ["src/a.ts"]);
        assert_eq!(run_find(&project, "./src/*.ts").await, ["src/a.ts"]);
        assert_eq!(run_find(&project, "pkg/src/*.ts").await, ["pkg/src/d.ts"]);
        assert_eq!(
            run_find(&project, "**/src/*.ts").await,
            ["pkg/src/d.ts", "src/a.ts"]
        );
        assert_eq!(
            run_find(&project, "**/src/**/*.ts").await,
            ["pkg/src/d.ts", "src/a.ts"]
        );
        assert_eq!(
            run_find(&project, "*.ts").await,
            ["lib/b.ts", "pkg/src/d.ts", "src/a.ts", "test/c.ts"]
        );
        let absolute = format!("{}/lib/*.ts", project.to_string_lossy().replace('\\', "/"));
        assert_eq!(run_find(&project, &absolute).await, ["lib/b.ts"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn treats_glob_characters_in_the_search_path_literally() {
        let (_guard, root) = root();
        let project = root.join("w*?[1]{x,y}").join("src");
        create_project(&project);

        assert_eq!(run_find(&project, "src/*.ts").await, ["src/a.ts"]);
    }

    #[tokio::test]
    async fn keeps_smart_case_when_the_search_path_has_upper_case_letters() {
        let (_guard, root) = root();
        let project = root.join("Upper");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src").join("A.ts"), "").unwrap();
        std::fs::write(project.join("src").join("b.ts"), "").unwrap();

        assert_eq!(run_find(&project, "src/a.ts").await, ["src/A.ts"]);
        assert!(run_find(&project, "src/B.ts").await.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn works_through_a_symlinked_search_path() {
        let (_guard, root) = root();
        let project = root.join("src").join("app");
        create_project(&project);
        let link = root.join("src").join("link");
        std::os::unix::fs::symlink(&project, &link).unwrap();

        assert_eq!(run_find(&link, "src/**/*.ts").await, ["src/a.ts"]);
    }
}

#[tokio::test]
async fn reads_the_global_fd_ignore_file_from_the_session_environment() {
    use pixy_core::core::session_environment::SessionEnvironment;

    let fixture = fixture();
    fixture.file("keep.log", "");
    fixture.file("drop.tmp", "");
    let config = TempDir::new().unwrap();
    std::fs::create_dir_all(config.path().join("fd")).unwrap();
    std::fs::write(config.path().join("fd").join("ignore"), "*.tmp\n").unwrap();
    let config_text = config.path().to_string_lossy().into_owned();
    let harness = ToolHarness::with_environment(SessionEnvironment::new(
        fixture.root(),
        "/home/user",
        move |name| (name == "XDG_CONFIG_HOME").then(|| config_text.clone()),
    ));
    let tool = harness.tool(create_find_tool_definition(None));

    let result = run_tool(&tool, json!({"pattern": "*"}), None)
        .await
        .unwrap();

    assert_eq!(text_output(&result), "keep.log");
}

#[tokio::test]
async fn honors_core_excludes_file_of_the_session_git_configuration() {
    use pixy_core::core::session_environment::SessionEnvironment;

    let fixture = fixture();
    fixture.file("keep.log", "");
    fixture.file("drop.tmp", "");
    let home = TempDir::new().unwrap();
    let config = TempDir::new().unwrap();
    std::fs::create_dir_all(config.path().join("git")).unwrap();
    std::fs::write(home.path().join("my-excludes"), "*.tmp\n").unwrap();
    std::fs::write(
        config.path().join("git").join("config"),
        format!(
            "[core]\n\texcludesfile = \"{}\"\n",
            home.path()
                .join("my-excludes")
                .to_string_lossy()
                .replace('\\', "/")
        ),
    )
    .unwrap();
    let config_text = config.path().to_string_lossy().into_owned();
    let harness = ToolHarness::with_environment(SessionEnvironment::new(
        fixture.root(),
        home.path(),
        move |name| (name == "XDG_CONFIG_HOME").then(|| config_text.clone()),
    ));
    let tool = harness.tool(create_find_tool_definition(None));

    let result = run_tool(&tool, json!({"pattern": "*"}), None)
        .await
        .unwrap();

    assert_eq!(text_output(&result), "keep.log");
}
