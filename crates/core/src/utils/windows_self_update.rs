use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pixy_identity::WINDOWS_NATIVE_QUARANTINE_DIR;

use super::paths::{get_cwd_relative_path, normalize_components};
use super::platform::HostPlatform;

fn normalize_path(platform: HostPlatform, path: &Path) -> PathBuf {
    let resolved = normalize_components(path);
    if platform.is_windows() {
        let text = resolved.to_string_lossy();
        if !text.starts_with(r"\\") {
            return PathBuf::from(format!(r"\\?\{text}"));
        }
    }
    resolved
}

fn get_quarantine_root(package_dir: &Path) -> Option<PathBuf> {
    let mut current = normalize_components(package_dir);
    loop {
        if current
            .file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("node_modules"))
        {
            return Some(current.join(WINDOWS_NATIVE_QUARANTINE_DIR));
        }
        if !current.pop() || current.as_os_str().is_empty() {
            return None;
        }
    }
}

fn loaded_shared_objects_in_package_dir(
    platform: HostPlatform,
    package_dir: &Path,
    shared_objects: &[PathBuf],
) -> Vec<PathBuf> {
    let root = PathBuf::from(
        normalize_path(platform, package_dir)
            .to_string_lossy()
            .to_lowercase(),
    );
    let mut seen: Vec<String> = Vec::new();
    let mut loaded = Vec::new();
    for value in shared_objects {
        let file_path = normalize_path(platform, value);
        let comparison = file_path.to_string_lossy().to_lowercase();
        if get_cwd_relative_path(Path::new(&comparison), &root, Path::new("/")).is_none()
            || seen.contains(&comparison)
        {
            continue;
        }
        seen.push(comparison);
        loaded.push(file_path);
    }
    loaded
}

pub fn cleanup_windows_self_update_quarantine(package_dir: &Path) {
    if let Some(root) = get_quarantine_root(package_dir) {
        let _ = fs::remove_dir_all(root);
    }
}

/// Move each loaded native library out of the way and copy it back, so the package can be replaced while the
/// process keeps the originals mapped. `loaded_shared_objects` lists the libraries this process has loaded.
pub fn quarantine_windows_native_dependencies(
    platform: HostPlatform,
    package_dir: &Path,
    loaded_shared_objects: &[PathBuf],
) -> std::io::Result<()> {
    let resolved_package_dir = normalize_path(platform, package_dir);
    let Some(quarantine_root) = get_quarantine_root(&resolved_package_dir) else {
        return Ok(());
    };
    let loaded_files = loaded_shared_objects_in_package_dir(
        platform,
        &resolved_package_dir,
        loaded_shared_objects,
    );
    if loaded_files.is_empty() {
        return Ok(());
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let run_dir = quarantine_root.join(format!(
        "{millis}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    for loaded_file in loaded_files {
        if !loaded_file.exists() {
            continue;
        }
        let relative = loaded_file
            .strip_prefix(&resolved_package_dir)
            .unwrap_or(&loaded_file);
        let quarantine_path = run_dir.join(relative);
        if let Some(parent) = quarantine_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&loaded_file, &quarantine_path)?;
        fs::copy(&quarantine_path, &loaded_file)?;
    }
    Ok(())
}
