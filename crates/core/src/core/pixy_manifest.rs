use std::{fs, path::Path};

use pixy_identity::EXTENSION_PACKAGE_MANIFEST;
use serde_json::Value;

use crate::utils::text::strip_bom;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PixyManifest {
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

pub fn read_pixy_manifest(package_json_path: &Path) -> Option<PixyManifest> {
    let text = fs::read(package_json_path).ok()?;
    let text = String::from_utf8_lossy(&text);
    let package: Value = serde_json::from_str(strip_bom(&text)).ok()?;
    let manifest = package.get(EXTENSION_PACKAGE_MANIFEST)?.as_object()?;
    Some(PixyManifest {
        extensions: string_list(manifest.get("extensions")),
        skills: string_list(manifest.get("skills")),
        prompts: string_list(manifest.get("prompts")),
        themes: string_list(manifest.get("themes")),
        changelog_path: manifest
            .get("changelogPath")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}
