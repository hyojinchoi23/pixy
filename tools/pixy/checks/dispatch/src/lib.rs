mod flow;
mod sources;

use std::path::Path;

pub use sources::scan;

pub const RULE: &str = "display-error-reclassification";
pub const NAME_RULE: &str = "name-based-dispatch";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Hit {
    pub rule: &'static str,
    pub symbol: String,
    pub syntax: String,
    pub line: usize,
    column: usize,
}

#[cfg(test)]
fn scan_source(source: &str) -> syn::Result<Vec<Hit>> {
    let items = syn::parse_file(source)?.items;
    let scope = ["test".to_owned()];
    let mut fixed = flow::FixedNames::default();
    fixed.index(&scope, &items);
    Ok(flow::scan(&items, &[], &scope, &fixed))
}

pub struct FileHit {
    pub path: String,
    pub hit: Hit,
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
