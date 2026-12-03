pub mod annotations;
pub mod checks;
pub mod formats;
mod number;
pub mod resolver;
mod value;

pub use number::BigInt;
pub use value::{Object, StringValue, Value};

pub mod builders;
mod coerce;
mod compiler;
mod explain;
pub mod shared;
pub mod types;
pub mod validator;

pub use builders::{
    Annotations, BigintBounds, LengthBounds, NumberBounds, Optional, Properties, Schema, arr,
    bigint, bool, bytes, int, lit, map, nul, nullable, num, obj, one_of, opt, recursive, r#str,
    tuple, union, unknown, r#unsafe,
};
pub use checks::deep_equal as equal;
pub use types::{
    Check, CompileOptions, Draft, FormatCheck, Formats, JsonSchema, ParseResult, UnresolvedRefs,
    ValidationError,
};
pub use validator::{CoercingValidator, Validator, compile, compile_coercing, compile_with_cache};
