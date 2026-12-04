use std::sync::LazyLock;

use regress::Regex;
use url::Url;

use super::text::trim_js;

/// Parsed git URL information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitSource {
    /// Clone URL (always valid for git clone, without ref suffix)
    pub repo: String,
    /// Git host domain (e.g., "github.com")
    pub host: String,
    /// Repository path (e.g., "user/repo")
    pub path: String,
    /// Git ref (branch, tag, commit) if specified
    pub r#ref: Option<String>,
    /// True if ref was specified. The update command reconciles the checkout to the ref without moving it.
    pub pinned: bool,
}

static SCP_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r"^git@([^:]+):(.+)$").expect("valid scp regex")
});
static PROTOCOL_URL: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags(r"^(https?|ssh|git)://", "i").expect("valid protocol regex")
});
static GITHUB_SHORTHAND: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r"^[^:@%/\s.\-][^:@%/\s]*[/][^:@\s/%]+(?:#.*)?$").expect("valid shorthand regex")
});
static HOSTED_SCP: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r"^([^@/]+)@([^:/]+):[/]?(.+?)(?:\.git)?(#.*)?$").expect("valid hosted scp regex")
});

struct SplitRef {
    repo: String,
    r#ref: Option<String>,
}

fn capture<'a>(found: &regress::Match, text: &'a str, index: usize) -> &'a str {
    found.group(index).map_or("", |range| &text[range])
}

fn split_at_ref(path_with_maybe_ref: &str) -> Option<(&str, &str)> {
    let separator = path_with_maybe_ref.find('@')?;
    let repo_path = &path_with_maybe_ref[..separator];
    let reference = &path_with_maybe_ref[separator + 1..];
    (!repo_path.is_empty() && !reference.is_empty()).then_some((repo_path, reference))
}

fn split_ref(url: &str) -> SplitRef {
    let unchanged = || SplitRef {
        repo: url.to_owned(),
        r#ref: None,
    };
    if let Some(found) = SCP_LIKE.find(url) {
        let host = capture(&found, url, 1);
        let path_with_maybe_ref = capture(&found, url, 2);
        return match split_at_ref(path_with_maybe_ref) {
            Some((repo_path, reference)) => SplitRef {
                repo: format!("git@{host}:{repo_path}"),
                r#ref: Some(reference.to_owned()),
            },
            None => unchanged(),
        };
    }
    if url.contains("://") {
        let Ok(mut parsed) = Url::parse(url) else {
            return unchanged();
        };
        let path = parsed.path().trim_start_matches('/').to_owned();
        return match split_at_ref(&path) {
            Some((repo_path, reference)) => {
                let reference = reference.to_owned();
                parsed.set_path(&format!("/{repo_path}"));
                SplitRef {
                    repo: parsed.as_str().trim_end_matches('/').to_owned(),
                    r#ref: Some(reference),
                }
            }
            None => unchanged(),
        };
    }
    let Some(slash) = url.find('/') else {
        return unchanged();
    };
    let host = &url[..slash];
    match split_at_ref(&url[slash + 1..]) {
        Some((repo_path, reference)) => SplitRef {
            repo: format!("{host}/{repo_path}"),
            r#ref: Some(reference.to_owned()),
        },
        None => unchanged(),
    }
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            if !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return None;
            }
            output.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn has_unsafe_git_install_part(value: &str, allow_slash: bool) -> bool {
    let Some(decoded) = percent_decode(value) else {
        return true;
    };
    [value, decoded.as_str()].iter().any(|candidate| {
        candidate.contains('\0')
            || candidate.contains('\\')
            || candidate.starts_with('/')
            || (!allow_slash && candidate.contains('/'))
            || candidate.split('/').any(|part| part == "..")
    })
}

fn build_git_source(
    repo: String,
    host: &str,
    path: &str,
    reference: Option<String>,
) -> Option<GitSource> {
    if path.starts_with('/') {
        return None;
    }
    let without_git = path.strip_suffix(".git").unwrap_or(path);
    let normalized_path = without_git.trim_start_matches('/');
    if host.is_empty()
        || normalized_path.is_empty()
        || normalized_path.split('/').count() < 2
        || has_unsafe_git_install_part(host, false)
        || has_unsafe_git_install_part(normalized_path, true)
    {
        return None;
    }
    let reference = reference.filter(|value| !value.is_empty());
    Some(GitSource {
        repo,
        host: host.to_owned(),
        path: normalized_path.to_owned(),
        pinned: reference.is_some(),
        r#ref: reference,
    })
}

fn parse_generic_git_url(url: &str) -> Option<GitSource> {
    let split = split_ref(url);
    let mut repo = split.repo.clone();
    let host;
    let path;
    if let Some(found) = SCP_LIKE.find(&split.repo) {
        host = capture(&found, &split.repo, 1).to_owned();
        path = capture(&found, &split.repo, 2).to_owned();
    } else if ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|prefix| split.repo.starts_with(prefix))
    {
        let parsed = Url::parse(&split.repo).ok()?;
        host = parsed.host_str().unwrap_or("").to_owned();
        path = parsed.path().trim_start_matches('/').to_owned();
    } else {
        let slash = split.repo.find('/')?;
        host = split.repo[..slash].to_owned();
        path = split.repo[slash + 1..].to_owned();
        if !host.contains('.') && host != "localhost" {
            return None;
        }
        repo = format!("https://{}", split.repo);
    }
    build_git_source(repo, &host, &path, split.r#ref)
}

struct HostedInfo {
    domain: &'static str,
    user: Option<String>,
    project: String,
    committish: Option<String>,
}

type HostedPath = (Option<String>, String, String);

struct HostSpec {
    domain: &'static str,
    shortcut: &'static str,
    shorthand_pattern: Option<&'static LazyLock<Regex>>,
    protocols: &'static [&'static str],
    extract: fn(&str, &str) -> Option<HostedPath>,
    requires_user: bool,
}

const HOSTS: &[HostSpec] = &[
    HostSpec {
        domain: "github.com",
        shortcut: "github:",
        shorthand_pattern: Some(&GITHUB_SHORTHAND),
        protocols: &["git:", "http:", "git+ssh:", "git+https:", "ssh:", "https:"],
        extract: extract_github_path,
        requires_user: true,
    },
    HostSpec {
        domain: "gitlab.com",
        shortcut: "gitlab:",
        shorthand_pattern: None,
        protocols: &["git+ssh:", "git+https:", "ssh:", "https:"],
        extract: extract_gitlab_path,
        requires_user: true,
    },
    HostSpec {
        domain: "bitbucket.org",
        shortcut: "bitbucket:",
        shorthand_pattern: None,
        protocols: &["git+ssh:", "git+https:", "ssh:", "https:"],
        extract: |pathname, hash| extract_user_project(pathname, hash, "get"),
        requires_user: true,
    },
    HostSpec {
        domain: "gist.github.com",
        shortcut: "gist:",
        shorthand_pattern: None,
        protocols: &["git:", "git+ssh:", "git+https:", "ssh:", "https:"],
        extract: extract_gist_path,
        requires_user: false,
    },
    HostSpec {
        domain: "git.sr.ht",
        shortcut: "sourcehut:",
        shorthand_pattern: None,
        protocols: &["git+ssh:", "https:"],
        extract: |pathname, hash| extract_user_project(pathname, hash, "archive"),
        requires_user: true,
    },
];

const KNOWN_PROTOCOLS: &[&str] = &[
    "git+ssh:",
    "ssh:",
    "git+https:",
    "git:",
    "http:",
    "git+http:",
    "https:",
    "git+file:",
];

struct ParsedHostedUrl {
    protocol: String,
    hostname: String,
    pathname: String,
    hash: String,
}

fn correct_protocol(arg: &str) -> String {
    let first_colon = arg.find(':');
    let protocol = first_colon.map_or("", |index| &arg[..=index]);
    if KNOWN_PROTOCOLS.contains(&protocol) || HOSTS.iter().any(|spec| spec.shortcut == protocol) {
        return arg.to_owned();
    }
    if let Some(first_at) = arg.find('@') {
        return if first_colon.is_none_or(|colon| first_at > colon) {
            format!("git+ssh://{arg}")
        } else {
            arg.to_owned()
        };
    }
    let colon = first_colon.map_or(0, |index| index + 1);
    if arg[colon..].starts_with("//") && first_colon.is_some() {
        return arg.to_owned();
    }
    format!("{}//{}", &arg[..colon], &arg[colon..])
}

fn parse_hosted_url(giturl: &str) -> Option<ParsedHostedUrl> {
    if let Some(found) = HOSTED_SCP.find(giturl)
        && !giturl.contains("://")
    {
        return Some(ParsedHostedUrl {
            protocol: "git+ssh:".into(),
            hostname: capture(&found, giturl, 2).to_owned(),
            pathname: format!("/{}", capture(&found, giturl, 3)),
            hash: capture(&found, giturl, 4).to_owned(),
        });
    }
    let url = Url::parse(giturl).ok()?;
    Some(ParsedHostedUrl {
        protocol: format!("{}:", url.scheme()),
        hostname: url.host_str().unwrap_or("").to_owned(),
        pathname: url.path().to_owned(),
        hash: url
            .fragment()
            .map_or_else(String::new, |fragment| format!("#{fragment}")),
    })
}

fn js_split(text: &str, limit: usize) -> Vec<&str> {
    text.split('/').take(limit).collect()
}

fn strip_git(project: &str) -> &str {
    project.strip_suffix(".git").unwrap_or(project)
}

fn extract_github_path(pathname: &str, hash: &str) -> Option<HostedPath> {
    let segments = js_split(pathname, 4);
    let (user, project) = (segments.first().copied()?, segments.get(1).copied()?);
    let kind = segments.get(2).copied().filter(|value| !value.is_empty());
    if kind.is_some_and(|kind| kind != "tree") {
        return None;
    }
    let committish = if kind.is_none() {
        hash.to_owned()
    } else {
        segments.get(3).copied().unwrap_or("").to_owned()
    };
    Some((
        Some(user.to_owned()),
        strip_git(project).to_owned(),
        committish,
    ))
}

fn extract_gitlab_path(pathname: &str, hash: &str) -> Option<HostedPath> {
    if pathname.contains("/-/") || pathname.contains("/archive.tar.gz") {
        return None;
    }
    let mut segments: Vec<&str> = pathname.split('/').collect();
    let project = segments.pop()?;
    Some((
        Some(segments.join("/")),
        strip_git(project).to_owned(),
        hash.to_owned(),
    ))
}

fn extract_user_project(pathname: &str, hash: &str, reserved_segment: &str) -> Option<HostedPath> {
    let segments = js_split(pathname, 4);
    if segments.get(2).copied() == Some(reserved_segment) {
        return None;
    }
    Some((
        segments.first().map(|user| (*user).to_owned()),
        strip_git(segments.get(1).copied()?).to_owned(),
        hash.to_owned(),
    ))
}

fn extract_gist_path(pathname: &str, hash: &str) -> Option<HostedPath> {
    let segments = js_split(pathname, 2);
    match (segments.first().copied(), segments.get(1).copied()) {
        (Some(user), Some(project)) if !project.is_empty() => Some((
            Some(user.to_owned()),
            strip_git(project).to_owned(),
            hash.to_owned(),
        )),
        (Some(project), _) => Some((None, strip_git(project).to_owned(), hash.to_owned())),
        _ => None,
    }
}

fn hosted_from_url(giturl: &str) -> Option<HostedInfo> {
    let shorthand = HOSTS.iter().find(|spec| {
        spec.shorthand_pattern
            .is_some_and(|pattern| pattern.find(giturl).is_some())
    });
    let url = match shorthand {
        Some(spec) => format!("{}{giturl}", spec.shortcut),
        None => correct_protocol(giturl),
    };
    let parsed = parse_hosted_url(&url)?;
    let hostname = parsed
        .hostname
        .strip_prefix("www.")
        .unwrap_or(&parsed.hostname);
    let spec = HOSTS
        .iter()
        .find(|spec| spec.shortcut == parsed.protocol)
        .or_else(|| HOSTS.iter().find(|spec| spec.domain == hostname))?;
    let is_shortcut = spec.shortcut == parsed.protocol;
    let hash = parsed.hash.strip_prefix('#').unwrap_or("");
    if is_shortcut {
        let mut pathname = parsed
            .pathname
            .strip_prefix('/')
            .unwrap_or(&parsed.pathname);
        if let Some(first_at) = pathname.find('@') {
            pathname = &pathname[first_at + 1..];
        }
        let (user, project) = match pathname.rfind('/') {
            Some(slash) => (
                Some(percent_decode(&pathname[..slash])?).filter(|user| !user.is_empty()),
                percent_decode(&pathname[slash + 1..])?,
            ),
            None => (None, percent_decode(pathname)?),
        };
        let project = strip_git(&project).to_owned();
        let committish = if hash.is_empty() {
            None
        } else {
            Some(percent_decode(hash)?)
        };
        return Some(HostedInfo {
            domain: spec.domain,
            user,
            project,
            committish,
        });
    }
    if !spec.protocols.contains(&parsed.protocol.as_str()) {
        return None;
    }
    let pathname = parsed
        .pathname
        .strip_prefix('/')
        .unwrap_or(&parsed.pathname);
    let (user, project, committish) = (spec.extract)(pathname, hash)?;
    let user = user.filter(|user| !user.is_empty());
    if project.is_empty() || (user.is_none() && spec.requires_user) {
        return None;
    }
    Some(HostedInfo {
        domain: spec.domain,
        user: match user {
            Some(user) => Some(percent_decode(&user)?),
            None => None,
        },
        project: percent_decode(&project)?,
        committish: Some(percent_decode(&committish)?).filter(|value| !value.is_empty()),
    })
}

fn hosted_source(info: &HostedInfo, repo: String, reference: &Option<String>) -> Option<GitSource> {
    build_git_source(
        repo,
        info.domain,
        &format!(
            "{}/{}",
            info.user.as_deref().unwrap_or("null"),
            info.project
        ),
        info.committish.clone().or_else(|| reference.clone()),
    )
}

/// Parse git source into a `GitSource`.
///
/// - With a `git:` prefix, all historical shorthand forms are accepted.
/// - Without it, only explicit protocol URLs are accepted.
pub fn parse_git_url(source: &str) -> Option<GitSource> {
    let trimmed = trim_js(source);
    let has_git_prefix = trimmed.starts_with("git:");
    let url = if has_git_prefix {
        trim_js(&trimmed[4..])
    } else {
        trimmed
    };
    if !has_git_prefix && PROTOCOL_URL.find(url).is_none() {
        return None;
    }
    let split = split_ref(url);
    let mut hosted_candidates = Vec::new();
    if let Some(reference) = &split.r#ref {
        hosted_candidates.push(format!("{}#{reference}", split.repo));
    }
    hosted_candidates.push(url.to_owned());
    for candidate in &hosted_candidates {
        if let Some(info) = hosted_from_url(candidate) {
            if split.r#ref.is_some() && info.project.contains('@') {
                continue;
            }
            let use_https_prefix = !["http://", "https://", "ssh://", "git://", "git@"]
                .iter()
                .any(|prefix| split.repo.starts_with(prefix));
            let repo = if use_https_prefix {
                format!("https://{}", split.repo)
            } else {
                split.repo.clone()
            };
            return hosted_source(&info, repo, &split.r#ref);
        }
    }
    let mut https_candidates = Vec::new();
    if let Some(reference) = &split.r#ref {
        https_candidates.push(format!("https://{}#{reference}", split.repo));
    }
    https_candidates.push(format!("https://{url}"));
    for candidate in &https_candidates {
        if let Some(info) = hosted_from_url(candidate) {
            if split.r#ref.is_some() && info.project.contains('@') {
                continue;
            }
            return hosted_source(&info, format!("https://{}", split.repo), &split.r#ref);
        }
    }
    parse_generic_git_url(url)
}

#[cfg(test)]
mod tests {
    use super::hosted_from_url;

    #[test]
    fn accepts_supported_hosted_transports() {
        for source in [
            "http://github.com/user/repo",
            "git://github.com/user/repo",
            "git+https://github.com/user/repo",
            "git+ssh://git@git.sr.ht/~user/repo",
        ] {
            assert!(hosted_from_url(source).is_some(), "{source}");
        }
    }

    #[test]
    fn rejects_unsupported_hosted_urls() {
        for source in [
            "https://github.com/user/repo/blob/main/file",
            "https://gitlab.com/group/repo/-/tree/main",
            "https://gitlab.com/group/repo/archive.tar.gz",
            "https://bitbucket.org/team/repo/get/main.tar.gz",
            "https://git.sr.ht/~user/repo/archive/main.tar.gz",
            "ssh://git@git.sr.ht/~user/repo",
            "http://gitlab.com/group/repo",
            "git+http://github.com/user/repo",
        ] {
            assert!(hosted_from_url(source).is_none(), "{source}");
        }
    }
}
