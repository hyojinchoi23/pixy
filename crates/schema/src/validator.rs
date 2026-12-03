use std::sync::Arc;

use crate::coerce::Coercer;
use crate::compiler::{Compiler, Slots};
use crate::explain::Explainer;
use crate::shared::RegexCache;
use crate::{Check, CompileOptions, JsonSchema, ParseResult, ValidationError, Value};

pub struct Validator {
    schema: JsonSchema,
    options: CompileOptions,
    pub check: Check,
    slots: Arc<Slots>,
}

pub struct CoercingValidator(Validator);

pub fn compile(
    schema: impl Into<JsonSchema>,
    options: CompileOptions,
) -> Result<Validator, String> {
    compile_with_cache(schema, options, &mut RegexCache::default())
}

pub fn compile_with_cache(
    schema: impl Into<JsonSchema>,
    options: CompileOptions,
    patterns: &mut RegexCache,
) -> Result<Validator, String> {
    let schema = schema.into();
    let mut compiler = Compiler::new(&schema, &options, patterns);
    let root = compiler.root()?;
    let slots = Arc::new(compiler.slots);
    let check = if slots.is_empty() {
        root
    } else {
        let slots = Arc::clone(&slots);
        Check::new(move |value, scope| {
            let _slots = &slots;
            root.run(value, scope)
        })
    };
    Ok(Validator {
        schema,
        options,
        check,
        slots,
    })
}

pub fn compile_coercing(
    schema: impl Into<JsonSchema>,
    mut options: CompileOptions,
) -> Result<CoercingValidator, String> {
    options.coerce = true;
    compile(schema, options).map(CoercingValidator)
}

impl Validator {
    pub fn check(&self, value: &Value) -> bool {
        self.check.test(value)
    }

    pub fn errors(&self, value: &Value) -> Vec<ValidationError> {
        if self.check(value) {
            return Vec::new();
        }
        Explainer::errors(
            self.compiler(&mut RegexCache::default()),
            &self.schema,
            value,
        )
    }

    pub fn validate<'value>(&self, value: &'value Value) -> ParseResult<&'value Value> {
        let errors = self.errors(value);
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(errors)
        }
    }

    pub fn into_coercing(self) -> Option<CoercingValidator> {
        self.options.coerce.then_some(CoercingValidator(self))
    }

    fn compiler<'cache>(&self, patterns: &'cache mut RegexCache) -> Compiler<'_, 'cache> {
        let mut compiler = Compiler::new(&self.schema, &self.options, patterns);
        compiler.reuse(&self.slots);
        compiler
    }
}

impl std::ops::Deref for CoercingValidator {
    type Target = Validator;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl CoercingValidator {
    pub fn coerce(&self, value: &Value) -> Value {
        Coercer::new(self.compiler(&mut RegexCache::default())).coerce(&self.schema, value.clone())
    }

    pub fn convert_only(&self, value: &Value) -> Value {
        Coercer::new(self.compiler(&mut RegexCache::default()))
            .convert_only(&self.schema, value.clone())
    }

    pub fn parse(&self, value: &Value) -> ParseResult<Value> {
        let value = self.coerce(value);
        let errors = self.errors(&value);
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(errors)
        }
    }
}
