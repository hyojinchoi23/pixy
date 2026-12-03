use std::cell::Cell;
use std::io::Write;
use std::time::{Duration, Instant};

use pixy_tui::terminal_host::LocalTime;
use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT, GetConsoleMode,
    GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::modes;
use crate::reader::Read;
use crate::time::local_time_from_parts;

const _: () = {
    assert!(ENABLE_PROCESSED_OUTPUT == modes::ENABLE_PROCESSED_OUTPUT);
    assert!(ENABLE_VIRTUAL_TERMINAL_PROCESSING == modes::ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    assert!(ENABLE_WINDOW_INPUT == modes::ENABLE_WINDOW_INPUT);
    assert!(ENABLE_VIRTUAL_TERMINAL_INPUT == modes::ENABLE_VIRTUAL_TERMINAL_INPUT);
};

fn handle_from(value: usize) -> HANDLE {
    value as HANDLE
}

fn std_handle(id: u32) -> usize {
    // SAFETY: GetStdHandle takes a plain constant.
    unsafe { GetStdHandle(id) as usize }
}

fn console_mode(handle: usize) -> Option<u32> {
    let mut mode = 0u32;
    // SAFETY: `mode` is a valid, writable u32.
    let status = unsafe { GetConsoleMode(handle_from(handle), &mut mode) };
    (status != 0).then_some(mode)
}

fn window_dimensions(handle: usize) -> Option<(f64, f64)> {
    // SAFETY: the struct is plain data and is initialised by the call on success.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid, writable CONSOLE_SCREEN_BUFFER_INFO.
    let status = unsafe { GetConsoleScreenBufferInfo(handle_from(handle), &mut info) };
    (status != 0).then(|| {
        modes::window_size(
            i32::from(info.srWindow.Left),
            i32::from(info.srWindow.Top),
            i32::from(info.srWindow.Right),
            i32::from(info.srWindow.Bottom),
        )
    })
}

pub struct Console {
    stdin: usize,
    stdout: usize,
    original_input: Cell<Option<u32>>,
    original_output: Cell<Option<u32>>,
}

impl Console {
    pub fn standard() -> std::io::Result<Self> {
        Ok(Self {
            stdin: std_handle(STD_INPUT_HANDLE),
            stdout: std_handle(STD_OUTPUT_HANDLE),
            original_input: Cell::new(None),
            original_output: Cell::new(None),
        })
    }

    pub fn stdin_is_tty(&self) -> bool {
        console_mode(self.stdin).is_some()
    }

    fn set_mode(handle: usize, mode: u32) -> bool {
        // SAFETY: SetConsoleMode takes a handle value and flags only.
        unsafe { SetConsoleMode(handle_from(handle), mode) != 0 }
    }

    pub fn set_raw_mode(&self, raw: bool) -> bool {
        let Some(current_input) = console_mode(self.stdin) else {
            return false;
        };
        if raw {
            if self.original_input.get().is_none() {
                self.original_input.set(Some(current_input));
            }
            if self.original_output.get().is_none() {
                self.original_output.set(console_mode(self.stdout));
            }
            if let Some(output) = console_mode(self.stdout) {
                Self::set_mode(self.stdout, modes::windows_vt_output_mode(output));
            }
            Self::set_mode(self.stdin, modes::windows_raw_input_mode())
        } else {
            let mut restored = true;
            if let Some(output) = self.original_output.get() {
                if Self::set_mode(self.stdout, output) {
                    self.original_output.set(None);
                } else {
                    restored = false;
                }
            }
            match self.original_input.get() {
                Some(input) => {
                    if Self::set_mode(self.stdin, input) {
                        self.original_input.set(None);
                    } else {
                        restored = false;
                    }
                    restored
                }
                None => false,
            }
        }
    }

    pub fn size(&self) -> Option<(f64, f64)> {
        window_dimensions(self.stdout)
    }

    pub fn write(&self, data: &str) -> Result<(), String> {
        let mut out = std::io::stdout().lock();
        out.write_all(data.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|error| error.to_string())
    }

    pub fn local_time(&self) -> LocalTime {
        // SAFETY: SYSTEMTIME is plain data and GetLocalTime fully initialises it.
        let mut time: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: `time` is a valid, writable SYSTEMTIME.
        unsafe { GetLocalTime(&mut time) };
        local_time_from_parts(
            i64::from(time.wYear),
            i64::from(time.wMonth),
            i64::from(time.wDay),
            i64::from(time.wHour),
            i64::from(time.wMinute),
            i64::from(time.wSecond),
        )
    }

    pub fn send_sigwinch_to_self(&self) -> Result<(), String> {
        Err("SIGWINCH is not available on Windows".into())
    }

    pub fn reader(&self) -> Reader {
        Reader {
            stdin: self.stdin,
            stdout: self.stdout,
            is_console: self.stdin_is_tty(),
            last_size: window_dimensions(self.stdout),
            pending_high_surrogate: None,
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.set_raw_mode(false);
    }
}

pub struct Reader {
    stdin: usize,
    stdout: usize,
    is_console: bool,
    last_size: Option<(f64, f64)>,
    pending_high_surrogate: Option<u16>,
}

impl Reader {
    pub fn read(&mut self, timeout_ms: i32) -> Read {
        if !self.is_console {
            return self.read_stream(timeout_ms);
        }
        let timeout = u32::try_from(timeout_ms).unwrap_or(0);
        // SAFETY: WaitForSingleObject takes a handle value and a timeout.
        let waited = unsafe { WaitForSingleObject(handle_from(self.stdin), timeout) };
        if waited != WAIT_OBJECT_0 {
            return Read::Idle;
        }
        // SAFETY: INPUT_RECORD is plain data.
        let mut records: [INPUT_RECORD; 128] = unsafe { std::mem::zeroed() };
        let mut count = 0u32;
        // SAFETY: the buffer and count pointers are valid for the lengths given.
        let status = unsafe {
            ReadConsoleInputW(
                handle_from(self.stdin),
                records.as_mut_ptr(),
                records.len() as u32,
                &mut count,
            )
        };
        if status == 0 {
            return Read::Eof;
        }
        let mut units: Vec<u16> = Vec::new();
        units.extend(self.pending_high_surrogate.take());
        for record in &records[..count as usize] {
            if u32::from(record.EventType) != KEY_EVENT {
                continue;
            }
            // SAFETY: EventType says the KeyEvent member is the active one.
            let key = unsafe { record.Event.KeyEvent };
            // SAFETY: UnicodeChar is the active member for ReadConsoleInputW.
            let unit = unsafe { key.uChar.UnicodeChar };
            if key.bKeyDown == 0 || unit == 0 {
                continue;
            }
            for _ in 0..key.wRepeatCount.max(1) {
                units.push(unit);
            }
        }
        if let Some(last) = units.last().copied()
            && (0xD800..0xDC00).contains(&last)
        {
            self.pending_high_surrogate = Some(last);
            units.pop();
        }
        if units.is_empty() {
            return Read::Idle;
        }
        Read::Text(String::from_utf16_lossy(&units))
    }

    fn pipe_available(&self) -> Result<u32, u32> {
        let mut available = 0u32;
        // SAFETY: the out pointer for the byte count is valid and the optional ones are null.
        let status = unsafe {
            PeekNamedPipe(
                handle_from(self.stdin),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Ok(available);
        }
        Err(std::io::Error::last_os_error()
            .raw_os_error()
            .map_or(0, |code| code as u32))
    }

    fn read_stream(&mut self, timeout_ms: i32) -> Read {
        let deadline =
            Instant::now() + Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(0));
        loop {
            match self.pipe_available() {
                Ok(0) => {}
                Ok(available) => return self.read_ready(available),
                Err(code) if code == ERROR_BROKEN_PIPE || code == ERROR_NO_DATA => {
                    return Read::Eof;
                }
                Err(_) => return self.read_ready(4096),
            }
            if Instant::now() >= deadline {
                return Read::Idle;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn read_ready(&self, available: u32) -> Read {
        let mut buffer = [0u8; 4096];
        let wanted = available.clamp(1, buffer.len() as u32);
        let mut read = 0u32;
        // SAFETY: the buffer holds at least `wanted` bytes and the count out pointer is valid.
        let status = unsafe {
            ReadFile(
                handle_from(self.stdin),
                buffer.as_mut_ptr().cast(),
                wanted,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if status == 0 || read == 0 {
            return Read::Eof;
        }
        Read::Bytes(buffer[..read as usize].to_vec())
    }

    pub fn poll_resize(&mut self) -> bool {
        let size = window_dimensions(self.stdout);
        let changed = size.is_some() && size != self.last_size;
        if size.is_some() {
            self.last_size = size;
        }
        changed
    }
}
