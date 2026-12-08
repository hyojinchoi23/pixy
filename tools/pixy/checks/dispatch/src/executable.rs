use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::{ParseStream, Parser, discouraged::Speculative};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, ExprPath, Item, ItemUse, Macro, Token};

use super::{
    EXECUTABLE_RULE, Hit, PROMPT_CLOCK_RULE, RPC_QUESTION_CLOCK_RULE, RPC_QUESTION_ID_RULE,
    SERVE_CLOCK_RULE, SERVE_SESSION_ID_RULE, SESSION_CLOCK_RULE, SESSION_ID_RULE, flow::imports,
    sources::test_only,
};

const CLOCK_BOUNDARY: &str = "crates/core/src/core/session_environment.rs";
const SESSION_MANAGER_DIR: &str = "crates/core/src/core/session_manager/";
const SESSION_MANAGER_FILE: &str = "crates/core/src/core/session_manager/file.rs";
const RPC_TYPES: &str = "crates/core/src/modes/rpc/rpc_types.rs";
const SERVE_HOST: &str = "crates/serve/src/host.rs";

pub(super) fn scan(file: &str, items: &[Item]) -> Vec<Hit> {
    let session_file = matches!(
        file,
        "crates/core/src/core/session_manager.rs" | "crates/core/src/core/session_export.rs"
    ) || file.starts_with(SESSION_MANAGER_DIR);
    let clock_rule = match file {
        CLOCK_BOUNDARY
        | "crates/core/src/core/system_prompt.rs"
        | "crates/core/src/core/agent_session/hooks.rs"
        | "crates/core/src/core/agent_session/run.rs"
        | "crates/core/src/core/agent_session/session.rs"
        | "crates/core/src/core/agent_session/tools.rs" => Some(PROMPT_CLOCK_RULE),
        RPC_TYPES | "crates/core/src/modes/rpc/rpc_mode.rs" => Some(RPC_QUESTION_CLOCK_RULE),
        SERVE_HOST | "crates/serve/src/session.rs" => Some(SERVE_CLOCK_RULE),
        _ if session_file => Some(SESSION_CLOCK_RULE),
        _ => None,
    };
    let id_rule = match clock_rule {
        Some(RPC_QUESTION_CLOCK_RULE) => Some(RPC_QUESTION_ID_RULE),
        Some(SERVE_CLOCK_RULE) => Some(SERVE_SESSION_ID_RULE),
        _ if session_file || file == CLOCK_BOUNDARY => Some(SESSION_ID_RULE),
        _ => None,
    };
    let mut check = Check {
        clock_rule,
        id_rule,
        ..Check::default()
    };
    check.index_imports(items.iter());
    for item in items {
        if matches!(item, Item::Fn(function) if matches!(
            (file, function.sig.ident.to_string().as_str()),
            ("crates/app/src/units/entry.rs", "snapshot") | (CLOCK_BOUNDARY, "system_executable_path")
        )) {
            continue;
        }
        check.clock_rule = clock_rule;
        check.id_rule = id_rule;
        if matches!(
            file,
            CLOCK_BOUNDARY | RPC_TYPES | SERVE_HOST | SESSION_MANAGER_FILE
        ) && let Item::Fn(function) = item
        {
            match (file, function.sig.ident.to_string().as_str()) {
                (CLOCK_BOUNDARY, "system_prompt_date" | "system_session_time")
                | (RPC_TYPES, "system_question_tokio_time" | "system_question_wall_time")
                | (SERVE_HOST, "system_timing_clock") => check.clock_rule = None,
                (CLOCK_BOUNDARY, "system_session_id")
                | (SESSION_MANAGER_FILE, "migrate_session_entries")
                | (RPC_TYPES, "system_question_id")
                | (SERVE_HOST, "system_host_session_id") => check.id_rule = None,
                _ => {}
            }
        }
        check.visit_item(item);
    }
    check.hits.into_iter().collect()
}

#[derive(Default)]
struct Check {
    env_aliases: BTreeSet<String>,
    source_aliases: BTreeMap<String, Vec<String>>,
    clock_rule: Option<&'static str>,
    id_rule: Option<&'static str>,
    hits: BTreeSet<Hit>,
}

impl Check {
    fn index_imports<'ast>(&mut self, items: impl Iterator<Item = &'ast Item>) {
        for item in items {
            if let Item::Use(item) = item
                && !test_only(&item.attrs)
            {
                imports(&item.tree, &mut Vec::new(), &mut |path, alias| {
                    if self.clock_rule.is_some() || self.id_rule.is_some() {
                        let path = path.strip_suffix(&["self".to_owned()]).unwrap_or(path);
                        let imported = path.last().map_or(alias.as_str(), String::as_str);
                        let name = if alias == "self" { imported } else { &alias };
                        if path != [name] {
                            self.source_aliases.insert(name.to_owned(), path.to_vec());
                        }
                    }
                    let path: Vec<_> = path.iter().map(String::as_str).collect();
                    if matches!(&path[..], ["std", "env"] | ["std", "env", "self"]) {
                        self.env_aliases.insert(if alias == "self" {
                            "env".to_owned()
                        } else {
                            alias
                        });
                    }
                });
            }
        }
    }

    fn is_current_exe(&self, path: &[&str]) -> bool {
        match path {
            ["std", "env", "current_exe"] => true,
            [alias, "current_exe"] => self.env_aliases.contains(*alias),
            _ => false,
        }
    }

    fn resolve_source_path<'a>(&'a self, path: &[&'a str]) -> Vec<&'a str> {
        let mut path = path.to_vec();
        let mut resolved_aliases = BTreeSet::new();
        while let [head, tail @ ..] = path.as_slice() {
            let Some(import) = self.source_aliases.get(*head) else {
                break;
            };
            if !resolved_aliases.insert(*head) {
                break;
            }
            path = import
                .iter()
                .map(String::as_str)
                .chain(tail.iter().copied())
                .collect();
        }
        path
    }

    fn clock_read(path: &[&str], rule: &str) -> Option<&'static str> {
        let path = match path {
            ["chrono", "offset" | "prelude", tail @ ..] | ["chrono" | "std", tail @ ..] => tail,
            _ => path,
        };
        match path {
            ["Local", "now"] => Some("chrono::Local::now"),
            ["Local", "today"] => Some("chrono::Local::today"),
            ["Utc", "now"] => Some("chrono::Utc::now"),
            ["Utc", "today"] => Some("chrono::Utc::today"),
            ["time", "SystemTime", "now"] | ["SystemTime", "now"] => {
                Some("std::time::SystemTime::now")
            }
            ["pixy_ai", "utils", "event_stream", "now_ms"] if rule != PROMPT_CLOCK_RULE => {
                Some("pixy_ai::utils::event_stream::now_ms")
            }
            ["uuid", "Timestamp", "now"] if rule != PROMPT_CLOCK_RULE => {
                Some("uuid::Timestamp::now")
            }
            ["tokio", "time", "Instant", "now"] if rule == RPC_QUESTION_CLOCK_RULE => {
                Some("tokio::time::Instant::now")
            }
            _ => None,
        }
    }

    fn report_path(&mut self, path: &[&str], span: proc_macro2::Span) {
        if self.is_current_exe(path) {
            self.report(EXECUTABLE_RULE, "std::env::current_exe", span);
        }
        if self.clock_rule.is_none() && self.id_rule.is_none() {
            return;
        }
        let path = self.resolve_source_path(path);
        if let Some(rule) = self.clock_rule
            && let Some(symbol) = Self::clock_read(&path, rule)
        {
            self.report(rule, symbol, span);
        } else if self.id_rule == Some(SESSION_ID_RULE)
            && path.ends_with(&["session_environment", "system_session_id"])
        {
            self.report(
                SESSION_ID_RULE,
                "session_environment::system_session_id",
                span,
            );
        } else if let Some(rule) = self.id_rule
            && let ["uuid", "Uuid", constructor] | ["Uuid", constructor] = path.as_slice()
            && matches!(
                *constructor,
                "new_v1"
                    | "new_v3"
                    | "new_v4"
                    | "new_v5"
                    | "new_v6"
                    | "new_v7"
                    | "new_v8"
                    | "now_v1"
                    | "now_v6"
                    | "now_v7"
            )
        {
            let symbol = format!("uuid::Uuid::{constructor}");
            self.report(rule, &symbol, span);
        }
    }

    fn report_syn_path(&mut self, path: &syn::Path) {
        let names: Vec<_> = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        let path_names: Vec<_> = names.iter().map(String::as_str).collect();
        self.report_path(&path_names, path.span());
    }

    fn visit_macro_tokens(&mut self, tokens: TokenStream) {
        let parse = |input: ParseStream<'_>| {
            while !input.is_empty() {
                let ahead = input.fork();
                if let Ok(path) = ahead.call(syn::Path::parse_mod_style) {
                    input.advance_to(&ahead);
                    self.report_syn_path(&path);
                } else if let TokenTree::Group(group) = input.parse()? {
                    if group.delimiter() == Delimiter::Brace
                        && let Ok(block) =
                            syn::parse2::<syn::Block>(TokenTree::Group(group.clone()).into())
                    {
                        self.visit_block(&block);
                    } else {
                        self.visit_macro_tokens(group.stream());
                    }
                }
            }
            Ok(())
        };
        let _ = parse.parse2(tokens);
    }

    fn report(&mut self, rule: &'static str, symbol: &str, span: proc_macro2::Span) {
        let start = span.start();
        self.hits.insert(Hit {
            rule,
            symbol: symbol.to_owned(),
            syntax: symbol.to_owned(),
            line: start.line,
            column: start.column,
        });
    }
}

impl<'ast> Visit<'ast> for Check {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Const(item) => &item.attrs,
            Item::Fn(item) => &item.attrs,
            Item::Impl(item) => &item.attrs,
            Item::Mod(item) => &item.attrs,
            Item::Static(item) => &item.attrs,
            Item::Trait(item) => &item.attrs,
            Item::Use(item) => &item.attrs,
            _ => return visit::visit_item(self, item),
        };
        if !test_only(attrs) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let outer = std::mem::take(&mut self.env_aliases);
        let outer_sources = std::mem::take(&mut self.source_aliases);
        if let Some((_, items)) = &item.content {
            self.index_imports(items.iter());
            for item in items {
                self.visit_item(item);
            }
        }
        self.env_aliases = outer;
        self.source_aliases = outer_sources;
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let outer = self.env_aliases.clone();
        let outer_sources = self.source_aliases.clone();
        self.index_imports(block.stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        }));
        visit::visit_block(self, block);
        self.env_aliases = outer;
        self.source_aliases = outer_sources;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_trait_item_fn(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        imports(&item.tree, &mut Vec::new(), &mut |path, _| {
            let path: Vec<_> = path.iter().map(String::as_str).collect();
            self.report_path(&path, item.span());
        });
    }

    fn visit_macro(&mut self, item: &'ast Macro) {
        if let Ok(args) =
            Punctuated::<Expr, Token![,]>::parse_terminated.parse2(item.tokens.clone())
        {
            let mut check = Check {
                env_aliases: self.env_aliases.clone(),
                source_aliases: self.source_aliases.clone(),
                clock_rule: self.clock_rule,
                id_rule: self.id_rule,
                hits: BTreeSet::new(),
            };
            for arg in &args {
                check.visit_expr(arg);
            }
            self.hits.extend(check.hits);
        } else {
            self.visit_macro_tokens(item.tokens.clone());
        }
    }

    fn visit_expr_path(&mut self, expr: &'ast ExprPath) {
        if expr.path.segments.last().is_some_and(|segment| {
            segment.ident == "current_exe"
                || self.id_rule.is_some()
                || self.clock_rule == Some(SESSION_CLOCK_RULE)
                || (self.clock_rule.is_some()
                    && (segment.ident == "now" || segment.ident == "today"))
        }) {
            self.report_syn_path(&expr.path);
        }
        visit::visit_expr_path(self, expr);
    }
}
