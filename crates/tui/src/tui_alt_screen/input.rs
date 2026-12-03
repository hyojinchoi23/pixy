use super::*;

use crate::keys::is_key_release;
use crate::layout::get_scroll_view_box;
use crate::tui::{InputListenerOutcome, TuiMouseEventType};
use crate::wheel_scroll::WheelDirection;

fn consume() -> Option<InputListenerOutcome> {
    Some(InputListenerOutcome {
        consume: true,
        data: None,
    })
}

fn parse_number(text: &str) -> i64 {
    text.parse::<i64>().unwrap_or(i64::MAX)
}

fn parse_sgr(data: &str) -> Option<(i64, i64, i64, bool)> {
    let body = data.strip_prefix("\x1b[<")?;
    let release = match body.chars().last()? {
        'M' => false,
        'm' => true,
        _ => return None,
    };
    let body = &body[..body.len() - 1];
    let mut parts = body.split(';');
    let (button, x, y) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(button) || !digits(x) || !digits(y) {
        return None;
    }
    Some((
        parse_number(button),
        parse_number(x),
        parse_number(y),
        release,
    ))
}

fn parse_x10(data: &str) -> Option<(i64, i64, i64)> {
    let units: Vec<u16> = data.encode_utf16().collect();
    if units.len() != 6
        || units[0] != 0x1b
        || units[1] != u16::from(b'[')
        || units[2] != u16::from(b'M')
    {
        return None;
    }
    Some((
        i64::from(units[3]) - 32,
        i64::from(units[4]) - 33,
        i64::from(units[5]) - 33,
    ))
}

fn parse_wheel_event(data: &str) -> Option<WheelEvent> {
    let (button, x, y) = if let Some((button, x, y, _)) = parse_sgr(data) {
        (button, x - 1, y - 1)
    } else {
        parse_x10(data)?
    };
    if (button & 64) == 0 {
        return None;
    }
    let direction = button & 3;
    if direction != 0 && direction != 1 {
        return None;
    }
    Some(WheelEvent {
        direction: if direction == 0 { -1 } else { 1 },
        x,
        y,
        button,
    })
}

fn parse_sgr_mouse_event(data: &str) -> Option<SgrMouseEvent> {
    let (button, x, y, release) = parse_sgr(data)?;
    Some(SgrMouseEvent {
        button,
        x: x - 1,
        y: y - 1,
        release,
    })
}

fn is_mouse_sequence(data: &str) -> bool {
    parse_sgr(data).is_some() || data.encode_utf16().count() == 6 && data.starts_with("\x1b[M")
}

fn is_prompt_start(line: &str) -> bool {
    line.strip_prefix("\x1b]133;A")
        .is_some_and(|rest| rest.starts_with('\x07') || rest.starts_with("\x1b\\"))
}

impl AltScreen {
    fn should_defer_viewport_input(&self, core: &TuiCore) -> bool {
        if core
            .get_focused_component()
            .is_some_and(|focused| focused.borrow().captures_viewport_input())
        {
            return true;
        }
        let search_focused = self
            .active_search
            .as_ref()
            .and_then(|search| search.overlay)
            .is_some_and(|handle| core.overlay_is_focused(handle));
        core.is_overlay_focused() && !search_focused
    }

    fn scroll_to_prompt(&mut self, core: &mut TuiCore, direction: i64) {
        let Some(layout) = &self.current_layout else {
            return;
        };
        let scroll_view = self.primary_scroll_view();
        let Some(lines) = get_scroll_view_box(layout, &scroll_view)
            .and_then(|layout_box| layout_box.scroll_content_lines.clone())
        else {
            return;
        };
        let mut row = scroll_view.borrow().scroll_top() + direction;
        while row >= 0 && (row as usize) < lines.len() {
            if is_prompt_start(&lines[row as usize]) {
                scroll_view.borrow_mut().scroll_to(row, false);
                core.request_view_render();
                return;
            }
            row += direction;
        }
    }

    pub(super) fn handle_input(
        &mut self,
        core: &mut TuiCore,
        data: &str,
    ) -> Option<InputListenerOutcome> {
        self.apply_pending_search_query(core);
        self.sync_implicit_document(core);
        if data == FOCUS_OUT {
            let had_active_selection = self.selection_press_active;
            let had_non_empty_active_selection =
                had_active_selection && self.get_selection_bounds().is_some();
            self.selection_press_active = false;
            self.stop_selection_auto_scroll();
            self.stop_scrollbar_hover();
            if let Some(search) = &self.active_search
                && search
                    .component
                    .borrow_mut()
                    .set_hovered_navigation_direction(None)
            {
                core.request_render_soft();
            }
            self.stop_scrollbar_drag();
            self.pressed_url = None;
            self.selection_dragged = false;
            self.clear_component_mouse_gesture();
            self.last_component_click = None;
            if had_active_selection {
                self.selection_anchor = None;
                self.selection_focus = None;
                self.selection_granularity = SelectionGranularity::Character;
                self.selection_initial_range = None;
                if had_non_empty_active_selection {
                    core.request_render_soft();
                }
            }
            self.last_click = None;
            return consume();
        }
        if data == FOCUS_IN {
            return consume();
        }

        if let Some(wheel) = parse_wheel_event(data) {
            let direction = if wheel.direction < 0 {
                WheelDirection::Backward
            } else {
                WheelDirection::Forward
            };
            let lines = self.wheel_scroll.next(direction, core.clock()) as i64;
            let wheel_delta = wheel.direction
                * if (wheel.button & 8) != 0 {
                    lines * ALT_WHEEL_SCROLL_MULTIPLIER
                } else {
                    lines
                };
            let event = self.create_mouse_event(
                core,
                TuiMouseEventType::Wheel,
                wheel.button,
                (wheel.x, wheel.y),
                MouseEventExtra {
                    wheel_delta: Some(wheel_delta as f64),
                    click_count: None,
                },
            );
            let (hit, overlay_result) = core.dispatch_mouse_to_overlay(&event);
            let result = overlay_result.or_else(|| {
                if hit {
                    None
                } else {
                    self.dispatch_mouse_to_layout(&event)
                }
            });
            if let Some(result) = result {
                if self.apply_mouse_dispatch_result(core, &event, &result) {
                    core.request_render_soft();
                }
                return consume();
            }
            self.route_wheel(core, wheel, wheel_delta);
            return consume();
        }
        if let Some(mouse_event) = parse_sgr_mouse_event(data) {
            self.handle_mouse_event(core, mouse_event);
            return consume();
        }
        if is_mouse_sequence(data) {
            return consume();
        }

        let keys = Rc::clone(&self.keys);
        let kitty = core.terminal.borrow().kitty_protocol_active();
        keys.keyboard()
            .borrow_mut()
            .set_kitty_protocol_active(kitty);
        let is_release = is_key_release(data);
        if keys.matches(data, "tui.altScreen.search") {
            if !is_release {
                self.toggle_search(core);
            }
            return consume();
        }
        let search_focused = self
            .active_search
            .as_ref()
            .and_then(|search| search.overlay)
            .is_some_and(|handle| core.overlay_is_focused(handle));
        if search_focused {
            if keys.matches(data, "tui.altScreen.searchNext") {
                if !is_release {
                    self.navigate_search(core, 1);
                }
                return consume();
            }
            if keys.matches(data, "tui.altScreen.searchPrevious") {
                if !is_release {
                    self.navigate_search(core, -1);
                }
                return consume();
            }
            if keys.matches(data, "tui.altScreen.searchClose") {
                if !is_release {
                    self.close_search(core);
                }
                return consume();
            }
        }
        if self.should_defer_viewport_input(core) {
            return None;
        }
        let viewport_height = || self.primary_scroll_view().borrow().viewport_height();
        if keys.matches(data, "tui.altScreen.pageUp") {
            if !is_release {
                let lines = 1.max(viewport_height() - PAGE_SCROLL_OVERLAP);
                self.scroll_by(core, -lines);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.pageDown") {
            if !is_release {
                let lines = 1.max(viewport_height() - PAGE_SCROLL_OVERLAP);
                self.scroll_by(core, lines);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.halfPageUp") {
            if !is_release {
                let lines = 1.max(viewport_height() / 2);
                self.scroll_by(core, -lines);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.halfPageDown") {
            if !is_release {
                let lines = 1.max(viewport_height() / 2);
                self.scroll_by(core, lines);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.lineUp") {
            if !is_release {
                self.scroll_by(core, -1);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.lineDown") {
            if !is_release {
                self.scroll_by(core, 1);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.previousPrompt") {
            if !is_release {
                self.scroll_to_prompt(core, -1);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.nextPrompt") {
            if !is_release {
                self.scroll_to_prompt(core, 1);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.top") {
            if !is_release {
                self.scroll_to_top(core);
            }
            return consume();
        }
        if keys.matches(data, "tui.altScreen.bottom") {
            if !is_release {
                self.scroll_to_bottom(core);
            }
            return consume();
        }
        None
    }
}
