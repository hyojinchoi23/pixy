use std::path::{Path, PathBuf};

use pixy_core::core::tools::path_utils::{expand_path, resolve_read_path, resolve_to_cwd};
use tempfile::TempDir;

const HOME: &str = "/home/user";

fn home() -> &'static Path {
    Path::new(HOME)
}

#[test]
fn expands_tilde_to_the_home_directory() {
    let result = expand_path("~", home()).unwrap();
    assert!(!result.contains('~'));
    assert_eq!(result, HOME);
}

#[test]
fn expands_tilde_slash_paths_to_the_home_directory() {
    let result = expand_path("~/Documents/file.txt", home()).unwrap();
    assert!(!result.contains("~/"));
    let expected = if cfg!(windows) {
        "\\home\\user\\Documents\\file.txt"
    } else {
        "/home/user/Documents/file.txt"
    };
    assert_eq!(result, expected);
}

#[test]
fn keeps_tilde_prefixed_filenames_literal() {
    assert_eq!(expand_path("~draft.md", home()).unwrap(), "~draft.md");
    assert_eq!(expand_path("@~draft.md", home()).unwrap(), "~draft.md");
}

#[test]
fn normalizes_unicode_spaces() {
    assert_eq!(
        expand_path("file\u{00a0}name.txt", home()).unwrap(),
        "file name.txt"
    );
}

#[test]
fn resolves_absolute_paths_as_is() {
    let base = TempDir::new().unwrap();
    let absolute = base.path().join("absolute").join("path").join("file.txt");
    let cwd = base.path().join("some").join("cwd");
    assert_eq!(
        resolve_to_cwd(&absolute.to_string_lossy(), &cwd, home()).unwrap(),
        absolute
    );
}

#[test]
fn resolves_relative_paths_against_cwd() {
    let base = TempDir::new().unwrap();
    let cwd = base.path().join("some").join("cwd");
    assert_eq!(
        resolve_to_cwd("relative/file.txt", &cwd, home()).unwrap(),
        cwd.join("relative").join("file.txt")
    );
}

#[test]
fn resolves_tilde_prefixed_filenames_against_cwd() {
    let base = TempDir::new().unwrap();
    let cwd = base.path().join("pi-path-utils-cwd");
    let expected = cwd.join("~draft.md");
    assert_eq!(resolve_to_cwd("~draft.md", &cwd, home()).unwrap(), expected);
    assert_eq!(
        resolve_to_cwd("@~draft.md", &cwd, home()).unwrap(),
        expected
    );
}

fn write_named(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, "content").unwrap();
    path
}

#[test]
fn resolves_an_existing_file_path() {
    let dir = TempDir::new().unwrap();
    write_named(dir.path(), "test-file.txt");
    assert_eq!(
        resolve_read_path("test-file.txt", dir.path(), home()).unwrap(),
        dir.path().join("test-file.txt")
    );
}

#[test]
fn handles_nfc_versus_nfd_unicode_normalization() {
    let dir = TempDir::new().unwrap();
    let nfd_name = "file\u{0065}\u{0301}.txt";
    let nfc_name = "file\u{00e9}.txt";
    assert_ne!(nfd_name, nfc_name);
    write_named(dir.path(), nfd_name);

    let result = resolve_read_path(nfc_name, dir.path(), home()).unwrap();
    assert!(result.starts_with(dir.path()));
    let name = result.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("file") && name.ends_with(".txt") && name.len() > "file.txt".len());
}

#[test]
fn handles_curly_quotes_versus_straight_quotes() {
    let dir = TempDir::new().unwrap();
    let curly = "Capture d\u{2019}cran.txt";
    let straight = "Capture d'cran.txt";
    assert_ne!(curly, straight);
    write_named(dir.path(), curly);

    assert_eq!(
        resolve_read_path(straight, dir.path(), home()).unwrap(),
        dir.path().join(curly)
    );
}

#[test]
fn handles_combined_nfc_and_curly_quote() {
    let dir = TempDir::new().unwrap();
    let curly = "Capture d\u{2019}\u{00e9}cran.txt";
    let straight = "Capture d'\u{00e9}cran.txt";
    assert_ne!(curly, straight);
    write_named(dir.path(), curly);

    assert_eq!(
        resolve_read_path(straight, dir.path(), home()).unwrap(),
        dir.path().join(curly)
    );
}

#[test]
fn handles_the_macos_screenshot_am_pm_variant_with_a_narrow_no_break_space() {
    let dir = TempDir::new().unwrap();
    let macos = "Screenshot 2024-01-01 at 10.00.00\u{202f}AM.png";
    let user = "Screenshot 2024-01-01 at 10.00.00 AM.png";
    write_named(dir.path(), macos);

    assert_eq!(
        resolve_read_path(user, dir.path(), home()).unwrap(),
        dir.path().join(macos)
    );
}

#[test]
fn handles_the_macos_screenshot_lowercase_am_pm_variant() {
    let dir = TempDir::new().unwrap();
    let macos = "Screenshot 2024-01-01 at 10.00.00\u{202f}am.png";
    let user = "Screenshot 2024-01-01 at 10.00.00 am.png";
    write_named(dir.path(), macos);

    assert_eq!(
        resolve_read_path(user, dir.path(), home()).unwrap(),
        dir.path().join(macos)
    );
}
