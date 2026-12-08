use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Item, ItemMod, Lit, Meta, Token};

use super::{FileHit, flow, relative};

type Files = BTreeMap<PathBuf, Result<syn::File, String>>;

pub fn scan(root: &Path) -> Result<Vec<FileHit>, Vec<String>> {
    let root = std::path::absolute(root)
        .map(|path| normalize(&path))
        .map_err(|error| vec![error.to_string()])?;
    let mut files = Files::new();
    let mut crate_roots = Vec::new();
    let crates = root.join("crates");
    let entries = fs::read_dir(&crates).map_err(|error| vec![format!("crates: {error}")])?;
    let app = root.join("rust/app/src");
    let mut dirs = vec![app];
    for entry in entries {
        let entry = entry.map_err(|error| vec![format!("crates: {error}")])?;
        if entry.path().join("src").is_dir() {
            dirs.push(entry.path().join("src"));
        }
    }
    for dir in dirs {
        read_sources(&root, &dir, &mut files).map_err(|error| vec![error])?;
        crate_roots.extend(
            files
                .keys()
                .filter(|file| is_crate_root(&dir, file))
                .cloned(),
        );
    }
    scan_files(&root, &files, &crate_roots)
}

fn read_sources(root: &Path, dir: &Path, files: &mut Files) -> Result<(), String> {
    let error_at = |err: std::io::Error| format!("{}: {err}", relative(root, dir));
    for entry in fs::read_dir(dir).map_err(error_at)? {
        let entry = entry.map_err(error_at)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(error_at)?;
        if kind.is_dir() {
            read_sources(root, &path, files)?;
        } else if kind.is_file() && path.extension().is_some_and(|extension| extension == "rs") {
            let source = fs::read_to_string(&path)
                .map_err(|err| err.to_string())
                .and_then(|text| {
                    syn::parse_file(&text)
                        .map_err(|err| format!("{}: {err}", err.span().start().line))
                });
            files.insert(path, source);
        }
    }
    Ok(())
}

fn is_crate_root(dir: &Path, path: &Path) -> bool {
    let Ok(local) = path.strip_prefix(dir) else {
        return false;
    };
    let parts: Vec<_> = local.iter().filter_map(|part| part.to_str()).collect();
    matches!(
        parts.as_slice(),
        ["lib.rs" | "main.rs"] | ["bin", _, "main.rs"] | ["bin", _]
    )
}

fn scan_files(
    root: &Path,
    files: &Files,
    crate_roots: &[PathBuf],
) -> Result<Vec<FileHit>, Vec<String>> {
    let mut tree = ModuleTree {
        files,
        product: BTreeMap::new(),
        tests: BTreeSet::new(),
    };
    for file in crate_roots {
        let dir = directory(file);
        tree.file(file, Vec::new(), dir.to_path_buf(), false);
    }
    let unlinked: BTreeSet<_> = files
        .keys()
        .filter(|path| !tree.product.contains_key(*path) && !tree.tests.contains(*path))
        .cloned()
        .collect();
    for path in &unlinked {
        if let Some(Ok(source)) = files.get(path) {
            let dir = module_dir(path);
            tree.items(&source.items, &[], &dir, &dir, true, true);
        }
    }
    for path in unlinked {
        if !tree.tests.contains(&path) && !tree.product.contains_key(&path) {
            let module: Vec<_> = relative(root, &path)
                .split('/')
                .skip_while(|part| *part != "src")
                .skip(1)
                .filter(|part| !matches!(*part, "mod.rs" | "lib.rs" | "main.rs"))
                .map(|part| part.trim_end_matches(".rs").to_owned())
                .collect();
            let dir = module_dir(&path);
            tree.file(&path, module, dir, false);
        }
    }
    let product: Vec<_> = tree
        .product
        .into_iter()
        .map(|(file, module)| {
            let path = relative(root, &file);
            let crate_name = path
                .strip_prefix("crates/")
                .and_then(|path| path.split_once('/'))
                .map_or_else(
                    || "pixy".to_owned(),
                    |(name, _)| format!("pixy_{}", name.replace('-', "_")),
                );
            let scope = [&[crate_name], module.as_slice()].concat();
            (file, path, module, scope)
        })
        .collect();
    let mut fixed = flow::FixedNames::default();
    for (file, _, _, scope) in &product {
        if let Ok(source) = &files[file] {
            fixed.index(scope, &source.items);
        }
    }
    let mut hits = Vec::new();
    let mut errors = Vec::new();
    for (file, path, module, scope) in product {
        match &files[&file] {
            Ok(source) => {
                hits.extend(
                    flow::scan(&source.items, &module, &scope, &fixed)
                        .into_iter()
                        .map(|hit| FileHit {
                            path: path.clone(),
                            hit,
                        }),
                );
            }
            Err(error) => errors.push(format!("{path}:{error}")),
        }
    }
    if errors.is_empty() {
        Ok(hits)
    } else {
        Err(errors)
    }
}

struct ModuleTree<'a> {
    files: &'a Files,
    product: BTreeMap<PathBuf, Vec<String>>,
    tests: BTreeSet<PathBuf>,
}

impl ModuleTree<'_> {
    fn file(&mut self, path: &Path, module: Vec<String>, dir: PathBuf, test: bool) {
        let Some(source) = self.files.get(path) else {
            return;
        };
        let test = test || source.as_ref().is_ok_and(|source| test_only(&source.attrs));
        if test {
            if !self.tests.insert(path.to_path_buf()) {
                return;
            }
        } else if self.product.contains_key(path) {
            return;
        } else {
            self.product.insert(path.to_path_buf(), module.clone());
        }
        if let Ok(source) = source {
            self.items(&source.items, &module, &dir, directory(path), test, false);
        }
    }

    fn items(
        &mut self,
        items: &[Item],
        module: &[String],
        dir: &Path,
        path_attr_dir: &Path,
        test: bool,
        test_edges_only: bool,
    ) {
        for item in items {
            let Item::Mod(item) = item else {
                continue;
            };
            let excluded = test_only(&item.attrs);
            let test = test || excluded;
            let mut module = module.to_vec();
            module.push(item.ident.to_string());
            if let Some((_, items)) = &item.content {
                let name = item.ident.to_string();
                let base = dir.join(path_attribute(item).unwrap_or(name));
                self.items(
                    items,
                    &module,
                    &base,
                    &base,
                    test,
                    test_edges_only && !excluded,
                );
            } else if (!test_edges_only || excluded)
                && let Some(path) = self.resolve(item, dir, path_attr_dir)
            {
                let base = if path_attribute(item).is_some() {
                    directory(&path).to_path_buf()
                } else {
                    module_dir(&path)
                };
                self.file(&path, module, base, test);
            }
        }
    }

    fn resolve(&self, item: &ItemMod, dir: &Path, path_attr_dir: &Path) -> Option<PathBuf> {
        if let Some(path) = path_attribute(item) {
            let path = normalize(&path_attr_dir.join(path));
            return self.files.contains_key(&path).then_some(path);
        }
        let base = dir.join(item.ident.to_string());
        [base.with_extension("rs"), base.join("mod.rs")]
            .into_iter()
            .find(|path| self.files.contains_key(path))
    }
}

fn directory(path: &Path) -> &Path {
    path.parent().expect("source file has a directory")
}

fn module_dir(path: &Path) -> PathBuf {
    if path.file_name().is_some_and(|file| file == "mod.rs") {
        directory(path).to_path_buf()
    } else {
        path.with_extension("")
    }
}

fn path_attribute(item: &ItemMod) -> Option<String> {
    item.attrs.iter().find_map(|attr| {
        let Meta::NameValue(meta) = &attr.meta else {
            return None;
        };
        if !meta.path.is_ident("path") {
            return None;
        }
        let Expr::Lit(value) = &meta.value else {
            return None;
        };
        let Lit::Str(value) = &value.lit else {
            return None;
        };
        Some(value.value())
    })
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            part => result.push(part.as_os_str()),
        }
    }
    result
}

pub(super) fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .parse_args::<Meta>()
                .is_ok_and(|meta| cfg_value(&meta) == Some(false))
    })
}

fn cfg_value(meta: &Meta) -> Option<bool> {
    match meta {
        Meta::Path(path) if path.is_ident("test") => Some(false),
        Meta::List(list) => {
            let args = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .ok()?;
            let values: Vec<_> = args.iter().map(cfg_value).collect();
            if list.path.is_ident("all") {
                if values.contains(&Some(false)) {
                    Some(false)
                } else if values.iter().all(Option::is_some) {
                    Some(true)
                } else {
                    None
                }
            } else if list.path.is_ident("any") {
                if values.contains(&Some(true)) {
                    Some(true)
                } else if values.iter().all(Option::is_some) {
                    Some(false)
                } else {
                    None
                }
            } else if list.path.is_ident("not")
                && let [value] = values.as_slice()
            {
                value.map(|value| !value)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_fixed_names_imported_from_another_product_file() {
        let root = Path::new("/repo/crates/ai/src");
        let files = [
            ("lib.rs", "mod names; mod consumer;"),
            ("names.rs", "pub static APIS: &[&str] = &[\"chat\"];"),
            (
                "consumer.rs",
                r#"
                use super::names::APIS as ACCEPTED;
                fn dispatch(model: &Model) -> bool {
                    ACCEPTED.contains(&model.api.as_str())
                }
                "#,
            ),
        ]
        .into_iter()
        .map(|(path, source)| {
            (
                root.join(path),
                syn::parse_file(source).map_err(|error| error.to_string()),
            )
        })
        .collect();
        let hits = scan_files(Path::new("/repo"), &files, &[root.join("lib.rs")]).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].hit.rule, crate::NAME_RULE);
        assert_eq!(hits[0].hit.symbol, "consumer::dispatch");
    }

    #[test]
    fn scans_product_modules_and_skips_transitive_test_files() {
        let root = Path::new("/repo");
        let mut files = Files::new();
        for (path, source) in [
            (
                "lib.rs",
                r#"
                mod prod;
                #[cfg(all(test, unix))] mod tests;
                #[cfg(test)] mod inline { mod child; }
                #[cfg(test)] #[path = "custom/check.rs"] mod custom_test;
                #[cfg(any(test, feature = "shipping"))] mod shipping;
            "#,
            ),
            (
                "prod.rs",
                "fn retry(err: StreamError) -> bool { err.name == \"x\" }",
            ),
            ("tests.rs", "mod child;"),
            ("tests/child.rs", "this intentionally does not parse"),
            ("inline/child.rs", "this intentionally does not parse"),
            ("custom/check.rs", "mod child;"),
            ("custom/child.rs", "this intentionally does not parse"),
            (
                "shipping.rs",
                "fn retry(err: StreamError) -> bool { err.message == \"x\" }",
            ),
            ("orphan.rs", "#[cfg(test)] mod tests;"),
            ("orphan/tests.rs", "mod child;"),
            ("orphan/tests/child.rs", "this intentionally does not parse"),
        ] {
            files.insert(
                root.join(path),
                syn::parse_file(source).map_err(|error| error.to_string()),
            );
        }
        let hits = scan_files(root, &files, &[root.join("lib.rs")]).unwrap();
        let symbols: Vec<_> = hits.iter().map(|hit| hit.hit.symbol.as_str()).collect();
        assert_eq!(symbols, ["prod::retry", "shipping::retry"]);
        files.insert(root.join("prod.rs"), Err("parse failed".into()));
        assert_eq!(
            scan_files(root, &files, &[root.join("lib.rs")])
                .err()
                .unwrap(),
            ["prod.rs:parse failed"]
        );
    }
}
