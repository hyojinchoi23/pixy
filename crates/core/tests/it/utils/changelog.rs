use pixy_core::utils::changelog::{
    ChangelogEntry, get_new_entries, normalize_changelog_links, parse_changelog,
};
use tempfile::TempDir;

fn entry(major: u64, minor: u64, patch: u64, content: &str) -> ChangelogEntry {
    ChangelogEntry {
        major,
        minor,
        patch,
        content: content.to_owned(),
    }
}

#[test]
fn rewrites_package_relative_changelog_links_to_tag_pinned_github_source_links() {
    let markdown = [
        "[Project Trust](README.md#project-trust)",
        "[Extensions](docs/extensions.md#project_trust)",
        "[Examples](examples/extensions/)",
        "[Root README](../../README.md#supply-chain-hardening)",
    ]
    .join("\n");
    let expected = [
        "[Project Trust](https://github.com/earendil-works/pi/blob/v0.79.0/packages/coding-agent/README.md#project-trust)",
        "[Extensions](https://github.com/earendil-works/pi/blob/v0.79.0/packages/coding-agent/docs/extensions.md#project_trust)",
        "[Examples](https://github.com/earendil-works/pi/tree/v0.79.0/packages/coding-agent/examples/extensions/)",
        "[Root README](https://github.com/earendil-works/pi/blob/v0.79.0/README.md#supply-chain-hardening)",
    ]
    .join("\n");
    assert_eq!(
        normalize_changelog_links(&markdown, &entry(0, 79, 0, "")),
        expected
    );
}

#[test]
fn canonicalizes_old_repository_urls_without_changing_external_links() {
    let markdown = [
        "[#5167](https://github.com/earendil-works/pi-mono/pull/5167)",
        "[#4163](https://github.com/badlogic/pi-mono/issues/4163)",
        "[Agent README](https://github.com/badlogic/pi-mono/blob/main/packages/agent/README.md)",
        "[External](https://example.com/docs)",
        "[Local anchor](#settings)",
    ]
    .join("\n");
    let expected = [
        "[#5167](https://github.com/earendil-works/pi/pull/5167)",
        "[#4163](https://github.com/earendil-works/pi/issues/4163)",
        "[Agent README](https://github.com/earendil-works/pi/blob/v0.79.0/packages/agent/README.md)",
        "[External](https://example.com/docs)",
        "[Local anchor](#settings)",
    ]
    .join("\n");
    assert_eq!(normalize_changelog_links(&markdown, "0.79.0"), expected);
}

fn new_content(last_version: &str) -> Option<Vec<String>> {
    let entries = [entry(0, 1, 5, "0.1.5"), entry(0, 1, 4, "0.1.4")];
    get_new_entries(&entries, last_version)
        .map(|found| found.into_iter().map(|entry| entry.content).collect())
}

#[test]
fn ignores_prerelease_and_build_suffixes_of_the_last_seen_version() {
    assert_eq!(new_content("0.1.5-20261020.7"), Some(vec![]));
    assert_eq!(new_content("0.1.5+build.3"), Some(vec![]));
    assert_eq!(new_content("0.1.4-beta.1"), Some(vec!["0.1.5".to_owned()]));
}

#[test]
fn compares_release_versions_numerically() {
    assert_eq!(new_content("0.1.5"), Some(vec![]));
    assert_eq!(
        new_content("0.1.3"),
        Some(vec!["0.1.5".to_owned(), "0.1.4".to_owned()])
    );
    let found = get_new_entries(&[entry(0, 10, 0, "0.10.0")], "0.9.0").unwrap();
    assert_eq!(found.len(), 1);
}

#[test]
fn returns_none_for_a_last_seen_version_without_major_minor_patch() {
    assert_eq!(new_content("latest"), None);
    assert_eq!(new_content("0.1"), None);
    assert_eq!(new_content(""), None);
}

#[test]
fn returns_no_entries_for_an_unreadable_changelog() {
    let dir = TempDir::new().unwrap();
    assert!(parse_changelog(dir.path()).is_empty());
}

#[test]
fn parses_version_sections_until_the_next_heading() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("CHANGELOG.md");
    std::fs::write(
        &path,
        "# Changelog\n\n## [0.2.0] - today\n\n- new\n\n## Unreleased\n\n- skipped\n\n## 0.1.0\n- old\n",
    )
    .unwrap();
    let entries = parse_changelog(&path);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].minor, 2);
    assert_eq!(entries[0].content, "## [0.2.0] - today\n\n- new");
    assert_eq!(entries[1].content, "## 0.1.0\n- old");
}
