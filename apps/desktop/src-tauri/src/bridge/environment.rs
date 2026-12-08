use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use super::error::{BridgeError, ErrorKind};

#[derive(Clone, Debug, Default)]
pub struct Environment {
    vars: Vec<(OsString, OsString)>,
}

impl Environment {
    pub fn new<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        Self {
            vars: vars
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        }
    }

    #[allow(clippy::disallowed_methods)]
    pub fn of_process() -> Self {
        Self::new(std::env::vars_os())
    }

    pub fn get(&self, name: &str) -> Option<&OsStr> {
        self.lookup(name, cfg!(windows))
    }

    fn lookup(&self, name: &str, case_insensitive: bool) -> Option<&OsStr> {
        self.vars
            .iter()
            .rev()
            .find(|(key, _)| {
                if case_insensitive {
                    key.to_str()
                        .is_some_and(|key| key.to_uppercase() == name.to_uppercase())
                } else {
                    key == name
                }
            })
            .map(|(_, value)| value.as_os_str())
            .filter(|value| !value.is_empty())
    }

    pub fn home(&self) -> Option<PathBuf> {
        self.get("HOME")
            .or_else(|| self.get("USERPROFILE"))
            .map(PathBuf::from)
    }

    pub fn agent_dir(&self) -> Result<PathBuf, BridgeError> {
        let home = self.home();
        let dir = match self.get("PIXY_CODING_AGENT_DIR") {
            Some(dir) => expand_home(dir, home.as_deref()),
            None => home
                .map(|home| home.join(".pixy").join("agent"))
                .ok_or_else(no_home),
        }?;
        Ok(std::path::absolute(dir)?)
    }

    pub fn path_dirs(&self) -> Vec<PathBuf> {
        self.get("PATH")
            .or_else(|| self.get("Path"))
            .map(|path| std::env::split_paths(path).collect())
            .unwrap_or_default()
    }
}

fn expand_home(dir: &OsStr, home: Option<&Path>) -> Result<PathBuf, BridgeError> {
    let path = Path::new(dir);
    let relative = path.strip_prefix("~").ok();

    #[cfg(unix)]
    let relative = relative.or_else(|| {
        use std::os::unix::ffi::OsStrExt;

        dir.as_bytes()
            .strip_prefix(b"~\\")
            .map(|rest| Path::new(OsStr::from_bytes(rest)))
    });

    match relative {
        Some(rest) => {
            let home = home.ok_or_else(no_home)?;
            Ok(if rest.as_os_str().is_empty() {
                home.to_path_buf()
            } else {
                home.join(rest)
            })
        }
        None => Ok(path.to_path_buf()),
    }
}

fn no_home() -> BridgeError {
    BridgeError::new(
        ErrorKind::Io,
        "The home directory is unknown, so set PIXY_CODING_AGENT_DIR.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_dir(vars: &[(&str, &str)]) -> PathBuf {
        Environment::new(vars.iter().copied()).agent_dir().unwrap()
    }

    #[test]
    fn defaults_to_pixy_agent_under_home() {
        let expected = std::path::absolute("/home/me/.pixy/agent").unwrap();
        assert_eq!(agent_dir(&[("HOME", "/home/me")]), expected);
        assert_eq!(
            agent_dir(&[("HOME", "/home/me"), ("PIXY_CODING_AGENT_DIR", "")]),
            expected
        );
    }

    #[test]
    fn expands_a_leading_tilde() {
        let home = ("HOME", "/home/me");
        let home_path = std::path::absolute(home.1).unwrap();
        assert_eq!(
            agent_dir(&[home, ("PIXY_CODING_AGENT_DIR", "~/agents/a")]),
            home_path.join("agents").join("a")
        );
        assert_eq!(
            agent_dir(&[home, ("PIXY_CODING_AGENT_DIR", "~")]),
            home_path
        );
        assert_eq!(
            agent_dir(&[home, ("PIXY_CODING_AGENT_DIR", "/srv/agent")]),
            std::path::absolute("/srv/agent").unwrap()
        );
        assert_eq!(
            agent_dir(&[home, ("PIXY_CODING_AGENT_DIR", "~other/agent")]),
            std::path::absolute("~other/agent").unwrap()
        );
    }

    #[test]
    fn needs_a_home_without_an_explicit_dir() {
        let error = Environment::default().agent_dir().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Io);
    }

    #[test]
    fn makes_a_relative_agent_directory_absolute_against_the_app_directory() {
        let dir = Path::new("agent-data").join("desktop");
        let vars = Environment::new([("PIXY_CODING_AGENT_DIR", dir.as_os_str())]);
        assert_eq!(
            vars.agent_dir().unwrap(),
            std::path::absolute(".").unwrap().join(dir)
        );
    }
    #[test]
    fn uses_case_insensitive_names_for_windows() {
        let vars = Environment::new([("Pixy_Desktop_Pixy", "override")]);
        assert_eq!(
            vars.lookup("PIXY_DESKTOP_PIXY", true),
            Some(OsStr::new("override"))
        );
        assert_eq!(vars.lookup("PIXY_DESKTOP_PIXY", false), None);
        assert_eq!(
            vars.get("PIXY_DESKTOP_PIXY"),
            if cfg!(windows) {
                Some(OsStr::new("override"))
            } else {
                None
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn keeps_all_path_entries_when_one_is_not_utf8() {
        use std::os::unix::ffi::OsStringExt;

        let non_utf8 = OsString::from_vec(b"/bin/pixy-\xff".to_vec());
        let paths = [
            OsString::from("/usr/bin"),
            non_utf8,
            OsString::from("/opt/bin"),
        ];
        let value = std::env::join_paths(&paths).unwrap();
        let vars = Environment::new([("PATH", value)]);
        assert_eq!(vars.path_dirs(), paths.map(PathBuf::from));
    }

    #[cfg(unix)]
    #[test]
    fn expands_a_home_relative_agent_dir_with_non_utf8_bytes() {
        use std::os::unix::ffi::OsStringExt;

        let vars = Environment::new([
            ("HOME", OsString::from("/home/me")),
            (
                "PIXY_CODING_AGENT_DIR",
                OsString::from_vec(b"~/agent-\xff".to_vec()),
            ),
        ]);
        assert_eq!(
            vars.agent_dir().unwrap(),
            PathBuf::from(OsString::from_vec(b"/home/me/agent-\xff".to_vec()))
        );
    }
}
