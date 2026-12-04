//! Component model, overlays, focus handling, and the differential-rendering core of the TUI.
//!
//! The original relies on shared object references, `process.nextTick`, timers, and signal
//! listeners. Here components are shared as [`ComponentRef`], the caller passes `now` (milliseconds)
//! to [`TuiCore::poll_with`] and every other call that may start or expire a timer, and components
//! reach the TUI through the [`TuiHandle`] command queue instead of a back reference.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

pub use pixy_identity::{
    TUI_CURSOR_MARKER as CURSOR_MARKER, TUI_FAKE_CURSOR_END as FAKE_CURSOR_END,
    TUI_FAKE_CURSOR_START as FAKE_CURSOR_START,
};

use crate::keys::{Keyboard, TerminalEnvironment, is_key_release};
use crate::layout_node::LayoutNode;
use crate::terminal::{Terminal, TerminalEvent};
use crate::terminal_colors::{
    OscColorTarget, RgbColor, TerminalColorScheme, TerminalColors, parse_osc_color_response,
    parse_terminal_color_scheme_report,
};
use crate::terminal_host::TerminalHost;
use crate::terminal_image::{CellDimensions, TerminalImages, is_image_line};
use crate::utils::{
    extract_segments, normalize_terminal_output, slice_by_column, slice_with_width, visible_width,
};

pub type ComponentRef = Rc<RefCell<dyn Component>>;
pub type RenderedLines = Rc<Vec<String>>;

pub fn rendered(lines: Vec<String>) -> RenderedLines {
    Rc::new(lines)
}

pub fn same_component(a: &ComponentRef, b: &ComponentRef) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

pub(crate) fn cell_width(text: &str) -> i64 {
    visible_width(text) as i64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuiMouseEventType {
    Press,
    Release,
    Move,
    Drag,
    Click,
    Wheel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuiMouseButton {
    Left,
    Middle,
    Right,
    None,
}

/// Normalized cell-based mouse event. Coordinates are zero-based.
#[derive(Clone, Debug, PartialEq)]
pub struct TuiMouseEvent {
    pub kind: TuiMouseEventType,
    pub button: TuiMouseButton,
    pub x: i64,
    pub y: i64,
    pub screen_x: i64,
    pub screen_y: i64,
    pub width: i64,
    pub height: i64,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub wheel_delta: Option<f64>,
    pub click_count: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TuiMouseEventResult {
    pub handled: bool,
    pub capture: bool,
    pub focus: bool,
    pub render: Option<bool>,
}

#[derive(Clone)]
pub struct TuiMouseDispatchTarget {
    pub component: ComponentRef,
    pub origin_x: i64,
    pub origin_y: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone)]
pub struct TuiMouseDispatchResult {
    pub capture: bool,
    pub focus: bool,
    pub render: Option<bool>,
    pub target: TuiMouseDispatchTarget,
    pub focus_target: Option<ComponentRef>,
}

#[derive(Clone)]
pub enum MouseResponse {
    Result(TuiMouseEventResult),
    Dispatched(TuiMouseDispatchResult),
}

pub fn dispatch_mouse_event(
    component: &ComponentRef,
    event: &TuiMouseEvent,
) -> Option<TuiMouseDispatchResult> {
    let response = component.borrow_mut().handle_mouse(event)?;
    match response {
        MouseResponse::Dispatched(forwarded) => {
            if forwarded.focus && component.borrow().handles_input() {
                Some(TuiMouseDispatchResult {
                    focus_target: Some(Rc::clone(component)),
                    ..forwarded
                })
            } else {
                Some(forwarded)
            }
        }
        MouseResponse::Result(result) => {
            if !result.handled && !result.capture && !result.focus {
                return None;
            }
            Some(TuiMouseDispatchResult {
                capture: result.capture,
                focus: result.focus,
                render: result.render,
                focus_target: result.focus.then(|| Rc::clone(component)),
                target: TuiMouseDispatchTarget {
                    component: Rc::clone(component),
                    origin_x: event.screen_x - event.x,
                    origin_y: event.screen_y - event.y,
                    width: event.width,
                    height: event.height,
                },
            })
        }
    }
}

pub fn retarget_mouse_event(
    event: &TuiMouseEvent,
    target: &TuiMouseDispatchTarget,
) -> TuiMouseEvent {
    TuiMouseEvent {
        x: event.screen_x - target.origin_x,
        y: event.screen_y - target.origin_y,
        width: target.width,
        height: target.height,
        ..event.clone()
    }
}

pub trait Component {
    fn render(&mut self, width: i64) -> RenderedLines;

    fn handle_input(&mut self, _data: &str) {}

    fn handles_input(&self) -> bool {
        false
    }

    fn handle_mouse(&mut self, _event: &TuiMouseEvent) -> Option<MouseResponse> {
        None
    }

    fn wants_key_release(&self) -> bool {
        false
    }

    fn captures_viewport_input(&self) -> bool {
        false
    }

    fn invalidate(&mut self) {}

    fn is_focusable(&self) -> bool {
        false
    }

    fn set_focused(&mut self, _focused: bool) {}

    fn children(&self) -> Vec<ComponentRef> {
        Vec::new()
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        None
    }

    /// Whether `handle_mouse` is the plain container dispatch by child heights, which a viewport
    /// layout must not apply to a laid-out node.
    fn uses_container_mouse_dispatch(&self) -> bool {
        false
    }

    /// Earliest time at which `poll_timers` has work to do.
    fn timer_deadline(&self) -> Option<f64> {
        None
    }

    /// Run the timers of this component that are due at `now`.
    fn poll_timers(&mut self, _now: f64) {}
}

const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";
const TERMINAL_PALETTE_SIZE: usize = 16;
const TERMINAL_COLOR_REPLY_COUNT: usize = 2 + TERMINAL_PALETTE_SIZE;
const MIN_RENDER_INTERVAL_MS: f64 = 16.0;

pub fn render_fake_cursor(text: &str) -> String {
    format!("{FAKE_CURSOR_START}{text}{FAKE_CURSOR_END}")
}

fn terminal_color_query() -> String {
    let mut query = String::from("\x1b]10;?\x07\x1b]11;?\x07");
    for index in 0..TERMINAL_PALETTE_SIZE {
        query.push_str(&format!("\x1b]4;{index};?\x07"));
    }
    query.push_str("\x1b[c");
    query
}

pub fn strip_osc133_zone_prefix(line: &str) -> &str {
    let mut rest = line;
    while let Some(after) = rest.strip_prefix("\x1b]133;") {
        if !matches!(after.chars().next(), Some('A' | 'B' | 'C')) {
            break;
        }
        let tail = &after[1..];
        match tail
            .strip_prefix('\x07')
            .or_else(|| tail.strip_prefix("\x1b\\"))
        {
            Some(next) => rest = next,
            None => break,
        }
    }
    rest
}

fn replace_focused_fake_cursor(line: &str) -> String {
    let needle = format!("{CURSOR_MARKER}{FAKE_CURSOR_START}");
    let Some(start) = line.find(&needle) else {
        return line.to_string();
    };
    let rest = &line[start + needle.len()..];
    let (inner, tail) = match rest.find(FAKE_CURSOR_END) {
        Some(end) => (&rest[..end], &rest[end + FAKE_CURSOR_END.len()..]),
        None => (rest, ""),
    };
    format!("{}{CURSOR_MARKER}{inner}{tail}", &line[..start])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayAnchor {
    Center,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopCenter,
    BottomCenter,
    LeftCenter,
    RightCenter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayMargin {
    pub top: Option<i64>,
    pub right: Option<i64>,
    pub bottom: Option<i64>,
    pub left: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMarginSpec {
    All(i64),
    Sides(OverlayMargin),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeValue {
    Abs(i64),
    Percent(f64),
}

fn parse_size_value(value: Option<SizeValue>, reference_size: i64) -> Option<i64> {
    match value? {
        SizeValue::Abs(value) => Some(value),
        SizeValue::Percent(percent) => {
            Some(((reference_size as f64 * percent) / 100.0).floor() as i64)
        }
    }
}

pub type OverlayVisible = Rc<dyn Fn(i64, i64) -> bool>;

#[derive(Clone, Default)]
pub struct OverlayOptions {
    pub width: Option<SizeValue>,
    pub min_width: Option<i64>,
    pub max_height: Option<SizeValue>,
    pub anchor: Option<OverlayAnchor>,
    pub offset_x: Option<i64>,
    pub offset_y: Option<i64>,
    pub row: Option<SizeValue>,
    pub col: Option<SizeValue>,
    pub margin: Option<OverlayMarginSpec>,
    pub visible: Option<OverlayVisible>,
    pub non_capturing: bool,
}

#[derive(Clone)]
pub struct OverlayUnfocusOptions {
    pub target: Option<ComponentRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayBounds {
    pub row: i64,
    pub col: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OverlayHandle(u64);

struct OverlayEntry {
    id: u64,
    component: ComponentRef,
    options: Option<OverlayOptions>,
    pre_focus: Option<ComponentRef>,
    hidden: bool,
    focus_order: u64,
    bounds: Option<OverlayBounds>,
}

struct RenderedOverlayLayout {
    id: u64,
    row: i64,
    col: i64,
    width: i64,
    height: i64,
}

#[derive(Clone)]
enum BlockedResume {
    RestoreOverlay,
    FocusTarget(Option<ComponentRef>),
}

#[derive(Clone)]
enum OverlayFocusRestore {
    Inactive,
    Eligible {
        overlay: u64,
    },
    Blocked {
        overlay: u64,
        blocked_by: ComponentRef,
        resume: BlockedResume,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestorePolicy {
    Clear,
    Preserve,
}

pub struct ChildLines {
    pub width: i64,
    pub children: Vec<ComponentRef>,
    pub parts: Vec<RenderedLines>,
    pub lines: RenderedLines,
}

fn same_lines(a: &RenderedLines, b: &RenderedLines) -> bool {
    Rc::ptr_eq(a, b) || a == b
}

pub fn render_child_lines(
    children: &[ComponentRef],
    width: i64,
    previous: Option<&Rc<ChildLines>>,
) -> Rc<ChildLines> {
    let parts: Vec<RenderedLines> = children
        .iter()
        .map(|child| child.borrow_mut().render(width))
        .collect();
    if let Some(previous) = previous
        && previous.width == width
        && previous.children.len() == children.len()
        && children.iter().enumerate().all(|(index, child)| {
            same_component(child, &previous.children[index])
                && same_lines(&parts[index], &previous.parts[index])
        })
    {
        return Rc::clone(previous);
    }
    let mut lines = Vec::new();
    for part in &parts {
        lines.extend(part.iter().cloned());
    }
    Rc::new(ChildLines {
        width,
        children: children.to_vec(),
        parts,
        lines: Rc::new(lines),
    })
}

pub fn dispatch_mouse_to_child_lines(
    layout: &ChildLines,
    event: &TuiMouseEvent,
) -> Option<TuiMouseDispatchResult> {
    let mut child_y = 0;
    for (index, child) in layout.children.iter().enumerate() {
        let child_height = layout.parts[index].len() as i64;
        if event.y >= child_y && event.y < child_y + child_height {
            let local = TuiMouseEvent {
                y: event.y - child_y,
                height: child_height,
                ..event.clone()
            };
            return dispatch_mouse_event(child, &local);
        }
        child_y += child_height;
    }
    None
}

#[derive(Default)]
pub struct Container {
    pub children: Vec<ComponentRef>,
    child_lines: Option<Rc<ChildLines>>,
}

impl Container {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_child(&mut self, component: ComponentRef) {
        self.children.push(component);
    }

    pub fn remove_child(&mut self, component: &ComponentRef) {
        if let Some(index) = self
            .children
            .iter()
            .position(|child| same_component(child, component))
        {
            self.children.remove(index);
        }
    }

    pub fn clear(&mut self) {
        self.children = Vec::new();
    }

    pub fn invalidate_children(&self) {
        for child in &self.children {
            child.borrow_mut().invalidate();
        }
    }

    pub fn dispatch_mouse(&mut self, event: &TuiMouseEvent) -> Option<TuiMouseDispatchResult> {
        if event.y < 0 || event.y >= event.height {
            return None;
        }
        let layout = match &self.child_lines {
            Some(lines) if lines.width == event.width => Rc::clone(lines),
            _ => render_child_lines(&self.children, event.width, None),
        };
        dispatch_mouse_to_child_lines(&layout, event)
    }

    pub fn render_lines(&mut self, width: i64) -> RenderedLines {
        let next = render_child_lines(&self.children, width, self.child_lines.as_ref());
        let lines = Rc::clone(&next.lines);
        self.child_lines = Some(next);
        lines
    }
}

impl Component for Container {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.render_lines(width)
    }

    fn invalidate(&mut self) {
        self.invalidate_children();
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.dispatch_mouse(event).map(MouseResponse::Dispatched)
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.children.clone()
    }
}

pub fn composite_tui_line(
    base_line: &str,
    overlay_line: &str,
    start_col: i64,
    overlay_width: i64,
    total_width: i64,
) -> String {
    if is_image_line(base_line) {
        return base_line.to_string();
    }
    let after_start = start_col + overlay_width;
    let base = extract_segments(
        base_line,
        start_col as f64,
        after_start as f64,
        (total_width - after_start) as f64,
        true,
    );
    let overlay = slice_with_width(overlay_line, 0.0, overlay_width as f64, true);
    let before_width = base.before_width as i64;
    let overlay_text_width = overlay.width as i64;
    let before_pad = (start_col - before_width).max(0);
    let overlay_pad = (overlay_width - overlay_text_width).max(0);
    let actual_before_width = start_col.max(before_width);
    let actual_overlay_width = overlay_width.max(overlay_text_width);
    let after_target = (total_width - actual_before_width - actual_overlay_width).max(0);
    let after_pad = (after_target - base.after_width as i64).max(0);
    let result = format!(
        "{}{}{SEGMENT_RESET}{}{}{SEGMENT_RESET}{}{}",
        base.before,
        " ".repeat(before_pad as usize),
        overlay.text,
        " ".repeat(overlay_pad as usize),
        base.after,
        " ".repeat(after_pad as usize),
    );
    if cell_width(&result) <= total_width {
        result
    } else {
        slice_by_column(&result, 0.0, total_width as f64, true)
    }
}

fn hide_images_under_overlay(
    images: &TerminalImages,
    lines: &mut [String],
    overlay: OverlayBounds,
    viewport_start: i64,
) {
    if overlay.height == 0 {
        return;
    }
    let first_index = (viewport_start as f64 - images.get_max_kitty_image_rows()).max(0.0) as usize;
    for (index, line) in lines.iter_mut().enumerate().skip(first_index) {
        let Some(extent) = images.get_image_line_extent(line) else {
            continue;
        };
        let first_row = index as f64 + extent.first_row - viewport_start as f64;
        let last_row = index as f64 + extent.last_row - viewport_start as f64;
        if first_row < (overlay.row + overlay.height) as f64
            && last_row >= overlay.row as f64
            && extent.start_col < (overlay.col + overlay.width) as f64
            && extent.end_col > overlay.col as f64
        {
            *line = crate::terminal_image::strip_image_sequences(line);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuiMode {
    Regular,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TuiStopOptions {
    pub preserve_screen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiError(pub String);

impl TuiError {
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TuiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TuiError {}

/// Operating system access the TUI needs beyond the terminal itself.
pub trait TuiHost: TerminalHost {
    fn tmp_dir(&self) -> String;

    /// Write a text file, creating missing parent directories first.
    fn write_file(&self, path: &str, data: &str, append: bool) -> Result<(), String>;

    fn iso_timestamp(&self) -> String;

    fn unique_suffix(&self) -> String;
}

#[derive(Clone)]
pub struct TuiEnv {
    pub host: Rc<dyn TuiHost>,
    pub images: Rc<RefCell<TerminalImages>>,
}

#[derive(Clone)]
pub enum TuiCommand {
    RequestRender { force: bool },
    RequestViewRender,
    SetFocus(Option<ComponentRef>),
    HideOverlay,
    OverlayHide(OverlayHandle),
    OverlaySetHidden(OverlayHandle, bool),
    OverlayFocus(OverlayHandle),
    OverlayUnfocus(OverlayHandle, Option<OverlayUnfocusOptions>),
}

/// Queue through which components ask the TUI to act while it is busy calling them.
#[derive(Clone, Default)]
pub struct TuiHandle {
    queue: Rc<RefCell<VecDeque<TuiCommand>>>,
}

impl TuiHandle {
    pub fn push(&self, command: TuiCommand) {
        self.queue.borrow_mut().push_back(command);
    }

    pub fn request_render(&self, force: bool) {
        self.push(TuiCommand::RequestRender { force });
    }

    pub fn set_focus(&self, component: Option<ComponentRef>) {
        self.push(TuiCommand::SetFocus(component));
    }

    pub fn render_callback(&self) -> crate::layout_node::RenderCallback {
        let handle = self.clone();
        Rc::new(move || handle.request_render(false))
    }

    /// Callback that asks for a frame without marking component output as changed.
    pub fn view_render_callback(&self) -> crate::layout_node::RenderCallback {
        let handle = self.clone();
        Rc::new(move || handle.push(TuiCommand::RequestViewRender))
    }

    fn pop(&self) -> Option<TuiCommand> {
        self.queue.borrow_mut().pop_front()
    }
}

pub struct InputListenerOutcome {
    pub consume: bool,
    pub data: Option<String>,
}

pub type InputListener = Box<dyn FnMut(&str) -> Option<InputListenerOutcome>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryPhase {
    Resolve,
    Late,
    Done,
}

type ColorsCallback = Box<dyn FnOnce(TerminalColors)>;
pub type ColorSchemeListener = Box<dyn FnMut(TerminalColorScheme)>;

struct PendingColorQuery {
    foreground: Option<RgbColor>,
    background: Option<RgbColor>,
    palette: [Option<RgbColor>; TERMINAL_PALETTE_SIZE],
    replied: HashSet<String>,
    phase: QueryPhase,
    on_result: Option<ColorsCallback>,
    on_late_reply: Option<ColorsCallback>,
    deadline: Option<f64>,
}

impl PendingColorQuery {
    fn result(&self) -> TerminalColors {
        let palette = if self.palette.iter().all(Option::is_some) {
            let mut colors = [RgbColor::from_channels([0.0, 0.0, 0.0]); TERMINAL_PALETTE_SIZE];
            for (slot, color) in colors.iter_mut().zip(self.palette.iter()) {
                if let Some(color) = color {
                    *slot = *color;
                }
            }
            Some(colors)
        } else {
            None
        };
        TerminalColors {
            foreground: self.foreground,
            background: self.background,
            palette,
        }
    }

    fn complete(&mut self) {
        let deliver = match self.phase {
            QueryPhase::Resolve => self.on_result.take(),
            QueryPhase::Late => self.on_late_reply.take(),
            QueryPhase::Done => None,
        };
        self.phase = QueryPhase::Done;
        self.deadline = None;
        if let Some(deliver) = deliver {
            deliver(self.result());
        }
    }
}

enum Tick {
    ScheduleRender,
    ImmediateRender,
}

/// Behavior that differs between the regular and the fullscreen renderer.
pub trait TuiScreen {
    fn mode(&self) -> TuiMode;

    fn do_render(&mut self, core: &mut TuiCore) -> Result<(), TuiError>;

    fn reset_render_state(&mut self) {}

    fn before_terminal_start(&mut self, _core: &mut TuiCore) {}

    fn after_terminal_start(&mut self, _core: &mut TuiCore) {}

    fn before_terminal_stop(&mut self, _core: &mut TuiCore, _options: &TuiStopOptions) {}

    fn after_terminal_stop(&mut self, _core: &mut TuiCore, _options: &TuiStopOptions) {}

    fn exit_restore_prefix(&self, core: &TuiCore) -> String {
        core.default_exit_restore_prefix()
    }

    fn exit_restore_suffix(&self, _core: &TuiCore) -> String {
        String::new()
    }

    /// Input the renderer handles before the registered input listeners see it.
    fn handle_viewport_input(
        &mut self,
        _core: &mut TuiCore,
        _data: &str,
    ) -> Option<InputListenerOutcome> {
        None
    }

    /// Run the timers the renderer and its components own that are due at `now`.
    fn poll_timers(&mut self, _core: &mut TuiCore, _now: f64) {}

    fn timer_deadline(&self, _core: &TuiCore) -> Option<f64> {
        None
    }
}

struct OverlayLayout {
    width: i64,
    row: i64,
    col: i64,
    max_height: Option<i64>,
}

pub struct TuiCore {
    pub container: Container,
    pub terminal: Rc<RefCell<dyn Terminal>>,
    pub env: TuiEnv,
    pub on_debug: Option<Box<dyn FnMut()>>,
    pub mounted_root_override: Option<ComponentRef>,
    keyboard: Keyboard,
    focused: Option<ComponentRef>,
    input_listeners: Vec<(u64, InputListener)>,
    next_id: u64,
    suspend_handler: Option<Rc<dyn Fn()>>,
    owns_terminal: bool,
    suspend_listening: Rc<Cell<bool>>,
    suspend_listener_adds: Rc<Cell<u32>>,
    suspend_listener_removes: Rc<Cell<u32>>,
    render_requested: bool,
    pub content_changed: bool,
    immediate_render_scheduled: bool,
    render_deadline: Option<f64>,
    last_render_at: f64,
    clock: Rc<Cell<f64>>,
    ticks: VecDeque<Tick>,
    show_hardware_cursor: bool,
    clear_on_shrink: bool,
    pub full_redraw_count: u32,
    pub stopped: bool,
    pending_color_queries: Vec<PendingColorQuery>,
    color_scheme_listeners: Vec<(u64, ColorSchemeListener)>,
    color_scheme_notifications_enabled: bool,
    pub log_directory: Option<String>,
    focus_order_counter: u64,
    overlay_stack: Vec<OverlayEntry>,
    rendered_overlay_layouts: Vec<RenderedOverlayLayout>,
    overlay_focus_restore: OverlayFocusRestore,
    handle: TuiHandle,
}

impl TuiCore {
    pub fn new(
        terminal: Rc<RefCell<dyn Terminal>>,
        env: TuiEnv,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
    ) -> Self {
        Self {
            container: Container::new(),
            terminal,
            env,
            on_debug: None,
            mounted_root_override: None,
            keyboard: Keyboard::default(),
            focused: None,
            input_listeners: Vec::new(),
            next_id: 0,
            suspend_handler: None,
            owns_terminal: false,
            suspend_listening: Rc::new(Cell::new(false)),
            suspend_listener_adds: Rc::new(Cell::new(0)),
            suspend_listener_removes: Rc::new(Cell::new(0)),
            render_requested: false,
            content_changed: true,
            immediate_render_scheduled: false,
            render_deadline: None,
            last_render_at: 0.0,
            clock: Rc::new(Cell::new(0.0)),
            ticks: VecDeque::new(),
            show_hardware_cursor: show_hardware_cursor.unwrap_or(false),
            clear_on_shrink: false,
            full_redraw_count: 0,
            stopped: false,
            pending_color_queries: Vec::new(),
            color_scheme_listeners: Vec::new(),
            color_scheme_notifications_enabled: false,
            log_directory,
            focus_order_counter: 0,
            overlay_stack: Vec::new(),
            rendered_overlay_layouts: Vec::new(),
            overlay_focus_restore: OverlayFocusRestore::Inactive,
            handle: TuiHandle::default(),
        }
    }

    pub fn handle(&self) -> TuiHandle {
        self.handle.clone()
    }

    pub fn clock(&self) -> f64 {
        self.clock.get()
    }

    /// A time source that follows the `now` last passed to this core, for components that arm timers.
    pub fn clock_source(&self) -> crate::clock::Clock {
        let clock = Rc::clone(&self.clock);
        Rc::new(move || clock.get())
    }

    pub fn add_child(&mut self, component: ComponentRef) {
        self.container.add_child(component);
    }

    pub fn remove_child(&mut self, component: &ComponentRef) {
        self.container.remove_child(component);
    }

    pub fn clear(&mut self) {
        self.container.clear();
    }

    pub fn children(&self) -> &[ComponentRef] {
        &self.container.children
    }

    pub fn render_children(&mut self, width: i64) -> RenderedLines {
        self.container.render_lines(width)
    }

    pub fn full_redraws(&self) -> u32 {
        self.full_redraw_count
    }

    pub fn has_overlay_entries(&self) -> bool {
        !self.overlay_stack.is_empty()
    }

    pub fn overlay_components(&self) -> Vec<ComponentRef> {
        self.overlay_stack
            .iter()
            .map(|entry| Rc::clone(&entry.component))
            .collect()
    }

    pub fn is_suspend_signal_listening(&self) -> bool {
        self.suspend_listening.get()
    }

    pub fn suspend_signal_listening_flag(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.suspend_listening)
    }

    pub fn suspend_signal_listener_changes(&self) -> (u32, u32) {
        (
            self.suspend_listener_adds.get(),
            self.suspend_listener_removes.get(),
        )
    }

    pub fn handle_suspend_signal(&self) {
        if self.suspend_listening.get()
            && let Some(handler) = &self.suspend_handler
        {
            handler();
        }
    }

    pub fn get_show_hardware_cursor(&self) -> bool {
        self.show_hardware_cursor
    }

    pub fn set_show_hardware_cursor(&mut self, enabled: bool) {
        if self.show_hardware_cursor == enabled {
            return;
        }
        self.show_hardware_cursor = enabled;
        if !enabled {
            self.hide_terminal_cursor();
        }
        self.request_render_soft();
    }

    pub fn get_clear_on_shrink(&self) -> bool {
        self.clear_on_shrink
    }

    pub fn set_clear_on_shrink(&mut self, enabled: bool) {
        self.clear_on_shrink = enabled;
    }

    pub fn get_focused_component(&self) -> Option<ComponentRef> {
        self.focused.clone()
    }

    pub fn default_exit_restore_prefix(&self) -> String {
        format!(
            "{}\x1b[?25h",
            if self.color_scheme_notifications_enabled {
                "\x1b[?2031l"
            } else {
                ""
            }
        )
    }

    pub fn set_focus(&mut self, component: Option<ComponentRef>) {
        self.set_focus_internal(component, RestorePolicy::Clear);
    }

    fn entry_index(&self, id: u64) -> Option<usize> {
        self.overlay_stack.iter().position(|entry| entry.id == id)
    }

    fn is_focused_component(&self, component: &ComponentRef) -> bool {
        self.focused
            .as_ref()
            .is_some_and(|focused| same_component(focused, component))
    }

    fn set_focus_internal(&mut self, component: Option<ComponentRef>, policy: RestorePolicy) {
        self.content_changed = true;
        let previous_focus = self.focused.clone();
        let mut next_focus = component;
        let previous_focused_overlay = previous_focus.as_ref().and_then(|previous| {
            self.overlay_stack
                .iter()
                .find(|entry| {
                    same_component(&entry.component, previous) && self.is_overlay_visible(entry)
                })
                .map(|entry| entry.id)
        });
        let next_focus_is_overlay = next_focus.as_ref().is_some_and(|next| {
            self.overlay_stack
                .iter()
                .any(|entry| same_component(&entry.component, next))
        });
        let restore_state = self.visible_overlay_focus_restore();
        if let Some(next) = next_focus.clone().filter(|_| !next_focus_is_overlay) {
            let blocked_by_previous = match (&restore_state, &previous_focus) {
                (OverlayFocusRestore::Blocked { blocked_by, .. }, Some(previous)) => {
                    same_component(blocked_by, previous)
                }
                _ => false,
            };
            if blocked_by_previous {
                if let OverlayFocusRestore::Blocked {
                    overlay,
                    blocked_by,
                    resume,
                } = restore_state.clone()
                {
                    let must_resolve = matches!(resume, BlockedResume::FocusTarget(_))
                        || !self.is_component_mounted(&blocked_by);
                    if must_resolve {
                        next_focus = self.resolve_blocked_overlay_focus_resume(overlay, &resume);
                    } else {
                        self.overlay_focus_restore = OverlayFocusRestore::Blocked {
                            overlay,
                            blocked_by: next,
                            resume,
                        };
                    }
                }
            } else if let Some(previous_overlay) = previous_focused_overlay
                && let Some(restore_overlay) = restore_overlay_id(&restore_state)
                && restore_overlay == previous_overlay
                && !self.is_overlay_focus_ancestor(previous_overlay, &next)
            {
                self.overlay_focus_restore = OverlayFocusRestore::Blocked {
                    overlay: previous_overlay,
                    blocked_by: next,
                    resume: BlockedResume::RestoreOverlay,
                };
            }
        } else if next_focus.is_none() {
            let blocked_by_previous = match (&restore_state, &previous_focus) {
                (OverlayFocusRestore::Blocked { blocked_by, .. }, Some(previous)) => {
                    same_component(blocked_by, previous)
                }
                _ => false,
            };
            if blocked_by_previous {
                if let OverlayFocusRestore::Blocked {
                    overlay, resume, ..
                } = restore_state.clone()
                {
                    next_focus = self.resolve_blocked_overlay_focus_resume(overlay, &resume);
                }
            } else if policy == RestorePolicy::Clear {
                self.clear_overlay_focus_restore();
            }
        }

        if let Some(current) = self.focused.clone()
            && current.borrow().is_focusable()
        {
            current.borrow_mut().set_focused(false);
        }

        self.focused = next_focus.clone();

        if let Some(next) = &next_focus
            && next.borrow().is_focusable()
        {
            next.borrow_mut().set_focused(true);
        }

        let focused_overlay = next_focus.as_ref().and_then(|next| {
            self.overlay_stack
                .iter()
                .find(|entry| {
                    same_component(&entry.component, next) && self.is_overlay_visible(entry)
                })
                .map(|entry| entry.id)
        });
        if let Some(overlay) = focused_overlay {
            self.overlay_focus_restore = OverlayFocusRestore::Eligible { overlay };
        }
    }

    fn clear_overlay_focus_restore(&mut self) {
        self.overlay_focus_restore = OverlayFocusRestore::Inactive;
    }

    fn clear_overlay_focus_restore_for(&mut self, overlay: u64) {
        if restore_overlay_id(&self.overlay_focus_restore) == Some(overlay) {
            self.clear_overlay_focus_restore();
        }
    }

    fn resolve_blocked_overlay_focus_resume(
        &mut self,
        overlay: u64,
        resume: &BlockedResume,
    ) -> Option<ComponentRef> {
        match resume {
            BlockedResume::RestoreOverlay => self
                .entry_index(overlay)
                .map(|index| Rc::clone(&self.overlay_stack[index].component)),
            BlockedResume::FocusTarget(target) => {
                self.clear_overlay_focus_restore();
                target.clone()
            }
        }
    }

    fn visible_overlay_focus_restore(&self) -> OverlayFocusRestore {
        let Some(overlay) = restore_overlay_id(&self.overlay_focus_restore) else {
            return OverlayFocusRestore::Inactive;
        };
        match self.entry_index(overlay) {
            Some(index) if self.is_overlay_visible(&self.overlay_stack[index]) => {
                self.overlay_focus_restore.clone()
            }
            _ => OverlayFocusRestore::Inactive,
        }
    }

    fn is_overlay_focus_ancestor(&self, overlay: u64, component: &ComponentRef) -> bool {
        let mut visited: Vec<ComponentRef> = Vec::new();
        let mut current = self
            .entry_index(overlay)
            .and_then(|index| self.overlay_stack[index].pre_focus.clone());
        while let Some(candidate) = current {
            if visited.iter().any(|seen| same_component(seen, &candidate)) {
                break;
            }
            visited.push(Rc::clone(&candidate));
            if same_component(&candidate, component) {
                return true;
            }
            current = self
                .overlay_stack
                .iter()
                .find(|entry| same_component(&entry.component, &candidate))
                .and_then(|entry| entry.pre_focus.clone());
        }
        false
    }

    fn retarget_overlay_pre_focus(&mut self, removed_id: u64) {
        let Some(index) = self.entry_index(removed_id) else {
            return;
        };
        let removed_component = Rc::clone(&self.overlay_stack[index].component);
        let removed_pre_focus = self.overlay_stack[index].pre_focus.clone();
        for overlay in &mut self.overlay_stack {
            if overlay.id != removed_id
                && overlay
                    .pre_focus
                    .as_ref()
                    .is_some_and(|pre| same_component(pre, &removed_component))
            {
                overlay.pre_focus = removed_pre_focus.clone();
            }
        }
    }

    pub fn mounted_roots(&self) -> Vec<ComponentRef> {
        match &self.mounted_root_override {
            Some(root) => vec![Rc::clone(root)],
            None => self.container.children.clone(),
        }
    }

    fn is_component_mounted(&self, component: &ComponentRef) -> bool {
        self.mounted_roots()
            .iter()
            .any(|root| contains_component(root, component))
    }

    pub fn contains_component(&self, root: &ComponentRef, target: &ComponentRef) -> bool {
        contains_component(root, target)
    }

    pub fn show_overlay(
        &mut self,
        component: ComponentRef,
        options: Option<OverlayOptions>,
    ) -> OverlayHandle {
        self.next_id += 1;
        let id = self.next_id;
        self.focus_order_counter += 1;
        let non_capturing = options
            .as_ref()
            .is_some_and(|options| options.non_capturing);
        self.overlay_stack.push(OverlayEntry {
            id,
            component: Rc::clone(&component),
            options,
            pre_focus: self.focused.clone(),
            hidden: false,
            focus_order: self.focus_order_counter,
            bounds: None,
        });
        let visible = {
            let index = self.overlay_stack.len() - 1;
            self.is_overlay_visible(&self.overlay_stack[index])
        };
        if !non_capturing && visible {
            self.set_focus(Some(component));
        }
        self.hide_terminal_cursor();
        self.request_render_soft();
        OverlayHandle(id)
    }

    pub fn overlay_hide(&mut self, handle: OverlayHandle) {
        let Some(index) = self.entry_index(handle.0) else {
            return;
        };
        let component = Rc::clone(&self.overlay_stack[index].component);
        let pre_focus = self.overlay_stack[index].pre_focus.clone();
        self.clear_overlay_focus_restore_for(handle.0);
        self.retarget_overlay_pre_focus(handle.0);
        if let Some(index) = self.entry_index(handle.0) {
            self.overlay_stack.remove(index);
        }
        if self.is_focused_component(&component) {
            let top_visible = self.topmost_visible_overlay_component();
            self.set_focus(top_visible.or(pre_focus));
        }
        if self.overlay_stack.is_empty() {
            self.hide_terminal_cursor();
        }
        self.request_render_soft();
    }

    pub fn overlay_set_hidden(&mut self, handle: OverlayHandle, hidden: bool) {
        let Some(index) = self.entry_index(handle.0) else {
            return;
        };
        if self.overlay_stack[index].hidden == hidden {
            return;
        }
        self.overlay_stack[index].hidden = hidden;
        let component = Rc::clone(&self.overlay_stack[index].component);
        let pre_focus = self.overlay_stack[index].pre_focus.clone();
        let non_capturing = self.overlay_stack[index]
            .options
            .as_ref()
            .is_some_and(|options| options.non_capturing);
        if hidden {
            self.clear_overlay_focus_restore_for(handle.0);
            if self.is_focused_component(&component) {
                let top_visible = self.topmost_visible_overlay_component();
                self.set_focus(top_visible.or(pre_focus));
            }
        } else if !non_capturing && self.is_overlay_visible(&self.overlay_stack[index]) {
            self.focus_order_counter += 1;
            self.overlay_stack[index].focus_order = self.focus_order_counter;
            self.set_focus(Some(component));
        }
        self.request_render_soft();
    }

    pub fn overlay_is_hidden(&self, handle: OverlayHandle) -> bool {
        self.entry_index(handle.0)
            .is_some_and(|index| self.overlay_stack[index].hidden)
    }

    pub fn overlay_focus(&mut self, handle: OverlayHandle) {
        let Some(index) = self.entry_index(handle.0) else {
            return;
        };
        if !self.is_overlay_visible(&self.overlay_stack[index]) {
            return;
        }
        self.focus_order_counter += 1;
        self.overlay_stack[index].focus_order = self.focus_order_counter;
        let component = Rc::clone(&self.overlay_stack[index].component);
        self.set_focus(Some(component));
        self.request_render_soft();
    }

    pub fn overlay_unfocus(
        &mut self,
        handle: OverlayHandle,
        options: Option<OverlayUnfocusOptions>,
    ) {
        let Some(index) = self.entry_index(handle.0) else {
            return;
        };
        let component = Rc::clone(&self.overlay_stack[index].component);
        let pre_focus = self.overlay_stack[index].pre_focus.clone();
        let is_focused = self.is_focused_component(&component);
        let restore_state = self.overlay_focus_restore.clone();
        let has_pending_restore = restore_overlay_id(&restore_state) == Some(handle.0);
        if !is_focused && !has_pending_restore {
            return;
        }
        if let OverlayFocusRestore::Blocked {
            overlay,
            blocked_by,
            ..
        } = &restore_state
            && *overlay == handle.0
            && self.is_focused_component(blocked_by)
        {
            if let Some(options) = options {
                self.overlay_focus_restore = OverlayFocusRestore::Blocked {
                    overlay: handle.0,
                    blocked_by: Rc::clone(blocked_by),
                    resume: BlockedResume::FocusTarget(options.target),
                };
            } else {
                self.clear_overlay_focus_restore();
            }
            self.request_render_soft();
            return;
        }
        self.clear_overlay_focus_restore_for(handle.0);
        if is_focused || options.is_some() {
            let top_visible = self
                .topmost_visible_overlay_id()
                .filter(|id| *id != handle.0)
                .and_then(|id| self.entry_index(id))
                .map(|index| Rc::clone(&self.overlay_stack[index].component));
            let fallback = top_visible.or(pre_focus);
            let target = match options {
                Some(options) => options.target,
                None => fallback,
            };
            self.set_focus(target);
        }
        self.request_render_soft();
    }

    pub fn overlay_is_focused(&self, handle: OverlayHandle) -> bool {
        self.entry_index(handle.0)
            .is_some_and(|index| self.is_focused_component(&self.overlay_stack[index].component))
    }

    pub fn overlay_bounds(&self, handle: OverlayHandle) -> Option<OverlayBounds> {
        let index = self.entry_index(handle.0)?;
        let entry = &self.overlay_stack[index];
        if !self.is_overlay_visible(entry) {
            return None;
        }
        entry.bounds
    }

    pub fn hide_overlay(&mut self) {
        let Some(overlay) = self.overlay_stack.last() else {
            return;
        };
        let id = overlay.id;
        let component = Rc::clone(&overlay.component);
        let pre_focus = overlay.pre_focus.clone();
        self.clear_overlay_focus_restore_for(id);
        self.retarget_overlay_pre_focus(id);
        self.overlay_stack.pop();
        if self.is_focused_component(&component) {
            let top_visible = self.topmost_visible_overlay_component();
            self.set_focus(top_visible.or(pre_focus));
        }
        if self.overlay_stack.is_empty() {
            self.hide_terminal_cursor();
        }
        self.request_render_soft();
    }

    fn hide_terminal_cursor(&mut self) {
        if !self.stopped {
            self.terminal.borrow_mut().hide_cursor();
        }
    }

    pub fn has_overlay(&self) -> bool {
        self.overlay_stack
            .iter()
            .any(|entry| self.is_overlay_visible(entry))
    }

    pub fn is_overlay_focused(&self) -> bool {
        self.overlay_stack.iter().any(|entry| {
            self.is_focused_component(&entry.component) && self.is_overlay_visible(entry)
        })
    }

    pub fn resolve_mouse_focus_target(&self, component: &ComponentRef) -> ComponentRef {
        for overlay in self.overlay_stack.iter().rev() {
            if self.is_overlay_visible(overlay) && contains_component(&overlay.component, component)
            {
                return Rc::clone(&overlay.component);
            }
        }
        Rc::clone(component)
    }

    pub fn dispatch_mouse_to_overlay(
        &self,
        event: &TuiMouseEvent,
    ) -> (bool, Option<TuiMouseDispatchResult>) {
        for layout in self.rendered_overlay_layouts.iter().rev() {
            if event.screen_x < layout.col
                || event.screen_x >= layout.col + layout.width
                || event.screen_y < layout.row
                || event.screen_y >= layout.row + layout.height
            {
                continue;
            }
            let Some(index) = self.entry_index(layout.id) else {
                continue;
            };
            let component = Rc::clone(&self.overlay_stack[index].component);
            let local = TuiMouseEvent {
                x: event.screen_x - layout.col,
                y: event.screen_y - layout.row,
                width: layout.width,
                height: layout.height,
                ..event.clone()
            };
            return match dispatch_mouse_event(&component, &local) {
                Some(result) => {
                    let result = if result.focus {
                        TuiMouseDispatchResult {
                            focus_target: Some(component),
                            ..result
                        }
                    } else {
                        result
                    };
                    (true, Some(result))
                }
                None => (true, None),
            };
        }
        (false, None)
    }

    fn is_overlay_visible(&self, entry: &OverlayEntry) -> bool {
        if entry.hidden {
            return false;
        }
        if let Some(visible) = entry
            .options
            .as_ref()
            .and_then(|options| options.visible.as_ref())
        {
            let terminal = self.terminal.borrow();
            return visible(terminal.columns() as i64, terminal.rows() as i64);
        }
        true
    }

    fn topmost_visible_overlay_id(&self) -> Option<u64> {
        let mut topmost: Option<&OverlayEntry> = None;
        for overlay in &self.overlay_stack {
            if overlay
                .options
                .as_ref()
                .is_some_and(|options| options.non_capturing)
                || !self.is_overlay_visible(overlay)
            {
                continue;
            }
            if topmost.is_none_or(|current| overlay.focus_order > current.focus_order) {
                topmost = Some(overlay);
            }
        }
        topmost.map(|entry| entry.id)
    }

    fn topmost_visible_overlay_component(&self) -> Option<ComponentRef> {
        self.topmost_visible_overlay_id()
            .and_then(|id| self.entry_index(id))
            .map(|index| Rc::clone(&self.overlay_stack[index].component))
    }

    pub fn invalidate_all(&mut self) {
        for root in self.mounted_roots() {
            root.borrow_mut().invalidate();
        }
        let overlays: Vec<ComponentRef> = self
            .overlay_stack
            .iter()
            .map(|entry| Rc::clone(&entry.component))
            .collect();
        for component in overlays {
            component.borrow_mut().invalidate();
        }
    }

    pub fn add_input_listener(&mut self, listener: InputListener) -> ListenerId {
        self.next_id += 1;
        self.input_listeners.push((self.next_id, listener));
        ListenerId(self.next_id)
    }

    pub fn remove_input_listener(&mut self, id: ListenerId) {
        self.input_listeners
            .retain(|(listener, _)| *listener != id.0);
    }

    pub fn on_terminal_color_scheme_change(&mut self, listener: ColorSchemeListener) -> ListenerId {
        self.next_id += 1;
        self.color_scheme_listeners.push((self.next_id, listener));
        ListenerId(self.next_id)
    }

    pub fn remove_terminal_color_scheme_listener(&mut self, id: ListenerId) {
        self.color_scheme_listeners
            .retain(|(listener, _)| *listener != id.0);
    }

    pub fn set_terminal_color_scheme_notifications(&mut self, enabled: bool) {
        if self.color_scheme_notifications_enabled == enabled {
            return;
        }
        self.color_scheme_notifications_enabled = enabled;
        if !self.stopped {
            self.terminal.borrow_mut().write(if enabled {
                "\x1b[?2031h"
            } else {
                "\x1b[?2031l"
            });
        }
    }

    pub fn set_suspend_signal_handler(&mut self, handler: Option<Rc<dyn Fn()>>) {
        self.suspend_handler = handler;
        self.update_suspend_signal_listener();
    }

    fn update_suspend_signal_listener(&mut self) {
        let listen = self.owns_terminal && self.suspend_handler.is_some();
        if listen == self.suspend_listening.get() {
            return;
        }
        self.suspend_listening.set(listen);
        if listen {
            self.suspend_listener_adds
                .set(self.suspend_listener_adds.get() + 1);
        } else {
            self.suspend_listener_removes
                .set(self.suspend_listener_removes.get() + 1);
        }
    }

    pub fn request_view_render(&mut self) {
        if self.render_requested {
            return;
        }
        self.render_requested = true;
        self.ticks.push_back(Tick::ScheduleRender);
    }

    pub fn request_immediate_render(&mut self) {
        self.content_changed = true;
        self.render_deadline = None;
        self.render_requested = true;
        if self.immediate_render_scheduled {
            return;
        }
        self.immediate_render_scheduled = true;
        self.ticks.push_back(Tick::ImmediateRender);
    }

    pub fn request_render_soft(&mut self) {
        self.content_changed = true;
        self.request_view_render();
    }

    fn schedule_render(&mut self) {
        if self.stopped || self.render_deadline.is_some() || !self.render_requested {
            return;
        }
        let clock = self.clock.get();
        let elapsed = clock - self.last_render_at;
        let delay = (MIN_RENDER_INTERVAL_MS - elapsed).max(0.0);
        self.render_deadline = Some(clock + delay);
    }

    pub fn next_deadline(&self) -> Option<f64> {
        let mut deadline = self.render_deadline;
        let mut merge = |candidate: Option<f64>| {
            if let Some(candidate) = candidate {
                deadline = Some(deadline.map_or(candidate, |current| current.min(candidate)));
            }
        };
        if !self.ticks.is_empty() {
            merge(Some(self.clock.get()));
        }
        for query in &self.pending_color_queries {
            merge(query.deadline);
        }
        merge(self.terminal.borrow().next_deadline());
        deadline
    }

    pub fn extract_cursor_position(&self, lines: &mut [String], height: i64) -> Option<(i64, i64)> {
        let viewport_top = (lines.len() as i64 - height).max(0);
        let mut row = lines.len() as i64 - 1;
        while row >= viewport_top {
            let line = &lines[row as usize];
            if let Some(marker_index) = line.find(CURSOR_MARKER) {
                let col = cell_width(&line[..marker_index]);
                lines[row as usize] = line.replace(CURSOR_MARKER, "");
                return Some((row, col));
            }
            row -= 1;
        }
        None
    }

    pub fn resolve_fake_cursors(&self, lines: &[String]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                if !line.contains(FAKE_CURSOR_START) {
                    return line.clone();
                }
                let resolved = if self.show_hardware_cursor {
                    replace_focused_fake_cursor(line)
                } else {
                    line.clone()
                };
                resolved
                    .replace(FAKE_CURSOR_START, "\x1b[7m")
                    .replace(FAKE_CURSOR_END, "\x1b[27m")
            })
            .collect()
    }

    pub fn apply_line_resets(&self, mut lines: Vec<String>) -> Vec<String> {
        for line in &mut lines {
            if !is_image_line(line) {
                let stripped = line.replace(CURSOR_MARKER, "");
                *line = format!("{}{SEGMENT_RESET}", normalize_terminal_output(&stripped));
            }
        }
        lines
    }

    fn resolve_overlay_layout(
        &self,
        options: Option<&OverlayOptions>,
        overlay_height: i64,
        term_width: i64,
        term_height: i64,
    ) -> OverlayLayout {
        let default_options = OverlayOptions::default();
        let opt = options.unwrap_or(&default_options);
        let margin = match opt.margin {
            Some(OverlayMarginSpec::All(value)) => OverlayMargin {
                top: Some(value),
                right: Some(value),
                bottom: Some(value),
                left: Some(value),
            },
            Some(OverlayMarginSpec::Sides(sides)) => sides,
            None => OverlayMargin::default(),
        };
        let margin_top = margin.top.unwrap_or(0).max(0);
        let margin_right = margin.right.unwrap_or(0).max(0);
        let margin_bottom = margin.bottom.unwrap_or(0).max(0);
        let margin_left = margin.left.unwrap_or(0).max(0);

        let avail_width = (term_width - margin_left - margin_right).max(1);
        let avail_height = (term_height - margin_top - margin_bottom).max(1);

        let mut width =
            parse_size_value(opt.width, term_width).unwrap_or_else(|| 80.min(avail_width));
        if let Some(min_width) = opt.min_width {
            width = width.max(min_width);
        }
        width = width.min(avail_width).max(1);

        let mut max_height = parse_size_value(opt.max_height, term_height);
        if let Some(value) = max_height {
            max_height = Some(value.min(avail_height).max(1));
        }

        let effective_height = match max_height {
            Some(max_height) => overlay_height.min(max_height),
            None => overlay_height,
        };

        let anchor = opt.anchor.unwrap_or(OverlayAnchor::Center);
        let mut row = match opt.row {
            Some(SizeValue::Percent(percent)) => {
                let max_row = (avail_height - effective_height).max(0);
                margin_top + (max_row as f64 * (percent / 100.0)).floor() as i64
            }
            Some(SizeValue::Abs(row)) => row,
            None => resolve_anchor_row(anchor, effective_height, avail_height, margin_top),
        };
        let mut col = match opt.col {
            Some(SizeValue::Percent(percent)) => {
                let max_col = (avail_width - width).max(0);
                margin_left + (max_col as f64 * (percent / 100.0)).floor() as i64
            }
            Some(SizeValue::Abs(col)) => col,
            None => resolve_anchor_col(anchor, width, avail_width, margin_left),
        };

        if let Some(offset_y) = opt.offset_y {
            row += offset_y;
        }
        if let Some(offset_x) = opt.offset_x {
            col += offset_x;
        }

        row = margin_top.max(row.min(term_height - margin_bottom - effective_height));
        col = margin_left.max(col.min(term_width - margin_right - width));

        OverlayLayout {
            width,
            row,
            col,
            max_height,
        }
    }

    pub fn composite_overlays(
        &mut self,
        lines: Vec<String>,
        term_width: i64,
        term_height: i64,
    ) -> Vec<String> {
        if self.overlay_stack.is_empty() {
            self.rendered_overlay_layouts = Vec::new();
            return lines;
        }
        let mut result = lines;

        for entry in &mut self.overlay_stack {
            entry.bounds = None;
        }

        struct RenderedOverlay {
            index: usize,
            lines: Vec<String>,
            row: i64,
            col: i64,
            width: i64,
        }
        let mut rendered_overlays: Vec<RenderedOverlay> = Vec::new();
        let mut min_lines_needed = result.len() as i64;

        let mut visible_indexes: Vec<usize> = (0..self.overlay_stack.len())
            .filter(|index| self.is_overlay_visible(&self.overlay_stack[*index]))
            .collect();
        visible_indexes.sort_by_key(|index| self.overlay_stack[*index].focus_order);
        for index in visible_indexes {
            let component = Rc::clone(&self.overlay_stack[index].component);
            let options = self.overlay_stack[index].options.clone();
            let first = self.resolve_overlay_layout(options.as_ref(), 0, term_width, term_height);
            let width = first.width;
            let max_height = first.max_height;

            let raw = component.borrow_mut().render(width);
            let mut overlay_lines = self.resolve_fake_cursors(&raw);
            if let Some(max_height) = max_height
                && overlay_lines.len() as i64 > max_height
            {
                overlay_lines.truncate(max_height as usize);
            }

            let layout = self.resolve_overlay_layout(
                options.as_ref(),
                overlay_lines.len() as i64,
                term_width,
                term_height,
            );
            let (row, col) = (layout.row, layout.col);
            self.overlay_stack[index].bounds = Some(OverlayBounds {
                row,
                col,
                width,
                height: overlay_lines.len() as i64,
            });
            min_lines_needed = min_lines_needed.max(row + overlay_lines.len() as i64);
            rendered_overlays.push(RenderedOverlay {
                index,
                lines: overlay_lines,
                row,
                col,
                width,
            });
        }
        self.rendered_overlay_layouts = rendered_overlays
            .iter()
            .map(|rendered| RenderedOverlayLayout {
                id: self.overlay_stack[rendered.index].id,
                row: rendered.row,
                col: rendered.col,
                width: rendered.width,
                height: rendered.lines.len() as i64,
            })
            .collect();

        let working_height = (result.len() as i64).max(term_height).max(min_lines_needed);
        while (result.len() as i64) < working_height {
            result.push(String::new());
        }
        let viewport_start = (working_height - term_height).max(0);

        let images = Rc::clone(&self.env.images);
        for rendered in &rendered_overlays {
            hide_images_under_overlay(
                &images.borrow(),
                &mut result,
                OverlayBounds {
                    row: rendered.row,
                    col: rendered.col,
                    width: rendered.width,
                    height: rendered.lines.len() as i64,
                },
                viewport_start,
            );
            for (i, overlay_line) in rendered.lines.iter().enumerate() {
                let idx = viewport_start + rendered.row + i as i64;
                if idx >= 0 && (idx as usize) < result.len() {
                    let truncated = if cell_width(overlay_line) > rendered.width {
                        slice_by_column(overlay_line, 0.0, rendered.width as f64, true)
                    } else {
                        overlay_line.clone()
                    };
                    result[idx as usize] = composite_tui_line(
                        &result[idx as usize],
                        &truncated,
                        rendered.col,
                        rendered.width,
                        term_width,
                    );
                }
            }
        }
        result
    }

    pub fn query_terminal_colors(
        &mut self,
        timeout_ms: f64,
        now: f64,
        on_result: ColorsCallback,
        on_late_reply: Option<ColorsCallback>,
    ) {
        self.clock.set(now);
        self.pending_color_queries.push(PendingColorQuery {
            foreground: None,
            background: None,
            palette: [None; TERMINAL_PALETTE_SIZE],
            replied: HashSet::new(),
            phase: QueryPhase::Resolve,
            on_result: Some(on_result),
            on_late_reply,
            deadline: Some(now + timeout_ms),
        });
        self.terminal.borrow_mut().write(&terminal_color_query());
    }

    fn consume_terminal_color_response(&mut self, data: &str) -> bool {
        if self.pending_color_queries.is_empty() {
            return false;
        }
        if is_device_attributes_response(data) {
            let mut query = self.pending_color_queries.remove(0);
            query.complete();
            return true;
        }
        let Some(response) = parse_osc_color_response(data) else {
            return false;
        };
        let query = &mut self.pending_color_queries[0];
        let key = match response.target {
            OscColorTarget::Foreground => "foreground".to_string(),
            OscColorTarget::Background => "background".to_string(),
            OscColorTarget::Index(index) => index.to_string(),
        };
        if query.phase == QueryPhase::Done || query.replied.contains(&key) {
            return true;
        }
        query.replied.insert(key);
        match response.target {
            OscColorTarget::Foreground => query.foreground = response.rgb,
            OscColorTarget::Background => query.background = response.rgb,
            OscColorTarget::Index(index) if (index as usize) < TERMINAL_PALETTE_SIZE => {
                query.palette[index as usize] = response.rgb;
            }
            OscColorTarget::Index(_) => {}
        }
        if query.replied.len() == TERMINAL_COLOR_REPLY_COUNT {
            query.complete();
        }
        true
    }

    fn consume_terminal_color_scheme_report(&mut self, data: &str) -> bool {
        let Some(scheme) = parse_terminal_color_scheme_report(data) else {
            return false;
        };
        for (_, listener) in &mut self.color_scheme_listeners {
            listener(scheme);
        }
        true
    }

    fn consume_cell_size_response(&mut self, data: &str) -> bool {
        let Some(body) = data
            .strip_prefix("\x1b[6;")
            .and_then(|rest| rest.strip_suffix('t'))
        else {
            return false;
        };
        let mut parts = body.split(';');
        let (Some(height), Some(width), None) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let digits =
            |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        if !digits(height) || !digits(width) {
            return false;
        }
        let height_px: f64 = height.parse().unwrap_or(f64::INFINITY);
        let width_px: f64 = width.parse().unwrap_or(f64::INFINITY);
        if height_px <= 0.0 || width_px <= 0.0 {
            return true;
        }
        self.env
            .images
            .borrow_mut()
            .set_cell_dimensions(CellDimensions {
                width_px,
                height_px,
            });
        self.invalidate_all();
        self.request_render_soft();
        true
    }

    fn query_cell_size(&mut self) {
        let host = Rc::clone(&self.env.host);
        let images = self
            .env
            .images
            .borrow_mut()
            .get_capabilities(&*host)
            .images
            .is_some();
        if !images {
            return;
        }
        self.terminal.borrow_mut().write("\x1b[16t");
    }

    pub fn start_with(&mut self, screen: &mut dyn TuiScreen) {
        self.stopped = false;
        self.owns_terminal = true;
        self.update_suspend_signal_listener();
        screen.before_terminal_start(self);
        self.terminal.borrow_mut().start();
        screen.after_terminal_start(self);
        self.terminal.borrow_mut().hide_cursor();
        if self.color_scheme_notifications_enabled {
            self.terminal.borrow_mut().write("\x1b[?2031h");
        }
        self.query_cell_size();
        self.request_render_soft();
    }

    pub fn stop_with(&mut self, screen: &mut dyn TuiScreen, options: TuiStopOptions) {
        self.stopped = true;
        self.render_deadline = None;
        if self.color_scheme_notifications_enabled {
            self.terminal.borrow_mut().write("\x1b[?2031l");
        }
        screen.before_terminal_stop(self, &options);
        self.terminal.borrow_mut().show_cursor();
        self.terminal.borrow_mut().stop();
        screen.after_terminal_stop(self, &options);
        self.owns_terminal = false;
        self.update_suspend_signal_listener();
    }

    pub fn restore_on_exit_with(&mut self, screen: &mut dyn TuiScreen) {
        if self.stopped {
            return;
        }
        let prefix = screen.exit_restore_prefix(self);
        let suffix = screen.exit_restore_suffix(self);
        self.terminal.borrow_mut().restore_on_exit(&prefix, &suffix);
    }

    pub fn render_now_with(
        &mut self,
        screen: &mut dyn TuiScreen,
        force: bool,
        now: f64,
    ) -> Result<(), TuiError> {
        self.clock.set(now);
        if force {
            screen.reset_render_state();
        }
        self.content_changed = true;
        self.render_requested = false;
        self.render_deadline = None;
        self.last_render_at = now;
        screen.do_render(self)
    }

    pub fn request_render_with(&mut self, screen: &mut dyn TuiScreen, force: bool) {
        if force {
            screen.reset_render_state();
            self.request_immediate_render();
            return;
        }
        self.request_render_soft();
    }

    pub fn process_commands_with(&mut self, screen: &mut dyn TuiScreen) {
        while let Some(command) = self.handle.pop() {
            match command {
                TuiCommand::RequestRender { force } => {
                    if force {
                        screen.reset_render_state();
                        self.request_immediate_render();
                    } else {
                        self.content_changed = true;
                        self.request_view_render();
                    }
                }
                TuiCommand::RequestViewRender => self.request_view_render(),
                TuiCommand::SetFocus(component) => self.set_focus(component),
                TuiCommand::HideOverlay => self.hide_overlay(),
                TuiCommand::OverlayHide(handle) => self.overlay_hide(handle),
                TuiCommand::OverlaySetHidden(handle, hidden) => {
                    self.overlay_set_hidden(handle, hidden);
                }
                TuiCommand::OverlayFocus(handle) => self.overlay_focus(handle),
                TuiCommand::OverlayUnfocus(handle, options) => {
                    self.overlay_unfocus(handle, options);
                }
            }
        }
    }

    pub fn process_terminal_events_with(
        &mut self,
        screen: &mut dyn TuiScreen,
    ) -> Result<(), TuiError> {
        let events = self.terminal.borrow_mut().take_events();
        for event in events {
            match event {
                TerminalEvent::Input(data) => self.handle_terminal_input(screen, data),
                TerminalEvent::Resize => self.request_render_soft(),
            }
        }
        Ok(())
    }

    pub fn poll_with(&mut self, screen: &mut dyn TuiScreen, now: f64) -> Result<(), TuiError> {
        self.clock.set(now);
        self.terminal.borrow_mut().poll(now);
        self.process_terminal_events_with(screen)?;
        screen.poll_timers(self, now);
        self.process_commands_with(screen);
        loop {
            while let Some(tick) = self.ticks.pop_front() {
                match tick {
                    Tick::ScheduleRender => self.schedule_render(),
                    Tick::ImmediateRender => {
                        self.immediate_render_scheduled = false;
                        if self.stopped || !self.render_requested {
                            continue;
                        }
                        self.render_deadline = None;
                        self.render_requested = false;
                        self.last_render_at = now;
                        screen.do_render(self)?;
                    }
                }
                self.process_commands_with(screen);
            }
            self.expire_color_queries(now);
            if let Some(deadline) = self.render_deadline
                && deadline <= now
            {
                self.render_deadline = None;
                if self.stopped || !self.render_requested {
                    continue;
                }
                self.render_requested = false;
                self.last_render_at = now;
                screen.do_render(self)?;
                if self.render_requested {
                    self.schedule_render();
                }
                self.process_commands_with(screen);
                continue;
            }
            if self.ticks.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn expire_color_queries(&mut self, now: f64) {
        for query in &mut self.pending_color_queries {
            if query.phase == QueryPhase::Resolve
                && let Some(deadline) = query.deadline
                && deadline <= now
            {
                query.phase = QueryPhase::Late;
                query.deadline = None;
                let result = query.result();
                if let Some(on_result) = query.on_result.take() {
                    on_result(result);
                }
            }
        }
    }

    pub fn handle_terminal_input(&mut self, screen: &mut dyn TuiScreen, data: String) {
        if self.consume_terminal_color_response(&data) {
            return;
        }
        if self.consume_terminal_color_scheme_report(&data) {
            return;
        }
        let mut data = data;
        if let Some(outcome) = screen.handle_viewport_input(self, &data) {
            if outcome.consume {
                return;
            }
            if let Some(next) = outcome.data {
                data = next;
            }
        }
        if !self.input_listeners.is_empty() {
            let mut current = data.clone();
            for (_, listener) in &mut self.input_listeners {
                if let Some(outcome) = listener(&current) {
                    if outcome.consume {
                        return;
                    }
                    if let Some(next) = outcome.data {
                        current = next;
                    }
                }
            }
            if current.is_empty() {
                return;
            }
            data = current;
        }

        if self.consume_cell_size_response(&data) {
            return;
        }

        if self.on_debug.is_some() && self.matches_shift_ctrl_d(&data) {
            if let Some(on_debug) = &mut self.on_debug {
                on_debug();
            }
            return;
        }

        let focused_overlay = self
            .overlay_stack
            .iter()
            .find(|entry| self.is_focused_component(&entry.component))
            .map(|entry| entry.id);
        if let Some(overlay_id) = focused_overlay
            && let Some(index) = self.entry_index(overlay_id)
            && !self.is_overlay_visible(&self.overlay_stack[index])
        {
            let pre_focus = self.overlay_stack[index].pre_focus.clone();
            match self.topmost_visible_overlay_component() {
                Some(top) => self.set_focus(Some(top)),
                None => self.set_focus_internal(pre_focus, RestorePolicy::Preserve),
            }
        }

        let focus_is_overlay = self
            .overlay_stack
            .iter()
            .any(|entry| self.is_focused_component(&entry.component));
        if !focus_is_overlay {
            match self.visible_overlay_focus_restore() {
                OverlayFocusRestore::Eligible { overlay } => {
                    if let Some(index) = self.entry_index(overlay) {
                        let component = Rc::clone(&self.overlay_stack[index].component);
                        self.set_focus(Some(component));
                    }
                }
                OverlayFocusRestore::Blocked {
                    overlay,
                    blocked_by,
                    resume,
                } if !self.is_focused_component(&blocked_by) => match resume {
                    BlockedResume::RestoreOverlay => {
                        if let Some(index) = self.entry_index(overlay) {
                            let component = Rc::clone(&self.overlay_stack[index].component);
                            self.set_focus(Some(component));
                        }
                    }
                    BlockedResume::FocusTarget(target) => {
                        self.clear_overlay_focus_restore();
                        self.set_focus(target);
                    }
                },
                _ => {}
            }
        }

        if let Some(focused) = self.focused.clone()
            && focused.borrow().handles_input()
        {
            if is_key_release(&data) && !focused.borrow().wants_key_release() {
                return;
            }
            focused.borrow_mut().handle_input(&data);
            self.process_commands_with(screen);
            self.request_immediate_render();
        }
    }

    fn matches_shift_ctrl_d(&mut self, data: &str) -> bool {
        let kitty = self.terminal.borrow().kitty_protocol_active();
        self.keyboard.set_kitty_protocol_active(kitty);
        let host = Rc::clone(&self.env.host);
        let wt_session = host.env("WT_SESSION");
        let ssh_connection = host.env("SSH_CONNECTION");
        let ssh_client = host.env("SSH_CLIENT");
        let ssh_tty = host.env("SSH_TTY");
        let env = TerminalEnvironment {
            wt_session: wt_session.as_deref(),
            ssh_connection: ssh_connection.as_deref(),
            ssh_client: ssh_client.as_deref(),
            ssh_tty: ssh_tty.as_deref(),
        };
        self.keyboard.matches_key(data, "shift+ctrl+d", env)
    }
}

fn restore_overlay_id(state: &OverlayFocusRestore) -> Option<u64> {
    match state {
        OverlayFocusRestore::Inactive => None,
        OverlayFocusRestore::Eligible { overlay }
        | OverlayFocusRestore::Blocked { overlay, .. } => Some(*overlay),
    }
}

fn contains_component(root: &ComponentRef, target: &ComponentRef) -> bool {
    if same_component(root, target) {
        return true;
    }
    let children = root.borrow().children();
    children
        .iter()
        .any(|child| contains_component(child, target))
}

fn is_device_attributes_response(data: &str) -> bool {
    data.strip_prefix("\x1b[?")
        .and_then(|rest| rest.strip_suffix('c'))
        .is_some_and(|middle| {
            middle
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b';')
        })
}

fn resolve_anchor_row(
    anchor: OverlayAnchor,
    height: i64,
    avail_height: i64,
    margin_top: i64,
) -> i64 {
    match anchor {
        OverlayAnchor::TopLeft | OverlayAnchor::TopCenter | OverlayAnchor::TopRight => margin_top,
        OverlayAnchor::BottomLeft | OverlayAnchor::BottomCenter | OverlayAnchor::BottomRight => {
            margin_top + avail_height - height
        }
        OverlayAnchor::LeftCenter | OverlayAnchor::Center | OverlayAnchor::RightCenter => {
            margin_top + (avail_height - height).div_euclid(2)
        }
    }
}

fn resolve_anchor_col(
    anchor: OverlayAnchor,
    width: i64,
    avail_width: i64,
    margin_left: i64,
) -> i64 {
    match anchor {
        OverlayAnchor::TopLeft | OverlayAnchor::LeftCenter | OverlayAnchor::BottomLeft => {
            margin_left
        }
        OverlayAnchor::TopRight | OverlayAnchor::RightCenter | OverlayAnchor::BottomRight => {
            margin_left + avail_width - width
        }
        OverlayAnchor::TopCenter | OverlayAnchor::Center | OverlayAnchor::BottomCenter => {
            margin_left + (avail_width - width).div_euclid(2)
        }
    }
}

pub struct Tui<S: TuiScreen> {
    pub core: TuiCore,
    pub screen: S,
}

impl<S: TuiScreen> Deref for Tui<S> {
    type Target = TuiCore;

    fn deref(&self) -> &TuiCore {
        &self.core
    }
}

impl<S: TuiScreen> DerefMut for Tui<S> {
    fn deref_mut(&mut self) -> &mut TuiCore {
        &mut self.core
    }
}

impl<S: TuiScreen> Tui<S> {
    pub fn with_screen(
        screen: S,
        terminal: Rc<RefCell<dyn Terminal>>,
        env: TuiEnv,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
    ) -> Self {
        Self {
            core: TuiCore::new(terminal, env, show_hardware_cursor, log_directory),
            screen,
        }
    }

    pub fn with_screen_factory(
        terminal: Rc<RefCell<dyn Terminal>>,
        env: TuiEnv,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
        make_screen: impl FnOnce(&TuiCore) -> S,
    ) -> Self {
        let core = TuiCore::new(terminal, env, show_hardware_cursor, log_directory);
        let screen = make_screen(&core);
        Self { core, screen }
    }

    pub fn mode(&self) -> TuiMode {
        self.screen.mode()
    }

    /// The earliest time at which `poll` has work to do, across the core and the renderer.
    pub fn next_deadline(&self) -> Option<f64> {
        let core = self.core.next_deadline();
        let screen = self.screen.timer_deadline(&self.core);
        match (core, screen) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn start(&mut self) {
        self.core.start_with(&mut self.screen);
    }

    pub fn stop(&mut self) {
        self.core
            .stop_with(&mut self.screen, TuiStopOptions::default());
    }

    pub fn stop_with_options(&mut self, options: TuiStopOptions) {
        self.core.stop_with(&mut self.screen, options);
    }

    pub fn restore_on_exit(&mut self) {
        self.core.restore_on_exit_with(&mut self.screen);
    }

    pub fn render_now(&mut self, force: bool, now: f64) -> Result<(), TuiError> {
        self.core.render_now_with(&mut self.screen, force, now)
    }

    pub fn request_render(&mut self, force: bool) {
        self.core.request_render_with(&mut self.screen, force);
    }

    pub fn poll(&mut self, now: f64) -> Result<(), TuiError> {
        self.core.poll_with(&mut self.screen, now)
    }

    pub fn process_terminal_events(&mut self) -> Result<(), TuiError> {
        self.core.process_terminal_events_with(&mut self.screen)
    }

    pub fn process_commands(&mut self) {
        self.core.process_commands_with(&mut self.screen);
    }

    pub fn handle_input(&mut self, data: &str) {
        self.core
            .handle_terminal_input(&mut self.screen, data.to_string());
    }
}
