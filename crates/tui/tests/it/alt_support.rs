use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::editor::{Editor, EditorContext, EditorOptions};
use pixy_tui::components::scroll_view::{ScrollView, ScrollViewOptions};
use pixy_tui::components::text::Text;
use pixy_tui::key_context::{KeyContext, SharedKeyContext};
use pixy_tui::keybindings::{KeybindingsConfig, KeybindingsManager, tui_keybindings};
use pixy_tui::keys::Keyboard;
use pixy_tui::terminal_image::{ImageProtocol, TerminalCapabilities, TerminalImages};
use pixy_tui::tui::{ComponentRef, TuiEnv};
use pixy_tui::tui_alt_screen::{AltScreenOptions, TuiAltScreen};

use crate::virtual_terminal::{FakeHost, TerminalLog, VirtualTerminal};

pub struct AltHarness {
    pub terminal: Rc<RefCell<VirtualTerminal>>,
    pub host: Rc<FakeHost>,
    pub images: Rc<RefCell<TerminalImages>>,
    pub tui: TuiAltScreen,
    pub now: f64,
}

pub fn key_context_for(host: Rc<FakeHost>, user: KeybindingsConfig) -> SharedKeyContext {
    Rc::new(KeyContext::new(
        Rc::new(RefCell::new(KeybindingsManager::new(
            tui_keybindings(),
            user,
        ))),
        Rc::new(RefCell::new(Keyboard::default())),
        host,
    ))
}

impl AltHarness {
    pub fn new(columns: f64, rows: f64) -> Self {
        Self::with(columns, rows, AltScreenOptions::default())
    }

    pub fn with(columns: f64, rows: f64, options: AltScreenOptions) -> Self {
        Self::build(
            columns,
            rows,
            options,
            KeybindingsConfig::new(),
            FakeHost::new(),
        )
    }

    pub fn with_host(columns: f64, rows: f64, host: FakeHost) -> Self {
        Self::build(
            columns,
            rows,
            AltScreenOptions::default(),
            KeybindingsConfig::new(),
            host,
        )
    }

    pub fn with_keybindings(columns: f64, rows: f64, user: KeybindingsConfig) -> Self {
        Self::build(
            columns,
            rows,
            AltScreenOptions::default(),
            user,
            FakeHost::new(),
        )
    }

    fn build(
        columns: f64,
        rows: f64,
        options: AltScreenOptions,
        user: KeybindingsConfig,
        host: FakeHost,
    ) -> Self {
        let terminal = Rc::new(RefCell::new(VirtualTerminal::new(columns, rows)));
        let host = Rc::new(host);
        let images = Rc::new(RefCell::new(TerminalImages::new()));
        let env = TuiEnv {
            host: host.clone(),
            images: images.clone(),
        };
        let keys = key_context_for(host.clone(), user);
        let tui = TuiAltScreen::new(terminal.clone(), env, keys, None, None, options);
        Self {
            terminal,
            host,
            images,
            tui,
            now: 1000.0,
        }
    }

    pub fn editor(&self) -> (Rc<RefCell<Editor>>, ComponentRef) {
        let rig = crate::editor_support::Rig::new(1.0, 1.0);
        let context = EditorContext {
            handle: self.tui.handle(),
            terminal: self.terminal.clone(),
            env: TuiEnv {
                host: self.host.clone(),
                images: self.images.clone(),
            },
            keybindings: Rc::new(RefCell::new(KeybindingsManager::new(
                tui_keybindings(),
                KeybindingsConfig::new(),
            ))),
            clock: Rc::new(|| 0.0),
        };
        crate::components_support::shared(Editor::new(
            context,
            rig.theme(),
            EditorOptions::default(),
        ))
    }

    pub fn set_images(&self, images: Option<ImageProtocol>) {
        self.images
            .borrow_mut()
            .set_capabilities(TerminalCapabilities {
                images,
                true_color: true,
                hyperlinks: true,
            });
    }

    pub fn start(&mut self) {
        self.tui.start();
        self.wait_for_render();
    }

    pub fn wait_for_render(&mut self) {
        self.tui.poll(self.now).unwrap();
        self.now += 20.0;
        self.tui.poll(self.now).unwrap();
        self.now += 20.0;
    }

    pub fn advance(&mut self, ms: f64) {
        self.now += ms;
        self.tui.poll(self.now).unwrap();
        self.wait_for_render();
    }

    pub fn send_input(&mut self, data: &str) {
        self.terminal.borrow_mut().send_input(data);
        self.tui.process_terminal_events().unwrap();
    }

    pub fn viewport(&self) -> Vec<String> {
        self.terminal.borrow().viewport()
    }

    pub fn viewport_trimmed(&self) -> Vec<String> {
        self.viewport()
            .iter()
            .map(|line| line.trim_end().to_string())
            .collect()
    }

    pub fn viewport_contains(&self, needle: &str) -> bool {
        self.viewport().iter().any(|line| line.contains(needle))
    }

    pub fn log_len(&self) -> usize {
        self.terminal.borrow().log.len()
    }

    pub fn writes_since(&self, index: usize) -> Vec<String> {
        self.terminal.borrow().log[index..]
            .iter()
            .filter_map(|entry| match entry {
                TerminalLog::Write(data) => Some(data.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn joined_writes_since(&self, index: usize) -> String {
        self.writes_since(index).concat()
    }

    pub fn all_writes(&self) -> String {
        self.joined_writes_since(0)
    }

    pub fn write_count(&self) -> usize {
        self.writes_since(0).len()
    }
}

pub fn numbered_lines(count: usize) -> String {
    (1..=count)
        .map(|index| format!("line {index}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn text(value: &str) -> (Rc<RefCell<Text>>, ComponentRef) {
    crate::components_support::shared(Text::new(value, 0, 0, None))
}

pub fn scroll_view(
    child: ComponentRef,
    options: ScrollViewOptions,
) -> (Rc<RefCell<ScrollView>>, ComponentRef) {
    crate::components_support::shared(ScrollView::new(child, options))
}

pub fn strs(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

pub fn opts(
    basis: Option<pixy_tui::layout_node::StackBasis>,
    grow: Option<i64>,
    shrink: Option<i64>,
    min_size: Option<i64>,
) -> pixy_tui::components::stack::StackEntryOptions {
    pixy_tui::components::stack::StackEntryOptions {
        basis,
        grow,
        shrink,
        min_size,
        ..Default::default()
    }
}

pub fn entry(
    component: ComponentRef,
    options: pixy_tui::components::stack::StackEntryOptions,
) -> pixy_tui::components::stack::StackChild {
    pixy_tui::components::stack::StackChild::Entry(pixy_tui::components::stack::StackEntry {
        component,
        options,
    })
}

pub fn vstack(children: Vec<pixy_tui::components::stack::StackChild>) -> ComponentRef {
    crate::components_support::shared(pixy_tui::components::v_stack::VStack::new(
        children,
        Default::default(),
    ))
    .1
}

pub fn hstack(children: Vec<pixy_tui::components::stack::StackChild>) -> ComponentRef {
    crate::components_support::shared(pixy_tui::components::h_stack::HStack::new(
        children,
        Default::default(),
    ))
    .1
}

pub fn view_options(h: &AltHarness, follow_end: bool, primary: bool) -> ScrollViewOptions {
    ScrollViewOptions {
        follow: follow_end.then_some(pixy_tui::components::scroll_view::ScrollViewFollow::End),
        primary: Some(primary),
        clock: Some(h.tui.clock_source()),
        ..ScrollViewOptions::default()
    }
}

pub fn dock_layout(
    transcript: ComponentRef,
    dock: ComponentRef,
    dock_basis: pixy_tui::layout_node::StackBasis,
    dock_shrink: Option<i64>,
) -> ComponentRef {
    use pixy_tui::layout_node::StackBasis;
    vstack(vec![
        entry(
            transcript,
            opts(Some(StackBasis::Fixed(0)), Some(1), None, Some(1)),
        ),
        entry(
            dock,
            opts(
                Some(dock_basis),
                None,
                dock_shrink,
                if dock_shrink.is_none() { Some(1) } else { None },
            ),
        ),
    ])
}
