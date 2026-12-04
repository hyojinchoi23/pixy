use pixy_core::utils::git::{GitSource, parse_git_url};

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
fn should_parse_hosted_git_urls() {
    for (source, host, path, repo, reference) in [
        (
            "https://www.github.com/user/%72epo.git#v%2F1",
            "github.com",
            "user/repo",
            "https://www.github.com/user/%72epo.git#v%2F1",
            Some("v/1"),
        ),
        (
            "https://github.com/user/repo/tree/main#ignored",
            "github.com",
            "user/repo",
            "https://github.com/user/repo/tree/main#ignored",
            Some("main"),
        ),
        (
            "git:git+ssh://git@github.com/user/repo.git#main",
            "github.com",
            "user/repo",
            "https://git+ssh://git@github.com/user/repo.git#main",
            Some("main"),
        ),
        (
            "git:github:user/repo.git#main",
            "github.com",
            "user/repo",
            "https://github:user/repo.git#main",
            Some("main"),
        ),
        (
            "git:github:repo",
            "github.com",
            "null/repo",
            "https://github:repo",
            None,
        ),
        (
            "git:user/repo",
            "github.com",
            "user/repo",
            "https://user/repo",
            None,
        ),
        (
            "https://gitlab.com/group/subgroup/repo.git#release",
            "gitlab.com",
            "group/subgroup/repo",
            "https://gitlab.com/group/subgroup/repo.git#release",
            Some("release"),
        ),
        (
            "git:gitlab:group/subgroup/repo",
            "gitlab.com",
            "group/subgroup/repo",
            "https://gitlab:group/subgroup/repo",
            None,
        ),
        (
            "ssh://git@bitbucket.org/team/repo/src/main#release",
            "bitbucket.org",
            "team/repo",
            "ssh://git@bitbucket.org/team/repo/src/main#release",
            Some("release"),
        ),
        (
            "git:bitbucket:team/repo",
            "bitbucket.org",
            "team/repo",
            "https://bitbucket:team/repo",
            None,
        ),
        (
            "https://gist.github.com/user/abc123.git/ignored#main",
            "gist.github.com",
            "user/abc123",
            "https://gist.github.com/user/abc123.git/ignored#main",
            Some("main"),
        ),
        (
            "https://gist.github.com/abc123",
            "gist.github.com",
            "null/abc123",
            "https://gist.github.com/abc123",
            None,
        ),
        (
            "git:gist:abc123",
            "gist.github.com",
            "null/abc123",
            "https://gist:abc123",
            None,
        ),
        (
            "https://git.sr.ht/~user/repo/tree/main#release",
            "git.sr.ht",
            "~user/repo",
            "https://git.sr.ht/~user/repo/tree/main#release",
            Some("release"),
        ),
        (
            "git:sourcehut:~user/repo",
            "git.sr.ht",
            "~user/repo",
            "https://sourcehut:~user/repo",
            None,
        ),
        (
            "https://github.com/user/repo/blob/main/file#ignored",
            "github.com",
            "user/repo/blob/main/file",
            "https://github.com/user/repo/blob/main/file#ignored",
            None,
        ),
    ] {
        assert_eq!(
            parse_git_url(source),
            Some(GitSource {
                host: host.into(),
                path: path.into(),
                repo: repo.into(),
                r#ref: reference.map(str::to_owned),
                pinned: reference.is_some(),
            }),
            "{source}"
        );
    }
}

#[test]
fn should_reject_invalid_hosted_git_sources() {
    for source in [
        "github:user/repo",
        "gitlab:group/repo",
        "bitbucket:team/repo",
        "gist:abc123",
        "sourcehut:~user/repo",
        "git+ssh://git@github.com/user/repo",
        "https://github.com/user",
        "https://gitlab.com/group",
        "https://bitbucket.org/team",
        "https://gist.github.com/",
        "https://git.sr.ht/~user",
    ] {
        assert!(parse_git_url(source).is_none(), "{source}");
    }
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
