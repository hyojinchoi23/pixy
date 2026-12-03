use pixy_core::utils::pi_user_agent::get_pi_user_agent;
use regress::Regex;

#[test]
fn formats_the_user_agent_expected_by_pi_dev() {
    let user_agent = get_pi_user_agent("1.2.3");
    assert!(user_agent.starts_with("pi/1.2.3 ("));
    let shape = Regex::new(r"^pi\/[^\s()]+ \([^;()]+;\s*[^;()]+;\s*[^()]+\)$").unwrap();
    assert!(shape.find(&user_agent).is_some(), "{user_agent}");
}
