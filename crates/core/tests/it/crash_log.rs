use std::path::PathBuf;

use pixy_core::core::{
    crash_log::{
        CrashInput, CrashKind, ExtensionStackMetadata, find_extension_stack_matches, record_crash,
        take_unnotified_crash,
    },
    source_info::{SourceInfo, SourceOrigin, SourceScope},
};

fn package_extension(source: &str, base_dir: &str, entry: &str) -> ExtensionStackMetadata {
    let normalized_base_dir = base_dir.replace('\\', "/");
    let resolved_path = format!("{normalized_base_dir}/{entry}");
    ExtensionStackMetadata {
        path: resolved_path.clone(),
        resolved_path: resolved_path.clone(),
        source_info: SourceInfo {
            path: PathBuf::from(&resolved_path),
            source: source.to_owned(),
            scope: SourceScope::User,
            origin: SourceOrigin::Package,
            base_dir: Some(PathBuf::from(base_dir)),
            changelog_path: None,
        },
    }
}

#[test]
fn matches_stack_frames_beneath_loaded_package_roots() {
    let memory = package_extension(
        "npm:pi-observational-memory",
        "/home/fedora/.pi/agent/npm/node_modules/pi-observational-memory",
        "extensions/index.ts",
    );
    let unrelated = package_extension(
        "npm:unrelated",
        "/home/fedora/.pi/agent/npm/node_modules/unrelated",
        "extensions/index.ts",
    );
    let stack = "TypeError: Cannot read properties of undefined (reading 'runtime')\n    at streamSimple (file:///home/fedora/.local/lib/node_modules/@earendil-works/pi-coding-agent/dist/bundle/chunks/chunk-CMRUVXTE.js:1093:16944)\n    at /home/fedora/.pi/agent/npm/node_modules/pi-observational-memory/src/agents/worker-stream.ts:43:45";

    assert_eq!(
        find_extension_stack_matches(Some(stack), &[memory, unrelated]),
        vec!["npm:pi-observational-memory"]
    );
}

#[test]
fn normalizes_windows_paths_and_deduplicates_package_extensions() {
    let root = "C:\\Users\\reporter\\.pi\\agent\\npm\\node_modules\\@scope\\memory";
    let first = package_extension("npm:@scope/memory", root, "extensions/first.ts");
    let second = package_extension("npm:@scope/memory", root, "extensions/second.ts");
    let stack = "Error: broken\n    at run (c:\\users\\reporter\\.pi\\agent\\npm\\node_modules\\@scope\\memory\\src\\worker.ts:4:2)";

    assert_eq!(
        find_extension_stack_matches(Some(stack), &[first, second]),
        vec!["npm:@scope/memory"]
    );
}

#[test]
fn does_not_attribute_sibling_single_file_packages() {
    let extension = |name: &str| {
        let path = format!("/plugins/{name}.ts");
        ExtensionStackMetadata {
            path: path.clone(),
            resolved_path: path.clone(),
            source_info: SourceInfo {
                path: PathBuf::from(&path),
                source: path.clone(),
                scope: SourceScope::User,
                origin: SourceOrigin::Package,
                base_dir: Some(PathBuf::from("/plugins")),
                changelog_path: None,
            },
        }
    };
    let stack = "Error: broken\n    at run (file:///plugins/b.ts:4:2)";

    assert_eq!(
        find_extension_stack_matches(Some(stack), &[extension("a"), extension("b")]),
        vec!["/plugins/b.ts"]
    );
}

#[test]
fn ignores_extension_paths_in_the_error_message() {
    let extension = package_extension(
        "npm:memory",
        "/tmp/node_modules/memory",
        "extensions/index.ts",
    );
    let stack = format!(
        "Error: Failed to read {}\n    at run (file:///opt/pi/dist/core.js:4:2)",
        extension.resolved_path
    );

    assert!(find_extension_stack_matches(Some(&stack), &[extension]).is_empty());
}

#[test]
fn decodes_frame_paths_independently_from_malformed_error_text() {
    let path = "/Users/reporter/.pi/agent/extensions/local memory/index.ts";
    let extension = ExtensionStackMetadata {
        path: path.to_owned(),
        resolved_path: path.to_owned(),
        source_info: SourceInfo {
            path: PathBuf::from(path),
            source: "local".to_owned(),
            scope: SourceScope::User,
            origin: SourceOrigin::TopLevel,
            base_dir: Some(PathBuf::from("/Users/reporter/.pi/agent/extensions")),
            changelog_path: None,
        },
    };
    let stack = "Error: progress 100%\n    at run (file:///Users/reporter/.pi/agent/extensions/local%20memory/worker.ts:4:2)";

    assert_eq!(
        find_extension_stack_matches(Some(stack), &[extension]),
        vec![path]
    );
}

#[test]
fn keeps_the_kind_so_the_next_start_can_tell_a_lost_terminal_from_a_crash() {
    let dir = tempfile::Builder::new()
        .prefix("pi-crash-log-")
        .tempdir()
        .expect("temp dir");
    let path = dir.path().join("crashes.json");

    record_crash(
        CrashInput {
            kind: CrashKind::TerminalLost,
            message: "write EPIPE".to_owned(),
            stack: None,
            session_file: None,
            cwd: dir.path().to_string_lossy().into_owned(),
        },
        &path,
    );

    let crash = take_unnotified_crash(&path, None).expect("crash");
    assert_eq!(crash.kind, "terminal_lost");
    assert_eq!(crash.message, "write EPIPE");
    assert!(take_unnotified_crash(&path, None).is_none());
}
