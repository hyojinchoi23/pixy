use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::SelfUpdateCommandStep;
use crate::{core::session_environment::SessionEnvironment, utils::paths::resolve_path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallMethod {
    BunBinary,
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Unknown,
}

impl InstallMethod {
    fn name(self) -> &'static str {
        match self {
            Self::BunBinary => "bun-binary",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SelfUpdateCommand {
    pub install: SelfUpdateCommandStep,
    pub uninstall: Option<SelfUpdateCommandStep>,
    pub display: String,
}

impl SelfUpdateCommand {
    fn new(install: SelfUpdateCommandStep, uninstall: Option<SelfUpdateCommandStep>) -> Self {
        let display = match &uninstall {
            Some(uninstall) => format!("{} && {}", uninstall.display, install.display),
            None => install.display.clone(),
        };
        Self {
            install,
            uninstall,
            display,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SelfUpdatePackageTarget<'a> {
    pub package_name: &'a str,
    pub install_spec: &'a str,
}

impl<'a> From<&'a str> for SelfUpdatePackageTarget<'a> {
    fn from(package_name: &'a str) -> Self {
        Self {
            package_name,
            install_spec: package_name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallRuntime {
    BunBinary,
    Bun,
    Other,
}

pub fn detect_install_method(
    module_dir: &Path,
    executable: &Path,
    runtime: InstallRuntime,
) -> InstallMethod {
    let paths = [module_dir, executable]
        .map(|path| path.to_string_lossy().to_lowercase().replace('\\', "/"));
    let contains = |markers: &[&str]| {
        paths
            .iter()
            .any(|path| markers.iter().any(|marker| path.contains(marker)))
    };
    match runtime {
        InstallRuntime::BunBinary => InstallMethod::BunBinary,
        _ if contains(&["/pnpm/", "/.pnpm/"]) => InstallMethod::Pnpm,
        _ if contains(&["/yarn/", "/.yarn/"]) => InstallMethod::Yarn,
        InstallRuntime::Bun => InstallMethod::Bun,
        _ if contains(&["/install/global/node_modules/"]) => InstallMethod::Bun,
        _ if contains(&["/npm/", "/node_modules/"]) => InstallMethod::Npm,
        _ => InstallMethod::Unknown,
    }
}

pub struct Installation<'a> {
    pub method: InstallMethod,
    pub package_dir: &'a Path,
    pub entrypoint: Option<&'a Path>,
    pub environment: &'a SessionEnvironment,
}

type ReadCommandOutput<'a> = dyn FnMut(&str, &[String]) -> io::Result<Option<String>> + 'a;

impl Installation<'_> {
    fn inferred_npm_install(&self) -> Option<(&Path, &Path)> {
        let parent = self.package_dir.parent()?;
        let root = if parent.file_name()?.to_string_lossy().starts_with('@') {
            parent.parent()?
        } else {
            parent
        };
        let lib = root.parent()?;
        (root.file_name()? == "node_modules" && lib.file_name()? == "lib")
            .then_some((root, lib.parent()?))
    }

    fn inferred_pnpm_root(&self) -> Option<&Path> {
        self.package_dir.ancestors().find_map(|path| {
            if path.file_name()? != ".pnpm" {
                return None;
            }
            let root = path.parent()?;
            (root.parent()?.file_name()? == "global").then_some(root)
        })
    }

    fn npm_command(npm_command: Option<&[String]>) -> (&str, &[String]) {
        npm_command
            .and_then(<[String]>::split_first)
            .map_or(("npm", &[]), |(command, args)| (command, args))
    }

    fn command_for_method(
        &self,
        installed: &str,
        target: SelfUpdatePackageTarget<'_>,
        npm_command: Option<&[String]>,
        read: &mut ReadCommandOutput<'_>,
    ) -> Option<SelfUpdateCommand> {
        let target_spec = target.install_spec;
        let target_name = target.package_name;
        let mut prefix = Vec::new();
        let (command, install_args, remove_args): (&str, &[&str], &[&str]) = match self.method {
            InstallMethod::BunBinary | InstallMethod::Unknown => return None,
            InstallMethod::Pnpm => {
                let root = read("pnpm", &strings(&["root", "-g"]))
                    .ok()
                    .flatten()
                    .filter(|output| !output.trim().is_empty());
                let mut args = strings(&[
                    "install",
                    "-g",
                    "--ignore-scripts",
                    "--config.minimumReleaseAge=0",
                ]);
                if root.is_none()
                    && let Some(root) = self.inferred_pnpm_root()
                {
                    let bin_dir = self
                        .environment
                        .env("PNPM_HOME")
                        .filter(|value| !value.is_empty())
                        .or_else(|| root.parent()?.parent()?.to_str().map(str::to_owned));
                    if let Some(bin_dir) = bin_dir {
                        args.push(format!("--config.global-bin-dir={bin_dir}"));
                    }
                }
                let install = finish_step("pnpm", args, target_spec);
                let uninstall = (installed != target_name)
                    .then(|| finish_step("pnpm", strings(&["remove", "-g"]), installed));
                return Some(SelfUpdateCommand::new(install, uninstall));
            }
            InstallMethod::Yarn => (
                "yarn",
                &["global", "add", "--ignore-scripts"],
                &["global", "remove"],
            ),
            InstallMethod::Bun => (
                "bun",
                &[
                    "install",
                    "-g",
                    "--ignore-scripts",
                    "--minimum-release-age=0",
                ],
                &["uninstall", "-g"],
            ),
            InstallMethod::Npm => {
                let (command, args) = Self::npm_command(npm_command);
                prefix.extend_from_slice(args);
                if npm_command.is_none_or(<[String]>::is_empty)
                    && let Some((_, inferred_prefix)) = self.inferred_npm_install()
                {
                    prefix.push("--prefix".to_owned());
                    prefix.push(inferred_prefix.to_string_lossy().into_owned());
                }
                (
                    command,
                    &["install", "-g", "--ignore-scripts", "--min-release-age=0"],
                    &["uninstall", "-g"],
                )
            }
        };
        let install = finish_step(
            command,
            prefix
                .iter()
                .cloned()
                .chain(strings(install_args))
                .collect(),
            target_spec,
        );
        let uninstall = (installed != target_name).then(|| {
            prefix.extend(strings(remove_args));
            finish_step(command, prefix, installed)
        });
        Some(SelfUpdateCommand::new(install, uninstall))
    }

    fn global_roots(
        &self,
        npm_command: Option<&[String]>,
        read: &mut ReadCommandOutput<'_>,
    ) -> io::Result<Vec<PathBuf>> {
        let mut root_command =
            |command: &str, mut args: Vec<String>, suffix: &[&str], required: bool| {
                args.extend(strings(suffix));
                match read(command, &args) {
                    Ok(path) => Ok(path
                        .as_deref()
                        .map(crate::utils::text::trim_js)
                        .filter(|path| !path.is_empty())
                        .map(PathBuf::from)),
                    Err(error) if required => Err(io::Error::other(format!(
                        "Failed to run {command} {}: {error}",
                        args.join(" ")
                    ))),
                    Err(_) => Ok(None),
                }
            };
        let bun_roots = |bin: Option<PathBuf>| {
            let mut roots = vec![
                self.environment
                    .home_dir()
                    .join(".bun")
                    .join("install")
                    .join("global")
                    .join("node_modules"),
            ];
            if let Some(parent) = bin.as_deref().and_then(Path::parent) {
                roots.push(parent.join("install").join("global").join("node_modules"));
            }
            roots
        };
        match self.method {
            InstallMethod::Npm => {
                let (command, args) = Self::npm_command(npm_command);
                let configured = npm_command.is_some_and(|argv| !argv.is_empty());
                if configured && command == "bun" {
                    return Ok(bun_roots(root_command(
                        command,
                        args.to_vec(),
                        &["pm", "bin", "-g"],
                        true,
                    )?));
                }
                let mut roots: Vec<_> =
                    root_command(command, args.to_vec(), &["root", "-g"], configured)?
                        .into_iter()
                        .collect();
                if !configured && let Some((root, _)) = self.inferred_npm_install() {
                    roots.push(root.to_owned());
                }
                Ok(roots)
            }
            InstallMethod::Pnpm => {
                if let Some(root) = root_command("pnpm", Vec::new(), &["root", "-g"], false)? {
                    Ok([Some(root.clone()), root.parent().map(Path::to_owned)]
                        .into_iter()
                        .flatten()
                        .collect())
                } else {
                    Ok(self
                        .inferred_pnpm_root()
                        .map(Path::to_owned)
                        .into_iter()
                        .collect())
                }
            }
            InstallMethod::Yarn => Ok(root_command("yarn", Vec::new(), &["global", "dir"], false)?
                .into_iter()
                .flat_map(|root| [root.join("node_modules"), root])
                .collect()),
            InstallMethod::Bun => Ok(bun_roots(root_command(
                "bun",
                Vec::new(),
                &["pm", "bin", "-g"],
                false,
            )?)),
            InstallMethod::BunBinary | InstallMethod::Unknown => Ok(Vec::new()),
        }
    }

    fn managed_by_global_package_manager(
        &self,
        npm_command: Option<&[String]>,
        read: &mut ReadCommandOutput<'_>,
    ) -> io::Result<bool> {
        let entrypoint_dir = self.entrypoint.and_then(Path::parent).and_then(|start| {
            start
                .ancestors()
                .filter(|dir| dir.parent().is_some())
                .find(|dir| dir.join("package.json").exists())
        });
        let candidates = std::iter::once(self.package_dir)
            .chain(entrypoint_dir)
            .flat_map(|path| path_candidates(path, self.environment))
            .collect::<Vec<_>>();
        Ok(self
            .global_roots(npm_command, read)?
            .iter()
            .flat_map(|root| path_candidates(root, self.environment))
            .any(|root| {
                candidates
                    .iter()
                    .any(|path| path != &root && path.starts_with(&root))
            }))
    }

    pub fn get_self_update_command(
        &self,
        installed: &str,
        target: SelfUpdatePackageTarget<'_>,
        npm_command: Option<&[String]>,
        read: &mut ReadCommandOutput<'_>,
        writable: impl Fn(&Path) -> bool,
    ) -> io::Result<Option<SelfUpdateCommand>> {
        let Some(command) = self.command_for_method(installed, target, npm_command, read) else {
            return Ok(None);
        };
        let writable_install = |dir: &Path| writable(dir) && dir.parent().is_some_and(writable);
        Ok((self.managed_by_global_package_manager(npm_command, read)?
            && writable_install(self.package_dir))
        .then_some(command))
    }

    pub fn get_self_update_unavailable_instruction(
        &self,
        installed: &str,
        target: SelfUpdatePackageTarget<'_>,
        npm_command: Option<&[String]>,
        read: &mut ReadCommandOutput<'_>,
        writable: impl Fn(&Path) -> bool,
    ) -> io::Result<String> {
        if self.method == InstallMethod::BunBinary {
            return Ok(
                "Download from: https://github.com/earendil-works/pi/releases/latest".to_owned(),
            );
        }
        if let Some(command) = self.command_for_method(installed, target, npm_command, read)
            && self.managed_by_global_package_manager(npm_command, read)?
            && !(writable(self.package_dir) && self.package_dir.parent().is_some_and(writable))
        {
            return Ok(format!(
                "This installation is managed by a global {} install, but the install path is not writable. Update it yourself with: {}",
                self.method.name(),
                command.display
            ));
        }
        Ok(format!(
            "Update {} using the package manager, wrapper, or source checkout that provides this installation.",
            target.install_spec
        ))
    }

    pub fn get_update_instruction(
        &self,
        package_name: &str,
        read: &mut ReadCommandOutput<'_>,
        writable: impl Fn(&Path) -> bool,
    ) -> io::Result<String> {
        let target = package_name.into();
        if let Some(command) = self.command_for_method(package_name, target, None, read) {
            return Ok(format!("Run: {}", command.display));
        }
        self.get_self_update_unavailable_instruction(package_name, target, None, read, writable)
    }
}

fn path_candidates(path: &Path, environment: &SessionEnvironment) -> Vec<PathBuf> {
    let Ok(path) = resolve_path(path, environment) else {
        return Vec::new();
    };
    if !path.exists() {
        return Vec::new();
    }
    let canonical = fs::canonicalize(&path).ok();
    std::iter::once(path)
        .chain(canonical)
        .map(|path| {
            if cfg!(windows) {
                PathBuf::from(path.to_string_lossy().to_lowercase())
            } else {
                path
            }
        })
        .collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn finish_step(command: &str, mut args: Vec<String>, target: &str) -> SelfUpdateCommandStep {
    args.push(target.to_owned());
    SelfUpdateCommandStep::new(command.to_owned(), args)
}
