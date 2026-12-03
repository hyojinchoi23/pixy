//! Renderer that draws into the terminal's alternate screen with a scrollable, application-owned
//! viewport, mouse selection, and transcript search.
//!
//! The original handles viewport input through an input listener registered by its constructor,
//! keeps timers with `setInterval`, and reads `process.env` and `performance.now()`. Here the
//! renderer receives that input through [`TuiScreen::handle_viewport_input`], expires its timers
//! from [`TuiScreen::poll_timers`], and reads the environment through the [`TuiHost`] and the time
//! from the core's clock.

mod input;
mod kitty;
mod mouse;
mod render;
mod search;
mod selection;

use std::cell::RefCell;
use std::rc::Rc;

use crate::alt_screen_search::{
    AltScreenSearchComponent, AltScreenSearchIndex, AltScreenSearchMatch,
};
use crate::components::alt_screen_flash::AltScreenFlashContainer;
use crate::components::scroll_view::{ScrollView, ScrollViewFollow, ScrollViewOptions};
use crate::components::text::StyleFn;
use crate::key_context::SharedKeyContext;
use crate::keys::TerminalEnvironment;
use crate::layout::{LayoutFrame, ScrollbarGeometry};
use crate::layout_node::ScrollViewRef;
use crate::terminal::Terminal;
use crate::terminal_image::{ImageProtocol, TerminalCapabilities};
use crate::tui::{
    ComponentRef, Container, OverlayHandle, RenderedLines, Tui, TuiCore, TuiEnv, TuiError, TuiMode,
    TuiMouseDispatchTarget, TuiScreen, TuiStopOptions, same_component,
};
use crate::wheel_scroll::{WheelScrollAccelerator, WheelScrollLines};

const ENTER_ALT_SCREEN: &str = "\x1b[?1049h";
const EXIT_ALT_SCREEN: &str = "\x1b[?1049l";
const DISABLE_AUTOWRAP: &str = "\x1b[?7l";
const ENABLE_AUTOWRAP: &str = "\x1b[?7h";
const ENABLE_BUTTON_MOTION_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1004h\x1b[?1006h";
const ENABLE_ALL_MOTION_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1004h\x1b[?1006h";
const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1004l\x1b[?1003l\x1b[?1002l\x1b[?1000l";
const FOCUS_IN: &str = "\x1b[I";
const FOCUS_OUT: &str = "\x1b[O";
const BEGIN_SYNCHRONIZED_OUTPUT: &str = "\x1b[?2026h";
const END_SYNCHRONIZED_OUTPUT: &str = "\x1b[?2026l";
const PAGE_SCROLL_OVERLAP: i64 = 4;
const ALT_WHEEL_SCROLL_MULTIPLIER: i64 = 5;
const MAX_CACHED_OFFSCREEN_KITTY_IMAGES: usize = 16;
const MAX_CACHED_OFFSCREEN_KITTY_TRANSMISSION_BYTES: f64 = 32.0 * 1024.0 * 1024.0;
const MAX_CACHED_OFFSCREEN_KITTY_DECODED_BYTES: f64 = 64.0 * 1024.0 * 1024.0;
const DOUBLE_CLICK_INTERVAL_MS: f64 = 500.0;
const COPY_ERROR_FLASH_DURATION_MS: f64 = 5000.0;
const SELECTION_AUTO_SCROLL_INTERVAL_MS: f64 = 50.0;
const TERMINAL_WORD_SELECTION_JOINERS: [&str; 7] = ["/", "-", "+", "\\", "~", "_", "."];
const RIGHT_CLICK_PASTING_TERMINALS: [&str; 2] = ["vscode", "tabby"];

/// The fullscreen renderer on top of the shared TUI core.
pub type TuiAltScreen = Tui<AltScreen>;

/// What an injected clipboard handler reports for one copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopySelectionResult {
    Copied,
    Failed,
    Error(String),
}

pub type CopySelection = Rc<dyn Fn(&str) -> CopySelectionResult>;
pub type OpenUrl = Rc<dyn Fn(&str)>;
pub type SearchNavigationButtonStyle = Rc<dyn Fn(&str, bool) -> String>;

#[derive(Clone, Default)]
pub struct AltScreenOptions {
    /// Logical lines moved for each mouse-wheel event (default: 1). Alt+wheel moves five times as far.
    pub wheel_scroll_lines: Option<WheelScrollLines>,
    /// Capture mouse events for viewport scrolling and application-owned text selection (default: true).
    pub mouse: Option<bool>,
    pub search_match_style: Option<StyleFn>,
    pub search_current_match_style: Option<StyleFn>,
    pub search_navigation_button_style: Option<SearchNavigationButtonStyle>,
    /// Label centered on the last row of a follow-end primary scroll view while it is scrolled away from its end.
    pub scroll_to_end_indicator: Option<Rc<dyn Fn() -> String>>,
    pub open_url: Option<OpenUrl>,
    /// Handle an unmodified secondary-button press for clipboard paste. Enabled on Windows only.
    pub on_right_click_paste: Option<Rc<dyn Fn()>>,
    /// Copy selected text to the clipboard on mouse release (default: true).
    pub copy_on_select: Option<bool>,
    pub copy_selection: Option<CopySelection>,
}

#[derive(Clone)]
struct CachedKittyImage {
    transmission_generation: u64,
    transmission_bytes: f64,
    estimated_decoded_bytes: f64,
}

#[derive(Clone)]
struct SelectionPoint {
    row: i64,
    col: i64,
    scroll_view: Option<ScrollViewRef>,
    boundary: bool,
}

#[derive(Clone)]
struct SelectionRange {
    start: SelectionPoint,
    end: SelectionPoint,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionGranularity {
    Character,
    Word,
    Line,
}

struct ClickTarget {
    timestamp: f64,
    count: u32,
    row: i64,
    scroll_view: Option<ScrollViewRef>,
    word_start: i64,
    word_end: i64,
}

struct ComponentClick {
    timestamp: f64,
    count: u32,
    component: ComponentRef,
    x: i64,
    y: i64,
}

#[derive(Clone, Copy, Default)]
struct MouseEventExtra {
    wheel_delta: Option<f64>,
    click_count: Option<u32>,
}

#[derive(Clone, Copy)]
struct SgrMouseEvent {
    button: i64,
    x: i64,
    y: i64,
    release: bool,
}

#[derive(Clone, Copy)]
struct WheelEvent {
    direction: i64,
    x: i64,
    y: i64,
    button: i64,
}

struct ScrollbarDrag {
    scroll_view: ScrollViewRef,
    grab_offset: i64,
}

struct ScrollbarTarget {
    scroll_view: ScrollViewRef,
    geometry: ScrollbarGeometry,
}

struct ScrollToEndIndicatorRect {
    row: i64,
    column: i64,
    width: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchSelectionMode {
    Query,
    Retain,
    Next,
    Previous,
}

struct ActiveSearch {
    component: Rc<RefCell<AltScreenSearchComponent>>,
    index: AltScreenSearchIndex,
    overlay: Option<OverlayHandle>,
    query: String,
    matches: Vec<AltScreenSearchMatch>,
    selected_index: i64,
    selected_key: Option<String>,
    anchor_row: i64,
    selection_mode: SearchSelectionMode,
}

struct SearchHighlightRange {
    start_col: i64,
    end_col: i64,
    current: bool,
}

fn same_scroll_view(a: &ScrollViewRef, b: &ScrollViewRef) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
}

fn same_optional_scroll_view(a: &Option<ScrollViewRef>, b: &Option<ScrollViewRef>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_scroll_view(a, b),
        _ => false,
    }
}

fn collect_components(
    root: &ComponentRef,
    seen: &mut std::collections::HashSet<usize>,
    out: &mut Vec<ComponentRef>,
) {
    let key = Rc::as_ptr(root).cast::<()>() as usize;
    if !seen.insert(key) {
        return;
    }
    out.push(Rc::clone(root));
    let children = root.borrow().children();
    for child in &children {
        collect_components(child, seen, out);
    }
}

/// Alternate-screen renderer state. Use it through [`TuiAltScreen`].
pub struct AltScreen {
    keys: SharedKeyContext,
    previous_screen: Vec<String>,
    previous_screen_width: i64,
    previous_screen_height: i64,
    layout_root: Option<ComponentRef>,
    current_layout: Option<LayoutFrame>,
    implicit_document: Rc<RefCell<Container>>,
    implicit_root: ComponentRef,
    implicit_state: ScrollViewRef,
    flashes: AltScreenFlashContainer,
    alt_screen_active: bool,
    image_protocol: Option<ImageProtocol>,
    saved_capabilities: Option<TerminalCapabilities>,
    uploaded_kitty_images: Vec<(u64, CachedKittyImage)>,
    selection_anchor: Option<SelectionPoint>,
    selection_focus: Option<SelectionPoint>,
    selection_granularity: SelectionGranularity,
    selection_initial_range: Option<SelectionRange>,
    last_click: Option<ClickTarget>,
    selection_drag_pointer: Option<(i64, i64)>,
    selection_auto_scroll_direction: i64,
    selection_auto_scroll_deadline: Option<f64>,
    selection_press_active: bool,
    scrollbar_drag: Option<ScrollbarDrag>,
    scrollbar_hover: Option<ScrollViewRef>,
    scroll_to_end_indicator_rect: Option<ScrollToEndIndicatorRect>,
    active_search: Option<ActiveSearch>,
    pending_search_query: Rc<RefCell<Option<String>>>,
    pressed_url: Option<String>,
    selection_dragged: bool,
    mouse_capture: Option<TuiMouseDispatchTarget>,
    mouse_press_target: Option<TuiMouseDispatchTarget>,
    mouse_press_point: Option<(i64, i64)>,
    mouse_press_moved: bool,
    last_component_click: Option<ComponentClick>,
    wheel_scroll: WheelScrollAccelerator,
    mouse_enabled: bool,
    search_match_style: StyleFn,
    search_current_match_style: StyleFn,
    search_navigation_button_style: SearchNavigationButtonStyle,
    scroll_to_end_indicator: Option<Rc<dyn Fn() -> String>>,
    open_url: Option<OpenUrl>,
    on_right_click_paste: Option<Rc<dyn Fn()>>,
    copy_on_select: bool,
    copy_selection: Option<CopySelection>,
    timer_components: Vec<ComponentRef>,
}

impl TuiAltScreen {
    pub fn new(
        terminal: Rc<RefCell<dyn Terminal>>,
        env: TuiEnv,
        keys: SharedKeyContext,
        show_hardware_cursor: Option<bool>,
        log_directory: Option<String>,
        options: AltScreenOptions,
    ) -> Self {
        Tui::with_screen_factory(terminal, env, show_hardware_cursor, log_directory, |core| {
            AltScreen::new(core, keys, options)
        })
    }

    /// Top row of the primary scroll view.
    pub fn viewport_top(&self) -> i64 {
        self.screen.viewport_top()
    }

    pub fn is_following_output(&self) -> bool {
        self.screen.is_following_output()
    }

    pub fn set_wheel_scroll_lines(&mut self, lines: WheelScrollLines) {
        self.screen.wheel_scroll.set_lines(lines);
    }

    pub fn get_copy_on_select(&self) -> bool {
        self.screen.copy_on_select
    }

    pub fn set_copy_on_select(&mut self, enabled: bool) {
        self.screen.copy_on_select = enabled;
    }

    /// Whether the fullscreen viewport has a non-empty active text selection.
    pub fn has_active_selection(&self) -> bool {
        self.screen.get_active_selection_text().is_some()
    }

    /// Copy the active fullscreen text selection, if any, using the configured selection clipboard path.
    pub fn copy_active_selection_to_clipboard(&mut self) -> bool {
        let Some(text) = self.screen.get_active_selection_text() else {
            return false;
        };
        self.screen.copy_text_to_clipboard(&mut self.core, &text)
    }

    /// Drop the text selection and multi-click history, e.g. before the host replaces the transcript.
    pub fn reset_text_selection(&mut self) {
        self.screen.clear_text_selection();
        self.screen.last_click = None;
    }

    /// The lines of the last rendered frame, one per terminal row, as written to the terminal.
    pub fn get_screen_lines(&self) -> Vec<String> {
        self.screen.previous_screen.clone()
    }

    pub fn set_layout_root(&mut self, component: Option<ComponentRef>) {
        let unchanged = match (&self.screen.layout_root, &component) {
            (None, None) => true,
            (Some(current), Some(next)) => same_component(current, next),
            _ => false,
        };
        if unchanged {
            return;
        }
        self.screen.layout_root = component.clone();
        self.core.mounted_root_override = component;
        self.screen.current_layout = None;
        self.core.request_render_soft();
    }

    /// Render the document the viewport shows, without the viewport.
    pub fn render(&mut self, width: i64) -> RenderedLines {
        self.screen.render_document(&mut self.core, width)
    }

    pub fn scroll_by(&mut self, lines: i64) {
        self.screen.scroll_by(&mut self.core, lines);
    }

    pub fn scroll_to_top(&mut self) {
        self.screen.scroll_to_top(&mut self.core);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.screen.scroll_to_bottom(&mut self.core);
    }

    /// Show a transient message in the alternate-screen flash stack.
    pub fn flash(&mut self, message: &str, duration_ms: Option<f64>) {
        self.screen.flash(message, duration_ms);
    }

    pub fn flash_deadline(&self) -> Option<f64> {
        self.screen.flashes.next_deadline()
    }
}

impl AltScreen {
    fn new(core: &TuiCore, keys: SharedKeyContext, options: AltScreenOptions) -> Self {
        let implicit_document = Rc::new(RefCell::new(Container::new()));
        let implicit_child: ComponentRef = implicit_document.clone();
        let implicit_view = ScrollView::new(
            implicit_child,
            ScrollViewOptions {
                follow: Some(ScrollViewFollow::End),
                primary: Some(true),
                clock: Some(core.clock_source()),
                ..ScrollViewOptions::default()
            },
        );
        let implicit_state: ScrollViewRef = implicit_view.state();
        let implicit_root: ComponentRef = Rc::new(RefCell::new(implicit_view));
        let host = Rc::clone(&core.env.host);
        let wt_session = host.env("WT_SESSION");
        let ssh_connection = host.env("SSH_CONNECTION");
        let ssh_client = host.env("SSH_CLIENT");
        let ssh_tty = host.env("SSH_TTY");
        let wheel_scroll = WheelScrollAccelerator::for_terminal(
            options
                .wheel_scroll_lines
                .unwrap_or(WheelScrollLines::Fixed(1.0)),
            TerminalEnvironment {
                wt_session: wt_session.as_deref(),
                ssh_connection: ssh_connection.as_deref(),
                ssh_client: ssh_client.as_deref(),
                ssh_tty: ssh_tty.as_deref(),
            },
        );
        Self {
            keys,
            previous_screen: Vec::new(),
            previous_screen_width: 0,
            previous_screen_height: 0,
            layout_root: None,
            current_layout: None,
            implicit_document,
            implicit_root,
            implicit_state,
            flashes: AltScreenFlashContainer::new(
                core.handle().render_callback(),
                core.clock_source(),
            ),
            alt_screen_active: false,
            image_protocol: None,
            saved_capabilities: None,
            uploaded_kitty_images: Vec::new(),
            selection_anchor: None,
            selection_focus: None,
            selection_granularity: SelectionGranularity::Character,
            selection_initial_range: None,
            last_click: None,
            selection_drag_pointer: None,
            selection_auto_scroll_direction: 0,
            selection_auto_scroll_deadline: None,
            selection_press_active: false,
            scrollbar_drag: None,
            scrollbar_hover: None,
            scroll_to_end_indicator_rect: None,
            active_search: None,
            pending_search_query: Rc::new(RefCell::new(None)),
            pressed_url: None,
            selection_dragged: false,
            mouse_capture: None,
            mouse_press_target: None,
            mouse_press_point: None,
            mouse_press_moved: false,
            last_component_click: None,
            wheel_scroll,
            mouse_enabled: options.mouse.unwrap_or(true),
            search_match_style: options
                .search_match_style
                .unwrap_or_else(|| Rc::new(|text| format!("\x1b[4m{text}\x1b[24m"))),
            search_current_match_style: options
                .search_current_match_style
                .unwrap_or_else(|| Rc::new(|text| format!("\x1b[1;7m{text}\x1b[22;27m"))),
            search_navigation_button_style: options
                .search_navigation_button_style
                .unwrap_or_else(|| Rc::new(|text, _| text.to_string())),
            scroll_to_end_indicator: options.scroll_to_end_indicator,
            open_url: options.open_url,
            on_right_click_paste: options.on_right_click_paste,
            copy_on_select: options.copy_on_select.unwrap_or(true),
            copy_selection: options.copy_selection,
            timer_components: Vec::new(),
        }
    }

    fn primary_scroll_view(&self) -> ScrollViewRef {
        self.current_layout
            .as_ref()
            .and_then(|layout| layout.primary_scroll_view.clone())
            .unwrap_or_else(|| Rc::clone(&self.implicit_state))
    }

    fn viewport_top(&self) -> i64 {
        self.primary_scroll_view().borrow().scroll_top()
    }

    fn is_following_output(&self) -> bool {
        self.primary_scroll_view().borrow().is_following_end()
    }

    fn sync_implicit_document(&self, core: &TuiCore) {
        self.implicit_document.borrow_mut().children = core.children().to_vec();
    }

    fn render_document(&mut self, core: &mut TuiCore, width: i64) -> RenderedLines {
        match &self.layout_root {
            Some(root) => root.borrow_mut().render(width),
            None => core.render_children(width),
        }
    }

    fn scroll_by(&mut self, core: &mut TuiCore, lines: i64) {
        self.primary_scroll_view().borrow_mut().scroll_by(lines);
        core.request_view_render();
    }

    fn scroll_to_top(&mut self, core: &mut TuiCore) {
        self.primary_scroll_view().borrow_mut().scroll_to_start();
        core.request_view_render();
    }

    fn scroll_to_bottom(&mut self, core: &mut TuiCore) {
        self.primary_scroll_view().borrow_mut().scroll_to_end();
        core.request_view_render();
    }

    fn flash(&mut self, message: &str, duration_ms: Option<f64>) {
        self.flashes.flash(message, duration_ms);
    }

    fn refresh_timer_components(&mut self, core: &TuiCore) {
        let mut seen = std::collections::HashSet::new();
        let mut components = Vec::new();
        for root in core.mounted_roots() {
            collect_components(&root, &mut seen, &mut components);
        }
        for overlay in core.overlay_components() {
            collect_components(&overlay, &mut seen, &mut components);
        }
        self.timer_components = components;
    }
}

impl TuiScreen for AltScreen {
    fn mode(&self) -> TuiMode {
        TuiMode::Fullscreen
    }

    fn do_render(&mut self, core: &mut TuiCore) -> Result<(), TuiError> {
        self.render_frame(core);
        Ok(())
    }

    fn reset_render_state(&mut self) {
        self.previous_screen = Vec::new();
        self.previous_screen_width = 0;
        self.previous_screen_height = 0;
        self.current_layout = None;
    }

    fn before_terminal_start(&mut self, core: &mut TuiCore) {
        self.before_start(core);
    }

    fn before_terminal_stop(&mut self, core: &mut TuiCore, _options: &TuiStopOptions) {
        self.before_stop(core);
    }

    fn after_terminal_stop(&mut self, core: &mut TuiCore, options: &TuiStopOptions) {
        self.after_stop(core, options);
    }

    fn exit_restore_prefix(&self, core: &TuiCore) -> String {
        let prefix = core.default_exit_restore_prefix();
        if !self.alt_screen_active {
            return prefix;
        }
        format!(
            "{END_SYNCHRONIZED_OUTPUT}{}{ENABLE_AUTOWRAP}{prefix}",
            if self.mouse_enabled {
                DISABLE_MOUSE
            } else {
                ""
            }
        )
    }

    fn exit_restore_suffix(&self, _core: &TuiCore) -> String {
        if self.alt_screen_active {
            format!("{EXIT_ALT_SCREEN}\x1b[?25h")
        } else {
            String::new()
        }
    }

    fn handle_viewport_input(
        &mut self,
        core: &mut TuiCore,
        data: &str,
    ) -> Option<crate::tui::InputListenerOutcome> {
        self.handle_input(core, data)
    }

    fn poll_timers(&mut self, core: &mut TuiCore, now: f64) {
        if let Some(deadline) = self.selection_auto_scroll_deadline
            && deadline <= now
        {
            self.selection_auto_scroll_deadline = Some(now + SELECTION_AUTO_SCROLL_INTERVAL_MS);
            self.auto_scroll_selection(core);
        }
        self.flashes.poll(now);
        self.implicit_state.borrow_mut().poll_timers(now);
        let components = self.timer_components.clone();
        for component in components {
            component.borrow_mut().poll_timers(now);
        }
    }

    fn timer_deadline(&self, _core: &TuiCore) -> Option<f64> {
        let mut deadline: Option<f64> = None;
        let mut merge = |candidate: Option<f64>| {
            if let Some(candidate) = candidate {
                deadline = Some(deadline.map_or(candidate, |current| current.min(candidate)));
            }
        };
        merge(self.selection_auto_scroll_deadline);
        merge(self.flashes.next_deadline());
        merge(self.implicit_state.borrow().timer_deadline());
        for component in &self.timer_components {
            merge(component.borrow().timer_deadline());
        }
        deadline
    }
}
