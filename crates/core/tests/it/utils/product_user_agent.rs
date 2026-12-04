use pixy_core::utils::product_user_agent::product_user_agent;
use regress::Regex;

#[test]
fn formats_the_detailed_product_user_agent() {
    let user_agent = product_user_agent("1.2.3");
    assert!(user_agent.starts_with("pixy/1.2.3 ("));
    let shape = Regex::new(r"^pixy\/[^\s()]+ \([^;()]+;\s*[^;()]+;\s*[^()]+\)$").unwrap();
    assert!(shape.find(&user_agent).is_some(), "{user_agent}");
}
