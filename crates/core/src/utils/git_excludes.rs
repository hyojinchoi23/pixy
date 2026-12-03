use std::path::{Path, PathBuf};

/// The file `core.excludesFile` names in the user's git configuration, or git's default
/// `<config dir>/git/ignore`. `~/.gitconfig` wins over `<config dir>/git/config`, as in git.
pub async fn global_git_excludes(home_dir: &Path, config_dir: &Path, cwd: &Path) -> PathBuf {
    let configs = [
        home_dir.join(".gitconfig"),
        config_dir.join("git").join("config"),
    ];
    for config in configs {
        let Ok(text) = tokio::fs::read_to_string(&config).await else {
            continue;
        };
        if let Some(path) = parse_excludes_file(&text) {
            return cwd.join(expand_tilde(&path, home_dir));
        }
    }
    config_dir.join("git").join("ignore")
}

pub fn parse_excludes_file(config: &str) -> Option<String> {
    let mut in_core = false;
    let mut found = None;
    for line in config.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('[') {
            let section = rest.split(']').next().unwrap_or("").trim();
            in_core = section.eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("excludesfile") {
            found = Some(config_value(value.trim()));
        }
    }
    found.filter(|value| !value.is_empty())
}

fn config_value(value: &str) -> String {
    let mut text = String::new();
    let mut quoted = false;
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    text.push(next);
                }
            }
            '#' | ';' if !quoted => break,
            _ => text.push(ch),
        }
    }
    text.trim_end().to_owned()
}

fn expand_tilde(path: &str, home_dir: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home_dir.join(rest),
        None if path == "~" => home_dir.to_path_buf(),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_core_section_and_ignores_comments() {
        let config = "[user]\n\texcludesfile = /wrong\n[Core]\n\tEXCLUDESFILE = ~/ignored # note\n[alias]\n\texcludesFile = /also-wrong\n";
        assert_eq!(parse_excludes_file(config).as_deref(), Some("~/ignored"));
        assert_eq!(
            parse_excludes_file("[core]\n\texcludesFile = \"/with space/ignore\"\n").as_deref(),
            Some("/with space/ignore")
        );
        assert_eq!(parse_excludes_file("[core]\n\teditor = vi\n"), None);
    }
}
