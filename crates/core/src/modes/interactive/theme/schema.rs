use serde_json::{Map, Value};

use super::THEME_TOKENS;

const ROOT_KEYS: [&str; 6] = ["$schema", "name", "appearance", "vars", "colors", "export"];
const EXPORT_KEYS: [&str; 3] = ["pageBg", "cardBg", "infoBg"];

fn check_color_value(path: &str, value: &Value, errors: &mut Vec<String>) {
    match value {
        Value::String(_) => {}
        Value::Number(number) => match number.as_i64() {
            Some(integer) if (0..=255).contains(&integer) => {}
            Some(integer) if integer < 0 => {
                errors.push(format!("  - {path}: must be >= 0"));
            }
            Some(_) => errors.push(format!("  - {path}: must be <= 255")),
            None => errors.push(format!("  - {path}: must be integer")),
        },
        _ => errors.push(format!("  - {path}: must match a union member")),
    }
}

fn check_extra_keys(
    path: &str,
    object: &Map<String, Value>,
    allowed: impl Fn(&str) -> bool,
    errors: &mut Vec<String>,
) {
    for key in object.keys() {
        if !allowed(key) {
            errors.push(format!(
                "  - {path}/{key}: must NOT have additional properties"
            ));
        }
    }
}

/// Validates one theme document and returns the message the original raises when it is not valid.
pub fn validate_theme_json(label: &str, json: &Value) -> Result<(), String> {
    if let Some(name) = json
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| name.contains('/'))
    {
        return Err(format!(
            "Invalid theme name \"{name}\": theme names cannot contain \"/\" because it is reserved for automatic light/dark theme settings."
        ));
    }
    let mut missing_colors: Vec<&str> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    match json.as_object() {
        None => errors.push("  - /: must be object".to_owned()),
        Some(root) => {
            check_extra_keys("", root, |key| ROOT_KEYS.contains(&key), &mut errors);
            match root.get("name") {
                Some(Value::String(name)) if !name.is_empty() => {}
                Some(Value::String(_)) => {
                    errors.push("  - /name: must match pattern \"^[^/]+$\"".to_owned());
                }
                Some(_) => errors.push("  - /name: must be string".to_owned()),
                None => errors.push("  - /: must have required property 'name'".to_owned()),
            }
            if let Some(schema) = root.get("$schema")
                && !schema.is_string()
            {
                errors.push("  - /$schema: must be string".to_owned());
            }
            if let Some(appearance) = root.get("appearance")
                && !matches!(appearance.as_str(), Some("dark" | "light"))
            {
                errors.push("  - /appearance: must match a union member".to_owned());
            }
            if let Some(vars) = root.get("vars") {
                match vars.as_object() {
                    Some(vars) => {
                        for (name, value) in vars {
                            check_color_value(&format!("/vars/{name}"), value, &mut errors);
                        }
                    }
                    None => errors.push("  - /vars: must be object".to_owned()),
                }
            }
            match root.get("colors").map(|colors| colors.as_object()) {
                Some(Some(colors)) => {
                    check_extra_keys(
                        "/colors",
                        colors,
                        |key| THEME_TOKENS.iter().any(|token| token.name == key),
                        &mut errors,
                    );
                    for token in THEME_TOKENS {
                        match colors.get(token.name) {
                            Some(value) => {
                                check_color_value(
                                    &format!("/colors/{}", token.name),
                                    value,
                                    &mut errors,
                                );
                            }
                            None if token.fallback.is_none() => missing_colors.push(token.name),
                            None => {}
                        }
                    }
                }
                Some(None) => errors.push("  - /colors: must be object".to_owned()),
                None => errors.push("  - /: must have required property 'colors'".to_owned()),
            }
            if let Some(export) = root.get("export") {
                match export.as_object() {
                    Some(export) => {
                        check_extra_keys(
                            "/export",
                            export,
                            |key| EXPORT_KEYS.contains(&key),
                            &mut errors,
                        );
                        for (key, value) in export {
                            if EXPORT_KEYS.contains(&key.as_str()) {
                                check_color_value(&format!("/export/{key}"), value, &mut errors);
                            }
                        }
                    }
                    None => errors.push("  - /export: must be object".to_owned()),
                }
            }
        }
    }
    if missing_colors.is_empty() && errors.is_empty() {
        return Ok(());
    }
    let mut message = format!("Invalid theme \"{label}\":\n");
    if !missing_colors.is_empty() {
        missing_colors.sort_unstable();
        message.push_str("\nMissing required color tokens:\n");
        message.push_str(
            &missing_colors
                .iter()
                .map(|color| format!("  - {color}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        message.push_str("\n\nPlease add these colors to your theme's \"colors\" object.");
        message.push_str("\nSee the built-in themes (dark.json, light.json) for reference values.");
    }
    if !errors.is_empty() {
        message.push_str(&format!("\n\nOther errors:\n{}", errors.join("\n")));
    }
    Err(message)
}
