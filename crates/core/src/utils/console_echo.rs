/// Keeps the terminal from echoing what is typed until it is dropped, for secret prompts.
pub struct EchoGuard {
    #[cfg(windows)]
    restore: Option<(isize, u32)>,
    #[cfg(unix)]
    active: bool,
}

#[cfg(unix)]
impl EchoGuard {
    pub fn disable() -> Result<Self, String> {
        let active = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if active {
            Ok(Self { active })
        } else {
            Err("Could not turn off terminal echo".to_owned())
        }
    }
}

#[cfg(unix)]
impl Drop for EchoGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    }
}

#[cfg(windows)]
impl EchoGuard {
    pub fn disable() -> Result<Self, String> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        // SAFETY: GetStdHandle takes a constant and returns a handle the process owns.
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode = 0_u32;
        // SAFETY: `mode` is a valid, writable u32 for the call.
        let have_mode = unsafe { GetConsoleMode(handle, &mut mode) } != 0;
        // SAFETY: the handle came from GetStdHandle and `mode` is a console mode value.
        let changed =
            have_mode && unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) } != 0;
        if changed {
            Ok(Self {
                restore: Some((handle as isize, mode)),
            })
        } else {
            Err("Could not turn off terminal echo".to_owned())
        }
    }
}

#[cfg(windows)]
impl Drop for EchoGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::SetConsoleMode;
        if let Some((handle, mode)) = self.restore {
            // SAFETY: restores the mode read from the same standard input handle.
            unsafe { SetConsoleMode(handle as _, mode) };
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl EchoGuard {
    pub fn disable() -> Result<Self, String> {
        Err("Could not turn off terminal echo".to_owned())
    }
}
