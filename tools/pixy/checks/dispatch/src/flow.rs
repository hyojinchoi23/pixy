use std::collections::{BTreeMap, BTreeSet};

use quote::{ToTokens, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Block, Expr, FnArg, GenericArgument, Item, Lit, Macro, Pat, PathArguments, ReturnType,
    Signature, Stmt, Token, Type, TypePath, UnOp, UseTree,
};

use super::sources::test_only;
use super::{Hit, NAME_RULE, RULE};

mod fixed;
mod value;
pub(crate) use fixed::FixedNames;
pub(super) use fixed::imports;
use value::{Value, known_record};

type Bindings = BTreeMap<String, Value>;

pub(super) fn scan(
    items: &[Item],
    module: &[String],
    scope: &[String],
    fixed: &FixedNames,
) -> Vec<Hit> {
    let mut functions = Functions {
        symbol: module.to_vec(),
        scope: scope.to_vec(),
        fixed,
        names: Bindings::new(),
        receiver: Value::Unknown,
        hits: BTreeSet::new(),
    };
    functions.items(items);
    functions.hits.into_iter().collect()
}

struct Functions<'a> {
    symbol: Vec<String>,
    scope: Vec<String>,
    fixed: &'a FixedNames,
    names: Bindings,
    receiver: Value,
    hits: BTreeSet<Hit>,
}

impl Functions<'_> {
    fn items(&mut self, items: &[Item]) {
        let outer = self.names.clone();
        for item in items {
            match item {
                Item::Use(item) => self.imports(&item.tree),
                Item::Struct(item) if known_record(&item.ident.to_string()) => {
                    let name = item.ident.to_string();
                    self.names.insert(name.clone(), Value::Record(name));
                }
                Item::Struct(item) if value::name_record(&item.ident.to_string()) => {
                    let name = item.ident.to_string();
                    let value = if value::name_record_declaration(&self.scope, &name) {
                        Value::Record(name.clone())
                    } else {
                        Value::Unknown
                    };
                    self.names.insert(name, value);
                }
                _ => {}
            }
        }
        for item in items {
            match item {
                Item::Type(item) => {
                    let value = type_value(&item.ty, &self.names, &Value::Unknown);
                    self.names.insert(item.ident.to_string(), value);
                }
                _ => {}
            }
            if let Some((name, value)) = fixed::fixed_item(item) {
                self.names.insert(name, value);
            } else if let Item::Fn(item) = item
                && let ReturnType::Type(_, ty) = &item.sig.output
                && plain_text(ty)
                && error_message_accessor(&item.sig.ident.to_string())
            {
                self.names.insert(
                    item.sig.ident.to_string(),
                    Value::Callable(Box::new(Value::Display)),
                );
            } else if let Item::Const(item) = item {
                self.names.insert(item.ident.to_string(), Value::Constant);
            } else if let Item::Static(item) = item {
                let value = type_value(&item.ty, &self.names, &Value::Unknown);
                self.names.insert(item.ident.to_string(), value);
            }
        }
        for item in items {
            if let Item::Struct(item) = item
                && !value::name_record(&item.ident.to_string())
                && !known_record(&item.ident.to_string())
            {
                let fields: BTreeMap<_, _> = item
                    .fields
                    .iter()
                    .filter_map(|field| {
                        let value = type_value(&field.ty, &self.names, &Value::Unknown);
                        value
                            .has_name_source()
                            .then_some((field.ident.as_ref()?.to_string(), value))
                    })
                    .collect();
                if !fields.is_empty() {
                    self.names
                        .insert(item.ident.to_string(), Value::RecordFields(fields));
                }
            }
        }
        for item in items {
            self.visit_item(item);
        }
        self.names = outer;
    }

    fn imports(&mut self, tree: &UseTree) {
        fixed::imports(tree, &mut Vec::new(), &mut |path, name| {
            let value = self
                .fixed
                .get(&self.scope, path)
                .unwrap_or_else(|| imported(path));
            self.names.insert(name, value);
        });
    }

    fn function(&mut self, sig: &Signature, block: &Block) {
        self.symbol.push(sig.ident.to_string());
        let receiver = &self.receiver;
        let mut flow = Flow {
            symbol: self.symbol.join("::"),
            scope: &self.scope,
            fixed: self.fixed,
            names: &self.names,
            receiver,
            locals: vec![Bindings::new()],
            returns: Vec::new(),
            hits: &mut self.hits,
        };
        let has_stream_error_info = sig.inputs.iter().any(|input| {
            let FnArg::Typed(arg) = input else {
                return false;
            };
            let value = type_value(&arg.ty, flow.names, receiver);
            [value.element(), value]
                .iter()
                .any(|value| matches!(value, Value::Record(name) if name == "StreamErrorInfo"))
        });
        for input in &sig.inputs {
            match input {
                FnArg::Receiver(arg) => {
                    let value = type_value(&arg.ty, flow.names, receiver);
                    flow.define("self".to_owned(), value);
                }
                FnArg::Typed(arg) => {
                    let value = if plain_text(&arg.ty)
                        && let Pat::Ident(binding) = arg.pat.as_ref()
                        && (matches!(
                            binding.ident.to_string().as_str(),
                            "error" | "err" | "error_message" | "error_text"
                        ) || (has_stream_error_info && binding.ident == "message"))
                    {
                        Value::Display
                    } else {
                        type_value(&arg.ty, flow.names, receiver)
                    };
                    flow.bind(&arg.pat, &value);
                }
            }
        }
        let tail = flow.block(block);
        if let ReturnType::Type(_, ty) = &sig.output
            && let Type::Path(path) = ty.as_ref()
            && path.path.is_ident("bool")
        {
            flow.use_checks(&tail);
            for value in std::mem::take(&mut flow.returns) {
                flow.use_checks(&value);
            }
        }
        let receiver = std::mem::take(&mut self.receiver);
        visit::visit_block(self, block);
        self.receiver = receiver;
        self.symbol.pop();
    }
}

impl<'ast> Visit<'ast> for Functions<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_only(&item.attrs)
            && let Some((_, items)) = &item.content
        {
            self.symbol.push(item.ident.to_string());
            self.scope.push(item.ident.to_string());
            self.items(items);
            self.scope.pop();
            self.symbol.pop();
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let receiver = type_value(&item.self_ty, &self.names, &Value::Unknown);
        let outer = std::mem::replace(&mut self.receiver, receiver);
        let name = item.self_ty.to_token_stream().to_string();
        let name = item.trait_.as_ref().map_or(name.clone(), |(_, path, _)| {
            format!("<{name} as {}>", path.to_token_stream())
        });
        self.symbol.push(name);
        visit::visit_item_impl(self, item);
        self.symbol.pop();
        self.receiver = outer;
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.symbol.push(item.ident.to_string());
        visit::visit_item_trait(self, item);
        self.symbol.pop();
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if let Some(block) = &item.default {
            self.function(&item.sig, block);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }
}

fn imported(path: &[String]) -> Value {
    let name = path.last().expect("path has a name").as_str();
    match name {
        "Regex" | "RegexSet" => Value::Regex,
        "ModelsError" => Value::Record("AuthError".into()),
        "StreamErrorInfo" => Value::Record(name.into()),
        _ if error_message_accessor(name) => Value::Callable(Box::new(Value::Display)),
        _ if known_record(name) => Value::Record(name.to_owned()),
        _ if value::name_record_path(path) => Value::Record(name.to_owned()),
        _ => Value::Constant,
    }
}

fn error_message_accessor(name: &str) -> bool {
    name == "error_message" || name.ends_with("_error_message")
}

fn plain_text(ty: &Type) -> bool {
    match ty {
        Type::Path(ty) => {
            ty.path.segments.last().is_some_and(|segment| {
                matches!(segment.ident.to_string().as_str(), "String" | "str")
            })
        }
        Type::Reference(ty) => plain_text(&ty.elem),
        Type::Paren(ty) => plain_text(&ty.elem),
        _ => false,
    }
}

fn path_names(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect()
}

fn type_path(path: &syn::Path, names: &Bindings, receiver: &Value) -> Value {
    let segment = path.segments.last().expect("paths have a segment");
    let name = segment.ident.to_string();
    let mut args = match &segment.arguments {
        PathArguments::AngleBracketed(args) => Some(args.args.iter().filter_map(|arg| match arg {
            GenericArgument::Type(ty) => Some(ty),
            GenericArgument::AssocType(ty) => Some(&ty.ty),
            _ => None,
        })),
        _ => None,
    };
    let mut next = || args.as_mut().and_then(Iterator::next);
    let value = |ty: Option<&Type>| {
        ty.map(|ty| type_value(ty, names, receiver))
            .unwrap_or_default()
    };
    match name.as_str() {
        "Result" => {
            let ok = value(next());
            let error = next();
            Value::result(
                ok,
                if error.is_some_and(plain_text) {
                    Value::Display
                } else {
                    value(error)
                },
            )
        }
        "Option" => Value::maybe(value(next())),
        "Vec" | "VecDeque" | "BoxStream" => Value::Collection(Box::new(value(next()))),
        "Box" | "Arc" | "Rc" | "Pin" | "BoxFuture" | "LazyLock" | "OnceLock" => value(next()),
        "Self" => receiver.clone(),
        _ if path.segments.len() == 1 && names.contains_key(&name) => match &names[&name] {
            Value::Constant | Value::TextConstant | Value::FixedTexts => Value::Unknown,
            value => value.clone(),
        },
        _ => match imported(&path_names(path)) {
            Value::Constant => Value::Unknown,
            value => value,
        },
    }
}

fn type_value(ty: &Type, names: &Bindings, receiver: &Value) -> Value {
    match ty {
        Type::Path(TypePath { path, .. }) => type_path(path, names, receiver),
        Type::Reference(ty) => type_value(&ty.elem, names, receiver),
        Type::Paren(ty) => type_value(&ty.elem, names, receiver),
        Type::Slice(ty) => Value::Collection(Box::new(type_value(&ty.elem, names, receiver))),
        Type::Array(ty) => Value::Collection(Box::new(type_value(&ty.elem, names, receiver))),
        Type::Tuple(ty) => Value::Tuple(
            ty.elems
                .iter()
                .map(|ty| type_value(ty, names, receiver))
                .collect(),
        ),
        _ => Value::Unknown,
    }
}

struct Flow<'a> {
    symbol: String,
    scope: &'a [String],
    fixed: &'a FixedNames,
    names: &'a Bindings,
    receiver: &'a Value,
    locals: Vec<Bindings>,
    returns: Vec<Value>,
    hits: &'a mut BTreeSet<Hit>,
}

impl Flow<'_> {
    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.locals.push(Bindings::new());
        let result = f(self);
        self.locals.pop();
        result
    }

    fn isolated(&mut self, f: impl FnOnce(&mut Self) -> Value) -> Value {
        let locals = self.locals.clone();
        let outer = std::mem::take(&mut self.returns);
        let tail = f(self);
        let value = self.returns.drain(..).fold(tail, Value::join);
        self.returns = outer;
        self.locals = locals;
        value
    }

    fn lookup(&self, name: &str) -> Value {
        self.locals
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .or_else(|| self.names.get(name))
            .cloned()
            .unwrap_or_default()
    }

    fn define(&mut self, name: String, value: Value) {
        self.locals
            .last_mut()
            .expect("a local scope exists")
            .insert(name, value);
    }

    fn path_value(&self, path: &syn::Path) -> Value {
        if let Some(name) = path.get_ident() {
            self.lookup(&name.to_string())
        } else {
            self.fixed
                .get(self.scope, &path_names(path))
                .unwrap_or_default()
        }
    }

    fn assign(&mut self, target: &Expr, value: Value) {
        match target {
            Expr::Path(path) if path.path.segments.len() == 1 => {
                let name = path.path.segments[0].ident.to_string();
                if let Some(current) = self
                    .locals
                    .iter_mut()
                    .rev()
                    .find_map(|scope| scope.get_mut(&name))
                {
                    *current = value;
                }
            }
            Expr::Tuple(tuple) => {
                for (index, target) in tuple.elems.iter().enumerate() {
                    self.assign(target, value.member(&syn::Member::Unnamed(index.into())));
                }
            }
            Expr::Paren(target) => self.assign(&target.expr, value),
            Expr::Field(_) => self.use_checks(&value),
            _ => {}
        }
    }

    fn block(&mut self, block: &Block) -> Value {
        self.scoped(|flow| {
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Item(Item::Use(item)) => {
                        fixed::imports(&item.tree, &mut Vec::new(), &mut |path, name| {
                            if let Some(value) = flow.fixed.get(flow.scope, path) {
                                flow.define(name, value);
                            }
                        });
                    }
                    Stmt::Item(item) => {
                        if let Some((name, value)) = fixed::fixed_item(item) {
                            flow.define(name, value);
                        }
                    }
                    _ => {}
                }
            }
            let mut tail = Value::Unknown;
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Local(local) => {
                        let value = local
                            .init
                            .as_ref()
                            .map(|init| {
                                let value = flow.expr(&init.expr);
                                if let Some((_, diverge)) = &init.diverge {
                                    let checks = flow.pattern_checks(&value, &local.pat, local);
                                    flow.use_checks(&checks);
                                    let locals = flow.locals.clone();
                                    flow.expr(diverge);
                                    flow.locals = locals;
                                }
                                value
                            })
                            .unwrap_or_default();
                        flow.bind(&local.pat, &value);
                    }
                    Stmt::Expr(expr, semi) => {
                        let value = flow.expr(expr);
                        if semi.is_none() {
                            tail = value;
                        }
                    }
                    Stmt::Macro(stmt) => {
                        flow.mac(&stmt.mac, stmt);
                    }
                    Stmt::Item(_) => {}
                }
            }
            tail
        })
    }

    fn bind(&mut self, pat: &Pat, value: &Value) {
        match pat {
            Pat::Ident(pat) => {
                self.define(pat.ident.to_string(), value.clone());
                if let Some((_, subpat)) = &pat.subpat {
                    self.bind(subpat, value);
                }
            }
            Pat::Type(pat) => {
                let typed = type_value(&pat.ty, self.names, self.receiver);
                let value = if matches!(typed, Value::Unknown) {
                    value.clone()
                } else {
                    value.clone().join(typed)
                };
                self.bind(&pat.pat, &value);
            }
            Pat::Reference(pat) => self.bind(&pat.pat, value),
            Pat::Paren(pat) => self.bind(&pat.pat, value),
            Pat::Or(pat) => {
                for case in &pat.cases {
                    self.bind(case, value);
                }
            }
            Pat::Tuple(pat) => {
                for (index, pat) in pat.elems.iter().enumerate() {
                    self.bind(pat, &value.member(&syn::Member::Unnamed(index.into())));
                }
            }
            Pat::TupleStruct(pat) => {
                if let Some(segment) = pat.path.segments.last() {
                    let inner = value.variant(&segment.ident.to_string());
                    for pat in &pat.elems {
                        self.bind(pat, &inner);
                    }
                }
            }
            Pat::Struct(pat) => {
                let record = value
                    .clone()
                    .join(type_path(&pat.path, self.names, self.receiver));
                for field in &pat.fields {
                    self.bind(&field.pat, &record.member(&field.member));
                }
            }
            _ => {}
        }
    }

    fn hit(&self, rule: &'static str, syntax: &impl ToTokens) -> Hit {
        let start = syntax.span().start();
        Hit {
            rule,
            symbol: self.symbol.clone(),
            syntax: syntax.to_token_stream().to_string(),
            line: start.line,
            column: start.column,
        }
    }

    fn use_checks(&mut self, value: &Value) {
        if let Value::Checks(checks) = value {
            self.hits.extend(checks.iter().cloned());
        }
    }

    fn pattern_checks(&self, value: &Value, pat: &Pat, node: &impl ToTokens) -> Value {
        match pat {
            Pat::Or(pat) => {
                return pat
                    .cases
                    .iter()
                    .map(|pat| self.pattern_checks(value, pat, node))
                    .fold(Value::Unknown, Value::join);
            }
            Pat::Reference(pat) => return self.pattern_checks(value, &pat.pat, node),
            Pat::Paren(pat) => return self.pattern_checks(value, &pat.pat, node),
            Pat::Ident(pat) if pat.subpat.is_some() => {
                let (_, pat) = pat.subpat.as_ref().expect("pattern has a subpattern");
                return self.pattern_checks(value, pat, node);
            }
            Pat::Tuple(pat) if let Value::Tuple(values) = value => {
                return values
                    .iter()
                    .zip(&pat.elems)
                    .map(|(value, pat)| self.pattern_checks(value, pat, node))
                    .fold(Value::Unknown, Value::join);
            }
            _ => {}
        }
        match value {
            Value::Display if self.string_pattern(pat) => Value::Checks(vec![self.hit(RULE, node)]),
            Value::Name if self.fixed_pattern(pat) => {
                Value::Checks(vec![self.hit(NAME_RULE, node)])
            }
            Value::Checks(_) if discriminates(pat) => value.clone(),
            Value::Maybe(inner, checks) if discriminates(pat) => {
                let nested = variant_pattern(pat, "Some")
                    .map(|pat| self.pattern_checks(inner, pat, node))
                    .unwrap_or_default();
                Value::Checks(checks.clone()).join(nested)
            }
            Value::Result(ok, err) => variant_pattern(pat, "Ok")
                .map(|pat| self.pattern_checks(ok, pat, node))
                .or_else(|| {
                    variant_pattern(pat, "Err").map(|pat| self.pattern_checks(err, pat, node))
                })
                .unwrap_or_default(),
            _ => Value::Unknown,
        }
    }

    fn string_pattern(&self, pat: &Pat) -> bool {
        match pat {
            Pat::Lit(lit) => matches!(lit.lit, Lit::Str(_) | Lit::ByteStr(_) | Lit::Char(_)),
            Pat::Path(_) => true,
            Pat::Ident(pat) => {
                matches!(
                    self.lookup(&pat.ident.to_string()),
                    Value::Constant | Value::TextConstant | Value::FixedTexts
                ) || pat
                    .subpat
                    .as_ref()
                    .is_some_and(|(_, pat)| self.string_pattern(pat))
            }
            Pat::Or(pat) => pat.cases.iter().any(|pat| self.string_pattern(pat)),
            Pat::Reference(pat) => self.string_pattern(&pat.pat),
            Pat::Paren(pat) => self.string_pattern(&pat.pat),
            _ => false,
        }
    }

    fn fixed_pattern(&self, pat: &Pat) -> bool {
        match pat {
            Pat::Lit(lit) => matches!(lit.lit, Lit::Str(_)),
            Pat::Path(path) => matches!(self.path_value(&path.path), Value::TextConstant),
            Pat::Ident(pat) => matches!(self.lookup(&pat.ident.to_string()), Value::TextConstant),
            _ => false,
        }
    }

    fn expr(&mut self, expr: &Expr) -> Value {
        match expr {
            Expr::Path(path) => match self.path_value(&path.path) {
                Value::TextConstant => Value::FixedText,
                value => value,
            },
            Expr::Lit(lit) if matches!(lit.lit, Lit::Str(_)) => Value::FixedText,
            Expr::Paren(expr) => self.expr(&expr.expr),
            Expr::Reference(expr) => self.expr(&expr.expr),
            Expr::Group(expr) => self.expr(&expr.expr),
            Expr::Unary(expr) => {
                let value = self.expr(&expr.expr);
                match expr.op {
                    UnOp::Deref(_) | UnOp::Not(_) => value,
                    _ => Value::Unknown,
                }
            }
            Expr::Field(expr) => self.expr(&expr.base).member(&expr.member),
            Expr::Index(expr) => {
                self.expr(&expr.index);
                self.expr(&expr.expr).element()
            }
            Expr::Try(expr) => {
                let value = self.expr(&expr.expr);
                self.use_checks(&value.success());
                value.unwrap()
            }
            Expr::Await(expr) => self.expr(&expr.base),
            Expr::Block(expr) => self.block(&expr.block),
            Expr::Async(expr) => self.isolated(|flow| flow.block(&expr.block)),
            Expr::Return(expr) => {
                let value = expr
                    .expr
                    .as_ref()
                    .map(|expr| self.expr(expr))
                    .unwrap_or_default();
                self.returns.push(value);
                Value::Unknown
            }
            Expr::Assign(expr) => {
                let value = self.expr(&expr.right);
                self.assign(&expr.left, value);
                Value::Unknown
            }
            Expr::Let(expr) => {
                let value = self.expr(&expr.expr);
                let checks = self.pattern_checks(&value, &expr.pat, expr);
                self.use_checks(&checks);
                self.bind(&expr.pat, &value);
                Value::Unknown
            }
            Expr::Binary(expr) => {
                let left = self.expr(&expr.left);
                let right = self.expr(&expr.right);
                match expr.op {
                    BinOp::Eq(_) | BinOp::Ne(_)
                        if matches!(left, Value::Display) || matches!(right, Value::Display) =>
                    {
                        Value::Checks(vec![self.hit(RULE, expr)])
                    }
                    BinOp::Eq(_) | BinOp::Ne(_) if left.fixed_name_comparison(&right) => {
                        Value::Checks(vec![self.hit(NAME_RULE, expr)])
                    }
                    BinOp::Eq(_) | BinOp::Ne(_) if is_none(&expr.right) => left.success(),
                    BinOp::Eq(_) | BinOp::Ne(_) if is_none(&expr.left) => right.success(),
                    BinOp::Eq(_)
                    | BinOp::Ne(_)
                    | BinOp::And(_)
                    | BinOp::Or(_)
                    | BinOp::BitAnd(_)
                    | BinOp::BitOr(_) => match (left, right) {
                        (left @ Value::Checks(_), right @ Value::Checks(_)) => left.join(right),
                        (value @ Value::Checks(_), _) | (_, value @ Value::Checks(_)) => value,
                        _ => Value::Unknown,
                    },
                    _ => Value::Unknown,
                }
            }
            Expr::If(expr) => {
                let initial = self.locals.clone();
                let yes = self.scoped(|flow| {
                    let condition = flow.expr(&expr.cond);
                    flow.use_checks(&condition);
                    flow.block(&expr.then_branch)
                });
                let yes_locals = std::mem::replace(&mut self.locals, initial);
                let no = expr
                    .else_branch
                    .as_ref()
                    .map(|(_, expr)| self.expr(expr))
                    .unwrap_or_default();
                join_locals(&mut self.locals, yes_locals);
                yes.join(no)
            }
            Expr::Match(expr) => {
                let value = self.expr(&expr.expr);
                let initial = self.locals.clone();
                let mut locals: Option<Vec<Bindings>> = None;
                let mut result = Value::Unknown;
                let scrutinee = &expr.expr;
                let patterns = expr.arms.iter().map(|arm| &arm.pat);
                let syntax =
                    quote_spanned!(expr.match_token.span=> match #scrutinee { #(#patterns),* });
                for arm in &expr.arms {
                    self.locals.clone_from(&initial);
                    let checks = self.pattern_checks(&value, &arm.pat, &syntax);
                    self.use_checks(&checks);
                    let branch = self.scoped(|flow| {
                        flow.bind(&arm.pat, &value);
                        if let Some((_, guard)) = &arm.guard {
                            let guard = flow.expr(guard);
                            flow.use_checks(&guard);
                        }
                        flow.expr(&arm.body)
                    });
                    result = result.join(branch);
                    match &mut locals {
                        Some(locals) => join_locals(locals, std::mem::take(&mut self.locals)),
                        None => locals = Some(std::mem::take(&mut self.locals)),
                    }
                }
                self.locals = locals.unwrap_or(initial);
                result
            }
            Expr::While(expr) => {
                let initial = self.locals.clone();
                self.scoped(|flow| {
                    let condition = flow.expr(&expr.cond);
                    flow.use_checks(&condition);
                    flow.block(&expr.body);
                });
                join_locals(&mut self.locals, initial);
                Value::Unknown
            }
            Expr::ForLoop(expr) => {
                let item = self.expr(&expr.expr).element();
                let initial = self.locals.clone();
                self.scoped(|flow| {
                    flow.bind(&expr.pat, &item);
                    flow.block(&expr.body);
                });
                join_locals(&mut self.locals, initial);
                Value::Unknown
            }
            Expr::Loop(expr) => {
                let initial = self.locals.clone();
                self.block(&expr.body);
                join_locals(&mut self.locals, initial);
                Value::Unknown
            }
            Expr::Array(expr) => {
                let item = expr
                    .elems
                    .iter()
                    .map(|expr| self.expr(expr))
                    .reduce(Value::join)
                    .unwrap_or_default();
                if matches!(item, Value::FixedText) {
                    Value::FixedTexts
                } else {
                    Value::Collection(Box::new(item))
                }
            }
            Expr::Repeat(expr) => {
                let value = self.expr(&expr.expr);
                if matches!(value, Value::FixedText) {
                    Value::FixedTexts
                } else {
                    Value::Collection(Box::new(value))
                }
            }
            Expr::Tuple(expr) => {
                Value::Tuple(expr.elems.iter().map(|expr| self.expr(expr)).collect())
            }
            Expr::Struct(expr) => {
                for field in &expr.fields {
                    let value = self.expr(&field.expr);
                    self.use_checks(&value);
                }
                if let Some(rest) = &expr.rest {
                    self.expr(rest);
                }
                type_path(&expr.path, self.names, self.receiver)
            }
            Expr::Call(expr) => self.call(expr),
            Expr::MethodCall(expr) => self.method(expr),
            Expr::Closure(expr) => Value::Callable(Box::new(self.closure(expr, &Value::Unknown))),
            Expr::Macro(expr) => self.mac(&expr.mac, expr),
            _ => {
                visit::visit_expr(self, expr);
                Value::Unknown
            }
        }
    }

    fn closure(&mut self, expr: &syn::ExprClosure, input: &Value) -> Value {
        self.isolated(|flow| {
            flow.scoped(|flow| {
                if let Some(first) = expr.inputs.first() {
                    flow.bind(first, input);
                }
                for pat in expr.inputs.iter().skip(1) {
                    flow.bind(pat, &Value::Unknown);
                }
                flow.expr(&expr.body)
            })
        })
    }

    fn call(&mut self, expr: &syn::ExprCall) -> Value {
        let callee = self.expr(&expr.func);
        let args: Vec<_> = expr
            .args
            .iter()
            .map(|arg| {
                let value = self.expr(arg);
                self.use_checks(&value);
                value
            })
            .collect();
        if let Value::Callable(value) = callee {
            return *value;
        }
        let Expr::Path(path) = expr.func.as_ref() else {
            return Value::Unknown;
        };
        let mut segments = path.path.segments.iter().rev();
        let Some(method) = segments.next() else {
            return Value::Unknown;
        };
        let has_display_arg = args.iter().any(|arg| matches!(arg, Value::Display));
        let mut first = args.into_iter().next().unwrap_or_default();
        if let PathArguments::AngleBracketed(args) = &method.arguments {
            let index = usize::from(method.ident == "Err");
            if let Some(GenericArgument::Type(ty)) = args.args.iter().nth(index) {
                first = first.join(type_value(ty, self.names, self.receiver));
            }
        }
        if let Some(owner) = segments.next() {
            let string_owner = matches!(owner.ident.to_string().as_str(), "String");
            let owner = if owner.ident == "Self" {
                self.receiver.clone()
            } else {
                let mut owner_path = path.path.clone();
                owner_path.segments.pop();
                owner_path.segments.pop_punct();
                type_path(&owner_path, self.names, self.receiver)
            };
            let name = method.ident.to_string();
            if let Some(value) = value::name_accessor(&owner, &name)
                && first.has_name_source()
            {
                return value;
            }
            return match (name.as_str(), owner) {
                ("new", Value::Regex) => Value::result(Value::Regex, Value::Unknown),
                ("is_match" | "is_match_at", Value::Regex) if has_display_arg => {
                    Value::Checks(vec![self.hit(RULE, expr)])
                }
                (
                    "new" | "named" | "from" | "plain" | "aborted" | "timed_out" | "aggregate",
                    value @ Value::Record(_),
                ) => value,
                ("new" | "default" | "with_capacity", value @ Value::Collection(_)) => value,
                ("to_string", _) if first.is_display_source() => Value::Display,
                ("as_str" | "as_ref" | "to_lowercase" | "to_ascii_lowercase", _)
                    if matches!(first, Value::Display | Value::Name | Value::FixedText) =>
                {
                    first
                }
                ("from", _)
                    if string_owner
                        && matches!(first, Value::Display | Value::FixedText | Value::Name) =>
                {
                    first
                }
                ("Chat" | "Image" | "Classifier", value @ Value::Record(_))
                    if value.variant(&name).has_name_source() =>
                {
                    value
                }
                _ => Value::Unknown,
            };
        }
        match method.ident.to_string().as_str() {
            "Ok" => Value::result(first, Value::Unknown),
            "Err" => Value::result(Value::Unknown, first),
            "Some" => Value::maybe(first),
            _ => Value::Unknown,
        }
    }

    fn method(&mut self, expr: &syn::ExprMethodCall) -> Value {
        let receiver = self.expr(&expr.receiver);
        let name = expr.method.to_string();
        let input = match name.as_str() {
            "map_err" | "inspect_err" | "is_err_and" => receiver.error(),
            "is_some_and" | "is_none_or" | "is_ok_and" | "and_then" | "inspect" | "map_or"
            | "map_or_else" => receiver.clone().unwrap(),
            _ => receiver.element(),
        };
        let args: Vec<_> = expr
            .args
            .iter()
            .map(|arg| match arg {
                Expr::Closure(closure) => self.closure(closure, &input),
                _ => {
                    let value = self.expr(arg);
                    self.use_checks(&value);
                    match value {
                        Value::Callable(value) => *value,
                        value => value,
                    }
                }
            })
            .collect();
        let has_display_arg = args.iter().any(|arg| matches!(arg, Value::Display));
        let display_receiver = matches!(receiver, Value::Display);
        let first = args.first().cloned().unwrap_or_default();
        if let Some(value) = value::name_accessor(&receiver, &name) {
            return value;
        }
        match name.as_str() {
            "contains" | "starts_with" | "ends_with" | "eq" | "ne" | "eq_ignore_ascii_case"
                if display_receiver || has_display_arg =>
            {
                Value::Checks(vec![self.hit(RULE, expr)])
            }
            "eq" | "ne" | "eq_ignore_ascii_case" if receiver.fixed_name_comparison(&first) => {
                Value::Checks(vec![self.hit(NAME_RULE, expr)])
            }
            "contains" | "starts_with" | "ends_with"
                if matches!((&receiver, &first), (Value::Name, Value::FixedText))
                    || (matches!(name.as_str(), "contains")
                        && matches!((&receiver, &first), (Value::FixedTexts, Value::Name))) =>
            {
                Value::Checks(vec![self.hit(NAME_RULE, expr)])
            }
            "is_match" | "is_match_at" if has_display_arg => {
                Value::Checks(vec![self.hit(RULE, expr)])
            }
            "strip_prefix" | "strip_suffix" if display_receiver => {
                Value::Maybe(Box::new(Value::Display), vec![self.hit(RULE, expr)])
            }
            "strip_prefix" | "strip_suffix" if matches!(receiver, Value::Name) => {
                let checks = if matches!(first, Value::FixedText) {
                    vec![self.hit(NAME_RULE, expr)]
                } else {
                    Vec::new()
                };
                Value::Maybe(Box::new(Value::Name), checks)
            }
            "find" | "find_at" | "captures" | "captures_at"
                if matches!(receiver, Value::Regex) && has_display_arg =>
            {
                Value::Maybe(Box::new(Value::Unknown), vec![self.hit(RULE, expr)])
            }
            "is_some" | "is_none" => match receiver {
                Value::Maybe(_, checks) => Value::Checks(checks),
                _ => Value::Unknown,
            },
            "then" | "then_some" => {
                self.use_checks(&receiver);
                Value::Unknown
            }
            "is_some_and" | "is_none_or" | "is_ok_and" | "is_err_and" | "any" | "all"
            | "position" | "rposition" => {
                self.use_checks(&first);
                first.join(receiver.success())
            }
            "filter" | "filter_map" => {
                self.use_checks(&first);
                self.use_checks(&first.success());
                if name == "filter_map" {
                    Value::Collection(Box::new(first.unwrap()))
                } else {
                    receiver
                }
            }
            "find" | "rfind" | "take_while" | "skip_while" => {
                self.use_checks(&first);
                if name == "find" || name == "rfind" {
                    Value::maybe(receiver.element())
                } else {
                    receiver
                }
            }
            "to_string" if receiver.is_display_source() => Value::Display,
            _ if error_message_accessor(&name) && receiver.is_display_source() => Value::Display,
            "message" | "name" if value::display_accessor(&receiver, &name) => Value::Display,
            "to_owned" | "to_string" | "as_str" | "as_bytes" | "trim" | "trim_start"
            | "trim_end" | "to_lowercase" | "to_ascii_lowercase" | "to_uppercase"
            | "to_ascii_uppercase"
                if display_receiver || matches!(receiver, Value::Name | Value::FixedText) =>
            {
                receiver
            }
            "clone" | "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" | "deref" | "iter"
            | "iter_mut" | "into_iter" | "cloned" | "copied" | "with_cause" | "with_code"
            | "inspect" | "inspect_err" => receiver,
            "map_or" | "map_or_else" => {
                self.use_checks(&receiver.success());
                first.join(args.get(1).cloned().unwrap_or_default())
            }
            "unwrap_or" | "unwrap_or_else" | "unwrap_or_default" => {
                self.use_checks(&receiver.success());
                receiver.unwrap().join(first)
            }
            "unwrap" | "expect" | "expect_ok" => receiver.unwrap(),
            "unwrap_err" | "expect_err" => receiver.error(),
            "ok" => Value::maybe(receiver.unwrap()),
            "err" => Value::maybe(receiver.error()),
            "map" | "map_err" => match receiver {
                Value::Result(ok, _) if name == "map_err" => Value::result(*ok, first),
                Value::Result(_, err) => Value::result(first, *err),
                Value::Maybe(_, checks) => Value::Maybe(Box::new(first), checks),
                Value::Collection(_) => Value::Collection(Box::new(first)),
                _ => Value::Unknown,
            },
            "first" | "last" | "get" | "next" => Value::maybe(receiver.element()),
            _ => Value::Unknown,
        }
    }

    fn mac(&mut self, mac: &Macro, node: &impl ToTokens) -> Value {
        match mac
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .as_deref()
        {
            Some("matches") => {
                let Ok(args) = syn::parse2::<Matches>(mac.tokens.clone()) else {
                    return Value::Unknown;
                };
                let value = self.expr(&args.value);
                let checks = self.pattern_checks(&value, &args.pat, node);
                let guard = self.scoped(|flow| {
                    flow.bind(&args.pat, &value);
                    args.guard
                        .as_ref()
                        .map(|guard| flow.expr(guard))
                        .unwrap_or_default()
                });
                let checks = checks.join(guard);
                if let Value::Checks(hits) = &checks {
                    self.hits
                        .extend(hits.iter().filter(|hit| hit.rule == RULE).cloned());
                }
                checks
            }
            Some("format") => self.format_args(mac),
            _ => Value::Unknown,
        }
    }

    fn format_args(&mut self, mac: &Macro) -> Value {
        let Ok(args) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated) else {
            return Value::Unknown;
        };
        let mut args = args.iter();
        let Some(Expr::Lit(literal)) = args.next() else {
            return Value::Unknown;
        };
        let Lit::Str(template) = &literal.lit else {
            return Value::Unknown;
        };
        let mut named = Bindings::new();
        let mut positional = Vec::new();
        for arg in args {
            if let Expr::Assign(arg) = arg
                && let Expr::Path(path) = arg.left.as_ref()
                && let Some(name) = path.path.get_ident()
            {
                named.insert(name.to_string(), self.expr(&arg.right));
            } else {
                positional.push(self.expr(arg));
            }
        }
        let mut text = template.value();
        let mut position = 0;
        while let Some((_, rest)) = text.split_once('{') {
            if let Some(rest) = rest.strip_prefix('{') {
                text = rest.to_owned();
                continue;
            }
            let Some((slot, rest)) = rest.split_once('}') else {
                break;
            };
            let key = slot.split(':').next().unwrap_or_default().trim();
            let value = if key.is_empty() {
                let value = positional.get(position).cloned().unwrap_or_default();
                position += 1;
                value
            } else if let Ok(index) = key.parse::<usize>() {
                positional.get(index).cloned().unwrap_or_default()
            } else {
                named.get(key).cloned().unwrap_or_else(|| self.lookup(key))
            };
            if value.is_display_source() {
                return Value::Display;
            }
            text = rest.to_owned();
        }
        Value::Unknown
    }
}

impl<'ast> Visit<'ast> for Flow<'_> {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        self.expr(expr);
    }

    fn visit_item(&mut self, _: &'ast Item) {}
}

fn join_locals(locals: &mut [Bindings], other: Vec<Bindings>) {
    for (scope, other) in locals.iter_mut().zip(other) {
        for (name, value) in other {
            if let Some(current) = scope.get_mut(&name) {
                *current = std::mem::take(current).join(value);
            }
        }
    }
}

fn is_none(expr: &Expr) -> bool {
    match expr {
        Expr::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "None"),
        Expr::Paren(expr) => is_none(&expr.expr),
        _ => false,
    }
}

fn variant_pattern<'a>(pat: &'a Pat, name: &str) -> Option<&'a Pat> {
    let Pat::TupleStruct(pat) = pat else {
        return None;
    };
    if pat
        .path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == name)
    {
        pat.elems.first()
    } else {
        None
    }
}

fn discriminates(pat: &Pat) -> bool {
    match pat {
        Pat::Wild(_) | Pat::Rest(_) => false,
        Pat::Ident(pat) => {
            pat.ident == "None"
                || pat
                    .subpat
                    .as_ref()
                    .is_some_and(|(_, pat)| discriminates(pat))
        }
        Pat::Or(pat) => pat.cases.iter().any(discriminates),
        Pat::Paren(pat) => discriminates(&pat.pat),
        Pat::Reference(pat) => discriminates(&pat.pat),
        _ => true,
    }
}

struct Matches {
    value: Expr,
    pat: Pat,
    guard: Option<Expr>,
}

impl Parse for Matches {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let value = input.parse()?;
        input.parse::<Token![,]>()?;
        let pat = Pat::parse_multi_with_leading_vert(input)?;
        let guard = if input.peek(Token![if]) {
            input.parse::<Token![if]>()?;
            Some(input.parse()?)
        } else {
            None
        };
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
        Ok(Self { value, pat, guard })
    }
}
