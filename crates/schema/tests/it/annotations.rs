use pixy_schema::Value;
use pixy_schema::annotations::*;
use pixy_schema::checks::{ALWAYS, Check, NEVER, Regex, const_check, type_check};
use serde_json::{Value as Json, json};

const PROPERTIES: &str = include_str!(concat!(
    "../../../../packages/schema/test/fixtures/json-schema-test-suite/tests/draft2020-12/",
    "unevaluatedProperties.json"
));
const ITEMS: &str = include_str!(concat!(
    "../../../../packages/schema/test/fixtures/json-schema-test-suite/tests/draft2020-12/",
    "unevaluatedItems.json"
));

fn run_cases(fixture: &str, group: &str, check: &AnnotatingCheck) {
    let fixture: Json = serde_json::from_str(fixture).expect("fixture JSON");
    let cases = fixture
        .as_array()
        .expect("fixture groups")
        .iter()
        .find(|entry| entry["description"] == group)
        .expect(group)["tests"]
        .as_array()
        .expect("fixture cases");
    for case in cases {
        let value = Value::from(case["data"].clone());
        assert_eq!(
            check.test(&value, &mut new_annotations()),
            case["valid"].as_bool().expect("fixture validity"),
            "{group}: {}",
            case["description"]
        );
    }
}

fn property(key: &str, check: Check) -> AnnotatingCheck {
    annotate_object(vec![(key.into(), check)], vec![], None)
}

fn required_constant(key: &str, value: &str) -> AnnotatingCheck {
    annotate_all(
        Check::new({
            let key = key.to_owned();
            move |v, _| v.own(&key).is_some()
        }),
        vec![property(key, const_check(Value::from(value)))],
    )
}

#[test]
fn successful_branches_contribute_properties() {
    for (group, exactly_one, names) in [
        (
            "unevaluatedProperties with anyOf",
            false,
            &["bar", "baz", "quux"][..],
        ),
        (
            "unevaluatedProperties with oneOf",
            true,
            &["bar", "baz"][..],
        ),
    ] {
        let branches = names
            .iter()
            .map(|name| required_constant(name, name))
            .collect();
        let check = annotate_all(
            ALWAYS,
            vec![
                property("foo", type_check(["string"])),
                annotate_any(branches, exactly_one),
                unevaluated_properties(NEVER),
            ],
        );
        run_cases(PROPERTIES, group, &check);
    }
}

#[test]
fn successful_condition_contributes_without_then_or_else() {
    let properties = annotate_object(
        vec![],
        vec![(
            Regex::new("foo", "u").expect("valid pattern"),
            type_check(["string"]),
        )],
        None,
    );
    let check = annotate_all(
        ALWAYS,
        vec![
            annotate_if(properties, None, None),
            unevaluated_properties(NEVER),
        ],
    );
    run_cases(
        PROPERTIES,
        "unevaluatedProperties can see annotations from if without then and else",
        &check,
    );

    let items = annotate_array(
        vec![const_check(Value::from("a"))],
        None,
        None,
        1.0,
        f64::INFINITY,
    );
    let check = annotate_all(
        ALWAYS,
        vec![annotate_if(items, None, None), unevaluated_items(NEVER)],
    );
    run_cases(
        ITEMS,
        "unevaluatedItems can see annotations from if without then and else",
        &check,
    );
}

#[test]
fn dependent_schemas_only_contribute_when_triggered() {
    let check = annotate_all(
        ALWAYS,
        vec![
            property("foo", type_check(["string"])),
            annotate_dependent("foo".into(), required_constant("bar", "bar")),
            unevaluated_properties(NEVER),
        ],
    );
    run_cases(
        PROPERTIES,
        "unevaluatedProperties with dependentSchemas",
        &check,
    );
}

#[test]
fn siblings_cannot_supply_annotations_to_a_nested_unevaluated_keyword() {
    let nested = isolate_annotations(annotate_all(
        ALWAYS,
        vec![property("foo", ALWAYS), unevaluated_properties(NEVER)],
    ));
    let check = annotate_all(ALWAYS, vec![property("bar", ALWAYS), nested]);
    run_cases(
        PROPERTIES,
        "in-place applicator siblings, allOf has unevaluated",
        &check,
    );
}

#[test]
fn prefix_items_and_contains_contribute_only_their_indices() {
    let array = annotate_array(
        vec![ALWAYS],
        None,
        Some(type_check(["string"])),
        1.0,
        f64::INFINITY,
    );
    let check = annotate_all(ALWAYS, vec![array, unevaluated_items(NEVER)]);
    run_cases(
        ITEMS,
        "unevaluatedItems depends on adjacent contains",
        &check,
    );

    let array = annotate_array(
        vec![],
        None,
        Some(type_check(["string"])),
        0.0,
        f64::INFINITY,
    );
    let check = annotate_all(ALWAYS, vec![array, unevaluated_items(NEVER)]);
    run_cases(ITEMS, "unevaluatedItems with minContains = 0", &check);
}

#[test]
fn relative_root_ids_allow_members_to_be_evaluated() {
    use pixy_schema::resolver::{DEFAULT_BASE, Resolver};

    for (schema, value, extra, key) in [
        (
            json!({"$id":"schemas/tool.json", "properties":{"count":{"$ref":"#/$defs/count"}}, "$defs":{"count":{"type":"integer"}}}),
            json!({"count":2}),
            json!({"count":2,"extra":1}),
            "count",
        ),
        (
            json!({"$id":"schemas/list.json", "prefixItems":[{"$ref":"#/$defs/count"}], "$defs":{"count":{"type":"integer"}}}),
            json!([2]),
            json!([2, 3]),
            "",
        ),
    ] {
        let schema = Value::from(schema);
        let mut resolver = Resolver::new(&schema, Default::default());
        let base = resolver.base_for(&schema, DEFAULT_BASE);
        assert_eq!(resolver.base_for(&schema, &base), base);
        let resolved = resolver
            .resolve("#/$defs/count", &base)
            .expect("resolve count");
        let integer = resolved
            .node
            .own("type")
            .and_then(Value::as_str)
            .expect("schema type");
        let check = type_check([integer]);
        let parts = if key.is_empty() {
            vec![
                annotate_array(vec![check], None, None, 1.0, f64::INFINITY),
                unevaluated_items(NEVER),
            ]
        } else {
            vec![property(key, check), unevaluated_properties(NEVER)]
        };
        let check = with_fresh_annotations(annotate_all(ALWAYS, parts));
        assert!(check.test(&value.into()));
        assert!(!check.test(&extra.into()));
    }
}
