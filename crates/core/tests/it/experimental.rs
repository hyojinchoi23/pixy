use pixy_core::core::{
    experimental::are_experimental_features_enabled, session_environment::SessionEnvironment,
};
use pixy_identity::ENV_EXPERIMENTAL;

fn enabled(value: Option<&'static str>) -> bool {
    let environment = SessionEnvironment::new("/", "/", move |name| {
        (name == ENV_EXPERIMENTAL)
            .then_some(value)
            .flatten()
            .map(str::to_owned)
    });
    are_experimental_features_enabled(&environment)
}

#[test]
fn returns_false_when_pi_experimental_is_unset() {
    assert!(!enabled(None));
}

#[test]
fn returns_false_when_pi_experimental_is_empty() {
    assert!(!enabled(Some("")));
}

#[test]
fn returns_true_when_pi_experimental_is_set_to_1() {
    assert!(enabled(Some("1")));
}

#[test]
fn returns_false_when_pi_experimental_is_set_to_0() {
    assert!(!enabled(Some("0")));
}

#[test]
fn returns_false_when_pi_experimental_is_set_to_a_non_1_value() {
    assert!(!enabled(Some("true")));
}
