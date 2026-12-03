use pixy_core::core::tools::ls::create_ls_tool_definition;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::tool_support::{ToolHarness, run_tool, text_output};

async fn ls(dir: &TempDir, args: Value) -> pixy_agent::types::AgentToolResult {
    let harness = ToolHarness::new(dir.path());
    let tool = harness.tool(create_ls_tool_definition(None));
    run_tool(&tool, args, None).await.unwrap()
}

fn dir_with(names: &[&str]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for name in names {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    dir
}

#[tokio::test]
async fn lists_dotfiles_and_directories() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(".hidden-file"), "secret").unwrap();
    std::fs::create_dir(dir.path().join(".hidden-dir")).unwrap();

    let output = text_output(&ls(&dir, json!({"path": dir.path().to_string_lossy()})).await);

    assert!(output.contains(".hidden-file"));
    assert!(output.contains(".hidden-dir/"));
}

#[tokio::test]
async fn treats_limits_below_1_as_1_and_floors_fractional_limits() {
    let dir = dir_with(&["a.txt", "b.txt", "c.txt"]);
    for limit in [json!(0), json!(-5), json!(0.5), json!(1.9)] {
        let result = ls(
            &dir,
            json!({"path": dir.path().to_string_lossy(), "limit": limit}),
        )
        .await;
        assert_eq!(
            text_output(&result),
            "a.txt\n\n[1 entries limit reached. Use limit=2 for more]"
        );
        assert_eq!(result.details, Some(json!({"entryLimitReached": 1})));
    }
}

#[tokio::test]
async fn reports_the_entry_limit_only_when_more_entries_exist() {
    let dir = dir_with(&["a.txt", "b.txt", "c.txt"]);

    let result = ls(
        &dir,
        json!({"path": dir.path().to_string_lossy(), "limit": 3}),
    )
    .await;

    assert_eq!(text_output(&result), "a.txt\nb.txt\nc.txt");
    assert!(result.details.is_none());
}

#[tokio::test]
async fn ls_uses_the_session_cwd() {
    let dir = dir_with(&["ctx-cwd-ls.txt"]);

    let result = ls(&dir, json!({})).await;

    assert!(text_output(&result).contains("ctx-cwd-ls.txt"));
}

#[tokio::test]
async fn sorts_case_insensitively_and_reports_empty_directories() {
    let dir = dir_with(&["b.txt", "A.txt", "a-dir.txt"]);
    std::fs::create_dir(dir.path().join("Zed")).unwrap();
    let empty = TempDir::new().unwrap();

    let result = ls(&dir, json!({})).await;

    assert_eq!(text_output(&result), "a-dir.txt\nA.txt\nb.txt\nZed/");
    assert_eq!(
        text_output(&ls(&empty, json!({})).await),
        "(empty directory)"
    );
}
