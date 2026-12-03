use std::path::Path;

use pixy_core::{
    core::source_info::get_resource_path_key,
    utils::{paths::get_path_comparison_key, platform::HostPlatform},
};

#[test]
fn folds_file_path_casing_on_windows_but_keeps_synthetic_identifiers_unchanged() {
    assert_eq!(
        get_path_comparison_key(HostPlatform::Win32, "C:\\Users\\Me\\ext.ts", ""),
        get_path_comparison_key(HostPlatform::Win32, "c:\\users\\me\\ext.ts", "")
    );
    assert_ne!(
        get_path_comparison_key(HostPlatform::Linux, "/Users/Me/ext.ts", ""),
        get_path_comparison_key(HostPlatform::Linux, "/users/me/ext.ts", "")
    );

    assert_eq!(
        get_resource_path_key(Path::new("builtin:MCP")),
        "builtin:MCP"
    );
    assert_ne!(
        get_resource_path_key(Path::new("builtin:MCP")),
        get_resource_path_key(Path::new("builtin:mcp"))
    );
    assert_eq!(
        get_resource_path_key(Path::new("<inline:Name>")),
        "<inline:Name>"
    );
    if cfg!(windows) {
        assert_eq!(
            get_resource_path_key(Path::new("C:\\Users\\Me\\ext.ts")),
            get_resource_path_key(Path::new("c:\\users\\me\\ext.ts"))
        );
    }
}
