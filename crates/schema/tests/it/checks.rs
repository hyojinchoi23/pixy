use pixy_schema::checks::{
    Bound, Bounds, Guard, NumberMode, Property, Regex, declared_object, number_check, open_object,
    string_check, type_check,
};
use pixy_schema::{BigInt, StringValue, Value};
use serde_json::json;

#[test]
fn string_length_and_ecmascript_regex_use_their_respective_unicode_rules() {
    let one = string_check(true, 1.0, 1.0, None, None);
    let unpaired = Value::String(StringValue::from_units(vec![0xd800]));
    let followed = Value::String(StringValue::from_units(vec![0xd800, 65]));
    assert!(one.test(&unpaired));
    assert!(!one.test(&followed));
    assert!(one.test(&Value::from("😀")));

    let unicode = Regex::new(r"^(?<face>.)\k<face>$", "u").expect("valid ECMAScript regex");
    assert!(unicode.test_str("😀😀"));
    assert!(Regex::new("^..$", "").expect("valid regex").test_str("😀"));
    assert!(!Regex::new("^..$", "u").expect("valid regex").test_str("😀"));
}

#[test]
fn number_checks_keep_decimal_and_bigint_arithmetic() {
    let multiple = number_check(
        NumberMode::Number,
        Bounds::default(),
        Some(Bound::Number(0.0001)),
    );
    assert!(multiple.test(&Value::Number(0.0075)));
    assert!(!multiple.test(&Value::Number(0.00751)));

    let large = format!("1{}", "0".repeat(400));
    let large_plus_one = format!("1{}1", "0".repeat(399));
    let five = number_check(
        NumberMode::BigInt,
        Bounds::default(),
        Some(Bound::BigInt(BigInt::parse("5").expect("bigint"))),
    );
    assert!(five.test(&Value::BigInt(BigInt::parse(&large).expect("bigint"))));
    assert!(!five.test(&Value::BigInt(
        BigInt::parse(&large_plus_one).expect("bigint")
    )));

    for divisor in [
        Bound::Number(0.5),
        Bound::BigInt(BigInt::parse("0").expect("bigint")),
    ] {
        let check = number_check(NumberMode::Loose, Bounds::default(), Some(divisor));
        assert!(!check.test(&Value::BigInt(BigInt::parse("4").expect("bigint"))));
    }
}

#[test]
fn declared_and_open_properties_distinguish_missing_from_present_undefined() {
    let properties = || {
        vec![
            Property {
                key: "value".into(),
                check: type_check(["undefined"]),
                required: true,
            },
            Property {
                key: "label".into(),
                check: type_check(["string"]),
                required: false,
            },
        ]
    };
    let declared = declared_object(properties(), 1, true, Guard::Strict);
    let open = open_object(
        properties(),
        vec!["value".into(), "label".into()],
        vec![],
        vec![],
        None,
        Guard::Strict,
    );
    for check in [&declared, &open] {
        assert!(check.test(&Value::from_bridge(
            json!({"label":{"$undefined":true},"value":{"$undefined":true}})
        )));
        assert!(!check.test(&Value::from(json!({}))));
        assert!(!check.test(&Value::from(json!({"value":null}))));
    }
}
