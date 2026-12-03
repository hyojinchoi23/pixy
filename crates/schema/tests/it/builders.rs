use pixy_schema::{
    CompileOptions, Object, Properties, Validator, Value, arr, bigint, bool, bytes, compile, equal,
    int, lit, map, nul, nullable, num, obj, one_of, opt, recursive, r#str, tuple, unknown,
    r#unsafe,
};
use serde_json::{Value as Json, json};

fn options() -> Object {
    Object::new()
}

fn opts(value: Json) -> Object {
    val(value).as_object().expect("object literal").clone()
}

fn val(value: Json) -> Value {
    Value::from_bridge(value)
}

fn props<const N: usize>(values: [(&str, pixy_schema::Optional); N]) -> Properties {
    values
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn validator(schema: Value) -> Validator {
    compile(schema, CompileOptions::default()).expect("compile")
}

fn assert_schema(actual: &Value, expected: Json) {
    let expected = val(expected);
    assert!(equal(actual, &expected), "{actual:?} != {expected:?}");
}

#[test]
fn plain_json_schema() {
    let schema = obj(
        props([
            (
                "path",
                r#str(opts(json!({"description":"File path","minLength":1}))).into(),
            ),
            ("offset", opt(int(opts(json!({"minimum":1}))))),
            (
                "mode",
                one_of(vec![Value::from("read"), Value::from("write")], options()).into(),
            ),
        ]),
        options(),
    );
    assert_schema(
        &schema,
        json!({
            "type":"object",
            "properties":{
                "path":{"type":"string","description":"File path","minLength":1},
                "offset":{"type":"integer","minimum":1},
                "mode":{"enum":["read","write"]}
            },
            "required":["path","mode"],
            "additionalProperties":false
        }),
    );
}

#[test]
fn every_leaf() {
    assert_schema(
        &Value::array(vec![
            r#str(options()),
            num(options()),
            int(options()),
            bool(options()),
            nul(options()),
            unknown(options()),
            lit(Value::Number(3.0), options()),
            bytes(opts(json!({"maxLength":8}))),
        ]),
        json!([
            {"type":"string"}, {"type":"number"}, {"type":"integer"}, {"type":"boolean"}, {"type":"null"}, {}, {"const":3}, {"type":"bytes","maxLength":8}
        ]),
    );
    assert_schema(
        &arr(r#str(options()), opts(json!({"maxItems":2}))),
        json!({"type":"array","items":{"type":"string"},"maxItems":2}),
    );
    assert_schema(
        &map(num(options()), options()),
        json!({"type":"object","additionalProperties":{"type":"number"}}),
    );
    assert_schema(
        &tuple(vec![r#str(options()), num(options())], options()),
        json!({"type":"array","prefixItems":[{"type":"string"},{"type":"number"}],"items":false,"minItems":2}),
    );
    assert_schema(
        &nullable(r#str(options()), options()),
        json!({"anyOf":[{"type":"string"},{"type":"null"}]}),
    );
    assert_schema(
        &obj(
            props([("a", r#str(options()).into())]),
            opts(json!({"open":true})),
        ),
        json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}),
    );
}

#[test]
fn checked_point() {
    let schema = obj(
        props([
            ("x", num(options()).into()),
            ("y", num(options()).into()),
            ("label", opt(r#str(options()))),
        ]),
        options(),
    );
    let input = val(json!({"x":1,"y":2}));
    assert!(validator(schema).check(&input));
    let (Some(Value::Number(x)), Some(Value::Number(y))) = (input.own("x"), input.own("y")) else {
        panic!("expected point");
    };
    assert_eq!(x + y, 3.0);
}

#[test]
fn bigint_with_bounds() {
    let metric = nullable(bigint(opts(json!({"minimum":{"$bigint":"0"}}))), options());
    assert_schema(
        &metric,
        json!({"anyOf":[{"type":"bigint","minimum":{"$bigint":"0"}},{"type":"null"}]}),
    );
    let validator = validator(metric);
    assert!(validator.check(&val(json!({"$bigint":"3"}))));
    assert!(!validator.check(&val(json!({"$bigint":"-1"}))));
    assert!(!validator.check(&val(json!(3))));
}

#[test]
fn unsafe_schema() {
    let usage = r#unsafe(unknown(options()));
    let level = r#unsafe(val(json!({"type":"string","enum":["low","high"]})));
    assert_schema(&usage, json!({}));
    assert_schema(&level, json!({"type":"string","enum":["low","high"]}));
    assert!(validator(usage).check(&Value::from("not usage")));
    assert!(!validator(level).check(&Value::from("medium")));
}

fn tree() -> Value {
    recursive("Tree", |this| {
        obj(
            props([
                ("name", r#str(options()).into()),
                ("children", arr(this, options()).into()),
            ]),
            options(),
        )
    })
}

#[test]
fn recursive_tree() {
    let tree = tree();
    assert_schema(
        &tree,
        json!({
            "type":"object","properties":{"name":{"type":"string"},"children":{"type":"array","items":{"$ref":"Tree"}}},
            "required":["name","children"],"additionalProperties":false,"$id":"Tree"
        }),
    );
    let validator = validator(tree);
    assert!(validator.check(&val(
        json!({"name":"a","children":[{"name":"b","children":[]}]})
    )));
    let deep =
        val(json!({"name":"a","children":[{"name":"b","children":[{"name":1,"children":[]}]}]}));
    assert_eq!(
        json!(validator.errors(&deep)),
        json!([
            {"path":"/children/0/children/0/name","keyword":"type","message":"expected string, got integer"}
        ])
    );
}

#[test]
fn nested_recursive_schemas() {
    let list = recursive("List", |this| {
        obj(
            props([
                ("value", num(options()).into()),
                ("next", nullable(this, options()).into()),
            ]),
            options(),
        )
    });
    let schema = obj(
        props([("tree", tree().into()), ("list", opt(list))]),
        options(),
    );
    let validator = validator(schema);
    let root = json!({"name":"a","children":[{"name":"b","children":[]}]});
    assert!(validator.check(&val(
        json!({"tree":root,"list":{"value":1,"next":{"value":2,"next":null}}})
    )));
    assert!(!validator.check(&val(
        json!({"tree":root,"list":{"value":1,"next":{"value":"2","next":null}}})
    )));
    assert!(!validator.check(&val(
        json!({"tree":{"name":"a","children":[{"name":"b","children":[{"name":3}]}]}})
    )));
}

#[test]
fn declared_semantics() {
    let schema = obj(
        props([
            ("name", r#str(opts(json!({"minLength":1}))).into()),
            (
                "tags",
                opt(arr(r#str(options()), opts(json!({"uniqueItems":true})))),
            ),
        ]),
        options(),
    );
    let validator = validator(schema);
    assert!(validator.check(&val(json!({"name":"a"}))));
    assert!(validator.check(&val(json!({"name":"a","tags":["x","y"]}))));
    assert_eq!(
        json!(validator.errors(&val(json!({"name":"","tags":["x","x"],"other":1})))),
        json!([
            {"path":"/name","keyword":"minLength","message":"expected at least 1 characters"},
            {"path":"/tags","keyword":"uniqueItems","message":"expected unique items"},
            {"path":"/other","keyword":"additionalProperties","message":"unknown field"}
        ])
    );
}
