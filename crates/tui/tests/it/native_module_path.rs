use std::path::{Path, PathBuf};

use pixy_tui::native_module_path::{NativeModuleCandidateOptions, get_native_module_candidates};

fn virtual_root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\virtual")
    } else {
        PathBuf::from("/virtual")
    }
}

fn path(parts: &[&str]) -> PathBuf {
    parts
        .iter()
        .fold(virtual_root(), |path, part| path.join(part))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn native_path(parts: &[&str]) -> String {
    text(&parts.iter().collect::<PathBuf>())
}

fn joined(base: &Path, parts: &[&str]) -> String {
    let mut parts_vec = vec![text(base)];
    parts_vec.extend(parts.iter().map(|part| (*part).to_string()));
    parts_vec.join(std::path::MAIN_SEPARATOR_STR)
}

#[test]
fn resolves_native_helpers_from_the_installed_tui_package_when_the_module_is_bundled_elsewhere() {
    let package_root = path(&["node_modules", "@earendil-works", "pi-tui"]);
    let bundled_module = path(&["pi-coding-agent", "dist", "bundle", "chunks", "chunk.js"]);
    let native = native_path(&[
        "native",
        "win32",
        "prebuilds",
        "win32-arm64",
        "win32-platform.node",
    ]);

    let resolve_package = |specifier: &str| {
        assert_eq!(specifier, "@earendil-works/pi-tui");
        Some(package_root.join("dist").join("index.js"))
    };
    let candidates = get_native_module_candidates(
        &native,
        &NativeModuleCandidateOptions {
            module_path: bundled_module.clone(),
            exec_path: path(&["node", "node.exe"]),
            resolve_package: Some(&resolve_package),
        },
    );

    assert_eq!(candidates[0], joined(&package_root, &[&native]));
    assert!(candidates.contains(&joined(
        &path(&["pi-coding-agent", "dist", "bundle"]),
        &[&native]
    )));
}

#[test]
fn keeps_standalone_binary_fallbacks_when_the_tui_package_is_unavailable() {
    let bundled_module = path(&["pi", "bundle", "chunks", "chunk.js"]);
    let exec_path = path(&["pi", "pi.exe"]);
    let native = native_path(&[
        "native",
        "darwin",
        "prebuilds",
        "darwin-arm64",
        "darwin-platform.node",
    ]);

    let resolve_package = |_: &str| None;
    let candidates = get_native_module_candidates(
        &native,
        &NativeModuleCandidateOptions {
            module_path: bundled_module,
            exec_path,
            resolve_package: Some(&resolve_package),
        },
    );

    assert_eq!(
        candidates,
        [
            joined(&path(&["pi", "bundle"]), &[&native]),
            joined(&path(&["pi", "bundle", "chunks"]), &[&native]),
            joined(&path(&["pi"]), &[&native]),
        ]
    );
}
