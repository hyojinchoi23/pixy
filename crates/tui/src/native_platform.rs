use std::collections::HashMap;
use std::rc::Rc;

use crate::node_path::join;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModifierKey {
    Shift,
    Command,
    Control,
    Option,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardRead<T> {
    Unavailable,
    Empty,
    Value(T),
}

pub trait NativeClipboard {
    fn get_text(&self) -> Result<ClipboardRead<String>, String>;

    fn get_image(&self) -> Result<ClipboardRead<Vec<u8>>, String>;

    fn get_file_paths(&self) -> Option<Result<ClipboardRead<Vec<String>>, String>> {
        None
    }

    fn set_text(&self, _text: &str) -> Option<Result<(), String>> {
        None
    }
}

pub trait NativePlatformHelper: NativeClipboard {
    fn enable_virtual_terminal_input(&self) -> Option<bool> {
        None
    }

    fn is_modifier_pressed(&self, _key: ModifierKey) -> Option<bool> {
        None
    }
}

pub type HelperLoader<'a> = &'a mut dyn FnMut(&str) -> Option<Rc<dyn NativePlatformHelper>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Darwin,
    Win32,
    Linux,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Darwin
        } else if cfg!(windows) {
            Self::Win32
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Darwin => "darwin",
            Self::Win32 => "win32",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
}

pub fn current_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    }
}

pub fn native_helper_path(platform: &str, arch: &str, suffix: &str) -> Option<String> {
    if arch != "x64" && arch != "arm64" {
        return None;
    }
    Some(join(&[
        "native",
        platform,
        "prebuilds",
        &format!("{platform}-{arch}"),
        &format!("{platform}-platform{suffix}.node"),
    ]))
}

#[derive(Default)]
pub struct NativePlatformHelpers {
    helpers: HashMap<String, Option<Rc<dyn NativePlatformHelper>>>,
}

impl NativePlatformHelpers {
    pub fn new() -> Self {
        Self::default()
    }

    fn load(
        &mut self,
        platform: &str,
        arch: &str,
        suffix: &str,
        candidates: &dyn Fn(&str) -> Vec<String>,
        loader: HelperLoader<'_>,
    ) -> Option<Rc<dyn NativePlatformHelper>> {
        let native_path = native_helper_path(platform, arch, suffix)?;
        if let Some(cached) = self.helpers.get(&native_path) {
            return cached.clone();
        }

        for module_path in candidates(&native_path) {
            if let Some(helper) = loader(&module_path) {
                self.helpers.insert(native_path, Some(helper.clone()));
                return Some(helper);
            }
        }
        self.helpers.insert(native_path, None);
        None
    }

    pub fn get_native_platform_helper(
        &mut self,
        platform: Platform,
        arch: &str,
        candidates: &dyn Fn(&str) -> Vec<String>,
        loader: HelperLoader<'_>,
    ) -> Option<Rc<dyn NativePlatformHelper>> {
        if platform != Platform::Darwin && platform != Platform::Win32 {
            return None;
        }
        self.load(platform.name(), arch, "", candidates, loader)
    }

    pub fn get_native_clipboard(
        &mut self,
        platform: Platform,
        arch: &str,
        display: Option<&str>,
        candidates: &dyn Fn(&str) -> Vec<String>,
        loader: HelperLoader<'_>,
    ) -> Option<Rc<dyn NativePlatformHelper>> {
        if platform != Platform::Linux {
            return self.get_native_platform_helper(platform, arch, candidates, loader);
        }
        if display.is_none_or(str::is_empty) {
            return None;
        }
        self.load("linux", arch, "-x11", candidates, loader)
    }
}
