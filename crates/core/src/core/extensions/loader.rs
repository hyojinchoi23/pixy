use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    core::{
        pixy_manifest::read_pixy_manifest,
        resource_loader::ExtensionLoadError,
        resource_support::{read_dir_entries, resolve_path},
        session_environment::SessionEnvironment,
    },
    utils::paths::{PathInputOptions, normalize_components},
};

use super::{ExtensionRunner, extension_factory};

pub struct LoadedExtensionPaths {
    pub runner: Arc<ExtensionRunner>,
    pub paths: Vec<PathBuf>,
    pub errors: Vec<ExtensionLoadError>,
}

fn is_extension_file(name: &str) -> bool {
    name.ends_with(".ts") || name.ends_with(".js")
}

pub fn resolve_extension_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let package_json = dir.join("package.json");
    if package_json.exists()
        && let Some(extensions) = read_pixy_manifest(&package_json).and_then(|m| m.extensions)
        && !extensions.is_empty()
    {
        let entries: Vec<PathBuf> = extensions
            .iter()
            .map(|extension| normalize_components(&dir.join(extension)))
            .filter(|resolved| resolved.exists())
            .collect();
        if !entries.is_empty() {
            return Some(entries);
        }
    }
    ["index.ts", "index.js"]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.exists())
        .map(|candidate| vec![candidate])
}

pub fn discover_extensions_in_dir(dir: &Path) -> Vec<PathBuf> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut discovered = Vec::new();
    for entry in read_dir_entries(dir) {
        if entry.is_file && is_extension_file(&entry.name) {
            discovered.push(entry.path);
            continue;
        }
        if entry.is_dir
            && let Some(entries) = resolve_extension_entries(&entry.path)
        {
            discovered.extend(entries);
        }
    }
    discovered
}

pub fn load_extensions(
    paths: &[PathBuf],
    cwd: &Path,
    environment: &SessionEnvironment,
) -> LoadedExtensionPaths {
    let runner = Arc::new(ExtensionRunner::new(environment.clone()));
    let mut loaded = Vec::new();
    let mut errors = Vec::new();
    let options = PathInputOptions {
        normalize_unicode_spaces: true,
        ..PathInputOptions::default()
    };
    for path in paths {
        let resolved = resolve_path(environment, &path.to_string_lossy(), Some(cwd), &options);
        let factory = extension_factory(resolved.clone(), environment.clone());
        match runner.register_extension(path.clone(), move |api| factory(api)) {
            Ok(()) => loaded.push(path.clone()),
            Err(error) => errors.push(ExtensionLoadError {
                path: path.clone(),
                error,
            }),
        }
    }
    LoadedExtensionPaths {
        runner,
        paths: loaded,
        errors,
    }
}

pub fn discover_and_load_extensions(
    configured_paths: &[String],
    cwd: &Path,
    agent_dir: &Path,
    environment: &SessionEnvironment,
) -> LoadedExtensionPaths {
    let options = PathInputOptions::default();
    let resolved_cwd = resolve_path(environment, &cwd.to_string_lossy(), None, &options);
    let resolved_agent_dir =
        resolve_path(environment, &agent_dir.to_string_lossy(), None, &options);
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |paths: Vec<PathBuf>| {
        for path in paths {
            if seen.insert(path.clone()) {
                all.push(path);
            }
        }
    };

    let local_dir = resolved_cwd
        .join(environment.app_config().config_dir_name())
        .join("extensions");
    add(discover_extensions_in_dir(&local_dir));
    add(discover_extensions_in_dir(
        &resolved_agent_dir.join("extensions"),
    ));

    let configured_options = PathInputOptions {
        normalize_unicode_spaces: true,
        ..PathInputOptions::default()
    };
    for configured in configured_paths {
        let resolved = resolve_path(
            environment,
            configured,
            Some(&resolved_cwd),
            &configured_options,
        );
        if fs::metadata(&resolved).is_ok_and(|meta| meta.is_dir()) {
            if let Some(entries) = resolve_extension_entries(&resolved) {
                add(entries);
                continue;
            }
            add(discover_extensions_in_dir(&resolved));
            continue;
        }
        add(vec![resolved]);
    }

    load_extensions(&all, &resolved_cwd, environment)
}
