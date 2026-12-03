use std::{
    fs,
    path::{Path, PathBuf},
};

use regex::{Captures, Regex};

use crate::utils::{
    frontmatter::parse_frontmatter, paths::PathInputOptions, text::is_js_whitespace,
};

use super::{
    diagnostics::ResourceDiagnostic,
    resource_support::{frontmatter_string, read_dir_entries, resolve_path},
    session_environment::SessionEnvironment,
    source_info::{SourceInfo, SourceScope, SyntheticSourceOptions, create_synthetic_source_info},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptTemplate {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub content: String,
    pub source_info: SourceInfo,
    pub file_path: PathBuf,
}

pub fn parse_command_args(args_string: &str) -> Vec<String> {
    let chars: Vec<char> = args_string.chars().collect();
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_quote: Option<char> = None;
    let mut quote_start = 0;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(quote) = in_quote {
            if ch == '\\' && chars.get(index + 1) == Some(&quote) {
                current.push(quote);
                index += 1;
            } else if ch == quote {
                in_quote = None;
            } else {
                current.push(ch);
            }
        } else if (ch == '"' || ch == '\'') && !has_token {
            in_quote = Some(ch);
            quote_start = index;
            has_token = true;
        } else if is_js_whitespace(ch) {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }

        if in_quote.is_some() && index == chars.len() - 1 {
            in_quote = None;
            current = chars[quote_start].to_string();
            index = quote_start;
        }
        index += 1;
    }
    if has_token {
        args.push(current);
    }
    args
}

fn substitution_pattern() -> Regex {
    // INFALLIBLE: the pattern is a fixed valid regex
    Regex::new(
        r"\$\{([0-9]+|ARGUMENTS|@):-([^}]*)\}|\$\{@:([0-9]+)(?::([0-9]+))?\}|\$(ARGUMENTS|@|[0-9]+)",
    )
    .expect("fixed regex")
}

fn parse_index(digits: &str) -> usize {
    digits.parse().unwrap_or(usize::MAX)
}

pub fn substitute_args(content: &str, args: &[String]) -> String {
    let all_args = args.join(" ");
    substitution_pattern()
        .replace_all(content, |captures: &Captures<'_>| {
            if let Some(target) = captures.get(1) {
                let default = captures.get(2).map_or("", |value| value.as_str());
                let value = match target.as_str() {
                    "@" | "ARGUMENTS" => Some(all_args.as_str()),
                    digits => parse_index(digits)
                        .checked_sub(1)
                        .and_then(|index| args.get(index))
                        .map(String::as_str),
                };
                return match value {
                    Some(value) if !value.is_empty() => value.to_owned(),
                    _ => default.to_owned(),
                };
            }
            if let Some(start) = captures.get(3) {
                let start = parse_index(start.as_str()).saturating_sub(1);
                let rest = args.get(start.min(args.len())..).unwrap_or_default();
                return match captures.get(4) {
                    Some(length) => {
                        let length = parse_index(length.as_str());
                        rest.iter()
                            .take(length)
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                    None => rest.join(" "),
                };
            }
            let simple = captures.get(5).map_or("", |value| value.as_str());
            if simple == "ARGUMENTS" || simple == "@" {
                return all_args.clone();
            }
            parse_index(simple)
                .checked_sub(1)
                .and_then(|index| args.get(index))
                .cloned()
                .unwrap_or_default()
        })
        .into_owned()
}

fn load_template_from_file(
    file_path: &Path,
    source_info: SourceInfo,
) -> (Option<PromptTemplate>, Vec<ResourceDiagnostic>) {
    let mut diagnostics = Vec::new();
    let raw = match fs::read(file_path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            diagnostics.push(ResourceDiagnostic::warning(error.to_string(), file_path));
            return (None, diagnostics);
        }
    };
    let frontmatter = match parse_frontmatter(&raw) {
        Ok(frontmatter) => frontmatter,
        Err(message) => {
            diagnostics.push(ResourceDiagnostic::warning(message.to_string(), file_path));
            return (None, diagnostics);
        }
    };
    let name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = name.strip_suffix(".md").unwrap_or(&name).to_owned();

    let mut description = frontmatter_string(&frontmatter.frontmatter, "description")
        .unwrap_or("")
        .to_owned();
    if description.is_empty()
        && let Some(first) = frontmatter
            .body
            .split('\n')
            .find(|line| !line.chars().all(is_js_whitespace))
    {
        let units: Vec<u16> = first.encode_utf16().collect();
        description = String::from_utf16_lossy(&units[..units.len().min(60)]);
        if units.len() > 60 {
            description.push_str("...");
        }
    }
    let argument_hint = frontmatter_string(&frontmatter.frontmatter, "argument-hint")
        .filter(|hint| !hint.is_empty())
        .map(str::to_owned);
    (
        Some(PromptTemplate {
            name,
            description,
            argument_hint,
            content: frontmatter.body,
            source_info,
            file_path: file_path.to_owned(),
        }),
        diagnostics,
    )
}

#[derive(Clone, Debug, Default)]
pub struct LoadPromptTemplatesResult {
    pub templates: Vec<PromptTemplate>,
    pub diagnostics: Vec<ResourceDiagnostic>,
}

fn load_templates_from_dir(
    dir: &Path,
    source_info: &dyn Fn(&Path) -> SourceInfo,
) -> LoadPromptTemplatesResult {
    let mut result = LoadPromptTemplatesResult::default();
    if !dir.exists() {
        return result;
    }
    for entry in read_dir_entries(dir) {
        if entry.is_file && entry.name.ends_with(".md") {
            let (template, diagnostics) =
                load_template_from_file(&entry.path, source_info(&entry.path));
            result.templates.extend(template);
            result.diagnostics.extend(diagnostics);
        }
    }
    result
}

#[derive(Clone, Debug)]
pub struct LoadPromptTemplatesOptions {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub prompt_paths: Vec<String>,
    pub include_defaults: bool,
}

fn is_under_path(target: &Path, root: &Path) -> bool {
    target == root || target.starts_with(root)
}

pub fn load_prompt_templates(
    environment: &SessionEnvironment,
    options: &LoadPromptTemplatesOptions,
) -> LoadPromptTemplatesResult {
    let resolved_cwd = resolve_path(
        environment,
        &options.cwd.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let resolved_agent_dir = resolve_path(
        environment,
        &options.agent_dir.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let global_dir = resolved_agent_dir.join("prompts");
    let project_dir = resolved_cwd
        .join(environment.app_config().config_dir_name())
        .join("prompts");

    let source_info = |resolved: &Path| -> SourceInfo {
        if is_under_path(resolved, &global_dir) {
            return create_synthetic_source_info(
                resolved,
                SyntheticSourceOptions {
                    source: "local".to_owned(),
                    scope: Some(SourceScope::User),
                    base_dir: Some(global_dir.clone()),
                    ..Default::default()
                },
            );
        }
        if is_under_path(resolved, &project_dir) {
            return create_synthetic_source_info(
                resolved,
                SyntheticSourceOptions {
                    source: "local".to_owned(),
                    scope: Some(SourceScope::Project),
                    base_dir: Some(project_dir.clone()),
                    ..Default::default()
                },
            );
        }
        let base_dir = if resolved.is_dir() {
            resolved.to_owned()
        } else {
            resolved.parent().map(Path::to_owned).unwrap_or_default()
        };
        create_synthetic_source_info(
            resolved,
            SyntheticSourceOptions {
                source: "local".to_owned(),
                base_dir: Some(base_dir),
                ..Default::default()
            },
        )
    };

    let mut result = LoadPromptTemplatesResult::default();
    let mut add = |loaded: LoadPromptTemplatesResult| {
        result.templates.extend(loaded.templates);
        result.diagnostics.extend(loaded.diagnostics);
    };

    if options.include_defaults {
        add(load_templates_from_dir(&global_dir, &source_info));
        add(load_templates_from_dir(&project_dir, &source_info));
    }

    for raw in &options.prompt_paths {
        let resolved = resolve_path(
            environment,
            raw,
            Some(&resolved_cwd),
            &PathInputOptions {
                trim: true,
                ..Default::default()
            },
        );
        if !resolved.exists() {
            continue;
        }
        match fs::metadata(&resolved) {
            Ok(metadata) if metadata.is_dir() => {
                add(load_templates_from_dir(&resolved, &source_info));
            }
            Ok(metadata) if metadata.is_file() && resolved.to_string_lossy().ends_with(".md") => {
                let (template, diagnostics) =
                    load_template_from_file(&resolved, source_info(&resolved));
                add(LoadPromptTemplatesResult {
                    templates: template.into_iter().collect(),
                    diagnostics,
                });
            }
            Ok(_) => {}
            Err(error) => add(LoadPromptTemplatesResult {
                templates: Vec::new(),
                diagnostics: vec![ResourceDiagnostic::warning(error.to_string(), resolved)],
            }),
        }
    }
    result
}

pub fn expand_prompt_template(text: &str, templates: &[PromptTemplate]) -> String {
    let Some(rest) = text.strip_prefix('/') else {
        return text.to_owned();
    };
    let name_end = rest
        .char_indices()
        .find(|(_, ch)| is_js_whitespace(*ch))
        .map_or(rest.len(), |(index, _)| index);
    if name_end == 0 {
        return text.to_owned();
    }
    let name = &rest[..name_end];
    let after = &rest[name_end..];
    let args_string = after.trim_start_matches(is_js_whitespace);
    match templates.iter().find(|template| template.name == name) {
        Some(template) => substitute_args(&template.content, &parse_command_args(args_string)),
        None => text.to_owned(),
    }
}
