use std::collections::HashMap;

use crate::Value;

pub use crate::checks::{Check, FormatCheck};
pub use crate::resolver::{Draft, UnresolvedRefs};

pub type JsonSchema = Value;
pub type Formats = HashMap<String, FormatCheck>;

#[derive(Clone, Default)]
pub struct CompileOptions {
    pub draft: Draft,
    pub formats: Formats,
    pub schemas: HashMap<String, JsonSchema>,
    pub coerce: bool,
    pub unresolved_refs: UnresolvedRefs,
}

pub type ParseResult<T> = Result<T, Vec<ValidationError>>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ValidationError {
    pub path: String,
    pub keyword: String,
    pub message: String,
}
