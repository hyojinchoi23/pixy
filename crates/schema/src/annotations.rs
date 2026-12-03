use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use crate::Value;
use crate::checks::{Check, PropertyPattern, Scope, is_object};

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotations {
    pub props: Option<HashSet<String>>,
    pub all_props: bool,
    pub items: usize,
    pub all_items: bool,
    pub indexes: Option<HashSet<usize>>,
}

impl Annotations {
    fn merge(&mut self, other: Self) {
        if let Some(props) = other.props {
            self.props.get_or_insert_with(HashSet::new).extend(props);
        }
        self.all_props |= other.all_props;
        self.items = self.items.max(other.items);
        self.all_items |= other.all_items;
        if let Some(indexes) = other.indexes {
            self.indexes
                .get_or_insert_with(HashSet::new)
                .extend(indexes);
        }
    }
}

pub fn new_annotations() -> Annotations {
    Annotations::default()
}

type Annotator = dyn Fn(&Value, &mut Annotations, &mut Scope) -> bool + Send + Sync;

#[derive(Clone)]
pub struct AnnotatingCheck(AnnotatingKind);

#[derive(Clone)]
enum AnnotatingKind {
    Constant(bool),
    Custom(Arc<Annotator>),
}

impl AnnotatingCheck {
    pub fn new(
        run: impl Fn(&Value, &mut Annotations, &mut Scope) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self(AnnotatingKind::Custom(Arc::new(run)))
    }

    pub fn test(&self, value: &Value, annotations: &mut Annotations) -> bool {
        self.run(value, annotations, &mut Scope::default())
    }

    pub fn run(&self, value: &Value, annotations: &mut Annotations, scope: &mut Scope) -> bool {
        match &self.0 {
            AnnotatingKind::Constant(result) => *result,
            AnnotatingKind::Custom(annotate) => annotate(value, annotations, scope),
        }
    }
}

pub const ANNOTATING_TRUE: AnnotatingCheck = AnnotatingCheck(AnnotatingKind::Constant(true));
pub const ANNOTATING_FALSE: AnnotatingCheck = AnnotatingCheck(AnnotatingKind::Constant(false));

pub type AnnotatingSlot = Arc<OnceLock<AnnotatingCheck>>;

pub fn indirect_annotating(slot: &AnnotatingSlot) -> AnnotatingCheck {
    let slot = Arc::downgrade(slot);
    AnnotatingCheck::new(move |v, a, scope| {
        // INFALLIBLE: the compiled schema owns every slot and installs its target before evaluation.
        let slot = slot.upgrade().expect("compiled annotating slot");
        // INFALLIBLE: the compiler installs the target before evaluation.
        slot.get()
            .expect("installed annotating check")
            .run(v, a, scope)
    })
}

pub fn ignore_annotations(check: Check) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, _, scope| check.run(v, scope))
}

pub fn with_fresh_annotations(check: AnnotatingCheck) -> Check {
    Check::new(move |v, scope| check.run(v, &mut new_annotations(), scope))
}

pub fn scoped_annotating(uri: String, check: AnnotatingCheck) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| scope.with_uri(&uri, |scope| check.run(v, a, scope)))
}

pub fn isolate_annotations(check: AnnotatingCheck) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        let mut local = new_annotations();
        if !check.run(v, &mut local, scope) {
            return false;
        }
        a.merge(local);
        true
    })
}

pub fn annotate_all(plain: Check, parts: Vec<AnnotatingCheck>) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        plain.run(v, scope) && parts.iter().all(|part| part.run(v, a, scope))
    })
}

pub fn annotate_object(
    props: Vec<(String, Check)>,
    patterns: Vec<PropertyPattern>,
    additional: Option<Check>,
) -> AnnotatingCheck {
    let declared: HashSet<_> = props.iter().map(|(key, _)| key.clone()).collect();
    AnnotatingCheck::new(move |v, a, scope| {
        let Some(object) = v.as_object() else {
            return true;
        };
        let mut seen = Vec::new();
        for (key, check) in &props {
            if let Some(value) = object.get(key) {
                if !check.run(value, scope) {
                    return false;
                }
                seen.push(key);
            }
        }
        for (key, value) in object {
            let mut matched = declared.contains(key);
            for (pattern, check) in &patterns {
                if pattern.test_str(key) {
                    if !check.run(value, scope) {
                        return false;
                    }
                    matched = true;
                    seen.push(key);
                }
            }
            if !matched && let Some(check) = &additional {
                if !check.run(value, scope) {
                    return false;
                }
                seen.push(key);
            }
        }
        if !seen.is_empty() {
            a.props
                .get_or_insert_with(HashSet::new)
                .extend(seen.into_iter().cloned());
        }
        true
    })
}

pub fn annotate_array(
    prefix: Vec<Check>,
    rest: Option<Check>,
    contains: Option<Check>,
    min_contains: f64,
    max_contains: f64,
) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        let Some(items) = v.as_array() else {
            return true;
        };
        if !prefix
            .iter()
            .zip(items)
            .all(|(check, item)| check.run(item, scope))
        {
            return false;
        }
        if let Some(check) = &rest {
            if !items
                .iter()
                .skip(prefix.len())
                .all(|item| check.run(item, scope))
            {
                return false;
            }
            a.all_items = true;
        }
        a.items = a.items.max(items.len().min(prefix.len()));
        if let Some(check) = &contains {
            let mut count = 0.0;
            for (index, item) in items.iter().enumerate() {
                if check.run(item, scope) {
                    count += 1.0;
                    a.indexes.get_or_insert_with(HashSet::new).insert(index);
                }
            }
            if count < min_contains || count > max_contains {
                return false;
            }
        }
        true
    })
}

pub fn annotate_any(branches: Vec<AnnotatingCheck>, exactly_one: bool) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        let mut passed = 0;
        for branch in &branches {
            let mut local = new_annotations();
            if branch.run(v, &mut local, scope) {
                passed += 1;
                a.merge(local);
            }
        }
        if exactly_one { passed == 1 } else { passed > 0 }
    })
}

pub fn annotate_if(
    condition: AnnotatingCheck,
    then: Option<AnnotatingCheck>,
    otherwise: Option<AnnotatingCheck>,
) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        let mut condition_annotations = new_annotations();
        if condition.run(v, &mut condition_annotations, scope) {
            a.merge(condition_annotations);
            then.as_ref().is_none_or(|check| check.run(v, a, scope))
        } else {
            otherwise
                .as_ref()
                .is_none_or(|check| check.run(v, a, scope))
        }
    })
}

pub fn annotate_dependent(key: String, check: AnnotatingCheck) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        !is_object(v) || v.own(&key).is_none() || check.run(v, a, scope)
    })
}

pub fn unevaluated_properties(check: Check) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        if !is_object(v) || a.all_props {
            return true;
        }
        for (key, value) in v.as_object().into_iter().flatten() {
            if !a.props.as_ref().is_some_and(|props| props.contains(key))
                && !check.run(value, scope)
            {
                return false;
            }
        }
        a.all_props = true;
        true
    })
}

pub fn unevaluated_items(check: Check) -> AnnotatingCheck {
    AnnotatingCheck::new(move |v, a, scope| {
        let Some(items) = v.as_array() else {
            return true;
        };
        if a.all_items {
            return true;
        }
        for (index, item) in items.iter().enumerate().skip(a.items) {
            if !a
                .indexes
                .as_ref()
                .is_some_and(|indexes| indexes.contains(&index))
                && !check.run(item, scope)
            {
                return false;
            }
        }
        a.all_items = true;
        true
    })
}
