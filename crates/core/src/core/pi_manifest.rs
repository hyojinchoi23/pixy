use std::{fs, path::Path};

use serde_json::Value;

use crate::utils::text::strip_bom;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PiManifest {
    pub extensions: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub prompts: Option<Vec<String>>,
    pub themes: Option<Vec<String>>,
    pub changelog_path: Option<String>,
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    value?
        .as_array()?
        .iter()
        .map(|entry| entry.as_str().map(str::to_owned))
        .collect()
}

pub fn read_pi_manifest(package_json_path: &Path) -> Option<PiManifest> {
    let text = fs::read(package_json_path).ok()?;
    let text = String::from_utf8_lossy(&text);
    let package: Value = serde_json::from_str(strip_bom(&text)).ok()?;
    let pi = package.as_object()?.get("pi")?.as_object()?;
    Some(PiManifest {
        extensions: string_list(pi.get("extensions")),
        skills: string_list(pi.get("skills")),
        prompts: string_list(pi.get("prompts")),
        themes: string_list(pi.get("themes")),
        changelog_path: pi
            .get("changelogPath")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}
