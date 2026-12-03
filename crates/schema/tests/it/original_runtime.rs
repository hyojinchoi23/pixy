use pixy_schema::{
    CompileOptions, Draft, Object, UnresolvedRefs, ValidationError, Validator, Value, compile,
    formats::formats,
};
use serde::Deserialize;
use serde_json::{Value as Json, json};

#[derive(Default, Deserialize)]
struct Options {
    #[serde(default)]
    draft7: bool,
    #[serde(default)]
    formats: bool,
    #[serde(default)]
    schemas: serde_json::Map<String, Json>,
    #[serde(default)]
    coerce: bool,
    #[serde(default)]
    reject: bool,
}

impl Options {
    fn compile(&self, schema: &Json) -> Result<Validator, String> {
        compile(
            Value::from_bridge(schema.clone()),
            CompileOptions {
                draft: if self.draft7 {
                    Draft::Draft7
                } else {
                    Draft::Draft2020
                },
                formats: if self.formats {
                    formats()
                } else {
                    Default::default()
                },
                schemas: self
                    .schemas
                    .iter()
                    .map(|(uri, schema)| (uri.clone(), Value::from_bridge(schema.clone())))
                    .collect(),
                coerce: self.coerce,
                unresolved_refs: if self.reject {
                    UnresolvedRefs::Reject
                } else {
                    UnresolvedRefs::Error
                },
            },
        )
    }
}

#[derive(Deserialize)]
struct Case {
    name: String,
    schema: Json,
    #[serde(default)]
    options: Options,
    #[serde(default)]
    input: Json,
    assertions: Vec<Assertion>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Assertion {
    Check {
        check: bool,
    },
    CheckConverted {
        check_converted: bool,
        before: Json,
    },
    Errors {
        errors: Json,
    },
    Message {
        message: String,
    },
    ErrorCount {
        error_count: usize,
    },
    Reject {
        reject: String,
    },
    Coerce {
        coerce: Json,
    },
    CoerceProperty {
        coerce_property: Json,
    },
    Same {
        same: bool,
    },
    Parse {
        parse: Json,
    },
    Parses {
        parses: bool,
    },
    Validate {
        validate: Json,
    },
    Convert {
        convert: Json,
    },
    ConvertCheck {
        convert_check: bool,
        check_schema: Json,
    },
    Agreement {
        agrees: Vec<Nested>,
    },
}

#[derive(Deserialize)]
struct Nested {
    schema: Json,
    input: Json,
}

fn assert_value(actual: &Value, expected: &Value, name: &str) {
    fn exact(left: &Value, right: &Value) -> bool {
        match (left, right) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Bool(left), Value::Bool(right)) => left == right,
            (Value::Number(left), Value::Number(right)) => {
                (left.is_nan() && right.is_nan()) || left.to_bits() == right.to_bits()
            }
            (Value::String(left), Value::String(right)) => left == right,
            (Value::BigInt(left), Value::BigInt(right)) => left == right,
            (Value::Bytes(left), Value::Bytes(right)) => left == right,
            (Value::Array(left), Value::Array(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right.iter())
                        .all(|(left, right)| exact(left, right))
            }
            (Value::Object(left), Value::Object(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .all(|(key, left)| right.get(key).is_some_and(|right| exact(left, right)))
            }
            _ => false,
        }
    }
    assert!(
        exact(actual, expected),
        "{name}\nactual: {actual:?}\nexpected: {expected:?}"
    );
}

fn assert_result(result: Result<&Value, Vec<ValidationError>>, expected: &Json, name: &str) {
    assert_eq!(
        result.is_ok(),
        expected["ok"].as_bool().expect("expected result status"),
        "{name}"
    );
    match result {
        Ok(value) => assert_value(value, &Value::from_bridge(expected["value"].clone()), name),
        Err(errors) => assert_eq!(json!(errors), expected["errors"], "{name}"),
    }
}

fn same_container(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => std::sync::Arc::ptr_eq(left, right),
        (Value::Array(left), Value::Array(right)) => std::sync::Arc::ptr_eq(left, right),
        _ => false,
    }
}

fn run_cases(data: &str) {
    for line in data.lines().filter(|line| !line.is_empty()) {
        let Case {
            name,
            schema,
            options,
            input,
            assertions,
        } = serde_json::from_str(line).expect("original test case");
        let compiled = options.compile(&schema);
        if let [Assertion::Reject { reject }] = assertions.as_slice() {
            let error = compiled
                .err()
                .unwrap_or_else(|| panic!("{name}: expected compile failure"));
            assert!(
                error.contains(reject),
                "{name}: {error} does not contain {reject}"
            );
            continue;
        }
        let validator = compiled.unwrap_or_else(|error| panic!("{name}: {error}"));
        let original = Value::from_bridge(input.clone());
        let input = Value::from_bridge(input);
        for assertion in assertions {
            match assertion {
                Assertion::Check { check } => assert_eq!(validator.check(&input), check, "{name}"),
                Assertion::Errors { errors } => {
                    assert_eq!(json!(validator.errors(&input)), errors, "{name}")
                }
                Assertion::Message { message } => {
                    assert_eq!(validator.errors(&input)[0].message, message, "{name}")
                }
                Assertion::ErrorCount { error_count } => {
                    assert_eq!(validator.errors(&input).len(), error_count, "{name}")
                }
                Assertion::Validate { validate } => {
                    let result = validator.validate(&input);
                    if let Ok(value) = result {
                        assert!(std::ptr::eq(value, &input), "{name}");
                    }
                    assert_result(result, &validate, &name);
                }
                Assertion::Agreement { agrees } => {
                    let expected = validator.check(&input);
                    for Nested { schema, input } in agrees {
                        let nested = options
                            .compile(&schema)
                            .unwrap_or_else(|error| panic!("{name}: {error}"));
                        assert_eq!(nested.check(&Value::from_bridge(input)), expected, "{name}");
                    }
                }
                Assertion::Reject { .. } => panic!("compile checks must be separate"),
                assertion => {
                    let coercer = options
                        .compile(&schema)
                        .expect("compile coercing schema")
                        .into_coercing()
                        .expect("coercion enabled");
                    match assertion {
                        Assertion::Coerce { coerce } => {
                            let result = coercer.coerce(&input);
                            assert_value(&result, &Value::from_bridge(coerce), &name);
                        }
                        Assertion::CoerceProperty { coerce_property } => {
                            let result = coercer.coerce(&input);
                            assert_value(
                                result.own("value").expect("converted property"),
                                &Value::from_bridge(coerce_property),
                                &name,
                            );
                        }
                        Assertion::Same { same } => assert_eq!(
                            same_container(&coercer.coerce(&input), &input),
                            same,
                            "{name}"
                        ),
                        Assertion::Parse { parse } => {
                            let result = coercer.parse(&input);
                            assert_result(result.as_ref().map_err(Clone::clone), &parse, &name);
                        }
                        Assertion::Parses { parses } => {
                            assert_eq!(coercer.parse(&input).is_ok(), parses, "{name}")
                        }
                        Assertion::Convert { convert } => assert_value(
                            &coercer.convert_only(&input),
                            &Value::from_bridge(convert),
                            &name,
                        ),
                        Assertion::ConvertCheck {
                            convert_check,
                            check_schema,
                        } => {
                            let result = coercer.convert_only(&input);
                            let check = options
                                .compile(&check_schema)
                                .expect("compile check schema");
                            assert_eq!(check.check(&result), convert_check, "{name}");
                        }
                        Assertion::CheckConverted {
                            check_converted,
                            before,
                        } => {
                            let result = coercer.coerce(&Value::from_bridge(before));
                            assert_value(&result, &input, &name);
                            assert_eq!(coercer.check(&result), check_converted, "{name}");
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
        assert_value(&input, &original, &name);
    }
}

fn value(input: Json) -> Value {
    Value::from_bridge(input)
}

fn coercer(schema: Value) -> pixy_schema::CoercingValidator {
    pixy_schema::compile_coercing(schema, CompileOptions::default()).expect("compile schema")
}

#[test]
fn coercion_options_and_structural_sharing() {
    let plain = compile(
        json!({"type":"object","properties":{"n":{"type":"number"}}}),
        CompileOptions::default(),
    )
    .expect("compile schema");
    assert!(plain.into_coercing().is_none());

    let schema = value(json!({
        "type": "object",
        "properties": {
            "a": {"type": "object", "properties":{"b":{"type":"array","items":{"type":"number"}}}},
            "c": {"type": "object", "properties":{"d":{"type":"number"}}}
        }
    }));
    let before = value(json!({"a":{"b":[1,2]},"c":{"d":"1"}}));
    let after = coercer(schema).coerce(&before);
    assert!(!same_container(&before, &after));
    assert!(same_container(
        before.own("a").expect("input child"),
        after.own("a").expect("output child")
    ));
    assert_value(
        &before,
        &value(json!({"a":{"b":[1,2]},"c":{"d":"1"}})),
        "input unchanged",
    );

    let before = value(json!({"count":"42","tags":"a"}));
    let after = coercer(value(json!({"type":"object","properties":{"count":{"type":"number"},"tags":{"type":"array","items":{"type":"string"}}}}))).coerce(&before);
    assert_value(
        &after,
        &value(json!({"count":42,"tags":["a"]})),
        "converted",
    );
    assert_value(
        &before,
        &value(json!({"count":"42","tags":"a"})),
        "input unchanged",
    );
}

#[test]
fn shared_object_cycle() {
    let schema = Value::cyclic_schema(|link| {
        Object::from([(
            "anyOf".into(),
            Value::array(vec![
                value(json!({"type":"number"})),
                Value::object(Object::from([
                    ("type".into(), Value::from("array")),
                    ("items".into(), link),
                ])),
            ]),
        )])
    });
    let validator = coercer(schema);
    for (input, expected) in [
        (json!("42"), json!(42)),
        (json!(["1", ["2"]]), json!([1, [2]])),
    ] {
        let result = validator.parse(&value(input)).expect("coerced");
        assert_value(&result, &value(expected), "cyclic result");
    }
    assert!(validator.parse(&value(json!({}))).is_err());
}

#[test]
fn reentry_resets_on_each_call() {
    let validator = coercer(value(
        json!({"anyOf":[{"type":"number"},{"type":"array","items":{"$ref":"#"}}]}),
    ));
    for _ in 0..20 {
        assert!(validator.parse(&value(json!({}))).is_err());
        assert_value(
            &validator
                .parse(&value(json!("42")))
                .expect("coerced scalar"),
            &value(json!(42)),
            "scalar",
        );
        let input = value(json!([1, "2", ["3"]]));
        assert_value(
            &validator.parse(&input).expect("coerced array"),
            &value(json!([1, 2, [3]])),
            "array",
        );
        assert_value(&input, &value(json!([1, "2", ["3"]])), "input unchanged");
    }
}

#[test]
fn deep_rejected_recursive_value() {
    let validator = coercer(value(json!({
        "type":"object",
        "properties":{"s":{"$ref":"#/$defs/S"}},
        "$defs":{"S":{"anyOf":[
            {"type":"object","additionalProperties":{"$ref":"#/$defs/S"},"required":["a"]},
            {"type":"object","additionalProperties":{"$ref":"#/$defs/S"},"required":["b"]}
        ]}}
    })));
    let mut input = value(json!({"x":1}));
    for _ in 0..40 {
        input = Value::object(Object::from([("c".into(), input)]));
    }
    let input = Value::object(Object::from([("s".into(), input)]));
    let errors = validator
        .parse(&input)
        .expect_err("recursive union rejects value");
    let mut expected: Vec<_> = (0..=40).map(|depth| json!({"path":format!("/s{}/a","/c".repeat(depth)), "keyword":"required","message":"missing"})).collect();
    expected.push(json!({"path":format!("/s{}/x","/c".repeat(40)), "keyword":"type","message":"expected object, got integer"}));
    assert_eq!(json!(errors), json!(expected));
}

#[test]
fn detached_check() {
    let check = compile(json!({
        "type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1}},
        "required":["path"],"additionalProperties":false
    }), CompileOptions::default()).expect("compile").check;
    let values = [value(json!({"path":"a"})), value(json!({"path":1}))];
    let valid: Vec<_> = values.iter().filter(|value| check.test(value)).collect();
    assert_eq!(valid.len(), 1);
    assert_value(valid[0], &values[0], "detached filter");
}

#[test]
fn limited_enum_message() {
    let values: Vec<_> = (0..5000).map(|i| format!("v{i}")).collect();
    let validator = compile(
        json!({"type":"object","properties":{"e":{"type":"string","enum":values}}}),
        CompileOptions::default(),
    )
    .expect("compile");
    assert!(validator.check(&value(json!({"e":"v4999"}))));
    let mut expected = json!(values[..20]).to_string();
    expected.pop();
    assert_eq!(
        validator.errors(&value(json!({"e":"v5000"})))[0].message,
        format!("expected one of {expected}, ... and 4980 more]")
    );
    let validator = compile(json!({"enum":["a","b"]}), CompileOptions::default()).expect("compile");
    assert_eq!(
        json!(validator.errors(&Value::from("c"))),
        json!([{"path":"","keyword":"enum","message":"expected one of [\"a\",\"b\"]"}])
    );
}

#[test]
fn large_enum() {
    let values: Vec<_> = (0..10_000).map(|i| format!("member{i}")).collect();
    let validator = compile(json!({"enum":values}), CompileOptions::default()).expect("compile");
    assert!(validator.check(&Value::from("member9999")));
}

#[test]
fn explain_shared_object_at_both_paths() {
    let validator = compile(
        json!({
            "type":"object","properties":{"a":{"$ref":"#/$defs/P"},"b":{"$ref":"#/$defs/P"}},
            "$defs":{"P":{"type":"object","properties":{"n":{"type":"integer"}}}}
        }),
        CompileOptions::default(),
    )
    .expect("compile");
    let shared = value(json!({"n":"x"}));
    let input = Value::object(Object::from([
        ("a".into(), shared.clone()),
        ("b".into(), shared),
    ]));
    assert_eq!(
        json!(validator.errors(&input)),
        json!([
            {"path":"/a/n","keyword":"type","message":"expected integer, got string"},
            {"path":"/b/n","keyword":"type","message":"expected integer, got string"}
        ])
    );
}

#[test]
fn equal_as_typebox() {
    for (left, right, expected) in [
        (json!(1), json!(1), true),
        (json!("a"), json!("b"), false),
        (json!(null), json!(null), true),
        (json!(null), json!({"$undefined":true}), false),
        (
            json!({"a":1,"b":[1,{"c":2}]}),
            json!({"b":[1,{"c":2}],"a":1}),
            true,
        ),
        (json!({"a":1}), json!({"a":1,"b":2}), false),
        (json!([1, 2]), json!([2, 1]), false),
        (json!([1]), json!({"0":1}), false),
        (json!({}), json!([]), false),
        (json!({"a":{"$undefined":true}}), json!({}), false),
    ] {
        assert_eq!(pixy_schema::equal(&value(left), &value(right)), expected);
    }
}

#[test]
fn typebox_conversion_cases() {
    run_cases(include_str!("../fixtures/coerce-typebox.jsonl"));
}

#[test]
fn coercion_cases() {
    run_cases(include_str!("../fixtures/coerce.jsonl"));
}

#[test]
fn validation_cases() {
    run_cases(include_str!("../fixtures/validator.jsonl"));
}
