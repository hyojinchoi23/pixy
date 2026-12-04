//! Renderer that draws into the terminal's main screen and scrollback.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use pixy_identity::{TUI_CRASH_LOG, TUI_DEBUG_LOG};
use serde_json::json;

use crate::js;
use crate::terminal::Terminal;
use crate::terminal_host::product_env;
use crate::terminal_image::{delete_kitty_image, is_image_line};
use crate::tui::{
    Tui, TuiCore, TuiEnv, TuiError, TuiMode, TuiScreen, TuiStopOptions, cell_width,
    strip_osc133_zone_prefix,
};

const KITTY_SEQUENCE_PREFIX: &str = "\x1b_G";
const MAX_RENDER_WRITE_CHARS: usize = 1024 * 1024;

struct BoundedTerminalWriter {
    terminal: Rc<RefCell<dyn Terminal>>,
    buffer: String,
    buffer_units: usize,
    written_units: usize,
}

impl BoundedTerminalWriter {
    fn new(terminal: Rc<RefCell<dyn Terminal>>) -> Self {
        Self {
            terminal,
            buffer: String::new(),
            buffer_units: 0,
            written_units: 0,
        }
    }

    fn append(&mut self, value: &str) {
        let mut rest = value;
        while !rest.is_empty() {
            let capacity = MAX_RENDER_WRITE_CHARS - self.buffer_units;
            if capacity == 0 {
                self.flush();
                continue;
            }
            let mut units = 0;
            let mut end = 0;
            for (index, ch) in rest.char_indices() {
                let width = ch.len_utf16();
                if units + width > capacity {
                    break;
                }
                units += width;
                end = index + ch.len_utf8();
                if units == capacity {
                    break;
                }
            }
            if end == 0 {
                self.flush();
                continue;
            }
            self.buffer.push_str(&rest[..end]);
            self.buffer_units += units;
            rest = &rest[end..];
            if self.buffer_units == MAX_RENDER_WRITE_CHARS {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        self.terminal.borrow_mut().write(&self.buffer);
        self.written_units += self.buffer_units;
        self.buffer.clear();
        self.buffer_units = 0;
    }

    fn length(&self) -> usize {
        self.written_units + self.buffer_units
    }
}

struct KittyImageHeader {
    ids: Vec<u64>,
    rows: i64,
}

fn parse_kitty_image_header(line: &str) -> Option<KittyImageHeader> {
    let sequence_start = line.find(KITTY_SEQUENCE_PREFIX)?;
    let params_start = sequence_start + KITTY_SEQUENCE_PREFIX.len();
    let params_end = params_start + line[params_start..].find(';')?;
    let mut ids = Vec::new();
    let mut rows = 1;
    for param in line[params_start..params_end].split(',') {
        let mut pieces = param.split('=');
        let key = pieces.next().unwrap_or("");
        let Some(value) = pieces.next() else {
            continue;
        };
        let number = js::to_number(&serde_json::Value::String(value.to_string()));
        if number.fract() != 0.0 || number <= 0.0 || number > 4_294_967_295.0 {
            continue;
        }
        match key {
            "i" => ids.push(number as u64),
            "r" => rows = number as i64,
            _ => {}
        }
    }
    Some(KittyImageHeader { ids, rows })
}

fn extract_kitty_image_ids(line: &str) -> Vec<u64> {
    parse_kitty_image_header(line)
        .map(|header| header.ids)
        .unwrap_or_default()
}

fn extract_kitty_image_rows(line: &str) -> i64 {
    parse_kitty_image_header(line).map_or(1, |header| header.rows)
}

fn push_unique(ids: &mut Vec<u64>, id: u64) {
    if !ids.contains(&id) {
        ids.push(id);
    }
}

fn delete_kitty_images(ids: &[u64]) -> String {
    ids.iter().map(|id| delete_kitty_image(*id)).collect()
}

fn collect_kitty_image_ids(lines: &[String]) -> Vec<u64> {
    let mut ids = Vec::new();
    for line in lines {
        for id in extract_kitty_image_ids(line) {
            push_unique(&mut ids, id);
        }
    }
    ids
}

fn kitty_image_reserved_rows(lines: &[String], index: i64, max_index: i64) -> i64 {
    let rows = extract_kitty_image_rows(&lines[index as usize]);
    if rows <= 1 {
        return 1;
    }
    let max_rows = rows
        .min(max_index - index + 1)
        .min(lines.len() as i64 - index);
    let mut reserved_rows = 1;
    while reserved_rows < max_rows {
        let line = lines
            .get((index + reserved_rows) as usize)
            .map_or("", String::as_str);
        if is_image_line(line) || cell_width(line) > 0 {
            break;
        }
        reserved_rows += 1;
    }
    reserved_rows
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiMainScreenRenderState {
    pub previous_lines: Vec<String>,
    pub previous_width: i64,
    pub previous_height: i64,
    pub cursor_row: i64,
    pub hardware_cursor_row: i64,
    pub max_lines_rendered: i64,
    pub previous_viewport_top: i64,
}

#[derive(Default)]
pub struct MainScreen {
    previous_lines: Vec<String>,
    previous_kitty_image_ids: Vec<u64>,
    previous_width: i64,
    previous_height: i64,
    cursor_row: i64,
    hardware_cursor_row: i64,
    max_lines_rendered: i64,
    previous_viewport_top: i64,
}

pub type TuiMainScreen = Tui<MainScreen>;

impl TuiMainScreen {
    pub fn new(
        terminal: Rc<RefCell<dyn Terminal>>,
        env: TuiEnv,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
    ) -> Self {
        Tui::with_screen(
            MainScreen::default(),
            terminal,
            env,
            show_hardware_cursor,
            log_directory,
        )
    }
}

impl MainScreen {
    pub fn capture_render_state(&self) -> TuiMainScreenRenderState {
        TuiMainScreenRenderState {
            previous_lines: self.previous_lines.clone(),
            previous_width: self.previous_width,
            previous_height: self.previous_height,
            cursor_row: self.cursor_row,
            hardware_cursor_row: self.hardware_cursor_row,
            max_lines_rendered: self.max_lines_rendered,
            previous_viewport_top: self.previous_viewport_top,
        }
    }

    pub fn restore_render_state(&mut self, state: TuiMainScreenRenderState) {
        self.previous_lines = state
            .previous_lines
            .into_iter()
            .map(|line| {
                if is_image_line(&line) {
                    String::new()
                } else {
                    line
                }
            })
            .collect();
        self.previous_kitty_image_ids = Vec::new();
        self.previous_width = state.previous_width;
        self.previous_height = state.previous_height;
        self.cursor_row = state.cursor_row;
        self.hardware_cursor_row = state.hardware_cursor_row;
        self.max_lines_rendered = state.max_lines_rendered;
        self.previous_viewport_top = state.previous_viewport_top;
    }

    fn expand_changed_range_for_kitty_images(
        &self,
        first_changed: i64,
        last_changed: i64,
        new_lines: &[String],
    ) -> (i64, i64) {
        let mut expanded_first = first_changed;
        let mut expanded_last = last_changed;
        let mut expand_for = |lines: &[String]| {
            for index in 0..lines.len() {
                if extract_kitty_image_ids(&lines[index]).is_empty() {
                    continue;
                }
                let index = index as i64;
                let block_end =
                    index + kitty_image_reserved_rows(lines, index, lines.len() as i64 - 1) - 1;
                if index >= first_changed || (index <= last_changed && block_end >= first_changed) {
                    expanded_first = expanded_first.min(index);
                    expanded_last = expanded_last.max(block_end);
                }
            }
        };
        expand_for(&self.previous_lines);
        expand_for(new_lines);
        (expanded_first, expanded_last)
    }

    fn delete_changed_kitty_images(&self, first_changed: i64, last_changed: i64) -> String {
        if first_changed < 0 || last_changed < first_changed {
            return String::new();
        }
        let mut ids = Vec::new();
        let max_line = last_changed.min(self.previous_lines.len() as i64 - 1);
        let mut index = first_changed;
        while index <= max_line {
            for id in extract_kitty_image_ids(&self.previous_lines[index as usize]) {
                push_unique(&mut ids, id);
            }
            index += 1;
        }
        delete_kitty_images(&ids)
    }

    fn log_redraw(
        &self,
        core: &TuiCore,
        reason: &str,
        new_len: usize,
        height: i64,
    ) -> Result<(), TuiError> {
        if !product_env(core.env.host.as_ref()).tui_debug_redraw() {
            return Ok(());
        }
        let Some(directory) = &core.log_directory else {
            return Ok(());
        };
        let path = Path::new(directory).join(TUI_DEBUG_LOG);
        let message = format!(
            "[{}] fullRender: {reason} (prev={}, new={new_len}, height={height})\n",
            core.env.host.iso_timestamp(),
            self.previous_lines.len(),
        );
        core.env
            .host
            .write_file(&path.to_string_lossy(), &message, true)
            .map_err(TuiError)
    }

    fn full_render(
        &mut self,
        core: &mut TuiCore,
        new_lines: Vec<String>,
        clear: bool,
        height: i64,
        width: i64,
        cursor_pos: Option<(i64, i64)>,
    ) {
        core.full_redraw_count += 1;
        let mut output = BoundedTerminalWriter::new(Rc::clone(&core.terminal));
        output.append("\x1b[?2026h");
        if clear {
            output.append(&delete_kitty_images(&self.previous_kitty_image_ids));
            output.append("\x1b[2J\x1b[H\x1b[3J");
        }
        let mut i: i64 = 0;
        while (i as usize) < new_lines.len() {
            if i > 0 {
                output.append("\r\n");
            }
            let line = &new_lines[i as usize];
            let is_image = is_image_line(line);
            let reserved = if is_image {
                kitty_image_reserved_rows(&new_lines, i, new_lines.len() as i64 - 1)
            } else {
                1
            };
            if reserved > 1 && reserved <= height {
                for _ in 1..reserved {
                    output.append("\r\n");
                }
                output.append(&format!("\x1b[{}A", reserved - 1));
                output.append(line);
                output.append(&format!("\x1b[{}B", reserved - 1));
                i += reserved;
                continue;
            }
            output.append(line);
            i += 1;
        }
        output.append("\x1b[?2026l");
        output.flush();
        self.cursor_row = (new_lines.len() as i64 - 1).max(0);
        self.hardware_cursor_row = self.cursor_row;
        if clear {
            self.max_lines_rendered = new_lines.len() as i64;
        } else {
            self.max_lines_rendered = self.max_lines_rendered.max(new_lines.len() as i64);
        }
        let buffer_length = height.max(new_lines.len() as i64);
        self.previous_viewport_top = (buffer_length - height).max(0);
        self.position_hardware_cursor(core, cursor_pos, new_lines.len() as i64);
        self.previous_kitty_image_ids = collect_kitty_image_ids(&new_lines);
        self.previous_lines = new_lines;
        self.previous_width = width;
        self.previous_height = height;
    }

    fn position_hardware_cursor(
        &mut self,
        core: &mut TuiCore,
        cursor_pos: Option<(i64, i64)>,
        total_lines: i64,
    ) {
        let Some((row, col)) = cursor_pos.filter(|_| total_lines > 0) else {
            core.terminal.borrow_mut().hide_cursor();
            return;
        };
        let target_row = row.min(total_lines - 1).max(0);
        let target_col = col.max(0);
        let row_delta = target_row - self.hardware_cursor_row;
        let mut buffer = String::new();
        if row_delta > 0 {
            buffer.push_str(&format!("\x1b[{row_delta}B"));
        } else if row_delta < 0 {
            buffer.push_str(&format!("\x1b[{}A", -row_delta));
        }
        buffer.push_str(&format!("\x1b[{}G", target_col + 1));
        core.terminal.borrow_mut().write(&buffer);
        self.hardware_cursor_row = target_row;
        if core.get_show_hardware_cursor() {
            core.terminal.borrow_mut().show_cursor();
        } else {
            core.terminal.borrow_mut().hide_cursor();
        }
    }
}

fn is_termux_session(core: &TuiCore) -> bool {
    core.env
        .host
        .env("TERMUX_VERSION")
        .is_some_and(|value| !value.is_empty())
}

fn line_diff(
    hardware_cursor_row: i64,
    prev_viewport_top: i64,
    viewport_top: i64,
    target_row: i64,
) -> i64 {
    let current_screen_row = hardware_cursor_row - prev_viewport_top;
    let target_screen_row = target_row - viewport_top;
    target_screen_row - current_screen_row
}

impl TuiScreen for MainScreen {
    fn mode(&self) -> TuiMode {
        TuiMode::Regular
    }

    fn reset_render_state(&mut self) {
        self.previous_lines = Vec::new();
        self.previous_width = -1;
        self.previous_height = -1;
        self.cursor_row = 0;
        self.hardware_cursor_row = 0;
        self.max_lines_rendered = 0;
        self.previous_viewport_top = 0;
    }

    fn before_terminal_stop(&mut self, core: &mut TuiCore, options: &TuiStopOptions) {
        if options.preserve_screen || self.previous_lines.is_empty() {
            return;
        }
        let mut terminal = core.terminal.borrow_mut();
        terminal.write(" ");
        let target_row = self.previous_lines.len() as i64;
        let diff = target_row - self.hardware_cursor_row;
        if diff > 0 {
            terminal.write(&format!("\x1b[{diff}B"));
        } else if diff < 0 {
            terminal.write(&format!("\x1b[{}A", -diff));
        }
        terminal.write("\r\n");
    }

    fn do_render(&mut self, core: &mut TuiCore) -> Result<(), TuiError> {
        if core.stopped {
            return Ok(());
        }
        let width = core.terminal.borrow().columns() as i64;
        let height = core.terminal.borrow().rows() as i64;
        let width_changed = self.previous_width != 0 && self.previous_width != width;
        let height_changed = self.previous_height != 0 && self.previous_height != height;
        let previous_buffer_length = if self.previous_height > 0 {
            self.previous_viewport_top + self.previous_height
        } else {
            height
        };
        let mut prev_viewport_top = if height_changed {
            (previous_buffer_length - height).max(0)
        } else {
            self.previous_viewport_top
        };
        let mut viewport_top = prev_viewport_top;
        let mut hardware_cursor_row = self.hardware_cursor_row;

        let rendered = core.render_children(width);
        let stripped: Vec<String> = rendered
            .iter()
            .map(|line| strip_osc133_zone_prefix(line).to_string())
            .collect();
        let mut new_lines = core.resolve_fake_cursors(&stripped);

        if core.has_overlay_entries() {
            new_lines = core.composite_overlays(new_lines, width, height);
        }

        let cursor_pos = core.extract_cursor_position(&mut new_lines, height);

        let new_lines = core.apply_line_resets(new_lines);

        if self.previous_lines.is_empty() && !width_changed && !height_changed {
            self.log_redraw(core, "first render", new_lines.len(), height)?;
            self.full_render(core, new_lines, false, height, width, cursor_pos);
            return Ok(());
        }

        if width_changed {
            self.log_redraw(
                core,
                &format!(
                    "terminal width changed ({} -> {width})",
                    self.previous_width
                ),
                new_lines.len(),
                height,
            )?;
            self.full_render(core, new_lines, true, height, width, cursor_pos);
            return Ok(());
        }

        if height_changed && !is_termux_session(core) {
            self.log_redraw(
                core,
                &format!(
                    "terminal height changed ({} -> {height})",
                    self.previous_height
                ),
                new_lines.len(),
                height,
            )?;
            self.full_render(core, new_lines, true, height, width, cursor_pos);
            return Ok(());
        }

        if core.get_clear_on_shrink()
            && (new_lines.len() as i64) < self.max_lines_rendered
            && !core.has_overlay_entries()
        {
            self.log_redraw(
                core,
                &format!(
                    "clearOnShrink (maxLinesRendered={})",
                    self.max_lines_rendered
                ),
                new_lines.len(),
                height,
            )?;
            self.full_render(core, new_lines, true, height, width, cursor_pos);
            return Ok(());
        }

        let mut first_changed: i64 = -1;
        let mut last_changed: i64 = -1;
        let max_lines = new_lines.len().max(self.previous_lines.len());
        for i in 0..max_lines {
            let old_line = self.previous_lines.get(i).map_or("", String::as_str);
            let new_line = new_lines.get(i).map_or("", String::as_str);
            if old_line != new_line {
                if first_changed == -1 {
                    first_changed = i as i64;
                }
                last_changed = i as i64;
            }
        }
        let appended_lines = new_lines.len() > self.previous_lines.len();
        if appended_lines {
            if first_changed == -1 {
                first_changed = self.previous_lines.len() as i64;
            }
            last_changed = new_lines.len() as i64 - 1;
        }
        if first_changed != -1 {
            let (first, last) =
                self.expand_changed_range_for_kitty_images(first_changed, last_changed, &new_lines);
            first_changed = first;
            last_changed = last;
        }
        let append_start = appended_lines
            && first_changed == self.previous_lines.len() as i64
            && first_changed > 0;

        if first_changed == -1 {
            self.position_hardware_cursor(core, cursor_pos, new_lines.len() as i64);
            self.previous_viewport_top = prev_viewport_top;
            self.previous_height = height;
            return Ok(());
        }

        if first_changed >= new_lines.len() as i64 {
            if self.previous_lines.len() > new_lines.len() {
                let mut output = BoundedTerminalWriter::new(Rc::clone(&core.terminal));
                output.append("\x1b[?2026h");
                output.append(&self.delete_changed_kitty_images(first_changed, last_changed));
                let target_row = (new_lines.len() as i64 - 1).max(0);
                if target_row < prev_viewport_top {
                    self.log_redraw(
                        core,
                        &format!(
                            "deleted lines moved viewport up ({target_row} < {prev_viewport_top})"
                        ),
                        new_lines.len(),
                        height,
                    )?;
                    self.full_render(core, new_lines, true, height, width, cursor_pos);
                    return Ok(());
                }
                let diff = line_diff(
                    hardware_cursor_row,
                    prev_viewport_top,
                    viewport_top,
                    target_row,
                );
                if diff > 0 {
                    output.append(&format!("\x1b[{diff}B"));
                } else if diff < 0 {
                    output.append(&format!("\x1b[{}A", -diff));
                }
                output.append("\r");
                let extra_lines = (self.previous_lines.len() - new_lines.len()) as i64;
                if extra_lines > height {
                    self.log_redraw(
                        core,
                        &format!("extraLines > height ({extra_lines} > {height})"),
                        new_lines.len(),
                        height,
                    )?;
                    self.full_render(core, new_lines, true, height, width, cursor_pos);
                    return Ok(());
                }
                let clear_start_offset = if new_lines.is_empty() { 0 } else { 1 };
                if extra_lines > 0 && clear_start_offset > 0 {
                    output.append(&format!("\x1b[{clear_start_offset}B"));
                }
                for i in 0..extra_lines {
                    output.append("\r\x1b[2K");
                    if i < extra_lines - 1 {
                        output.append("\x1b[1B");
                    }
                }
                let move_back = (extra_lines - 1 + clear_start_offset).max(0);
                if move_back > 0 {
                    output.append(&format!("\x1b[{move_back}A"));
                }
                output.append("\x1b[?2026l");
                output.flush();
                self.cursor_row = target_row;
                self.hardware_cursor_row = target_row;
            }
            self.position_hardware_cursor(core, cursor_pos, new_lines.len() as i64);
            self.previous_kitty_image_ids = collect_kitty_image_ids(&new_lines);
            self.previous_lines = new_lines;
            self.previous_width = width;
            self.previous_height = height;
            self.previous_viewport_top = prev_viewport_top;
            return Ok(());
        }

        if first_changed < prev_viewport_top {
            self.log_redraw(
                core,
                &format!("firstChanged < viewportTop ({first_changed} < {prev_viewport_top})"),
                new_lines.len(),
                height,
            )?;
            self.full_render(core, new_lines, true, height, width, cursor_pos);
            return Ok(());
        }

        let mut output = BoundedTerminalWriter::new(Rc::clone(&core.terminal));
        output.append("\x1b[?2026h");
        output.append(&self.delete_changed_kitty_images(first_changed, last_changed));
        let prev_viewport_bottom = prev_viewport_top + height - 1;
        let move_target_row = if append_start {
            first_changed - 1
        } else {
            first_changed
        };
        if move_target_row > prev_viewport_bottom {
            let current_screen_row = (hardware_cursor_row - prev_viewport_top)
                .min(height - 1)
                .max(0);
            let move_to_bottom = height - 1 - current_screen_row;
            if move_to_bottom > 0 {
                output.append(&format!("\x1b[{move_to_bottom}B"));
            }
            let scroll = move_target_row - prev_viewport_bottom;
            output.append(&"\r\n".repeat(scroll as usize));
            prev_viewport_top += scroll;
            viewport_top += scroll;
            hardware_cursor_row = move_target_row;
        }

        let diff = line_diff(
            hardware_cursor_row,
            prev_viewport_top,
            viewport_top,
            move_target_row,
        );
        if diff > 0 {
            output.append(&format!("\x1b[{diff}B"));
        } else if diff < 0 {
            output.append(&format!("\x1b[{}A", -diff));
        }

        output.append(if append_start { "\r\n" } else { "\r" });

        let render_end = last_changed.min(new_lines.len() as i64 - 1);
        let mut i = first_changed;
        while i <= render_end {
            if i > first_changed {
                output.append("\r\n");
            }
            let line = &new_lines[i as usize];
            let is_image = is_image_line(line);
            let reserved = if is_image {
                kitty_image_reserved_rows(&new_lines, i, render_end)
            } else {
                1
            };
            if reserved > 1 {
                if reserved > height {
                    self.log_redraw(
                        core,
                        &format!("kitty image taller than screen ({reserved} > {height})"),
                        new_lines.len(),
                        height,
                    )?;
                    self.full_render(core, new_lines, true, height, width, cursor_pos);
                    return Ok(());
                }
                output.append("\x1b[2K");
                for _ in 1..reserved {
                    output.append("\r\n\x1b[2K");
                }
                output.append(&format!("\x1b[{}A", reserved - 1));
                output.append(line);
                output.append(&format!("\x1b[{}B", reserved - 1));
                i += reserved;
                continue;
            }

            output.append("\x1b[2K");
            if !is_image && cell_width(line) > width {
                let crash_log_path = Path::new(
                    core.log_directory
                        .clone()
                        .unwrap_or_else(|| core.env.host.tmp_dir())
                        .as_str(),
                )
                .join(TUI_CRASH_LOG)
                .to_string_lossy()
                .into_owned();
                let mut crash_data = vec![
                    format!("Crash at {}", core.env.host.iso_timestamp()),
                    format!("Terminal width: {width}"),
                    format!("Line {i} visible width: {}", cell_width(line)),
                    String::new(),
                    "=== All rendered lines ===".to_string(),
                ];
                for (index, rendered_line) in new_lines.iter().enumerate() {
                    crash_data.push(format!(
                        "[{index}] (w={}) {rendered_line}",
                        cell_width(rendered_line)
                    ));
                }
                crash_data.push(String::new());
                let crash_log_status =
                    match core
                        .env
                        .host
                        .write_file(&crash_log_path, &crash_data.join("\n"), false)
                    {
                        Ok(()) => format!("Debug log written to: {crash_log_path}"),
                        Err(error) => {
                            format!("Could not write debug log to {crash_log_path}: {error}")
                        }
                    };
                let line_width = cell_width(line);
                core.stop_with(self, TuiStopOptions::default());
                let message = [
                    format!("Rendered line {i} exceeds terminal width ({line_width} > {width})."),
                    String::new(),
                    "This is likely caused by a custom TUI component not truncating its output."
                        .to_string(),
                    "Use visibleWidth() to measure and truncateToWidth() to truncate lines."
                        .to_string(),
                    String::new(),
                    crash_log_status,
                ]
                .join("\n");
                return Err(TuiError(message));
            }
            output.append(line);
            i += 1;
        }

        let mut final_cursor_row = render_end;

        if self.previous_lines.len() > new_lines.len() {
            if render_end < new_lines.len() as i64 - 1 {
                let move_down = new_lines.len() as i64 - 1 - render_end;
                output.append(&format!("\x1b[{move_down}B"));
                final_cursor_row = new_lines.len() as i64 - 1;
            }
            let extra_lines = self.previous_lines.len() - new_lines.len();
            for _ in new_lines.len()..self.previous_lines.len() {
                output.append("\r\n\x1b[2K");
            }
            output.append(&format!("\x1b[{extra_lines}A"));
        }

        output.append("\x1b[?2026l");

        if product_env(core.env.host.as_ref()).tui_debug() {
            let debug_path = Path::new("/tmp/tui")
                .join(format!("render-{}.log", core.env.host.unique_suffix()))
                .to_string_lossy()
                .into_owned();
            let cursor_json = match cursor_pos {
                Some((row, col)) => json!({ "row": row, "col": col }).to_string(),
                None => "null".to_string(),
            };
            let debug_data = [
                format!("firstChanged: {first_changed}"),
                format!("viewportTop: {viewport_top}"),
                format!("cursorRow: {}", self.cursor_row),
                format!("height: {height}"),
                format!("lineDiff: {diff}"),
                format!("hardwareCursorRow: {hardware_cursor_row}"),
                format!("renderEnd: {render_end}"),
                format!("finalCursorRow: {final_cursor_row}"),
                format!("cursorPos: {cursor_json}"),
                format!("newLines.length: {}", new_lines.len()),
                format!("previousLines.length: {}", self.previous_lines.len()),
                String::new(),
                "=== newLines ===".to_string(),
                serde_json::to_string_pretty(&new_lines).unwrap_or_default(),
                String::new(),
                "=== previousLines ===".to_string(),
                serde_json::to_string_pretty(&self.previous_lines).unwrap_or_default(),
                String::new(),
                "=== buffer ===".to_string(),
                format!("[{} chars written in bounded chunks]", output.length()),
            ]
            .join("\n");
            core.env
                .host
                .write_file(&debug_path, &debug_data, false)
                .map_err(TuiError)?;
        }

        output.flush();

        self.cursor_row = (new_lines.len() as i64 - 1).max(0);
        self.hardware_cursor_row = final_cursor_row;
        self.max_lines_rendered = self.max_lines_rendered.max(new_lines.len() as i64);
        self.previous_viewport_top = prev_viewport_top.max(final_cursor_row - height + 1);

        self.position_hardware_cursor(core, cursor_pos, new_lines.len() as i64);

        self.previous_kitty_image_ids = collect_kitty_image_ids(&new_lines);
        self.previous_lines = new_lines;
        self.previous_width = width;
        self.previous_height = height;
        Ok(())
    }
}
