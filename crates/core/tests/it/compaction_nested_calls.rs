use pixy_core::core::compaction::{
    FileLists, FileOperations, compute_file_lists, create_file_ops, extract_file_ops_from_message,
    format_file_operations,
};
use serde_json::json;

#[test]
fn include_files_touched_by_nested_calls_recorded_on_tool_results() {
    let result = json!({
        "role": "toolResult", "toolCallId": "codemode-1", "toolName": "codemode",
        "content": [], "isError": false, "timestamp": 0,
        "nestedCalls": {
            "calls": [
                {"id": "codemode-1/1", "name": "read", "arguments": {"path": "a.ts"}, "status": "ok"},
                {"id": "codemode-1/2", "name": "edit", "arguments": {"path": "b.ts", "edits": []}, "status": "ok"},
                {"id": "codemode-1/3", "name": "write", "argumentsBytes": 40000, "status": "ok"},
            ],
            "complete": false,
        },
    });
    let mut file_ops = create_file_ops();
    extract_file_ops_from_message(&result, &mut file_ops);
    assert_eq!(
        compute_file_lists(&file_ops),
        FileLists {
            read_files: vec!["a.ts".to_owned()],
            modified_files: vec!["b.ts".to_owned()],
        }
    );
}

#[test]
fn preserve_file_operation_summary_blocks_for_direct_and_nested_calls() {
    let assistant = json!({
        "role": "assistant",
        "content": [
            {"type": "toolCall", "name": "read", "arguments": {"path": "z.ts"}},
            {"type": "toolCall", "name": "read", "arguments": {"path": "b.ts"}},
            {"type": "toolCall", "name": "write", "arguments": {"path": "b.ts"}},
            {"type": "toolCall", "name": "edit", "arguments": {"path": "e.ts"}},
            {"type": "toolCall", "name": "grep", "arguments": {"path": "search.ts"}},
            {"type": "toolCall", "name": "legacy_read", "arguments": {"path": "legacy.ts"}},
            {"type": "toolCall", "name": "read", "arguments": {}},
        ],
    });
    let result = json!({
        "role": "toolResult",
        "nestedCalls": {
            "calls": [
                {"name": "read", "arguments": {"path": "a.ts"}},
                {"name": "write", "arguments": {"path": "w.ts"}},
                {"name": "edit", "arguments": {"path": "b.ts"}},
                {"name": "extension_read", "arguments": {"path": "extension.ts"}},
            ],
        },
    });
    let mut file_ops = create_file_ops();
    extract_file_ops_from_message(&assistant, &mut file_ops);
    extract_file_ops_from_message(&result, &mut file_ops);

    assert_eq!(
        file_ops,
        FileOperations {
            read: ["z.ts", "b.ts", "a.ts"]
                .map(str::to_owned)
                .into_iter()
                .collect(),
            written: ["b.ts", "w.ts"].map(str::to_owned).into_iter().collect(),
            edited: ["e.ts", "b.ts"].map(str::to_owned).into_iter().collect(),
        }
    );
    let lists = compute_file_lists(&file_ops);
    assert_eq!(
        format_file_operations(&lists.read_files, &lists.modified_files),
        "\n\n<read-files>\na.ts\nz.ts\n</read-files>\n\n<modified-files>\nb.ts\ne.ts\nw.ts\n</modified-files>"
    );
}
