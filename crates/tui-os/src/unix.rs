use std::cell::Cell;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use pixy_tui::terminal_host::LocalTime;

use crate::reader::Read;
use crate::time::local_time_from_parts;

/// Terminal settings for raw input, matching libuv's `uv_tty_set_mode(UV_TTY_MODE_RAW)`.
pub fn raw_termios(original: &libc::termios) -> libc::termios {
    let mut raw = *original;
    raw.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
    raw.c_oflag |= libc::ONLCR;
    raw.c_cflag |= libc::CS8;
    raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    raw
}

pub fn winsize_dimensions(size: &libc::winsize) -> (f64, f64) {
    (f64::from(size.ws_col), f64::from(size.ws_row))
}

fn last_error() -> String {
    std::io::Error::last_os_error().to_string()
}

fn interrupted() -> bool {
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
}

pub struct Console {
    stdin_fd: Arc<OwnedFd>,
    stdout_fd: OwnedFd,
    original: Cell<Option<libc::termios>>,
}

impl Console {
    pub fn standard() -> std::io::Result<Self> {
        // SAFETY: descriptors 0 and 1 stay open for the whole process lifetime.
        let (stdin, stdout) = unsafe {
            (
                BorrowedFd::borrow_raw(libc::STDIN_FILENO),
                BorrowedFd::borrow_raw(libc::STDOUT_FILENO),
            )
        };
        Self::with_fds(stdin, stdout)
    }

    pub fn with_fds(stdin_fd: BorrowedFd<'_>, stdout_fd: BorrowedFd<'_>) -> std::io::Result<Self> {
        Ok(Self {
            stdin_fd: Arc::new(stdin_fd.try_clone_to_owned()?),
            stdout_fd: stdout_fd.try_clone_to_owned()?,
            original: Cell::new(None),
        })
    }

    pub fn stdin_is_tty(&self) -> bool {
        // SAFETY: isatty only inspects the descriptor owned by this console.
        unsafe { libc::isatty(self.stdin_fd.as_raw_fd()) == 1 }
    }

    fn apply(&self, settings: &libc::termios) -> bool {
        loop {
            // SAFETY: `settings` is a valid termios and the descriptor is only inspected.
            let status =
                unsafe { libc::tcsetattr(self.stdin_fd.as_raw_fd(), libc::TCSADRAIN, settings) };
            if status == 0 {
                return true;
            }
            if !interrupted() {
                return false;
            }
        }
    }

    pub fn set_raw_mode(&self, raw: bool) -> bool {
        if !self.stdin_is_tty() {
            return false;
        }
        if raw {
            // SAFETY: termios is plain data and tcgetattr fully initialises it on success.
            let mut current: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: `current` is a valid, writable termios.
            if unsafe { libc::tcgetattr(self.stdin_fd.as_raw_fd(), &mut current) } != 0 {
                return false;
            }
            if self.original.get().is_none() {
                self.original.set(Some(current));
            }
            self.apply(&raw_termios(&current))
        } else {
            match self.original.get() {
                Some(original) => {
                    let restored = self.apply(&original);
                    if restored {
                        self.original.set(None);
                    }
                    restored
                }
                None => false,
            }
        }
    }

    pub fn size(&self) -> Option<(f64, f64)> {
        // SAFETY: winsize is plain data and TIOCGWINSZ fully initialises it on success.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `size` is a valid, writable winsize for TIOCGWINSZ.
        let status =
            unsafe { libc::ioctl(self.stdout_fd.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
        (status == 0).then(|| winsize_dimensions(&size))
    }

    pub fn write(&self, data: &str) -> Result<(), String> {
        let mut rest = data.as_bytes();
        while !rest.is_empty() {
            // SAFETY: the pointer and length describe the live `rest` slice.
            let written = unsafe {
                libc::write(self.stdout_fd.as_raw_fd(), rest.as_ptr().cast(), rest.len())
            };
            if written >= 0 {
                rest = &rest[written as usize..];
                continue;
            }
            let error = std::io::Error::last_os_error();
            match error.kind() {
                std::io::ErrorKind::Interrupted => {}
                std::io::ErrorKind::WouldBlock => self.wait_writable(),
                _ => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    fn wait_writable(&self) {
        let mut poll = libc::pollfd {
            fd: self.stdout_fd.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `poll` is a valid pollfd and the count is one.
        unsafe { libc::poll(&mut poll, 1, 100) };
    }

    pub fn local_time(&self) -> LocalTime {
        // SAFETY: time(NULL) only returns the clock.
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        // SAFETY: tm is plain data and localtime_r fully initialises it on success.
        let mut parts: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are valid for the call.
        if unsafe { libc::localtime_r(&now, &mut parts) }.is_null() {
            return LocalTime::default();
        }
        local_time_from_parts(
            i64::from(parts.tm_year) + 1900,
            i64::from(parts.tm_mon) + 1,
            i64::from(parts.tm_mday),
            i64::from(parts.tm_hour),
            i64::from(parts.tm_min),
            i64::from(parts.tm_sec),
        )
    }

    pub fn send_sigwinch_to_self(&self) -> Result<(), String> {
        // SAFETY: kill and getpid take plain integers.
        let status = unsafe { libc::kill(libc::getpid(), libc::SIGWINCH) };
        if status == 0 {
            Ok(())
        } else {
            Err(last_error())
        }
    }

    pub fn reader(&self) -> Reader {
        Reader {
            fd: Arc::clone(&self.stdin_fd),
            buffer: vec![0; 4096],
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.set_raw_mode(false);
    }
}

pub struct Reader {
    fd: Arc<OwnedFd>,
    buffer: Vec<u8>,
}

impl Reader {
    pub fn read(&mut self, timeout_ms: i32) -> Read {
        let mut poll = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` is a valid pollfd and the count is one.
        let ready = unsafe { libc::poll(&mut poll, 1, timeout_ms) };
        if ready < 0 {
            return if interrupted() { Read::Idle } else { Read::Eof };
        }
        if ready == 0 {
            return Read::Idle;
        }
        // SAFETY: the pointer and length describe the live buffer.
        let count = unsafe {
            libc::read(
                self.fd.as_raw_fd(),
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len(),
            )
        };
        if count < 0 {
            let kind = std::io::Error::last_os_error().kind();
            return if matches!(
                kind,
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                Read::Idle
            } else {
                Read::Eof
            };
        }
        if count == 0 {
            return Read::Eof;
        }
        Read::Bytes(self.buffer[..count as usize].to_vec())
    }

    pub fn poll_resize(&mut self) -> bool {
        false
    }
}
