use pixy_core::utils::git::parse_git_url;

fn parsed(source: &str) -> (String, String, String, Option<String>) {
    let found = parse_git_url(source).unwrap_or_else(|| panic!("{source} should parse"));
    (found.host, found.path, found.repo, found.r#ref)
}

#[test]
fn should_parse_https_url() {
    assert_eq!(
        parsed("https://github.com/user/repo"),
        (
            "github.com".into(),
            "user/repo".into(),
            "https://github.com/user/repo".into(),
            None
        )
    );
}

#[test]
fn should_parse_ssh_url() {
    assert_eq!(
        parsed("ssh://git@github.com/user/repo"),
        (
            "github.com".into(),
            "user/repo".into(),
            "ssh://git@github.com/user/repo".into(),
            None
        )
    );
}

#[test]
fn should_parse_protocol_url_with_ref() {
    assert_eq!(
        parsed("https://github.com/user/repo@v1.0.0"),
        (
            "github.com".into(),
            "user/repo".into(),
            "https://github.com/user/repo".into(),
            Some("v1.0.0".into())
        )
    );
}

#[test]
fn should_parse_git_at_host_path_with_git_prefix() {
    assert_eq!(
        parsed("git:git@github.com:user/repo"),
        (
            "github.com".into(),
            "user/repo".into(),
            "git@github.com:user/repo".into(),
            None
        )
    );
}

#[test]
fn should_parse_host_path_shorthand_with_git_prefix() {
    assert_eq!(
        parsed("git:github.com/user/repo"),
        (
            "github.com".into(),
            "user/repo".into(),
            "https://github.com/user/repo".into(),
            None
        )
    );
}

#[test]
fn should_parse_shorthand_with_ref_and_git_prefix() {
    assert_eq!(
        parsed("git:git@github.com:user/repo@v1.0.0"),
        (
            "github.com".into(),
            "user/repo".into(),
            "git@github.com:user/repo".into(),
            Some("v1.0.0".into())
        )
    );
}

#[test]
fn should_reject_unsafe_git_install_path_inputs() {
    for source in [
        "git:git@evil.example:../../victim/repo",
        "https://evil.example/..%2F..%2Fvictim/repo",
        "https://evil.example/..%2F..%2Fvictim/repo%",
        "git:git@evil.example:/absolute/repo",
        "git:git@evil.example:user\\repo/name",
        "git:git@evil.example:user/repo\0name",
    ] {
        assert!(parse_git_url(source).is_none(), "{source:?}");
    }
}

#[test]
fn should_reject_unprefixed_shorthand_forms() {
    for source in [
        "git@github.com:user/repo",
        "github.com/user/repo",
        "user/repo",
    ] {
        assert!(parse_git_url(source).is_none(), "{source}");
    }
}
