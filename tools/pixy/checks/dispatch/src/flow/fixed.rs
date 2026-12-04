use std::collections::BTreeMap;

use syn::{Item, StaticMutability, Type, UseTree};

use super::Value;
use crate::sources::test_only;

#[derive(Default)]
pub(crate) struct FixedNames(BTreeMap<Vec<String>, Value>);

impl FixedNames {
    pub(crate) fn index(&mut self, scope: &[String], items: &[Item]) {
        for item in items {
            if let Some((name, value)) = fixed_item(item) {
                self.0.insert([scope, &[name]].concat(), value);
            }
            if let Item::Mod(item) = item
                && !test_only(&item.attrs)
                && let Some((_, items)) = &item.content
            {
                self.index(&[scope, &[item.ident.to_string()]].concat(), items);
            }
        }
    }

    pub(super) fn get(&self, scope: &[String], path: &[String]) -> Option<Value> {
        let mut base = scope;
        let mut path = path;
        match path.first()?.as_str() {
            "crate" => {
                base = &scope[..1];
                path = &path[1..];
            }
            "self" => path = &path[1..],
            "super" => {
                while matches!(path.first().map(String::as_str), Some("super")) {
                    if base.len() == 1 {
                        return None;
                    }
                    base = &base[..base.len() - 1];
                    path = &path[1..];
                }
            }
            _ if path.len() > 1 => {
                if let Some(value) = self.0.get(path) {
                    return Some(value.clone());
                }
            }
            _ => {}
        }
        self.0.get(&[base, path].concat()).cloned()
    }
}

pub(super) fn fixed_item(item: &Item) -> Option<(String, Value)> {
    let (name, ty) = match item {
        Item::Const(item) if !test_only(&item.attrs) => (&item.ident, &item.ty),
        Item::Static(item)
            if !test_only(&item.attrs) && matches!(item.mutability, StaticMutability::None) =>
        {
            (&item.ident, &item.ty)
        }
        _ => return None,
    };
    let value = match peel_refs(ty) {
        ty if is_str(ty) => Value::TextConstant,
        Type::Array(array) if is_str(peel_refs(&array.elem)) => Value::FixedTexts,
        Type::Slice(slice) if is_str(peel_refs(&slice.elem)) => Value::FixedTexts,
        _ => return None,
    };
    Some((name.to_string(), value))
}

fn peel_refs(ty: &Type) -> &Type {
    match ty {
        Type::Reference(reference) if reference.mutability.is_none() => peel_refs(&reference.elem),
        Type::Paren(paren) => peel_refs(&paren.elem),
        _ => ty,
    }
}

fn is_str(ty: &Type) -> bool {
    matches!(ty, Type::Path(ty) if ty.path.is_ident("str"))
}

pub(super) fn imports(
    tree: &UseTree,
    path: &mut Vec<String>,
    bind: &mut impl FnMut(&[String], String),
) {
    match tree {
        UseTree::Path(tree) => {
            path.push(tree.ident.to_string());
            imports(&tree.tree, path, bind);
            path.pop();
        }
        UseTree::Group(tree) => {
            for tree in &tree.items {
                imports(tree, path, bind);
            }
        }
        UseTree::Name(tree) => {
            let name = tree.ident.to_string();
            path.push(name.clone());
            bind(path, name);
            path.pop();
        }
        UseTree::Rename(tree) => {
            path.push(tree.ident.to_string());
            bind(path, tree.rename.to_string());
            path.pop();
        }
        UseTree::Glob(_) => {}
    }
}
