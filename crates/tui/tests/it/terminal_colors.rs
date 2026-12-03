use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::stdin_buffer::{StdinBuffer, StdinBufferOptions, StdinEvent};
use pixy_tui::terminal_colors::{
    OscColorResponse, OscColorTarget, RgbColor, TerminalColorScheme, TerminalColors,
    parse_osc_color_response, parse_terminal_color_scheme_report,
};

use crate::virtual_terminal::{Harness, TestComponent, comp};

const DA1: &str = "\x1b[?62;22c";
const BLACK: RgbColor = RgbColor {
    r: 0.0,
    g: 0.0,
    b: 0.0,
};
const WHITE: RgbColor = RgbColor {
    r: 255.0,
    g: 255.0,
    b: 255.0,
};

fn palette_replies() -> Vec<String> {
    (0..16)
        .map(|index| format!("\x1b]4;{index};#000000\x07"))
        .collect()
}

type Slot = Rc<RefCell<Option<TerminalColors>>>;

fn query(h: &mut Harness, timeout_ms: f64) -> Slot {
    let slot: Slot = Rc::new(RefCell::new(None));
    let target = Rc::clone(&slot);
    h.tui.query_terminal_colors(
        timeout_ms,
        h.now,
        Box::new(move |colors| *target.borrow_mut() = Some(colors)),
        None,
    );
    slot
}

fn setup() -> (Harness, crate::virtual_terminal::Shared) {
    let mut h = Harness::new(80.0, 24.0);
    let component = TestComponent::input_recorder();
    h.tui.add_child(comp(&component));
    h.tui.set_focus(Some(comp(&component)));
    h.tui.start();
    (h, component)
}

fn rgb(r: f64, g: f64, b: f64) -> RgbColor {
    RgbColor { r, g, b }
}

#[test]
fn parses_color_scheme_reports() {
    let parse = parse_terminal_color_scheme_report;
    assert_eq!(parse("\x1b[?997;1n"), Some(TerminalColorScheme::Dark));
    assert_eq!(parse("\x1b[?997;2n"), Some(TerminalColorScheme::Light));
    assert_eq!(
        parse("\x1b[?997;2n\x1b[?997;1n\x1b[?997;1n"),
        Some(TerminalColorScheme::Dark)
    );
    assert_eq!(
        parse("\x1b[?997;1n\x1b[?997;2n\x1b[?997;2n"),
        Some(TerminalColorScheme::Light)
    );
    assert_eq!(parse("\x1b[?997;3n"), None);
    assert_eq!(parse("\x1b[?996n"), None);
    assert_eq!(parse("x\x1b[?997;1n"), None);
}

#[test]
fn parses_osc_10_11_and_4_replies() {
    assert_eq!(
        parse_osc_color_response("\x1b]10;rgb:ffff/ffff/ffff\x07"),
        Some(OscColorResponse {
            target: OscColorTarget::Foreground,
            rgb: Some(WHITE)
        })
    );
    assert_eq!(
        parse_osc_color_response("\x1b]4;13;#ff0080\x1b\\"),
        Some(OscColorResponse {
            target: OscColorTarget::Index(13),
            rgb: Some(rgb(255.0, 0.0, 128.0))
        })
    );
    assert_eq!(
        parse_osc_color_response("\x1b]4;1;bogus\x07"),
        Some(OscColorResponse {
            target: OscColorTarget::Index(1),
            rgb: None
        })
    );
    assert_eq!(parse_osc_color_response("\x1b]12;#ffffff\x07"), None);
}

#[test]
fn queries_all_colors_in_one_write_and_consumes_the_replies() {
    let (mut h, component) = setup();
    let result = query(&mut h, 1000.0);
    let written = h.output();
    assert!(written.contains("\x1b]10;?\x07\x1b]11;?\x07\x1b]4;0;?\x07"));
    assert!(written.ends_with("\x1b[c"));

    h.send_input("x");
    h.send_input("\x1b]10;#ffffff\x07");
    h.send_input("\x1b]11;rgb:0000/0000/0000\x1b\\");
    for reply in palette_replies() {
        h.send_input(&reply);
    }
    assert_eq!(
        *result.borrow(),
        Some(TerminalColors {
            foreground: Some(WHITE),
            background: Some(BLACK),
            palette: Some([BLACK; 16]),
        })
    );
    h.send_input(DA1);
    assert_eq!(component.borrow().inputs, vec!["x"]);
    h.tui.stop();
}

#[test]
fn consumes_delayed_ghostty_color_fragments_without_typing_their_tail_or_opening_the_editor() {
    let (mut h, component) = setup();
    let result = query(&mut h, 1000.0);
    let mut buffer = StdinBuffer::new(StdinBufferOptions::default());
    let feed = |h: &mut Harness, events: Vec<StdinEvent>| {
        for event in events {
            if let StdinEvent::Data(data) = event {
                h.send_input(&data);
            }
        }
    };

    let events = buffer.process("\x1b]4;1;rgb:eaea/6c", 0.0);
    feed(&mut h, events);
    let events = buffer.poll(100.0);
    feed(&mut h, events);
    let events = buffer.process(&format!("6c/6d6d\x07{DA1}"), 100.0);
    feed(&mut h, events);
    assert_eq!(*result.borrow(), Some(TerminalColors::default()));
    assert!(component.borrow().inputs.is_empty());

    let events = buffer.process("\x07", 100.0);
    feed(&mut h, events);
    assert_eq!(component.borrow().inputs, vec!["\x07"]);
    buffer.destroy();
    h.tui.stop();
}

#[test]
fn resolves_on_da1_with_the_replies_that_arrived_in_query_order() {
    let (mut h, _component) = setup();
    let first = query(&mut h, 1000.0);
    let second = query(&mut h, 1000.0);
    h.send_input("\x1b]11;#000000\x07");
    for reply in palette_replies().iter().take(8) {
        h.send_input(reply);
    }
    h.send_input(DA1);
    h.send_input(DA1);
    assert_eq!(
        *first.borrow(),
        Some(TerminalColors {
            foreground: None,
            background: Some(BLACK),
            palette: None
        })
    );
    assert_eq!(*second.borrow(), Some(TerminalColors::default()));
    h.tui.stop();
}

#[test]
fn reports_late_replies_after_a_timeout_and_consumes_them_until_da1() {
    let (mut h, component) = setup();
    let result: Slot = Rc::new(RefCell::new(None));
    let late: Rc<RefCell<Vec<TerminalColors>>> = Rc::new(RefCell::new(Vec::new()));
    let (result_target, late_target) = (Rc::clone(&result), Rc::clone(&late));
    h.tui.query_terminal_colors(
        1.0,
        h.now,
        Box::new(move |colors| *result_target.borrow_mut() = Some(colors)),
        Some(Box::new(move |colors| {
            late_target.borrow_mut().push(colors)
        })),
    );
    h.now += 5.0;
    h.wait_for_render();
    assert_eq!(result.borrow().expect("resolved").background, None);

    h.send_input("\x1b]11;#ffffff\x07");
    h.send_input(DA1);
    assert_eq!(
        *late.borrow(),
        vec![TerminalColors {
            foreground: None,
            background: Some(WHITE),
            palette: None
        }]
    );
    assert!(component.borrow().inputs.is_empty());

    h.send_input("\x1b]11;#ffffff\x07");
    assert_eq!(component.borrow().inputs, vec!["\x1b]11;#ffffff\x07"]);
    h.tui.stop();
}
