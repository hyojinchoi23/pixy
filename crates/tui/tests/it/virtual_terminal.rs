use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use pixy_tui::native_platform::{
    ClipboardRead, ModifierKey, NativeClipboard, NativePlatformHelper, Platform,
};
use pixy_tui::program_status::ProgramStatus;
use pixy_tui::terminal::{Terminal, TerminalEvent};
use pixy_tui::terminal_host::{LocalTime, TerminalHost};
use pixy_tui::terminal_image::TerminalImages;
use pixy_tui::tui::{Component, ComponentRef, RenderedLines, TuiEnv, TuiHost, rendered};
use pixy_tui::tui_main_screen::TuiMainScreen;
use pixy_tui::utils::visible_width;

pub struct FakeHelper {
    pub shift_pressed: bool,
    pub vt_input_calls: Cell<u32>,
}

impl NativeClipboard for FakeHelper {
    fn get_text(&self) -> Result<ClipboardRead<String>, String> {
        Ok(ClipboardRead::Unavailable)
    }

    fn get_image(&self) -> Result<ClipboardRead<Vec<u8>>, String> {
        Ok(ClipboardRead::Unavailable)
    }
}

impl NativePlatformHelper for FakeHelper {
    fn enable_virtual_terminal_input(&self) -> Option<bool> {
        self.vt_input_calls.set(self.vt_input_calls.get() + 1);
        Some(true)
    }

    fn is_modifier_pressed(&self, key: ModifierKey) -> Option<bool> {
        Some(key == ModifierKey::Shift && self.shift_pressed)
    }
}

pub struct FakeHost {
    pub env: RefCell<HashMap<String, String>>,
    pub platform: Cell<Platform>,
    pub home: RefCell<Option<String>>,
    pub pid: Cell<u32>,
    pub local_time: Cell<LocalTime>,
    pub tmux_features: RefCell<Option<String>>,
    pub directories: RefCell<HashSet<String>>,
    pub appended: RefCell<Vec<(String, String)>>,
    pub writes: RefCell<Vec<String>>,
    pub sync_writes: RefCell<Vec<String>>,
    pub columns: Cell<Option<f64>>,
    pub rows: Cell<Option<f64>>,
    pub raw: Cell<bool>,
    pub raw_calls: RefCell<Vec<bool>>,
    pub resumes: Cell<u32>,
    pub pauses: Cell<u32>,
    pub sigwinch_calls: Cell<u32>,
    pub sigwinch_error: RefCell<Option<String>>,
    pub helper: RefCell<Option<Rc<FakeHelper>>>,
    pub tmp_dir: RefCell<String>,
    pub suffix_counter: Cell<u32>,
}

impl FakeHost {
    pub fn new() -> Self {
        Self {
            env: RefCell::new(HashMap::new()),
            platform: Cell::new(Platform::Linux),
            home: RefCell::new(Some("/home/tester".into())),
            pid: Cell::new(4242),
            local_time: Cell::new(LocalTime {
                year: 2026,
                month: 1,
                day: 2,
                hour: 3,
                minute: 4,
                second: 5,
            }),
            tmux_features: RefCell::new(None),
            directories: RefCell::new(HashSet::new()),
            appended: RefCell::new(Vec::new()),
            writes: RefCell::new(Vec::new()),
            sync_writes: RefCell::new(Vec::new()),
            columns: Cell::new(None),
            rows: Cell::new(None),
            raw: Cell::new(false),
            raw_calls: RefCell::new(Vec::new()),
            resumes: Cell::new(0),
            pauses: Cell::new(0),
            sigwinch_calls: Cell::new(0),
            sigwinch_error: RefCell::new(None),
            helper: RefCell::new(None),
            tmp_dir: RefCell::new("/tmp".into()),
            suffix_counter: Cell::new(0),
        }
    }

    pub fn set_env(&self, name: &str, value: Option<&str>) {
        match value {
            Some(value) => {
                self.env.borrow_mut().insert(name.into(), value.into());
            }
            None => {
                self.env.borrow_mut().remove(name);
            }
        }
    }

    pub fn with_env(env: &[(&str, &str)]) -> Self {
        let host = Self::new();
        for (name, value) in env {
            host.env
                .borrow_mut()
                .insert((*name).to_string(), (*value).to_string());
        }
        host
    }

    pub fn writes(&self) -> Vec<String> {
        self.writes.borrow().clone()
    }
}

impl TerminalHost for FakeHost {
    fn env(&self, name: &str) -> Option<String> {
        self.env.borrow().get(name).cloned()
    }

    fn platform(&self) -> Platform {
        self.platform.get()
    }

    fn home_dir(&self) -> Option<String> {
        self.home.borrow().clone()
    }

    fn pid(&self) -> u32 {
        self.pid.get()
    }

    fn local_time(&self) -> LocalTime {
        self.local_time.get()
    }

    fn tmux_client_termfeatures(&self) -> Option<String> {
        self.tmux_features.borrow().clone()
    }

    fn is_directory(&self, path: &str) -> bool {
        self.directories.borrow().contains(path)
    }

    fn append_file(&self, path: &str, data: &str) -> Result<(), String> {
        self.appended
            .borrow_mut()
            .push((path.to_string(), data.to_string()));
        Ok(())
    }

    fn write_stdout(&self, data: &str) {
        self.writes.borrow_mut().push(data.to_string());
    }

    fn write_stdout_sync(&self, data: &str) -> Result<(), String> {
        self.sync_writes.borrow_mut().push(data.to_string());
        Ok(())
    }

    fn stdout_columns(&self) -> Option<f64> {
        self.columns.get()
    }

    fn stdout_rows(&self) -> Option<f64> {
        self.rows.get()
    }

    fn stdin_is_raw(&self) -> bool {
        self.raw.get()
    }

    fn set_stdin_raw_mode(&self, raw: bool) {
        self.raw.set(raw);
        self.raw_calls.borrow_mut().push(raw);
    }

    fn stdin_resume(&self) {
        self.resumes.set(self.resumes.get() + 1);
    }

    fn stdin_pause(&self) {
        self.pauses.set(self.pauses.get() + 1);
    }

    fn send_sigwinch_to_self(&self) -> Result<(), String> {
        self.sigwinch_calls.set(self.sigwinch_calls.get() + 1);
        match self.sigwinch_error.borrow().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn native_platform_helper(&self) -> Option<Rc<dyn NativePlatformHelper>> {
        self.helper
            .borrow()
            .as_ref()
            .map(|helper| Rc::clone(helper) as Rc<dyn NativePlatformHelper>)
    }
}

impl TuiHost for FakeHost {
    fn tmp_dir(&self) -> String {
        self.tmp_dir.borrow().clone()
    }

    fn write_file(&self, path: &str, data: &str, append: bool) -> Result<(), String> {
        use std::io::Write;
        let path = std::path::Path::new(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true);
        if append {
            options.append(true);
        } else {
            options.truncate(true);
        }
        let mut file = options.open(path).map_err(|error| error.to_string())?;
        file.write_all(data.as_bytes())
            .map_err(|error| error.to_string())
    }

    fn iso_timestamp(&self) -> String {
        "2026-01-02T03:04:05.000Z".into()
    }

    fn unique_suffix(&self) -> String {
        self.suffix_counter.set(self.suffix_counter.get() + 1);
        format!("1-{}", self.suffix_counter.get())
    }
}

#[derive(Clone, Default)]
struct Cell2 {
    text: Option<String>,
    italic: bool,
    wide_tail: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Parse {
    Ground,
    Esc,
    Csi,
    Str,
    StrEsc,
}

pub struct Screen {
    cols: usize,
    rows: usize,
    lines: Vec<Vec<Cell2>>,
    cursor_x: usize,
    cursor_y: usize,
    wrap_pending: bool,
    italic: bool,
    pub cursor_visible: bool,
    parse: Parse,
    params: String,
}

impl Screen {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            lines: (0..rows).map(|_| vec![Cell2::default(); cols]).collect(),
            cursor_x: 0,
            cursor_y: 0,
            wrap_pending: false,
            italic: false,
            cursor_visible: true,
            parse: Parse::Ground,
            params: String::new(),
        }
    }

    fn viewport_start(&self) -> usize {
        self.lines.len() - self.rows
    }

    fn blank_line(&self) -> Vec<Cell2> {
        vec![Cell2::default(); self.cols]
    }

    fn abs_row(&self) -> usize {
        self.viewport_start() + self.cursor_y
    }

    fn index(&mut self) {
        if self.cursor_y + 1 >= self.rows {
            let blank = self.blank_line();
            self.lines.push(blank);
        } else {
            self.cursor_y += 1;
        }
    }

    fn print(&mut self, ch: char) {
        let width = visible_width(ch.encode_utf8(&mut [0; 4])) as usize;
        if width == 0 {
            let row = self.abs_row();
            let column = if self.wrap_pending {
                self.cursor_x
            } else {
                self.cursor_x.saturating_sub(1)
            };
            if let Some(cell) = self.lines[row].get_mut(column)
                && let Some(text) = &mut cell.text
            {
                text.push(ch);
            }
            return;
        }
        if self.wrap_pending || self.cursor_x + width > self.cols {
            self.cursor_x = 0;
            self.index();
            self.wrap_pending = false;
        }
        let row = self.abs_row();
        let italic = self.italic;
        let x = self.cursor_x;
        if x < self.cols {
            self.lines[row][x] = Cell2 {
                text: Some(ch.to_string()),
                italic,
                wide_tail: false,
            };
        }
        if width == 2 && x + 1 < self.cols {
            self.lines[row][x + 1] = Cell2 {
                text: None,
                italic,
                wide_tail: true,
            };
        }
        self.cursor_x += width;
        if self.cursor_x >= self.cols {
            self.cursor_x = self.cols.saturating_sub(1);
            self.wrap_pending = true;
        }
    }

    fn erase_cells(&mut self, row: usize, from: usize, to: usize) {
        let cols = self.cols;
        for cell in self.lines[row].iter_mut().take(to.min(cols)).skip(from) {
            *cell = Cell2::default();
        }
    }

    fn param(params: &[Option<usize>], index: usize, default: usize) -> usize {
        match params.get(index).copied().flatten() {
            Some(0) | None => default,
            Some(value) => value,
        }
    }

    fn csi(&mut self, final_byte: char) {
        let raw = std::mem::take(&mut self.params);
        let private = raw.starts_with(['?', '>', '<', '=']);
        let body = raw.trim_start_matches(['?', '>', '<', '=']);
        let params: Vec<Option<usize>> = body
            .split(';')
            .map(|part| part.split(':').next().and_then(|p| p.parse::<usize>().ok()))
            .collect();
        if private {
            if final_byte == 'h' || final_byte == 'l' {
                for param in &params {
                    if *param == Some(25) {
                        self.cursor_visible = final_byte == 'h';
                    }
                }
            }
            return;
        }
        let rows = self.rows;
        let cols = self.cols;
        match final_byte {
            'A' => {
                self.cursor_y = self.cursor_y.saturating_sub(Self::param(&params, 0, 1));
                self.wrap_pending = false;
            }
            'B' => {
                self.cursor_y = (self.cursor_y + Self::param(&params, 0, 1)).min(rows - 1);
                self.wrap_pending = false;
            }
            'C' => {
                self.cursor_x = (self.cursor_x + Self::param(&params, 0, 1)).min(cols - 1);
                self.wrap_pending = false;
            }
            'D' => {
                self.cursor_x = self.cursor_x.saturating_sub(Self::param(&params, 0, 1));
                self.wrap_pending = false;
            }
            'G' => {
                self.cursor_x = (Self::param(&params, 0, 1) - 1).min(cols - 1);
                self.wrap_pending = false;
            }
            'H' | 'f' => {
                self.cursor_y = (Self::param(&params, 0, 1) - 1).min(rows - 1);
                self.cursor_x = (Self::param(&params, 1, 1) - 1).min(cols - 1);
                self.wrap_pending = false;
            }
            'J' => {
                let mode = params.first().copied().flatten().unwrap_or(0);
                let start = self.viewport_start();
                let row = self.abs_row();
                match mode {
                    0 => {
                        self.erase_cells(row, self.cursor_x, cols);
                        for r in row + 1..start + rows {
                            self.erase_cells(r, 0, cols);
                        }
                    }
                    1 => {
                        for r in start..row {
                            self.erase_cells(r, 0, cols);
                        }
                        self.erase_cells(row, 0, self.cursor_x + 1);
                    }
                    2 => {
                        for r in start..start + rows {
                            self.erase_cells(r, 0, cols);
                        }
                    }
                    3 => {
                        self.lines.drain(0..start);
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = params.first().copied().flatten().unwrap_or(0);
                let row = self.abs_row();
                match mode {
                    0 => self.erase_cells(row, self.cursor_x, cols),
                    1 => self.erase_cells(row, 0, self.cursor_x + 1),
                    2 => self.erase_cells(row, 0, cols),
                    _ => {}
                }
            }
            'm' => self.sgr(&params),
            _ => {}
        }
    }

    fn sgr(&mut self, params: &[Option<usize>]) {
        let mut index = 0;
        while index < params.len() {
            match params[index].unwrap_or(0) {
                0 => self.italic = false,
                3 => self.italic = true,
                23 => self.italic = false,
                38 | 48 => match params.get(index + 1).copied().flatten() {
                    Some(5) => index += 2,
                    Some(2) => index += 4,
                    _ => {}
                },
                _ => {}
            }
            index += 1;
        }
    }

    pub fn write(&mut self, data: &str) {
        for ch in data.chars() {
            match self.parse {
                Parse::Ground => match ch {
                    '\x1b' => self.parse = Parse::Esc,
                    '\r' => {
                        self.cursor_x = 0;
                        self.wrap_pending = false;
                    }
                    '\n' | '\x0b' | '\x0c' => {
                        self.index();
                        self.wrap_pending = false;
                    }
                    '\x08' => {
                        self.cursor_x = self.cursor_x.saturating_sub(1);
                        self.wrap_pending = false;
                    }
                    '\t' => {
                        self.cursor_x = ((self.cursor_x / 8 + 1) * 8).min(self.cols - 1);
                        self.wrap_pending = false;
                    }
                    ch if (ch as u32) < 0x20 || ch == '\x7f' => {}
                    ch => self.print(ch),
                },
                Parse::Esc => match ch {
                    '[' => {
                        self.params.clear();
                        self.parse = Parse::Csi;
                    }
                    ']' | '_' | 'P' | '^' | 'X' => self.parse = Parse::Str,
                    _ => self.parse = Parse::Ground,
                },
                Parse::Csi => {
                    if ('\u{40}'..='\u{7e}').contains(&ch) {
                        self.csi(ch);
                        self.parse = Parse::Ground;
                    } else {
                        self.params.push(ch);
                    }
                }
                Parse::Str => match ch {
                    '\x07' => self.parse = Parse::Ground,
                    '\x1b' => self.parse = Parse::StrEsc,
                    _ => {}
                },
                Parse::StrEsc => {
                    self.parse = if ch == '\\' {
                        Parse::Ground
                    } else {
                        Parse::Esc
                    };
                    if self.parse == Parse::Esc {
                        self.parse = Parse::Ground;
                        if ch == '[' {
                            self.params.clear();
                            self.parse = Parse::Csi;
                        }
                    }
                }
            }
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let absolute = self.abs_row();
        for line in &mut self.lines {
            line.resize(cols, Cell2::default());
        }
        self.cols = cols;
        if rows > self.rows {
            let mut ybase = self.viewport_start();
            let mut add_to_y = 0;
            for _ in self.rows..rows {
                if ybase > 0 && self.lines.len() <= ybase + self.cursor_y + add_to_y + 1 {
                    ybase -= 1;
                    add_to_y += 1;
                } else {
                    let blank = self.blank_line();
                    self.lines.push(blank);
                }
            }
        } else if rows < self.rows {
            let mut ybase = self.viewport_start();
            for _ in rows..self.rows {
                if self.lines.len() > rows + ybase {
                    if self.lines.len() > ybase + self.cursor_y + 1 {
                        self.lines.pop();
                    } else {
                        ybase += 1;
                    }
                }
            }
        }
        self.rows = rows;
        let start = self.lines.len().saturating_sub(rows);
        self.cursor_y = absolute.saturating_sub(start).min(rows - 1);
        self.cursor_x = self.cursor_x.min(cols - 1);
    }

    fn line_string(line: &[Cell2]) -> String {
        let end = line
            .iter()
            .rposition(|cell| cell.text.is_some())
            .map_or(0, |index| index + 1);
        let mut text = String::new();
        for cell in &line[..end] {
            if cell.wide_tail {
                continue;
            }
            match &cell.text {
                Some(content) => text.push_str(content),
                None => text.push(' '),
            }
        }
        text
    }

    pub fn viewport(&self) -> Vec<String> {
        self.lines[self.viewport_start()..]
            .iter()
            .map(|line| Self::line_string(line))
            .collect()
    }

    pub fn is_italic(&self, row: usize, col: usize) -> bool {
        self.lines[self.viewport_start() + row][col].italic
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalLog {
    Start,
    Write(String),
    Stop,
}

pub struct VirtualTerminal {
    pub log: Vec<TerminalLog>,
    columns: f64,
    rows: f64,
    started: bool,
    kitty: bool,
    pub writes: Vec<String>,
    pub data_writes: Vec<String>,
    pub program_statuses: Vec<ProgramStatus>,
    events: Vec<TerminalEvent>,
    pub screen: Option<Screen>,
    pub on_stop: Option<Box<dyn FnMut()>>,
}

impl VirtualTerminal {
    pub fn new(columns: f64, rows: f64) -> Self {
        Self {
            log: Vec::new(),
            columns,
            rows,
            started: false,
            kitty: false,
            writes: Vec::new(),
            data_writes: Vec::new(),
            program_statuses: Vec::new(),
            events: Vec::new(),
            screen: Some(Screen::new(columns as usize, rows as usize)),
            on_stop: None,
        }
    }

    pub fn recorder(columns: f64, rows: f64) -> Self {
        let mut terminal = Self::new(columns, rows);
        terminal.screen = None;
        terminal
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn output(&self) -> String {
        self.writes.concat()
    }

    fn emit(&mut self, data: String) {
        if let Some(screen) = &mut self.screen {
            screen.write(&data);
        }
        self.writes.push(data);
    }

    pub fn clear_writes(&mut self) {
        self.writes.clear();
        self.data_writes.clear();
    }

    pub fn data_output(&self) -> String {
        self.data_writes.concat()
    }

    pub fn viewport(&self) -> Vec<String> {
        self.screen
            .as_ref()
            .map(Screen::viewport)
            .unwrap_or_default()
    }

    pub fn cursor_visible(&self) -> bool {
        self.screen
            .as_ref()
            .is_none_or(|screen| screen.cursor_visible)
    }

    pub fn is_italic(&self, row: usize, col: usize) -> bool {
        self.screen
            .as_ref()
            .is_some_and(|screen| screen.is_italic(row, col))
    }

    pub fn resize(&mut self, columns: f64, rows: f64) {
        self.columns = columns;
        self.rows = rows;
        if let Some(screen) = &mut self.screen {
            screen.resize(columns as usize, rows as usize);
        }
        self.on_resize();
    }

    pub fn send_input(&mut self, data: &str) {
        self.feed_stdin(data, 0.0);
    }
}

impl Terminal for VirtualTerminal {
    fn start(&mut self) {
        self.log.push(TerminalLog::Start);
        self.started = true;
        self.emit("\x1b[?2004h".into());
    }

    fn stop(&mut self) {
        self.log.push(TerminalLog::Stop);
        if let Some(on_stop) = &mut self.on_stop {
            on_stop();
        }
        self.emit("\x1b[?2004l".into());
        self.started = false;
    }

    fn drain_input(&mut self, _now: f64, _max_ms: f64, _idle_ms: f64) {}

    fn poll_drain_input(&mut self, _now: f64) -> bool {
        true
    }

    fn feed_stdin(&mut self, data: &str, _now: f64) {
        if self.started {
            self.events.push(TerminalEvent::Input(data.into()));
        }
    }

    fn on_resize(&mut self) {
        if self.started {
            self.events.push(TerminalEvent::Resize);
        }
    }

    fn poll(&mut self, _now: f64) {}

    fn next_deadline(&self) -> Option<f64> {
        None
    }

    fn take_events(&mut self) -> Vec<TerminalEvent> {
        std::mem::take(&mut self.events)
    }

    fn write(&mut self, data: &str) {
        self.log.push(TerminalLog::Write(data.into()));
        self.data_writes.push(data.into());
        self.emit(data.into());
    }

    fn columns(&self) -> f64 {
        self.columns
    }

    fn rows(&self) -> f64 {
        self.rows
    }

    fn kitty_protocol_active(&self) -> bool {
        self.kitty
    }

    fn move_by(&mut self, lines: f64) {
        if lines > 0.0 {
            self.emit(format!("\x1b[{lines}B"));
        } else if lines < 0.0 {
            self.emit(format!("\x1b[{}A", -lines));
        }
    }

    fn hide_cursor(&mut self) {
        self.emit("\x1b[?25l".into());
    }

    fn show_cursor(&mut self) {
        self.emit("\x1b[?25h".into());
    }

    fn clear_line(&mut self) {
        self.emit("\x1b[K".into());
    }

    fn clear_from_cursor(&mut self) {
        self.emit("\x1b[J".into());
    }

    fn clear_screen(&mut self) {
        self.emit("\x1b[2J\x1b[H".into());
    }

    fn set_title(&mut self, title: &str) {
        self.emit(format!("\x1b]0;{title}\x07"));
    }

    fn set_progress(&mut self, active: bool, _now: f64) {
        self.emit(format!("\x1b]9;4;{}\x07", if active { 3 } else { 0 }));
    }

    fn set_program_status(&mut self, status: ProgramStatus) {
        self.program_statuses.push(status);
    }
}

pub type OnInput = Box<dyn FnMut(&str)>;

pub struct TestComponent {
    pub lines: Vec<String>,
    pub render_count: usize,
    pub requested_width: i64,
    pub inputs: Vec<String>,
    pub focused: bool,
    pub focusable: bool,
    pub accepts_input: bool,
    pub lines_follow_input: bool,
    pub on_input: Option<OnInput>,
}

pub type Shared = Rc<RefCell<TestComponent>>;

impl TestComponent {
    fn base(lines: Vec<String>) -> Self {
        Self {
            lines,
            render_count: 0,
            requested_width: 0,
            inputs: Vec::new(),
            focused: false,
            focusable: false,
            accepts_input: false,
            lines_follow_input: false,
            on_input: None,
        }
    }

    pub fn lines(lines: &[&str]) -> Shared {
        Rc::new(RefCell::new(Self::base(
            lines.iter().map(|line| (*line).to_string()).collect(),
        )))
    }

    pub fn empty() -> Shared {
        Self::lines(&[])
    }

    pub fn focusable(lines: &[&str]) -> Shared {
        let component = Self::lines(lines);
        {
            let mut inner = component.borrow_mut();
            inner.focusable = true;
            inner.accepts_input = true;
        }
        component
    }

    pub fn input_recorder() -> Shared {
        let component = Self::lines(&[""]);
        component.borrow_mut().accepts_input = true;
        component
    }

    pub fn set_lines(&mut self, lines: Vec<String>) {
        self.lines = lines;
    }
}

impl Component for TestComponent {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.render_count += 1;
        self.requested_width = width;
        rendered(self.lines.clone())
    }

    fn handle_input(&mut self, data: &str) {
        self.inputs.push(data.to_string());
        if self.lines_follow_input {
            self.lines = vec![data.to_string()];
        }
        if let Some(on_input) = &mut self.on_input {
            on_input(data);
        }
    }

    fn handles_input(&self) -> bool {
        self.accepts_input
    }

    fn is_focusable(&self) -> bool {
        self.focusable
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
}

pub fn comp(component: &Shared) -> ComponentRef {
    component.clone()
}

pub struct Harness {
    pub terminal: Rc<RefCell<VirtualTerminal>>,
    pub host: Rc<FakeHost>,
    pub images: Rc<RefCell<TerminalImages>>,
    pub tui: TuiMainScreen,
    pub now: f64,
}

impl Harness {
    pub fn new(columns: f64, rows: f64) -> Self {
        Self::with_terminal(VirtualTerminal::new(columns, rows), None, None)
    }

    pub fn with_terminal(
        terminal: VirtualTerminal,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
    ) -> Self {
        let terminal = Rc::new(RefCell::new(terminal));
        let host = Rc::new(FakeHost::new());
        let images = Rc::new(RefCell::new(TerminalImages::new()));
        let env = TuiEnv {
            host: host.clone(),
            images: images.clone(),
        };
        let tui = TuiMainScreen::new(terminal.clone(), env, show_hardware_cursor, log_directory);
        Self {
            terminal,
            host,
            images,
            tui,
            now: 1000.0,
        }
    }

    pub fn viewport(&self) -> Vec<String> {
        self.terminal.borrow().viewport()
    }

    pub fn output(&self) -> String {
        self.terminal.borrow().data_output()
    }

    pub fn clear_writes(&self) {
        self.terminal.borrow_mut().clear_writes();
    }

    pub fn send_input(&mut self, data: &str) {
        self.terminal.borrow_mut().send_input(data);
        self.tui.process_terminal_events().unwrap();
    }

    pub fn wait_for_render(&mut self) {
        self.tui.poll(self.now).unwrap();
        self.now += 20.0;
        self.tui.poll(self.now).unwrap();
        self.now += 20.0;
    }

    pub fn render_and_flush(&mut self) {
        self.tui.request_render(true);
        self.wait_for_render();
    }

    pub fn render_now(&mut self) {
        self.tui.render_now(false, self.now).unwrap();
    }
}

pub struct FnComponent(pub Box<dyn FnMut(i64) -> Vec<String>>);

impl Component for FnComponent {
    fn render(&mut self, width: i64) -> RenderedLines {
        rendered((self.0)(width))
    }
}

pub fn from_fn(render: impl FnMut(i64) -> Vec<String> + 'static) -> ComponentRef {
    Rc::new(RefCell::new(FnComponent(Box::new(render))))
}

pub fn static_component(lines: &[&str]) -> ComponentRef {
    let lines: Vec<String> = lines.iter().map(|line| (*line).to_string()).collect();
    from_fn(move |_| lines.clone())
}
