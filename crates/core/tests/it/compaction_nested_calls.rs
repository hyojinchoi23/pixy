use pixy_core::core::compaction::{
    FileLists, compute_file_lists, create_file_ops, extract_file_ops_from_message,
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
