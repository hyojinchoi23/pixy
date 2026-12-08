use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use pixy_identity::product_env::resolve_agent_dir;

fn home() -> &'static Path {
    Path::new(if cfg!(windows) {
        r"C:\home\me"
    } else {
        "/home/me"
    })
}

fn base() -> &'static Path {
    Path::new(if cfg!(windows) { r"D:\app" } else { "/app" })
}

fn resolve(value: &str) -> PathBuf {
    resolve_agent_dir(Some(OsStr::new(value)), Some(home()), Some(base())).unwrap()
}

#[test]
fn defaults_to_the_agent_directory_under_home() {
    for value in [None, Some(OsStr::new(""))] {
        assert_eq!(
            resolve_agent_dir(value, Some(home()), Some(base())).unwrap(),
            home().join(".pixy").join("agent")
        );
    }
}

#[test]
fn expands_only_the_current_users_tilde() {
    assert_eq!(resolve("~"), home());
    assert_eq!(resolve("~/agents/a"), home().join("agents").join("a"));
    assert_eq!(resolve("~/first/../agent"), home().join("agent"));
    assert_eq!(resolve(r"~\agent"), home().join("agent"));
    assert_eq!(resolve("~other/agent"), base().join("~other").join("agent"));
}

#[test]
fn needs_a_home_for_the_default_and_tilde_paths() {
    for value in [None, Some(OsStr::new("")), Some(OsStr::new("~/agent"))] {
        assert_eq!(
            resolve_agent_dir(value, None, Some(base()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}

#[test]
fn uses_the_supplied_base_for_relative_paths() {
    let value = OsStr::new("agent-data/desktop");
    assert_eq!(
        resolve_agent_dir(Some(value), None, Some(base())).unwrap(),
        base().join(value)
    );
    assert_eq!(
        resolve_agent_dir(Some(value), None, None).unwrap(),
        Path::new(value)
    );
    let absolute = base().join(value);
    assert_eq!(
        resolve_agent_dir(Some(absolute.as_os_str()), None, Some(home())).unwrap(),
        absolute
    );
}

#[test]
fn decodes_an_absolute_file_url() {
    let (url, expected) = if cfg!(windows) {
        ("file://localhost/C:/data/agent%20dir", r"C:\data\agent dir")
    } else {
        ("file://localhost/data/agent%20dir", "/data/agent dir")
    };
    assert_eq!(resolve(url), Path::new(expected));
    for url in ["file:///C:/a%2Fb", "file:///C:/a%GG", "file:///C:/a%FF"] {
        assert_eq!(
            resolve_agent_dir(Some(OsStr::new(url)), None, Some(base()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}

#[test]
fn handles_explicit_platform_path_forms() {
    if cfg!(windows) {
        let expected = Path::new(r"C:\data\agent dir");
        assert_eq!(resolve("/c/data/agent dir"), expected);
        assert_eq!(resolve("/mnt/c/data/agent dir"), expected);
        assert_eq!(resolve("/cygdrive/c/data/agent dir"), expected);
        assert_eq!(resolve("file:///C:/data/agent%20dir"), expected);
        assert_eq!(
            resolve("file://server/share/agent%20dir"),
            Path::new(r"\\server\share\agent dir")
        );
    } else {
        assert_eq!(resolve("/c/data/agent dir"), Path::new("/c/data/agent dir"));
        assert!(
            resolve_agent_dir(Some(OsStr::new("file://server/share/agent")), None, None).is_err()
        );
    }
}

#[cfg(unix)]
#[test]
fn expands_a_home_relative_agent_dir_with_non_utf8_bytes() {
    use std::os::unix::ffi::OsStrExt;

    let value = OsStr::from_bytes(b"~/agent-\xff");
    assert_eq!(
        resolve_agent_dir(Some(value), Some(home()), Some(base())).unwrap(),
        home().join(OsStr::from_bytes(b"agent-\xff"))
    );
}
