use std::path::PathBuf;

use crate::node_path::{dirname, join};

const TUI_PACKAGE_NAME: &str = "@earendil-works/pi-tui";

pub type ResolvePackage<'a> = &'a dyn Fn(&str) -> Option<PathBuf>;

pub struct NativeModuleCandidateOptions<'a> {
    pub module_path: PathBuf,
    pub exec_path: PathBuf,
    pub resolve_package: Option<ResolvePackage<'a>>,
}

fn display(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn get_native_module_candidates(
    native_path: &str,
    options: &NativeModuleCandidateOptions<'_>,
) -> Vec<String> {
    let module_dir = dirname(&display(&options.module_path));
    let mut candidates: Vec<String> = Vec::new();

    if let Some(resolve_package) = options.resolve_package
        && let Some(package_entry) = resolve_package(TUI_PACKAGE_NAME)
    {
        candidates.push(join(&[
            &dirname(&display(&package_entry)),
            "..",
            native_path,
        ]));
    }

    candidates.push(join(&[&module_dir, "..", native_path]));
    candidates.push(join(&[&module_dir, native_path]));
    candidates.push(join(&[&dirname(&display(&options.exec_path)), native_path]));

    let mut unique: Vec<String> = Vec::new();
    for candidate in candidates {
        if !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}
