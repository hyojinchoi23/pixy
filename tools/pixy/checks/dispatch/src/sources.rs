use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Item, ItemMod, Lit, Meta, Token};

use super::{FileHit, executable, flow, relative};

type Files = BTreeMap<PathBuf, Result<syn::File, String>>;

pub fn scan(root: &Path) -> Result<Vec<FileHit>, Vec<String>> {
    let root = std::path::absolute(root)
        .map(|path| normalize(&path))
        .map_err(|error| vec![error.to_string()])?;
    let mut files = Files::new();
    let mut crate_roots = Vec::new();
    let crates = root.join("crates");
    let entries = fs::read_dir(&crates).map_err(|error| vec![format!("crates: {error}")])?;
    let mut dirs = Vec::new();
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
                        .chain(executable::scan(&path, &source.items))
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
    fn rejects_prompt_clock_and_executable_calls_inside_object_macros() {
        let root = Path::new("/repo");
        let files = [
            (
                "crates/core/src/core/system_prompt.rs",
                r#"fn bypass() { json!({"k": chrono::Local::now().to_rfc3339()}); }"#,
                crate::PROMPT_CLOCK_RULE,
            ),
            (
                "crates/app/src/units/entry.rs",
                r#"fn bypass() { json!({"k": std::env::current_exe().unwrap()}); }"#,
                crate::EXECUTABLE_RULE,
            ),
        ];
        let found: Vec<_> = files
            .iter()
            .map(|(path, source, _)| {
                let path = root.join(path);
                let sources = Files::from([(path.clone(), Ok(syn::parse_file(source).unwrap()))]);
                scan_files(root, &sources, &[path])
                    .unwrap()
                    .into_iter()
                    .map(|hit| hit.hit.rule)
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(found, files.map(|(_, _, rule)| vec![rule]));
    }

    #[test]
    fn rejects_locally_aliased_prompt_clock_in_an_object_macro() {
        let file = "crates/core/src/core/system_prompt.rs";
        let source =
            r#"fn bypass() { json!({"k": { Wall::now(); use chrono::Local as Wall; }}); }"#;
        let parsed = syn::parse_file(source).unwrap();
        let hits = crate::executable::scan(file, &parsed.items);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, crate::PROMPT_CLOCK_RULE);
    }

    #[test]
    fn rejects_locally_aliased_executable_in_an_object_macro() {
        let file = "crates/app/src/units/entry.rs";
        let source =
            r#"fn bypass() { json!({"k": { use std::env as HostEnv; HostEnv::current_exe() }}); }"#;
        let parsed = syn::parse_file(source).unwrap();
        let hits = crate::executable::scan(file, &parsed.items);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, crate::EXECUTABLE_RULE);
    }

    #[test]
    fn rejects_direct_session_sources_in_store_submodules() {
        let root = Path::new("/repo");
        let file = root.join("crates/core/src/core/session_manager/file.rs");
        let source = r#"
            fn bypass() {
                crate::core::session_environment::system_session_id(SessionIdKind::Entry);
                std::time::SystemTime::now();
                uuid::Uuid::new_v4();
            }
        "#;
        let files = Files::from([(file.clone(), Ok(syn::parse_file(source).unwrap()))]);
        let mut hits = scan_files(root, &files, &[file]).unwrap();
        hits.sort_by_key(|hit| hit.hit.line);
        let rules: Vec<_> = hits.iter().map(|hit| hit.hit.rule).collect();
        assert_eq!(
            rules,
            [
                crate::SESSION_ID_RULE,
                crate::SESSION_CLOCK_RULE,
                crate::SESSION_ID_RULE
            ]
        );
    }

    #[test]
    fn rejects_direct_prompt_clock_reads_in_converted_modules() {
        let root = Path::new("/repo");
        let file = root.join("crates/core/src/core/system_prompt.rs");
        let boundary = root.join("crates/core/src/core/session_environment.rs");
        let source = r#"
            fn fully_qualified() { let _ = ::chrono::Local::now(); }
            use chrono::{Local, Utc as Clock};
            use chrono as time;
            fn imported() { let _ = Local::now(); }
            fn renamed() { let _ = Clock::now().with_timezone(&Local); }
            fn crate_alias() { dbg!(time::Local::now()); }
            fn system_time() { let _ = std::time::SystemTime::now(); }
            fn injected(environment: SessionEnvironment) { let _ = environment.prompt_date(); }
            #[cfg(test)] fn test_helper() { let _ = chrono::Local::now(); }
            fn legacy_date() { let _ = chrono::offset::Local::today(); }
            fn function_value() { let _ = chrono::prelude::Utc::now; }
            fn aliased_time() { use std::time::SystemTime as WallTime; let _ = WallTime::now(); }
        "#;
        let boundary_source = "fn system_prompt_date() { chrono::Local::now(); }\n\
                               fn bypass() { chrono::Local::now(); }";
        let files = Files::from([
            (file.clone(), Ok(syn::parse_file(source).unwrap())),
            (
                boundary.clone(),
                Ok(syn::parse_file(boundary_source).unwrap()),
            ),
        ]);
        let hits = scan_files(root, &files, &[file, boundary]).unwrap();
        let (boundary_hits, renderer_hits): (Vec<_>, Vec<_>) = hits
            .iter()
            .filter(|hit| hit.hit.rule == crate::PROMPT_CLOCK_RULE)
            .partition(|hit| hit.path.ends_with("/session_environment.rs"));
        let mut lines: Vec<_> = renderer_hits.iter().map(|hit| hit.hit.line).collect();
        lines.sort_unstable();
        assert_eq!(lines, [2, 5, 6, 7, 8, 11, 12, 13]);
        assert_eq!(boundary_hits.len(), 1);
        assert_eq!(boundary_hits[0].hit.line, 2);
    }

    #[test]
    fn rejects_direct_session_file_sources_and_accepts_the_injected_providers() {
        let root = Path::new("/repo");
        let store = root.join("crates/core/src/core/session_manager.rs");
        let export = root.join("crates/core/src/core/session_export.rs");
        let boundary = root.join("crates/core/src/core/session_environment.rs");
        let injected = r#"
            fn injected(environment: SessionEnvironment) {
                let _ = environment.session_time();
                let _ = environment.session_id(SessionIdKind::Header);
                let _ = uuid::Uuid::parse_str("x");
            }
            #[cfg(test)]
            fn test_only() {
                std::time::SystemTime::now();
                uuid::Uuid::new_v4();
            }
        "#;
        let direct = r#"
            use chrono::Utc as WallClock;
            use uuid::{self as ids, Uuid as Generator};
            fn bypass() {
                let _ = WallClock::now();
                let _ = std::time::SystemTime::now;
                let _ = pixy_ai::utils::event_stream::now_ms();
                let _ = Generator::now_v7();
                dbg!(ids::Uuid::new_v4());
                json!({"timestamp": WallClock::now()});
            }
        "#;
        let provider = r#"
            fn system_session_time() { std::time::SystemTime::now(); }
            fn system_session_id() { uuid::Uuid::now_v7(); uuid::Uuid::new_v4(); }
        "#;
        let sources = |extra: &str| {
            let consumers = format!("{injected}{extra}");
            Files::from([
                (store.clone(), Ok(syn::parse_file(&consumers).unwrap())),
                (export.clone(), Ok(syn::parse_file(&consumers).unwrap())),
                (boundary.clone(), Ok(syn::parse_file(provider).unwrap())),
            ])
        };
        let roots = [store.clone(), export.clone(), boundary.clone()];
        let hits = scan_files(root, &sources(direct), &roots).unwrap();
        for file in [&store, &export] {
            let mut found: Vec<_> = hits
                .iter()
                .filter(|hit| hit.path == relative(root, file))
                .map(|hit| (hit.hit.rule, hit.hit.symbol.as_str()))
                .collect();
            found.sort_unstable();
            assert_eq!(
                found,
                [
                    ("session-clock", "chrono::Utc::now"),
                    ("session-clock", "chrono::Utc::now"),
                    ("session-clock", "pixy_ai::utils::event_stream::now_ms"),
                    ("session-clock", "std::time::SystemTime::now"),
                    ("session-id", "uuid::Uuid::new_v4"),
                    ("session-id", "uuid::Uuid::now_v7"),
                ]
            );
        }
        assert_eq!(hits.len(), 12);
        assert!(scan_files(root, &sources(""), &roots).unwrap().is_empty());
    }

    #[test]
    fn rejects_direct_rpc_question_and_serve_sources_outside_providers() {
        let root = Path::new("/repo");
        let cases = [
            (
                root.join("crates/core/src/modes/rpc/rpc_mode.rs"),
                "fn injected(sources: RpcQuestionSources) { (sources.id)(); (sources.tokio_now)(); (sources.wall_now)(); }",
                "use tokio::time::Instant as Timer; use uuid::Uuid as Id; fn bypass() { Id::new_v4(); Timer::now(); json!({\"timestamp\": std::time::SystemTime::now()}); }",
                vec![
                    ("rpc-question-clock", "std::time::SystemTime::now"),
                    ("rpc-question-clock", "tokio::time::Instant::now"),
                    ("rpc-question-id", "uuid::Uuid::new_v4"),
                ],
            ),
            (
                root.join("crates/core/src/modes/rpc/rpc_types.rs"),
                "fn system_question_id() { uuid::Uuid::new_v4(); } fn system_question_tokio_time() { tokio::time::Instant::now(); } fn system_question_wall_time() { std::time::SystemTime::now(); }",
                "fn bypass() { uuid::Uuid::now_v7(); pixy_ai::utils::event_stream::now_ms(); }",
                vec![
                    ("rpc-question-clock", "pixy_ai::utils::event_stream::now_ms"),
                    ("rpc-question-id", "uuid::Uuid::now_v7"),
                ],
            ),
            (
                root.join("crates/serve/src/host.rs"),
                "fn system_host_session_id() { uuid::Uuid::new_v4(); } fn system_timing_clock() { std::time::SystemTime::now(); }",
                "fn bypass() { uuid::Uuid::new_v4(); dbg!(std::time::SystemTime::now()); }",
                vec![
                    ("serve-clock", "std::time::SystemTime::now"),
                    ("serve-session-id", "uuid::Uuid::new_v4"),
                ],
            ),
            (
                root.join("crates/serve/src/session.rs"),
                "fn injected(clock: TimingClock) { clock(); }",
                "use std::time::{self as wall}; fn bypass() { (wall::SystemTime::now)(); uuid::Uuid::new_v4(); }",
                vec![
                    ("serve-clock", "std::time::SystemTime::now"),
                    ("serve-session-id", "uuid::Uuid::new_v4"),
                ],
            ),
        ];
        for (file, injected, direct, expected) in cases {
            let scan = |extra: &str| {
                let source = syn::parse_file(&format!("{injected}\n{extra}")).unwrap();
                scan_files(
                    root,
                    &Files::from([(file.clone(), Ok(source))]),
                    std::slice::from_ref(&file),
                )
                .unwrap()
            };
            let hits = scan(direct);
            let mut found: Vec<_> = hits
                .iter()
                .map(|hit| (hit.hit.rule, hit.hit.symbol.as_str()))
                .collect();
            found.sort_unstable();
            assert_eq!(found, expected, "{}", file.display());
            assert!(scan("").is_empty(), "{}", file.display());
        }
    }

    #[test]
    fn rejects_executable_lookup_outside_the_entry_snapshot_and_tests() {
        let root = Path::new("/repo");
        let file = root.join("crates/app/src/units/entry.rs");
        let source = r#"
            fn snapshot() { let _ = std::env::current_exe(); }
            fn other() { let _ = ::std::env::current_exe(); }
            use std::env::{current_exe as executable, var};
            use std::env as process_env;
            fn alias() { let _ = process_env::current_exe(); }
            #[cfg(test)] fn test_helper() { let _ = std::env::current_exe(); }
            #[cfg(all(test, windows))] mod tests {
                fn helper() { let _ = std::env::current_exe(); }
            }
            #[cfg(any(test, windows))] fn windows() { let _ = std::env::current_exe(); }
            fn log() { dbg!(std::env::current_exe()); }
        "#;
        let files = Files::from([(file.clone(), Ok(syn::parse_file(source).unwrap()))]);
        let hits = scan_files(root, &files, &[file]).unwrap();
        let lines: Vec<_> = hits
            .iter()
            .filter(|hit| hit.hit.rule == crate::EXECUTABLE_RULE)
            .map(|hit| hit.hit.line)
            .collect();
        assert_eq!(lines, [3, 4, 6, 11, 12]);
    }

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
