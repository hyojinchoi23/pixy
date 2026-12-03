use std::rc::Rc;

use pixy_tui::alt_screen_search::{AltScreenSearchComponent, NavigationDirection};
use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::layout_node::StackBasis;
use pixy_tui::native_platform::Platform;
use pixy_tui::tui::Component;
use pixy_tui::tui_alt_screen::AltScreenOptions;
use pixy_tui::utils::{strip_terminal_sequences, visible_width};

use crate::alt_support::{AltHarness, dock_layout, scroll_view, text, view_options};
use crate::components_support::key_context;
use crate::virtual_terminal::{TestComponent, comp};

const CTRL_SHIFT_F: &str = "\x1b[102;6u";
const CTRL_SHIFT_G: &str = "\x1b[103;6u";

fn char_index(line: &str, needle: &str) -> Option<usize> {
    line.find(needle).map(|byte| line[..byte].chars().count())
}

fn last_char_index(line: &str, needle: &str) -> Option<usize> {
    line.rfind(needle).map(|byte| line[..byte].chars().count())
}

fn search_component() -> AltScreenSearchComponent {
    let keys = key_context();
    let input = Input::new(
        Rc::clone(&keys),
        InputOptions {
            prompt: Some(" ".to_string()),
            placeholder: Some("Find in transcript".to_string()),
            placeholder_style: Some(Rc::new(|text| format!("\x1b[2m{text}\x1b[22m"))),
        },
    );
    AltScreenSearchComponent::new(
        Box::new(input),
        Box::new(|_| {}),
        None,
        keys.keybindings(),
        Platform::Linux,
    )
}

#[test]
fn renders_transcript_search_with_a_muted_placeholder_and_right_aligned_controls() {
    let mut component = search_component();
    let rendered = component.render(48);
    let lines: Vec<String> = rendered
        .iter()
        .map(|line| strip_terminal_sequences(line).to_string())
        .collect();

    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|line| visible_width(line) == 48.0));
    let top = lines[0]
        .strip_prefix('┌')
        .and_then(|rest| rest.strip_suffix('┐'))
        .unwrap();
    assert!(!top.is_empty() && top.chars().all(|ch| ch == '─'));
    let middle = lines[1]
        .strip_prefix("│ Find in transcript")
        .and_then(|rest| rest.strip_suffix('│'))
        .unwrap();
    assert!(!middle.is_empty() && middle.chars().all(|ch| ch == ' '));
    assert!(rendered[1].contains("\x1b[2m"));
    let controls = &lines[2];
    let bottom = controls
        .strip_prefix('└')
        .and_then(|rest| rest.strip_suffix(" ↑ Shift+Enter · ↓ Enter ─┘"))
        .unwrap();
    assert!(!bottom.is_empty() && bottom.chars().all(|ch| ch == '─'));

    let previous_arrow = char_index(controls, "↑").unwrap() as i64;
    let previous_label = char_index(controls, "Shift+Enter").unwrap() as i64 + 5;
    let separator = char_index(controls, "·").unwrap() as i64;
    let next_arrow = char_index(controls, "↓").unwrap() as i64;
    let next_label = last_char_index(controls, "Enter").unwrap() as i64 + 2;
    assert_eq!(
        component.get_navigation_direction_at(2, previous_arrow),
        Some(NavigationDirection::Previous)
    );
    assert_eq!(
        component.get_navigation_direction_at(2, previous_label),
        Some(NavigationDirection::Previous)
    );
    assert_eq!(component.get_navigation_direction_at(2, separator), None);
    assert_eq!(
        component.get_navigation_direction_at(2, next_arrow),
        Some(NavigationDirection::Next)
    );
    assert_eq!(
        component.get_navigation_direction_at(2, next_label),
        Some(NavigationDirection::Next)
    );

    component.handle_input("n");
    component.set_result(0, 2);
    let populated_render = component.render(48);
    let populated: Vec<String> = populated_render
        .iter()
        .map(|line| strip_terminal_sequences(line).to_string())
        .collect();
    assert!(populated[1].contains('n'));
    assert!(populated[1].contains("1/2"));
    assert!(populated_render[1].contains("\x1b[2m 1/2 \x1b[22m"));
    assert!(
        !populated
            .iter()
            .any(|line| line.contains("Find in transcript"))
    );
}

#[test]
fn navigates_transcript_search_with_hoverable_arrow_buttons_and_toggles_it_with_its_shortcut() {
    let mut h = AltHarness::with(
        120.0,
        6.0,
        AltScreenOptions {
            search_navigation_button_style: Some(Rc::new(|text, hovered| {
                format!(
                    "{}{text}\x1b[49m",
                    if hovered { "\x1b[45m" } else { "\x1b[44m" }
                )
            })),
            ..Default::default()
        },
    );
    h.tui
        .add_child(text("needle one\nmiddle\nneedle two\nend").1);
    h.start();

    h.send_input(CTRL_SHIFT_F);
    h.send_input("needle");
    h.wait_for_render();
    assert!(h.viewport_contains("1/2"));
    assert!(h.viewport_contains("↑ Shift+Enter · ↓ Enter"));

    let viewport = h.viewport();
    let arrow_row = viewport
        .iter()
        .position(|line| line.contains('↑') && line.contains('↓'))
        .unwrap();
    let arrow_column = last_char_index(&viewport[arrow_row], "Enter").unwrap();
    let hover_count = h.log_len();
    h.send_input(&format!("\x1b[<35;{};{}M", arrow_column + 1, arrow_row + 1));
    h.wait_for_render();
    assert!(
        h.writes_since(hover_count)
            .iter()
            .any(|data| data.contains("\x1b[45m↓ Enter\x1b[49m"))
    );
    h.send_input(&format!("\x1b[<0;{};{}M", arrow_column + 1, arrow_row + 1));
    h.wait_for_render();
    assert!(h.viewport_contains("2/2"));
    assert!(h.viewport_contains("↑ Shift+Enter · ↓ Enter"));

    let viewport = h.viewport();
    let arrow_row = viewport
        .iter()
        .position(|line| line.contains('↑') && line.contains('↓'))
        .unwrap();
    let arrow_column = char_index(&viewport[arrow_row], "Shift+Enter").unwrap() + 3;
    h.send_input(&format!("\x1b[<0;{};{}M", arrow_column + 1, arrow_row + 1));
    h.wait_for_render();
    assert!(h.viewport_contains("1/2"));
    assert!(h.viewport_contains("↑ Shift+Enter · ↓ Enter"));

    h.send_input(CTRL_SHIFT_F);
    h.wait_for_render();
    assert!(!h.viewport_contains("↑ Shift+Enter · ↓ Enter"));
    h.tui.stop();
}

#[test]
fn does_not_treat_transcript_box_drawing_as_search_navigation_buttons() {
    let mut h = AltHarness::new(80.0, 10.0);
    let document = [
        "needle one",
        "middle",
        "needle two",
        "filler",
        "┌────────────────────────────────────────┐",
        "│ box                                    │",
        "└────────────────────────────────────────┘",
        "end",
    ]
    .join("\n");
    h.tui.add_child(text(&document).1);
    h.start();

    h.send_input(CTRL_SHIFT_F);
    h.send_input("needle");
    h.wait_for_render();
    assert!(h.viewport_contains("1/2"));
    assert!(!h.viewport_contains("2/2"));

    let box_bottom_row = h
        .viewport()
        .iter()
        .position(|line| line.starts_with('└'))
        .unwrap();
    h.send_input(&format!("\x1b[<0;24;{}M", box_bottom_row + 1));
    h.wait_for_render();

    assert!(h.viewport_contains("1/2"));
    assert!(!h.viewport_contains("2/2"));
    h.tui.stop();
}

#[test]
fn uses_configured_styles_for_current_and_non_current_search_matches() {
    let mut h = AltHarness::with(
        60.0,
        4.0,
        AltScreenOptions {
            search_match_style: Some(Rc::new(|text| format!("\x1b[41m{text}\x1b[49m"))),
            search_current_match_style: Some(Rc::new(|text| format!("\x1b[42m{text}\x1b[49m"))),
            ..Default::default()
        },
    );
    h.tui
        .add_child(text("needle first\nmiddle\nneedle second\nend").1);
    h.start();

    h.send_input(CTRL_SHIFT_F);
    h.send_input("needle");
    h.wait_for_render();

    let writes = h.writes_since(0);
    assert!(
        writes
            .iter()
            .any(|data| data.contains("\x1b[42mneedle\x1b[49m"))
    );
    assert!(
        writes
            .iter()
            .any(|data| data.contains("\x1b[41mneedle\x1b[49m"))
    );
    h.tui.stop();
}

#[test]
fn keeps_search_matches_current_across_view_only_scroll_frames_and_content_changes() {
    let mut h = AltHarness::new(60.0, 8.0);
    let mut lines: Vec<String> = (0..12)
        .map(|index| {
            if index == 4 {
                "line 5 needle one".to_string()
            } else {
                format!("line {}", index + 1)
            }
        })
        .collect();
    let (transcript_text, content) = text(&lines.join("\n"));
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, true, true));
    h.tui.set_layout_root(Some(transcript_ref));
    h.start();

    h.send_input(CTRL_SHIFT_F);
    h.send_input("needle");
    h.wait_for_render();
    assert!(h.viewport_contains("1/1"));

    for _ in 0..3 {
        h.send_input("\x1b[<65;1;4M");
    }
    h.wait_for_render();
    assert!(transcript.borrow().scroll_top() > 0);

    lines[10] = "line 11 needle two".to_string();
    transcript_text.borrow_mut().set_text(&lines.join("\n"));
    h.tui.request_render(false);
    h.wait_for_render();
    assert!(h.viewport_contains("1/2"));

    h.send_input(CTRL_SHIFT_G);
    h.wait_for_render();
    assert!(h.viewport_contains("2/2"));
    assert!(h.viewport_contains("line 11 needle two"));
    h.tui.stop();
}

#[test]
fn searches_the_transcript_with_ctrl_shift_f_and_restores_editor_focus_on_close() {
    let mut h = AltHarness::new(60.0, 8.0);
    let document = (0..12)
        .map(|index| match index {
            4 => "line 5 needle one".to_string(),
            9 => "line 10 needle two".to_string(),
            _ => format!("line {}", index + 1),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (_, content) = text(&document);
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, true, true));
    let editor = TestComponent::input_recorder();
    editor.borrow_mut().set_lines(vec!["editor".to_string()]);
    h.tui.set_layout_root(Some(dock_layout(
        transcript_ref,
        comp(&editor),
        StackBasis::Fixed(1),
        Some(0),
    )));
    h.tui.set_focus(Some(comp(&editor)));
    h.start();

    h.send_input(CTRL_SHIFT_F);
    h.send_input("needle");
    h.wait_for_render();
    assert!(!transcript.borrow().is_following_end());
    assert!(h.viewport_contains("2/2"));
    assert!(h.viewport_contains("↑ Shift+Enter · ↓ Enter"));
    assert!(h.viewport_contains("line 10 needle two"));
    assert!(editor.borrow().inputs.is_empty());
    assert!(
        h.writes_since(0)
            .iter()
            .any(|data| data.contains("\x1b[1;7mneedle\x1b[22;27m"))
    );

    for _ in 0..6 {
        h.send_input("\x1b[<64;1;4M");
    }
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), 0);
    assert!(
        h.viewport()
            .iter()
            .any(|line| line.contains("needle") && line.contains("2/2"))
    );

    h.send_input("\x07");
    h.wait_for_render();
    assert!(h.viewport_contains("1/2"));
    assert!(h.viewport_contains("line 5 needle one"));

    h.send_input(CTRL_SHIFT_G);
    h.wait_for_render();
    assert!(h.viewport_contains("2/2"));
    assert!(h.viewport_contains("line 10 needle two"));

    h.send_input("\x1b");
    h.send_input("x");
    h.wait_for_render();
    assert!(!h.viewport_contains("↑ Shift+Enter · ↓ Enter"));
    assert_eq!(editor.borrow().inputs, vec!["x".to_string()]);
    h.tui.stop();
}
