use pixy_schema::checks::{Leaf, leaf_of, type_bit};
use pixy_schema::shared::RegexCache;
use pixy_schema::{CompileOptions, Value, compile, compile_with_cache};
use serde_json::json;

#[test]
fn bare_type_leaf() {
    let a = compile(
        json!({"type":"string","description":"a"}),
        CompileOptions::default(),
    )
    .expect("compile");
    let b = compile(
        json!({"type":"string","title":"b"}),
        CompileOptions::default(),
    )
    .expect("compile");
    for check in [&a.check, &b.check] {
        assert!(matches!(leaf_of(check), Some(Leaf::Types(types)) if *types == type_bit("string")));
    }
}

#[test]
fn cache_does_not_keep_patterns_alive() {
    let mut patterns = RegexCache::default();
    let validators: Vec<_> = (0..50)
        .map(|index| {
            compile_with_cache(
                json!({"type":"string","pattern":format!("^unique-{index}$")}),
                CompileOptions::default(),
                &mut patterns,
            )
            .expect("compile")
        })
        .collect();
    let again = compile_with_cache(
        json!({"type":"string","pattern":"^unique-0$"}),
        CompileOptions::default(),
        &mut patterns,
    )
    .expect("compile");
    let first_pattern = patterns.get("^unique-0$").expect("pattern");
    assert!(first_pattern.shares_pattern_with(&patterns.get("^unique-0$").expect("same pattern")));
    drop(first_pattern);
    assert_eq!(patterns.live_count(), 50);
    assert!(again.check(&Value::from("unique-0")));
    drop(validators);
    assert_eq!(patterns.live_count(), 1);
    drop(again);
    assert_eq!(patterns.live_count(), 0);
}

#[test]
fn uses_legacy_mode_only_for_patterns_that_need_it() {
    let mut patterns = RegexCache::default();
    assert!(patterns.get(r"^\-$").expect("legacy escape").test_str("-"));
    assert!(patterns.get("^.$").expect("unicode pattern").test_str("😀"));
    assert!(
        !patterns
            .get(r"^\-.$")
            .expect("legacy pattern")
            .test_str("-😀")
    );
    assert!(patterns.get("[").is_err());
}

#[test]
fn patterns_and_formats_accept_utf16_strings() {
    let schema = Value::from_bridge(json!({"type":"string","pattern":{"$utf16":[94,55296,36]}}));
    let validator = compile(schema, CompileOptions::default()).expect("compile code-unit pattern");
    let surrogate = Value::from_bridge(json!({"$utf16":[55296]}));
    assert!(validator.check(&surrogate));
    assert!(!validator.check(&Value::from("😀")));

    let schema = json!({"type":"string","format":"json-pointer"});
    let opts = CompileOptions {
        formats: pixy_schema::formats::formats(),
        ..Default::default()
    };
    let validator = compile(schema, opts).expect("compile pointer format");
    assert!(validator.check(&Value::from_bridge(json!({"$utf16":[47,55296]}))));
    assert!(!validator.check(&surrogate));
}
