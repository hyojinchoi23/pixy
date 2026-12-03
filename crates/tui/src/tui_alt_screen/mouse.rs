use super::*;

use crate::layout::{
    get_layout_boxes_at, get_scroll_view_box, get_scroll_views_at, get_scrollbar_geometry,
};
use crate::layout_node::Overscroll;
use crate::native_platform::Platform;
use crate::tui::{
    TuiMouseButton, TuiMouseDispatchResult, TuiMouseEvent, TuiMouseEventType, dispatch_mouse_event,
    retarget_mouse_event,
};

impl AltScreen {
    pub(super) fn decode_mouse_button(button: i64) -> TuiMouseButton {
        match button & 3 {
            0 => TuiMouseButton::Left,
            1 => TuiMouseButton::Middle,
            2 => TuiMouseButton::Right,
            _ => TuiMouseButton::None,
        }
    }

    pub(super) fn create_mouse_event(
        &self,
        core: &TuiCore,
        kind: TuiMouseEventType,
        button: i64,
        (x, y): (i64, i64),
        extra: MouseEventExtra,
    ) -> TuiMouseEvent {
        let (columns, rows) = Self::terminal_size(core);
        TuiMouseEvent {
            kind,
            button: if kind == TuiMouseEventType::Wheel {
                TuiMouseButton::None
            } else {
                Self::decode_mouse_button(button)
            },
            x,
            y,
            screen_x: x,
            screen_y: y,
            width: columns.max(1),
            height: rows.max(1),
            shift: (button & 4) != 0,
            alt: (button & 8) != 0,
            ctrl: (button & 16) != 0,
            wheel_delta: extra.wheel_delta,
            click_count: extra.click_count,
        }
    }

    pub(super) fn dispatch_mouse_to_layout(
        &self,
        event: &TuiMouseEvent,
    ) -> Option<TuiMouseDispatchResult> {
        let layout = self.current_layout.as_ref()?;
        let mut visited: Vec<ComponentRef> = Vec::new();
        for layout_box in get_layout_boxes_at(layout, event.screen_x, event.screen_y) {
            if visited
                .iter()
                .any(|seen| same_component(seen, &layout_box.component))
            {
                continue;
            }
            {
                let component = layout_box.component.borrow();
                if component.layout_node().is_some() && component.uses_container_mouse_dispatch() {
                    continue;
                }
            }
            visited.push(Rc::clone(&layout_box.component));
            let local = TuiMouseEvent {
                x: event.screen_x - layout_box.rect.x,
                y: event.screen_y - layout_box.rect.y,
                width: layout_box.rect.width,
                height: layout_box.rect.height,
                ..event.clone()
            };
            if let Some(result) = dispatch_mouse_event(&layout_box.component, &local) {
                return Some(result);
            }
        }
        None
    }

    pub(super) fn apply_mouse_dispatch_result(
        &mut self,
        core: &mut TuiCore,
        event: &TuiMouseEvent,
        result: &TuiMouseDispatchResult,
    ) -> bool {
        let focus_target = core.resolve_mouse_focus_target(
            result
                .focus_target
                .as_ref()
                .unwrap_or(&result.target.component),
        );
        let focus_changed = result.focus
            && !core
                .get_focused_component()
                .is_some_and(|focused| same_component(&focused, &focus_target));
        if result.focus {
            core.set_focus(Some(focus_target));
        }
        if result.capture {
            self.mouse_capture = Some(result.target.clone());
        }
        result.render.unwrap_or(
            focus_changed
                || matches!(
                    event.kind,
                    TuiMouseEventType::Press
                        | TuiMouseEventType::Click
                        | TuiMouseEventType::Drag
                        | TuiMouseEventType::Wheel
                ),
        )
    }

    fn dispatch_mouse_to_target(
        event: &TuiMouseEvent,
        target: &TuiMouseDispatchTarget,
    ) -> Option<TuiMouseDispatchResult> {
        dispatch_mouse_event(&target.component, &retarget_mouse_event(event, target))
    }

    fn get_component_click_count(
        &mut self,
        core: &TuiCore,
        target: &TuiMouseDispatchTarget,
        x: i64,
        y: i64,
    ) -> u32 {
        let now = core.clock();
        let count = match &self.last_component_click {
            Some(previous)
                if now - previous.timestamp <= DOUBLE_CLICK_INTERVAL_MS
                    && same_component(&previous.component, &target.component)
                    && previous.x == x
                    && previous.y == y =>
            {
                (previous.count % 3) + 1
            }
            _ => 1,
        };
        self.last_component_click = Some(ComponentClick {
            timestamp: now,
            count,
            component: Rc::clone(&target.component),
            x,
            y,
        });
        count
    }

    pub(super) fn clear_component_mouse_gesture(&mut self) {
        self.mouse_capture = None;
        self.mouse_press_target = None;
        self.mouse_press_point = None;
        self.mouse_press_moved = false;
    }

    pub(super) fn handle_mouse_event(&mut self, core: &mut TuiCore, raw: SgrMouseEvent) {
        let is_motion = (raw.button & 32) != 0;
        let kind = if raw.release {
            TuiMouseEventType::Release
        } else if is_motion {
            if Self::decode_mouse_button(raw.button) == TuiMouseButton::None {
                TuiMouseEventType::Move
            } else {
                TuiMouseEventType::Drag
            }
        } else {
            TuiMouseEventType::Press
        };
        let event = self.create_mouse_event(
            core,
            kind,
            raw.button,
            (raw.x, raw.y),
            MouseEventExtra::default(),
        );

        if let Some(target) = self
            .mouse_capture
            .clone()
            .or_else(|| self.mouse_press_target.clone())
        {
            if let Some((px, py)) = self.mouse_press_point
                && (raw.x != px || raw.y != py)
            {
                self.mouse_press_moved = true;
                self.last_component_click = None;
            }
            let mut render = false;
            if let Some(result) = Self::dispatch_mouse_to_target(&event, &target) {
                render = self.apply_mouse_dispatch_result(core, &event, &result);
            }
            if raw.release {
                if !self.mouse_press_moved && self.mouse_press_point == Some((raw.x, raw.y)) {
                    let count = self.get_component_click_count(core, &target, raw.x, raw.y);
                    let click_event = self.create_mouse_event(
                        core,
                        TuiMouseEventType::Click,
                        raw.button,
                        (raw.x, raw.y),
                        MouseEventExtra {
                            wheel_delta: None,
                            click_count: Some(count),
                        },
                    );
                    if let Some(result) = Self::dispatch_mouse_to_target(&click_event, &target) {
                        render =
                            self.apply_mouse_dispatch_result(core, &click_event, &result) || render;
                    }
                }
                self.clear_component_mouse_gesture();
            }
            if render {
                core.request_render_soft();
            }
            return;
        }

        if self.handle_search_mouse_event(core, raw) {
            return;
        }

        let (hit, overlay_result) = core.dispatch_mouse_to_overlay(&event);
        if !hit {
            if self.handle_scroll_to_end_indicator_mouse_event(core, raw) {
                return;
            }
            let scrollbar_handled = self.handle_scrollbar_mouse_event(core, raw);
            if self.scrollbar_drag.is_none() {
                self.update_scrollbar_hover(core, raw.x, raw.y);
            }
            if scrollbar_handled {
                return;
            }
        } else {
            self.stop_scrollbar_hover();
        }

        let result = overlay_result.or_else(|| {
            if hit {
                None
            } else {
                self.dispatch_mouse_to_layout(&event)
            }
        });
        if let Some(result) = result {
            let render = self.apply_mouse_dispatch_result(core, &event, &result);
            if kind == TuiMouseEventType::Press {
                self.clear_text_selection();
                self.mouse_press_target = Some(result.target.clone());
                self.mouse_press_point = Some((raw.x, raw.y));
                self.mouse_press_moved = false;
            }
            if render {
                core.request_render_soft();
            }
            return;
        }

        if self.handle_right_click_paste(core, raw) {
            return;
        }
        self.handle_selection_mouse_event(core, raw);
    }

    pub(super) fn route_wheel(&mut self, core: &mut TuiCore, event: WheelEvent, delta: i64) {
        let mut remaining = delta;
        let mut seen: Vec<ScrollViewRef> = Vec::new();
        if let Some(layout) = &self.current_layout {
            for scroll_view in get_scroll_views_at(layout, event.x, event.y) {
                seen.push(Rc::clone(&scroll_view));
                remaining = scroll_view.borrow_mut().scroll_by(remaining);
                if remaining == 0 || scroll_view.borrow().overscroll() == Overscroll::Contain {
                    break;
                }
            }
        }
        let primary = self.primary_scroll_view();
        if remaining != 0 && !seen.iter().any(|view| same_scroll_view(view, &primary)) {
            primary.borrow_mut().scroll_by(remaining);
        }
        self.update_scrollbar_hover(core, event.x, event.y);
        core.request_view_render();
    }

    fn handle_right_click_paste(&mut self, core: &TuiCore, event: SgrMouseEvent) -> bool {
        let Some(paste) = self.on_right_click_paste.clone() else {
            return false;
        };
        if core.env.host.platform() != Platform::Win32
            || self.terminal_pastes_on_right_click(core)
            || event.release
            || event.button != 2
        {
            return false;
        }
        paste();
        true
    }

    fn terminal_pastes_on_right_click(&self, core: &TuiCore) -> bool {
        core.env.host.env("TERM_PROGRAM").is_some_and(|program| {
            RIGHT_CLICK_PASTING_TERMINALS.contains(&program.to_lowercase().as_str())
        })
    }

    fn handle_scroll_to_end_indicator_mouse_event(
        &mut self,
        core: &mut TuiCore,
        event: SgrMouseEvent,
    ) -> bool {
        let Some(rect) = &self.scroll_to_end_indicator_rect else {
            return false;
        };
        if event.release || (event.button & 32) != 0 || (event.button & 3) != 0 {
            return false;
        }
        if event.y != rect.row || event.x < rect.column || event.x >= rect.column + rect.width {
            return false;
        }
        self.scroll_to_bottom(core);
        true
    }

    fn get_scrollbar_target_at(
        &self,
        core: &TuiCore,
        x: i64,
        y: i64,
        include_hidden_auto: bool,
    ) -> Option<ScrollbarTarget> {
        if core.has_overlay() {
            return None;
        }
        let layout = self.current_layout.as_ref()?;
        for scroll_view in get_scroll_views_at(layout, x, y) {
            let geometry = get_scroll_view_box(layout, &scroll_view)
                .and_then(|layout_box| get_scrollbar_geometry(layout_box, include_hidden_auto));
            if let Some(geometry) = geometry
                && x == geometry.column
                && y >= geometry.track_top
                && y < geometry.track_top + geometry.track_height
            {
                return Some(ScrollbarTarget {
                    scroll_view,
                    geometry,
                });
            }
        }
        None
    }

    fn set_scrollbar_hover(&mut self, scroll_view: Option<ScrollViewRef>) {
        if same_optional_scroll_view(&scroll_view, &self.scrollbar_hover) {
            return;
        }
        if let Some(previous) = &self.scrollbar_hover {
            previous.borrow_mut().set_scrollbar_active(false);
        }
        self.scrollbar_hover = scroll_view;
        if let Some(current) = &self.scrollbar_hover {
            current.borrow_mut().set_scrollbar_active(true);
        }
    }

    pub(super) fn update_scrollbar_hover(&mut self, core: &TuiCore, x: i64, y: i64) {
        let target = self
            .get_scrollbar_target_at(core, x, y, true)
            .map(|target| target.scroll_view);
        self.set_scrollbar_hover(target);
    }

    pub(super) fn stop_scrollbar_hover(&mut self) {
        self.set_scrollbar_hover(None);
    }

    fn scroll_scrollbar_to_pointer(
        scroll_view: &ScrollViewRef,
        geometry: &crate::layout::ScrollbarGeometry,
        pointer_y: i64,
        grab_offset: i64,
    ) {
        let max_thumb_offset = geometry.track_height - geometry.thumb_height;
        let thumb_offset =
            0.max(max_thumb_offset.min(pointer_y - geometry.track_top - grab_offset));
        let scroll_top = if max_thumb_offset == 0 {
            0
        } else {
            crate::js::round(
                thumb_offset as f64 / max_thumb_offset as f64 * geometry.max_scroll_top as f64,
            ) as i64
        };
        scroll_view.borrow_mut().scroll_to(scroll_top, false);
    }

    fn handle_scrollbar_mouse_event(&mut self, core: &TuiCore, event: SgrMouseEvent) -> bool {
        if let Some(drag) = &self.scrollbar_drag {
            if event.release {
                self.stop_scrollbar_drag();
                return true;
            }
            let geometry = self.current_layout.as_ref().and_then(|layout| {
                get_scroll_view_box(layout, &drag.scroll_view)
                    .and_then(|layout_box| get_scrollbar_geometry(layout_box, false))
            });
            if let Some(geometry) = geometry {
                Self::scroll_scrollbar_to_pointer(
                    &drag.scroll_view,
                    &geometry,
                    event.y,
                    drag.grab_offset,
                );
            }
            return true;
        }

        if event.release || (event.button & 32) != 0 || (event.button & 3) != 0 {
            return false;
        }
        let Some(target) = self.get_scrollbar_target_at(core, event.x, event.y, false) else {
            return false;
        };
        self.stop_selection_auto_scroll();
        self.selection_press_active = false;
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_granularity = SelectionGranularity::Character;
        self.selection_initial_range = None;
        self.last_click = None;
        self.pressed_url = None;
        self.selection_dragged = false;
        self.set_scrollbar_hover(Some(Rc::clone(&target.scroll_view)));
        let geometry = target.geometry;
        let on_thumb =
            event.y >= geometry.thumb_top && event.y < geometry.thumb_top + geometry.thumb_height;
        let grab_offset = if on_thumb {
            event.y - geometry.thumb_top
        } else {
            geometry.thumb_height / 2
        };
        if !on_thumb {
            Self::scroll_scrollbar_to_pointer(&target.scroll_view, &geometry, event.y, grab_offset);
        }
        self.scrollbar_drag = Some(ScrollbarDrag {
            scroll_view: target.scroll_view,
            grab_offset,
        });
        true
    }

    pub(super) fn stop_scrollbar_drag(&mut self) {
        self.scrollbar_drag = None;
    }
}
