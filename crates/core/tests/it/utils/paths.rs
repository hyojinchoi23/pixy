use std::path::{Path, PathBuf};

use pixy_core::utils::{
    paths::{
        canonicalize_path, get_cwd_relative_path, get_path_comparison_key, is_local_path,
        is_path_within, normalize_path, normalize_windows_shell_path_text, paths_equal_on,
        resolve_path_in, resolve_path_in_on, shorten_home_path,
    },
    platform::HostPlatform,
};
use tempfile::TempDir;

const WIN: HostPlatform = HostPlatform::Win32;
const LINUX: HostPlatform = HostPlatform::Linux;

#[test]
fn treats_drive_letters_and_path_components_case_insensitively_on_windows() {
    let cwd = "C:\\";
    assert_eq!(
        get_path_comparison_key(WIN, "c:\\Users\\me\\.agents\\skills", cwd),
        get_path_comparison_key(WIN, "C:\\Users\\Me\\.agents\\skills", cwd)
    );
    assert!(paths_equal_on(WIN, "c:\\Users\\me", "C:/Users/Me/", cwd));
    assert!(!paths_equal_on(WIN, "C:\\Users\\me", "D:\\Users\\me", cwd));
    assert!(is_path_within(
        WIN,
        "C:\\Users\\Me",
        "c:\\users\\me\\project",
        cwd
    ));
    assert!(!is_path_within(WIN, "C:\\Users\\Me", "C:\\Users\\Me2", cwd));
    assert!(is_path_within(WIN, "C:\\", "c:\\Users", cwd));
    assert!(is_path_within(
        WIN,
        "\\\\server\\share",
        "\\\\SERVER\\Share\\folder",
        cwd
    ));
}

#[test]
fn keeps_casing_on_case_sensitive_platforms() {
    assert!(!paths_equal_on(LINUX, "/home/me", "/home/Me", "/"));
    assert!(!is_path_within(LINUX, "/home/me", "/home/Me/project", "/"));
}

#[test]
fn is_path_within_matches_whole_path_segments() {
    assert!(is_path_within(LINUX, "/home/me", "/home/me", "/"));
    assert!(is_path_within(LINUX, "/home/me", "/home/me/project", "/"));
    assert!(is_path_within(LINUX, "/home/me/", "/home/me/project", "/"));
    assert!(!is_path_within(LINUX, "/home/me", "/home/me2", "/"));
    assert!(is_path_within(LINUX, "/", "/home", "/"));
}

#[test]
fn shorten_home_path_replaces_only_a_leading_home_directory() {
    let shorten = |path: &str, home: &str| shorten_home_path(LINUX, path, home, "/");
    assert_eq!(shorten("/home/me", "/home/me"), "~");
    assert_eq!(shorten("/home/me/project", "/home/me"), "~/project");
    assert_eq!(
        shorten("/home/me2/project", "/home/me"),
        "/home/me2/project"
    );
    assert_eq!(shorten("/home/Me/project", "/home/me"), "/home/Me/project");
    assert_eq!(shorten("/etc/passwd", "/"), "~/etc/passwd");
    assert_eq!(shorten("home/me/project", "/home/me"), "home/me/project");
    assert_eq!(shorten("/home/me/project", ""), "/home/me/project");
}

#[test]
fn shorten_home_path_ignores_casing_and_keeps_separators_on_windows() {
    assert_eq!(
        shorten_home_path(WIN, "c:\\users\\me\\project", "C:\\Users\\Me", "C:\\"),
        "~\\project"
    );
    assert_eq!(
        shorten_home_path(
            WIN,
            "\\\\server\\share\\folder",
            "\\\\server\\share",
            "C:\\"
        ),
        "~\\folder"
    );
}

#[test]
fn returns_the_real_path_for_a_regular_file() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("file.txt");
    std::fs::write(&file, "hello").unwrap();
    let real = std::fs::canonicalize(&file).unwrap();
    let real = match real.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if cfg!(windows) => std::path::PathBuf::from(plain),
        _ => real,
    };
    assert_eq!(canonicalize_path(&file), real);
}

#[cfg(unix)]
#[test]
fn resolves_symlinks_to_their_targets() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target.txt");
    let link = dir.path().join("link.txt");
    std::fs::write(&target, "hello").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        canonicalize_path(&link),
        std::fs::canonicalize(&target).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn resolves_directory_symlinks() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target-dir");
    let link = dir.path().join("link-dir");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        canonicalize_path(&link),
        std::fs::canonicalize(&target).unwrap()
    );
}

#[test]
fn falls_back_to_the_raw_path_when_the_target_does_not_exist() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no-such-file");
    assert_eq!(canonicalize_path(&missing), missing);
}

#[cfg(unix)]
#[test]
fn falls_back_to_the_raw_path_for_a_dangling_symlink() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target.txt");
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(canonicalize_path(&link), link);
}

fn home() -> PathBuf {
    tempfile::env::temp_dir().join("pi-paths-home")
}

fn cwd() -> PathBuf {
    tempfile::env::temp_dir().join("pi-paths-cwd")
}

#[test]
fn keeps_cwd_relative_names_that_start_with_dots() {
    let cwd = cwd();
    let path = cwd.join("..config").join("AGENTS.md");
    assert_eq!(
        get_cwd_relative_path(&path, &cwd, &home()),
        Some(
            Path::new("..config")
                .join("AGENTS.md")
                .to_string_lossy()
                .into_owned()
        )
    );
}

#[test]
fn rejects_parent_directory_traversals() {
    let cwd = cwd();
    assert_eq!(
        get_cwd_relative_path(&cwd.join("..").join("AGENTS.md"), &cwd, &home()),
        None
    );
}

#[test]
fn expands_only_home_tilde_shortcuts() {
    let (home, cwd) = (home(), cwd());
    assert_eq!(
        normalize_path(Path::new("~"), Some(&home), None).unwrap(),
        home
    );
    assert_eq!(
        normalize_path(Path::new("~/file.txt"), Some(&home), None).unwrap(),
        home.join("file.txt")
    );
    assert_eq!(
        resolve_path_in(Path::new("~draft.md"), &cwd, &home).unwrap(),
        cwd.join("~draft.md")
    );
    assert_eq!(
        normalize_path(Path::new("~draft.md"), Some(&home), None).unwrap(),
        Path::new("~draft.md")
    );
}

#[test]
fn resolves_relative_paths_against_the_base_directory() {
    let (home, cwd) = (home(), cwd());
    assert_eq!(
        resolve_path_in(Path::new("subdir/file.txt"), &cwd, &home).unwrap(),
        cwd.join("subdir/file.txt")
    );
    let base_url = url::Url::from_directory_path(&cwd).unwrap();
    assert_eq!(
        resolve_path_in(
            Path::new("subdir/file.txt"),
            Path::new(base_url.as_str()),
            &home
        )
        .unwrap(),
        cwd.join("subdir/file.txt")
    );
}

#[test]
fn accepts_file_urls() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("file with spaces.txt");
    let file_url = url::Url::from_file_path(&file).unwrap();
    assert_eq!(
        resolve_path_in(
            Path::new(file_url.as_str()),
            &dir.path().join("base"),
            &home()
        )
        .unwrap(),
        file
    );
}

#[test]
fn throws_for_invalid_file_urls() {
    assert!(resolve_path_in(Path::new("file:///%E0%A4%A"), &cwd(), &home()).is_err());
}

#[test]
fn does_not_treat_windows_file_url_pathname_strings_as_native_paths() {
    let url = url::Url::parse("file:///C:/dir/SKILL.md").unwrap();
    let pathname = url.path();
    assert!(
        pathname.as_bytes()[1].is_ascii_alphabetic() && pathname.as_bytes()[2] == b':',
        "{pathname}"
    );
    let base = Path::new("E:\\project");
    assert_eq!(
        resolve_path_in_on(Path::new(pathname), base, &home(), true).unwrap(),
        pixy_core::utils::paths::normalize_components(&base.join(pathname))
    );
}

#[cfg(unix)]
#[test]
fn preserves_posix_absolute_paths_with_literal_percent_sequences() {
    let dir = TempDir::new().unwrap();
    for name in ["report%2026.md", "foo%2Fbar", "malformed%A.md"] {
        let file = dir.path().join(name);
        assert_eq!(
            resolve_path_in(&file, &dir.path().join("base"), &home()).unwrap(),
            file
        );
    }
}

#[test]
fn converts_git_bash_msys_cygwin_and_wsl_drive_paths() {
    assert_eq!(
        normalize_windows_shell_path_text("/c/Users/example/project"),
        "C:\\Users\\example\\project"
    );
    assert_eq!(
        normalize_windows_shell_path_text("/cygdrive/d/work"),
        "D:\\work"
    );
    assert_eq!(
        normalize_windows_shell_path_text("/mnt/e/source"),
        "E:\\source"
    );
    assert_eq!(normalize_windows_shell_path_text("/c"), "C:\\");
}

#[test]
fn leaves_other_path_forms_unchanged() {
    for path in [
        "C:/Users/example",
        "C:\\Users\\example",
        "//server/share/file",
        "/c/Users\\example",
        "relative/file",
        "/tmp/file",
    ] {
        assert_eq!(normalize_windows_shell_path_text(path), path);
    }
}

#[test]
fn is_local_path_classifies_sources() {
    assert!(is_local_path("my-package"));
    assert!(is_local_path("./foo"));
    assert!(is_local_path("file:///tmp/foo"));
    assert!(!is_local_path("npm:package"));
    assert!(!is_local_path("git://repo"));
    assert!(!is_local_path("https://example.com"));
}

#[test]
fn strip_verbatim_prefix_converts_extended_length_paths() {
    use pixy_core::utils::paths::strip_verbatim_prefix;
    assert_eq!(
        strip_verbatim_prefix(Path::new(r"\\?\C:\Users\dev\project")),
        Path::new(r"C:\Users\dev\project")
    );
    assert_eq!(
        strip_verbatim_prefix(Path::new(r"\\?\UNC\host\share\dir")),
        Path::new(r"\\host\share\dir")
    );
    assert_eq!(
        strip_verbatim_prefix(Path::new(r"\\?\Volume{1234}\dir")),
        Path::new(r"\\?\Volume{1234}\dir")
    );
    assert_eq!(
        strip_verbatim_prefix(Path::new(r"C:\plain")),
        Path::new(r"C:\plain")
    );
}

#[test]
fn preserves_verbatim_prefix_on_drive_relative_paths() {
    use pixy_core::utils::paths::strip_verbatim_prefix;
    for text in [r"\\?\C:", r"\\?\C:foo"] {
        let path = Path::new(text);
        assert_eq!(strip_verbatim_prefix(path), path);
    }
}

#[test]
fn normalizes_forward_slashes_before_stripping_the_verbatim_prefix() {
    use pixy_core::utils::paths::plugin_path_text;
    assert_eq!(plugin_path_text("//?/C:/x", true), r"C:\x");
    assert_eq!(
        plugin_path_text("//?/UNC/server/share/x", true),
        r"\\server\share\x"
    );
    assert_eq!(plugin_path_text("//?/C:/x", false), "//?/C:/x");
}

#[test]
fn plugin_path_text_accepts_forward_slashes_on_windows_only() {
    use pixy_core::utils::paths::plugin_path_text;
    assert_eq!(
        plugin_path_text(r"\\?\C:\work/src/index.ts", true),
        r"C:\work\src\index.ts"
    );
    assert_eq!(plugin_path_text("src/index.ts", true), r"src\index.ts");
    assert_eq!(plugin_path_text("src/index.ts", false), "src/index.ts");
}
