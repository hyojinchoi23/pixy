use super::*;

use crate::layout::{get_scroll_view_box, get_scrollbar_geometry, render_layout_frame_shared};
use crate::terminal_image::{delete_all_kitty_placements, is_image_line};
use crate::tui::{CURSOR_MARKER, cell_width, composite_tui_line, strip_osc133_zone_prefix};
use crate::utils::{slice_by_column, truncate_to_width};

impl AltScreen {
    pub(super) fn before_start(&mut self, core: &mut TuiCore) {
        self.stop_selection_auto_scroll();
        self.selection_press_active = false;
        self.stop_scrollbar_hover();
        self.stop_scrollbar_drag();
        self.flashes.dispose();
        self.alt_screen_active = true;
        let host = Rc::clone(&core.env.host);
        let capabilities = core.env.images.borrow_mut().get_capabilities(&*host);
        self.image_protocol = capabilities.images;
        self.uploaded_kitty_images.clear();
        if capabilities.images == Some(ImageProtocol::Iterm2) {
            self.saved_capabilities = Some(capabilities);
            core.env
                .images
                .borrow_mut()
                .set_capabilities(TerminalCapabilities {
                    images: None,
                    ..capabilities
                });
            core.invalidate_all();
        }
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_granularity = SelectionGranularity::Character;
        self.selection_initial_range = None;
        self.last_click = None;
        self.pressed_url = None;
        self.selection_dragged = false;
        self.clear_component_mouse_gesture();
        self.last_component_click = None;
        TuiScreen::reset_render_state(self);
        let term = host.env("TERM").unwrap_or_default().to_lowercase();
        let multiplexer = host.env("TMUX").is_some()
            || host.env("ZELLIJ").is_some()
            || host.env("STY").is_some()
            || term.starts_with("tmux")
            || term.starts_with("screen");
        let mouse_sequence = if multiplexer {
            ENABLE_BUTTON_MOTION_MOUSE
        } else {
            ENABLE_ALL_MOTION_MOUSE
        };
        core.terminal.borrow_mut().write(&format!(
            "{ENTER_ALT_SCREEN}{DISABLE_AUTOWRAP}{}\x1b[2J\x1b[H\x1b[?25l",
            if self.mouse_enabled {
                mouse_sequence
            } else {
                ""
            }
        ));
    }

    pub(super) fn before_stop(&mut self, core: &mut TuiCore) {
        self.close_search(core);
        self.stop_selection_auto_scroll();
        self.selection_press_active = false;
        self.stop_scrollbar_hover();
        self.stop_scrollbar_drag();
        self.clear_component_mouse_gesture();
        self.flashes.dispose();
        if !self.alt_screen_active {
            return;
        }
        core.terminal.borrow_mut().write(&format!(
            "{BEGIN_SYNCHRONIZED_OUTPUT}{}{}{ENABLE_AUTOWRAP}{END_SYNCHRONIZED_OUTPUT}",
            self.delete_kitty_images(),
            if self.mouse_enabled {
                DISABLE_MOUSE
            } else {
                ""
            }
        ));
        self.uploaded_kitty_images.clear();
    }

    pub(super) fn after_stop(&mut self, core: &mut TuiCore, options: &TuiStopOptions) {
        if !self.alt_screen_active {
            return;
        }
        self.alt_screen_active = false;
        if options.preserve_screen {
            core.terminal.borrow_mut().write(&format!(
                "{BEGIN_SYNCHRONIZED_OUTPUT}{EXIT_ALT_SCREEN}\x1b[?25h{END_SYNCHRONIZED_OUTPUT}"
            ));
        } else {
            let width = (core.terminal.borrow().columns() as i64).max(1);
            let rendered = self.render_document(core, width);
            let stripped: Vec<String> = rendered
                .iter()
                .map(|line| strip_osc133_zone_prefix(line).to_string())
                .collect();
            let document_lines = core.resolve_fake_cursors(&stripped);
            let without_markers: Vec<String> = document_lines
                .iter()
                .map(|line| line.replace(CURSOR_MARKER, ""))
                .collect();
            let last_document: Vec<String> = core
                .apply_line_resets(without_markers)
                .into_iter()
                .map(|line| {
                    if is_image_line(&line) || cell_width(&line) <= width {
                        line
                    } else {
                        slice_by_column(&line, 0.0, width as f64, true)
                    }
                })
                .collect();
            let mut buffer =
                format!("{BEGIN_SYNCHRONIZED_OUTPUT}{EXIT_ALT_SCREEN}{DISABLE_AUTOWRAP}");
            for (row, line) in last_document.iter().enumerate() {
                if row > 0 {
                    buffer.push_str("\r\n");
                }
                buffer.push_str(&format!("\r\x1b[2K{line}"));
            }
            buffer.push_str(&format!(
                "\x1b[0m{ENABLE_AUTOWRAP}\r\n\x1b[?25h{END_SYNCHRONIZED_OUTPUT}"
            ));
            core.terminal.borrow_mut().write(&buffer);
        }
        if let Some(saved) = self.saved_capabilities.take() {
            core.env.images.borrow_mut().set_capabilities(saved);
        }
    }

    pub(super) fn render_frame(&mut self, core: &mut TuiCore) {
        if core.stopped || !self.alt_screen_active {
            return;
        }
        self.apply_pending_search_query(core);
        self.sync_implicit_document(core);
        let (columns, rows) = {
            let terminal = core.terminal.borrow();
            (terminal.columns() as i64, terminal.rows() as i64)
        };
        let width = columns.max(1);
        let height = rows.max(1);
        let root = self
            .layout_root
            .clone()
            .unwrap_or_else(|| Rc::clone(&self.implicit_root));
        let request_view_render = core.handle().view_render_callback();
        let reusable_output = if core.content_changed {
            None
        } else {
            self.current_layout
                .as_ref()
                .map(|layout| &layout.render_cache)
        };
        core.content_changed = false;
        let mut next_layout = render_layout_frame_shared(
            &core.env.images,
            &root,
            width,
            height,
            Rc::clone(&request_view_render),
            reusable_output,
        );
        if self.refresh_search(core, &next_layout) {
            next_layout = render_layout_frame_shared(
                &core.env.images,
                &root,
                width,
                height,
                request_view_render,
                Some(&next_layout.render_cache),
            );
        }
        let stripped: Vec<String> = next_layout
            .lines
            .iter()
            .map(|line| strip_osc133_zone_prefix(line).to_string())
            .collect();
        let mut screen = core.resolve_fake_cursors(&stripped);
        screen = self.apply_search_highlights(screen, &next_layout, columns);
        screen = self.composite_scroll_to_end_indicator(screen, &next_layout, width);
        screen = core.composite_overlays(screen, width, height);
        if screen.len() as i64 > height {
            screen = screen.split_off(screen.len() - height as usize);
        }
        screen = self.apply_selection(screen, Some(&next_layout), columns);
        screen = self.composite_flashes(screen, width, height);

        let cursor_pos = core.extract_cursor_position(&mut screen, height);
        let screen: Vec<String> = core
            .apply_line_resets(screen)
            .into_iter()
            .map(|line| {
                if is_image_line(&line) || cell_width(&line) <= width {
                    line
                } else {
                    slice_by_column(&line, 0.0, width as f64, true)
                }
            })
            .collect();

        let full_redraw = self.previous_screen.is_empty()
            || self.previous_screen_width != width
            || self.previous_screen_height != height;
        let changed_rows: Vec<bool> = screen
            .iter()
            .enumerate()
            .map(|(row, line)| self.previous_screen.get(row) != Some(line))
            .collect();
        let image_anchors_need_redraw = screen.iter().enumerate().any(|(row, line)| {
            changed_rows[row]
                && (is_image_line(line)
                    || is_image_line(self.previous_screen.get(row).map_or("", String::as_str)))
        });
        let kitty = self.image_protocol == Some(ImageProtocol::Kitty);
        let image_cells_need_redraw =
            !image_anchors_need_redraw && kitty && changed_rows.iter().any(|changed| *changed) && {
                let images = core.env.images.borrow();
                screen.iter().enumerate().any(|(row, line)| {
                    let Some(placement_rows) = images.get_kitty_image_placement_rows(line) else {
                        return false;
                    };
                    let mut covered_row = row;
                    while (covered_row as f64) < row as f64 + placement_rows {
                        if changed_rows.get(covered_row).copied().unwrap_or(false) {
                            return true;
                        }
                        covered_row += 1;
                    }
                    false
                })
            };
        let images_need_redraw = image_anchors_need_redraw || image_cells_need_redraw;
        let redraw_images = full_redraw || images_need_redraw;
        let had_uploaded_kitty_images = !self.uploaded_kitty_images.is_empty();
        let (prepared_lines, evicted_image_deletion) = if redraw_images && kitty {
            self.prepare_kitty_screen(core, &screen)
        } else {
            (screen.clone(), String::new())
        };

        let mut buffer = String::from(BEGIN_SYNCHRONIZED_OUTPUT);
        if full_redraw {
            core.full_redraw_count += 1;
            if kitty && had_uploaded_kitty_images {
                buffer.push_str(&delete_all_kitty_placements());
            } else {
                buffer.push_str(&self.delete_kitty_images());
                buffer.push_str("\x1b[2J");
            }
        } else if images_need_redraw {
            if self.image_protocol == Some(ImageProtocol::Iterm2) {
                buffer.push_str("\x1b[2J");
            } else if kitty {
                buffer.push_str(&delete_all_kitty_placements());
            }
        }
        buffer.push_str(&evicted_image_deletion);

        let row_unchanged = |row: usize| {
            !full_redraw && !images_need_redraw && self.previous_screen.get(row) == screen.get(row)
        };
        let draw_kitty_images_last =
            redraw_images && kitty && screen.iter().any(|line| is_image_line(line));
        let prepared = |row: usize| prepared_lines.get(row).map_or("", String::as_str);
        if draw_kitty_images_last {
            for row in 0..height as usize {
                if row_unchanged(row) {
                    continue;
                }
                buffer.push_str(&format!("\x1b[{};1H\x1b[2K", row + 1));
            }
            for row in 0..height as usize {
                if row_unchanged(row) || is_image_line(prepared(row)) {
                    continue;
                }
                buffer.push_str(&format!("\x1b[{};1H{}", row + 1, prepared(row)));
            }
            for row in 0..height as usize {
                if row_unchanged(row) || !is_image_line(prepared(row)) {
                    continue;
                }
                buffer.push_str(&format!("\x1b[{};1H{}", row + 1, prepared(row)));
            }
        } else {
            for row in 0..height as usize {
                if row_unchanged(row) {
                    continue;
                }
                buffer.push_str(&format!("\x1b[{};1H\x1b[2K{}", row + 1, prepared(row)));
            }
        }

        match cursor_pos {
            Some((row, col)) => {
                buffer.push_str(&format!("\x1b[{};{}H", row + 1, width.min(col) + 1));
                buffer.push_str(if core.get_show_hardware_cursor() {
                    "\x1b[?25h"
                } else {
                    "\x1b[?25l"
                });
            }
            None => buffer.push_str("\x1b[?25l"),
        }
        buffer.push_str(END_SYNCHRONIZED_OUTPUT);
        core.terminal.borrow_mut().write(&buffer);

        self.previous_screen = screen;
        self.previous_screen_width = width;
        self.previous_screen_height = height;
        self.current_layout = Some(next_layout);
        self.refresh_timer_components(core);
    }

    fn composite_scroll_to_end_indicator(
        &mut self,
        screen: Vec<String>,
        layout: &LayoutFrame,
        width: i64,
    ) -> Vec<String> {
        self.scroll_to_end_indicator_rect = None;
        let scroll_view = layout
            .primary_scroll_view
            .clone()
            .unwrap_or_else(|| Rc::clone(&self.implicit_state));
        let Some(indicator) = &self.scroll_to_end_indicator else {
            return screen;
        };
        {
            let state = scroll_view.borrow();
            if !state.follow_end() || state.is_following_end() {
                return screen;
            }
        }
        let layout_box = get_scroll_view_box(layout, &scroll_view);
        let Some(clip) = layout_box.map(|layout_box| layout_box.clip) else {
            return screen;
        };
        if clip.width <= 0 || clip.height <= 0 {
            return screen;
        }
        let row = clip.y + clip.height - 1;
        if row < 0
            || row as usize >= screen.len()
            || is_image_line(screen.get(row as usize).map_or("", String::as_str))
        {
            return screen;
        }
        let scrollbar_column = layout_box
            .and_then(|layout_box| get_scrollbar_geometry(layout_box, false))
            .map(|geometry| geometry.column);
        let label =
            truncate_to_width(&indicator(), clip.width as f64, "", false).unwrap_or_default();
        let label_width = cell_width(&label);
        let column = clip.x + (clip.width - label_width).div_euclid(2);
        let right_edge = scrollbar_column.unwrap_or(clip.x + clip.width);
        let available_width = (right_edge - column).max(0);
        let text = truncate_to_width(&label, available_width as f64, "", false).unwrap_or_default();
        let text_width = cell_width(&text);
        if text_width == 0 {
            return screen;
        }
        let mut result = screen;
        result[row as usize] =
            composite_tui_line(&result[row as usize], &text, column, text_width, width);
        self.scroll_to_end_indicator_rect = Some(ScrollToEndIndicatorRect {
            row,
            column,
            width: text_width,
        });
        result
    }

    fn composite_flashes(&mut self, screen: Vec<String>, width: i64, height: i64) -> Vec<String> {
        let rendered = crate::tui::Component::render(&mut self.flashes, width);
        let skip = rendered.len().saturating_sub(height as usize);
        let flash_lines = &rendered[skip..];
        if flash_lines.is_empty() {
            return screen;
        }
        let mut result = screen;
        while (result.len() as i64) < height {
            result.push(String::new());
        }
        for (row, line) in flash_lines.iter().enumerate() {
            let flash_width = cell_width(line);
            if flash_width == 0 {
                continue;
            }
            result[row] =
                composite_tui_line(&result[row], line, width - flash_width, flash_width, width);
        }
        result
    }
}
