use std::os::fd::{BorrowedFd, RawFd};
use std::time::{Duration, Instant};

use pixy_tui::terminal_host::TerminalHost;
use pixy_tui_os::sys::{raw_termios, winsize_dimensions};
use pixy_tui_os::{HostEvent, OsHostConfig, OsTerminalHost};

fn open_pty() -> (RawFd, RawFd) {
    let mut master = 0;
    let mut slave = 0;
    // SAFETY: both out pointers are valid and the optional arguments are null.
    let status = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0, "openpty failed");
    (master, slave)
}

fn open_pipe() -> (RawFd, RawFd) {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    (fds[0], fds[1])
}

fn write_fd(fd: RawFd, bytes: &[u8]) {
    // SAFETY: the pointer and length describe the live slice.
    let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    assert_eq!(written as usize, bytes.len());
}

fn borrow(fd: RawFd) -> BorrowedFd<'static> {
    // SAFETY: every caller keeps `fd` open until after the host built from it is dropped.
    unsafe { BorrowedFd::borrow_raw(fd) }
}

fn close_fd(fd: RawFd) {
    // SAFETY: the test owns this descriptor and closes it once.
    unsafe { libc::close(fd) };
}

fn termios_of(fd: RawFd) -> libc::termios {
    // SAFETY: termios is plain data and tcgetattr fully initialises it on success.
    let mut value: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `value` is a valid, writable termios.
    assert_eq!(unsafe { libc::tcgetattr(fd, &mut value) }, 0);
    value
}

fn config() -> OsHostConfig {
    OsHostConfig {
        pid: 4242,
        tmp_dir: "/tmp".into(),
        ..OsHostConfig::default()
    }
}

fn collect_stdin(host: &OsTerminalHost, until: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut text = String::new();
    while !text.contains(until) && Instant::now() < deadline {
        if let Some(HostEvent::Stdin(chunk)) = host.next_event(Duration::from_millis(100)) {
            text.push_str(&chunk);
        }
    }
    text
}

#[test]
fn raw_termios_clears_and_sets_libuv_flags() {
    // SAFETY: termios is plain data; all-ones is a valid bit pattern for its flag words.
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    original.c_iflag = !0;
    original.c_oflag = 0;
    original.c_cflag = 0;
    original.c_lflag = !0;
    original.c_cc[libc::VMIN] = 0;
    original.c_cc[libc::VTIME] = 9;
    let raw = raw_termios(&original);
    for flag in [
        libc::BRKINT,
        libc::ICRNL,
        libc::INPCK,
        libc::ISTRIP,
        libc::IXON,
    ] {
        assert_eq!(raw.c_iflag & flag, 0);
    }
    for flag in [libc::ECHO, libc::ICANON, libc::IEXTEN, libc::ISIG] {
        assert_eq!(raw.c_lflag & flag, 0);
    }
    assert_ne!(raw.c_oflag & libc::ONLCR, 0);
    assert_ne!(raw.c_cflag & libc::CS8, 0);
    assert_eq!(raw.c_cc[libc::VMIN], 1);
    assert_eq!(raw.c_cc[libc::VTIME], 0);
    assert_ne!(raw.c_iflag & libc::IXOFF, 0);
}

#[test]
fn winsize_maps_columns_then_rows() {
    // SAFETY: winsize is plain data.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    size.ws_col = 120;
    size.ws_row = 40;
    assert_eq!(winsize_dimensions(&size), (120.0, 40.0));
}

#[test]
fn raw_mode_is_set_and_restored_on_a_pty() {
    let (master, slave) = open_pty();
    let host = OsTerminalHost::with_fds(config(), borrow(slave), borrow(slave)).unwrap();
    let before = termios_of(slave);
    assert_ne!(before.c_lflag & libc::ICANON, 0);

    host.set_stdin_raw_mode(true);
    assert!(host.stdin_is_raw());
    let during = termios_of(slave);
    assert_eq!(during.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG), 0);
    assert_eq!(during.c_cc[libc::VMIN], 1);

    host.set_stdin_raw_mode(false);
    assert!(!host.stdin_is_raw());
    let after = termios_of(slave);
    assert_eq!(after.c_iflag, before.c_iflag);
    assert_eq!(after.c_oflag, before.c_oflag);
    assert_eq!(after.c_cflag, before.c_cflag);
    assert_eq!(
        after.c_lflag & !libc::PENDIN,
        before.c_lflag & !libc::PENDIN
    );
    assert_eq!(after.c_cc, before.c_cc);

    drop(host);
    close_fd(slave);
    close_fd(master);
}

#[test]
fn dropping_the_host_restores_raw_mode() {
    let (master, slave) = open_pty();
    let before = termios_of(slave);
    let host = OsTerminalHost::with_fds(config(), borrow(slave), borrow(slave)).unwrap();
    host.set_stdin_raw_mode(true);
    drop(host);
    assert_eq!(
        termios_of(slave).c_lflag & !libc::PENDIN,
        before.c_lflag & !libc::PENDIN
    );
    close_fd(slave);
    close_fd(master);
}

#[test]
fn reads_the_pty_window_size() {
    let (master, slave) = open_pty();
    let host = OsTerminalHost::with_fds(config(), borrow(slave), borrow(slave)).unwrap();
    let size = libc::winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `size` is a valid winsize for TIOCSWINSZ.
    assert_eq!(unsafe { libc::ioctl(master, libc::TIOCSWINSZ, &size) }, 0);
    assert_eq!(host.stdout_columns(), Some(120.0));
    assert_eq!(host.stdout_rows(), Some(40.0));
    drop(host);
    close_fd(slave);
    close_fd(master);
}

#[test]
fn a_pipe_is_not_a_terminal() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();
    host.set_stdin_raw_mode(true);
    assert!(!host.stdin_is_raw());
    assert_eq!(host.stdout_columns(), None);
    assert_eq!(host.stdout_rows(), None);
    drop(host);
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn writes_stdout_bytes_to_the_descriptor() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();
    host.write_stdout("\u{1b}[2Jhi");
    host.write_stdout_sync("!").unwrap();
    let mut buffer = [0u8; 16];
    // SAFETY: the pointer and length describe the live buffer.
    let count = unsafe { libc::read(read_end, buffer.as_mut_ptr().cast(), buffer.len()) };
    assert_eq!(&buffer[..count as usize], b"\x1b[2Jhi!");
    drop(host);
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn delivers_stdin_only_while_resumed_and_joins_split_characters() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();

    write_fd(write_end, &[0xE3, 0x81]);
    host.stdin_resume();
    write_fd(write_end, &[0x82]);
    assert_eq!(collect_stdin(&host, "\u{3042}"), "\u{3042}");

    host.stdin_pause();
    std::thread::sleep(Duration::from_millis(300));
    host.drain_events();
    write_fd(write_end, b"held");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        host.drain_events()
            .iter()
            .all(|event| !matches!(event, HostEvent::Stdin(_)))
    );

    host.stdin_resume();
    assert_eq!(collect_stdin(&host, "held"), "held");
    drop(host);
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn sigwinch_to_self_becomes_a_resize_event() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();
    host.send_sigwinch_to_self().unwrap();
    assert_eq!(
        host.next_event(Duration::from_secs(5)),
        Some(HostEvent::Resize)
    );
    drop(host);
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn environment_facts_come_from_the_config() {
    let mut config = config();
    config.env.insert("TERM".into(), "xterm".into());
    config.home_dir = Some("/home/tester".into());
    let host = OsTerminalHost::with_fds(config, borrow(0), borrow(1)).unwrap();
    assert_eq!(host.env("TERM").as_deref(), Some("xterm"));
    assert_eq!(host.env("PIXY_TEST_ABSENT"), None);
    assert_eq!(host.home_dir().as_deref(), Some("/home/tester"));
    assert_eq!(host.pid(), 4242);
}

fn fd_is_readable(fd: RawFd, timeout_ms: i32) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` is a valid pollfd and the count is one.
    unsafe { libc::poll(&mut poll, 1, timeout_ms) == 1 }
}

#[test]
fn keeps_working_after_the_caller_closes_and_reuses_the_descriptor() {
    let (master, slave) = open_pty();
    // SAFETY: `slave` is open and dup returns a new descriptor.
    let probe = unsafe { libc::dup(slave) };
    assert!(probe >= 0);
    let host = OsTerminalHost::with_fds(config(), borrow(slave), borrow(slave)).unwrap();
    close_fd(slave);
    // SAFETY: the path is a valid NUL-terminated string.
    let reused = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR) };
    assert!(reused >= 0);

    host.set_stdin_raw_mode(true);
    assert!(host.stdin_is_raw());
    assert_eq!(
        termios_of(probe).c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG),
        0
    );
    host.set_stdin_raw_mode(false);
    drop(host);
    close_fd(reused);
    close_fd(probe);
    close_fd(master);
}

#[test]
fn a_paused_reader_leaves_later_input_for_the_next_owner() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();
    host.stdin_resume();
    std::thread::sleep(Duration::from_millis(60));
    host.stdin_pause();
    write_fd(write_end, b"x");
    std::thread::sleep(Duration::from_millis(150));
    assert!(fd_is_readable(read_end, 300));
    let mut buffer = [0u8; 4];
    // SAFETY: the pointer and length describe the live buffer.
    let count = unsafe { libc::read(read_end, buffer.as_mut_ptr().cast(), buffer.len()) };
    assert_eq!(&buffer[..count as usize], b"x");
    assert!(
        host.drain_events()
            .iter()
            .all(|event| !matches!(event, HostEvent::Stdin(_)))
    );
    drop(host);
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn a_dropped_host_leaves_later_input_for_the_next_owner() {
    let (read_end, write_end) = open_pipe();
    let host = OsTerminalHost::with_fds(config(), borrow(read_end), borrow(write_end)).unwrap();
    host.stdin_resume();
    std::thread::sleep(Duration::from_millis(60));
    drop(host);
    write_fd(write_end, b"y");
    std::thread::sleep(Duration::from_millis(150));
    assert!(fd_is_readable(read_end, 300));
    close_fd(read_end);
    close_fd(write_end);
}

#[test]
fn relative_paths_resolve_against_the_session_directory() {
    let session = tempfile::tempdir().unwrap();
    std::fs::create_dir(session.path().join("logs")).unwrap();
    let mut config = config();
    config.cwd = Some(session.path().to_string_lossy().into_owned());
    let host = OsTerminalHost::with_fds(config, borrow(0), borrow(1)).unwrap();
    assert!(host.is_directory("logs"));
    assert!(!host.is_directory("missing"));
    host.append_file("logs/out.log", "a").unwrap();
    host.append_file("logs/out.log", "b").unwrap();
    assert_eq!(
        std::fs::read_to_string(session.path().join("logs/out.log")).unwrap(),
        "ab"
    );
}

#[test]
fn tmux_child_gets_only_the_session_environment() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let script = bin.path().join("tmux");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s|%s|' \"${CARGO_MANIFEST_DIR-unset}\" \"${SESSION_ONLY-unset}\"\npwd -P\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        std::process::Command::new(&script)
            .output()
            .unwrap()
            .status
            .success()
    );
    let session = tempfile::tempdir().unwrap();
    let mut config = config();
    config
        .env
        .insert("PATH".into(), bin.path().to_string_lossy().into_owned());
    config.env.insert("SESSION_ONLY".into(), "kept".into());
    config.cwd = Some(session.path().to_string_lossy().into_owned());
    let host = OsTerminalHost::with_fds(config, borrow(0), borrow(1)).unwrap();
    let output = host.tmux_client_termfeatures().unwrap();
    let output = output.trim_end();
    let expected_cwd = std::fs::canonicalize(session.path()).unwrap();
    assert_eq!(output, format!("unset|kept|{}", expected_cwd.display()));
}
