use pixy_mcp::naming::{create_mcp_tool_name, mcp_namespace, mcp_server_summary};

#[test]
fn joins_server_and_tool_and_replaces_characters() {
    assert_eq!(
        create_mcp_tool_name("docs", "search", None),
        "mcp__docs__search"
    );
    assert_eq!(
        create_mcp_tool_name("my-server", "get.item/v2", None),
        "mcp__my_server__get_item_v2"
    );
}

#[test]
fn shortens_names_over_64_characters_with_a_hash() {
    let long = create_mcp_tool_name("server", &"x".repeat(100), None);
    assert_eq!(long.len(), 64);
    let (prefix, hash) = long.rsplit_once('_').expect("hash suffix");
    assert!(prefix.starts_with("mcp__server__x"));
    assert!(prefix["mcp__server__".len()..].chars().all(|c| c == 'x'));
    assert_eq!(hash.len(), 8);
    assert!(hash.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_ne!(
        create_mcp_tool_name("server", &format!("{}y", "x".repeat(100)), None),
        long
    );
    assert_eq!(create_mcp_tool_name("server", &"x".repeat(100), None), long);
    assert_ne!(
        create_mcp_tool_name("ser-ver", &"x".repeat(100), None),
        create_mcp_tool_name("ser_ver", &"x".repeat(100), None)
    );
}

#[test]
fn adds_the_hash_suffix_when_the_sanitized_name_is_taken() {
    let taken = create_mcp_tool_name("s", "a_b", None);
    assert_eq!(taken, "mcp__s__a_b");
    let is_taken = |name: &str| name == taken;
    let second = create_mcp_tool_name("s", "a-b", Some(&is_taken));
    let (prefix, hash) = second.rsplit_once('_').expect("hash suffix");
    assert_eq!(prefix, "mcp__s__a_b");
    assert_eq!(hash.len(), 8);
    assert_ne!(create_mcp_tool_name("s", "a_b", Some(&is_taken)), second);
}

#[test]
fn namespace_replaces_dashes_and_prefixes_tool_names() {
    assert_eq!(mcp_namespace("docs"), "mcp__docs");
    assert_eq!(mcp_namespace("my-server"), "mcp__my_server");
    assert_eq!(mcp_namespace("my-server"), mcp_namespace("my_server"));
    assert!(
        create_mcp_tool_name("my-server", "search", None)
            .starts_with(&format!("{}__", mcp_namespace("my-server")))
    );
}

#[test]
fn summary_takes_the_first_line_of_the_description_else_the_instructions() {
    assert_eq!(
        mcp_server_summary(Some(" Docs search.\nMore. "), Some("Ignored.")),
        "Docs search."
    );
    assert_eq!(
        mcp_server_summary(
            None,
            Some("\n  Web search for current information.\nDetails.")
        ),
        "Web search for current information."
    );
    assert_eq!(
        mcp_server_summary(Some("  "), Some("From instructions.")),
        "From instructions."
    );
    assert_eq!(mcp_server_summary(None, None), "");
}
