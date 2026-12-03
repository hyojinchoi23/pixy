use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::tui::{
    Container, OverlayHandle, OverlayOptions, OverlayUnfocusOptions, SizeValue, TuiHandle,
};

use crate::virtual_terminal::{Harness, Shared, TestComponent, comp};

fn non_capturing() -> Option<OverlayOptions> {
    Some(OverlayOptions {
        non_capturing: true,
        ..Default::default()
    })
}

fn corner(non_capturing: bool) -> Option<OverlayOptions> {
    Some(OverlayOptions {
        row: Some(SizeValue::Abs(0)),
        col: Some(SizeValue::Abs(0)),
        width: Some(SizeValue::Abs(1)),
        non_capturing,
        ..Default::default()
    })
}

fn started(columns: f64, rows: f64) -> (Harness, Shared) {
    let mut h = Harness::new(columns, rows);
    let editor = TestComponent::focusable(&["EDITOR"]);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.set_focus(Some(comp(&editor)));
    h.tui.start();
    (h, editor)
}

fn started_without_focus() -> Harness {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.start();
    h
}

fn focusable(label: &str) -> Shared {
    TestComponent::focusable(&[label])
}

fn inputs(component: &Shared) -> Vec<String> {
    component.borrow().inputs.clone()
}

fn is_focused(component: &Shared) -> bool {
    component.borrow().focused
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn switch_focus_on(component: &Shared, trigger: &'static str, handle: &TuiHandle, target: &Shared) {
    let handle = handle.clone();
    let target = comp(target);
    component.borrow_mut().on_input = Some(Box::new(move |data| {
        if data == trigger {
            handle.set_focus(Some(target.clone()));
        }
    }));
}

fn first_char(h: &Harness) -> Option<char> {
    h.viewport()[0].chars().next()
}

fn static_overlay(label: &str) -> Shared {
    TestComponent::lines(&[label])
}

#[test]
fn non_capturing_overlay_preserves_focus_on_creation() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    h.tui.show_overlay(comp(&overlay), non_capturing());
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn focus_transfers_focus_to_the_overlay() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_focus(handle);
    h.render_and_flush();
    assert!(!is_focused(&editor));
    assert!(is_focused(&overlay));
    assert!(h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn unfocus_restores_previous_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_focus(handle);
    h.tui.overlay_unfocus(handle, None);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&overlay));
    assert!(!h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn set_hidden_false_on_non_capturing_overlay_does_not_auto_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_set_hidden(handle, true);
    h.tui.overlay_set_hidden(handle, false);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn hide_when_overlay_is_not_focused_does_not_change_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_hide(handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn hide_when_focused_restores_focus_correctly() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_focus(handle);
    h.tui.overlay_hide(handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn capturing_overlay_removed_with_non_capturing_below_restores_focus_to_editor() {
    let (mut h, editor) = started(80.0, 24.0);
    let non_capturing_overlay = focusable("NC");
    let capturing = focusable("CAP");
    h.tui
        .show_overlay(comp(&non_capturing_overlay), non_capturing());
    let handle = h.tui.show_overlay(comp(&capturing), None);
    assert!(is_focused(&capturing));
    h.tui.overlay_hide(handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&non_capturing_overlay));
    h.tui.stop();
}

#[test]
fn sub_overlay_cleanup_then_hide_overlay_restores_focus_and_input_to_editor() {
    let (mut h, editor) = started(80.0, 24.0);
    let timer = focusable("TIMER");
    let controller = focusable("CTRL");
    let timer_handle = h.tui.show_overlay(comp(&timer), non_capturing());
    h.tui.show_overlay(comp(&controller), None);
    assert!(is_focused(&controller));
    assert!(!is_focused(&editor));
    h.tui.overlay_hide(timer_handle);
    h.tui.hide_overlay();
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&controller));
    assert!(!is_focused(&timer));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&controller).is_empty());
    assert!(inputs(&timer).is_empty());
    h.tui.stop();
}

#[test]
fn removed_focused_child_overlay_does_not_become_parent_overlay_fallback() {
    let (mut h, editor) = started(80.0, 24.0);
    let child = focusable("CHILD");
    let parent = focusable("PARENT");
    let child_handle = h.tui.show_overlay(comp(&child), non_capturing());
    h.tui.overlay_focus(child_handle);
    let parent_handle = h.tui.show_overlay(comp(&parent), None);
    assert!(is_focused(&parent));

    h.tui.overlay_hide(child_handle);
    h.tui.overlay_hide(parent_handle);
    h.send_input("x");
    h.render_and_flush();

    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&child).is_empty());
    assert!(inputs(&parent).is_empty());
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn microtask_deferred_sub_overlay_pattern_show_extension_custom_simulation_restores_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let timer = focusable("TIMER");
    let controller = focusable("CTRL");

    let timer_handle = h.tui.show_overlay(comp(&timer), non_capturing());
    h.tui.show_overlay(comp(&controller), None);

    h.render_and_flush();

    assert!(is_focused(&controller));
    assert!(!is_focused(&editor));

    h.tui.overlay_hide(timer_handle);
    h.tui.hide_overlay();
    h.render_and_flush();

    assert!(is_focused(&editor));
    assert!(!is_focused(&controller));
    assert!(!is_focused(&timer));

    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&controller).is_empty());
    h.tui.stop();
}

#[test]
fn handle_input_redirection_skips_non_capturing_overlays_when_focused_overlay_becomes_invisible() {
    let (mut h, _editor) = started(80.0, 24.0);
    let fallback_capturing = focusable("FALLBACK");
    let non_capturing_overlay = focusable("NC");
    let primary = focusable("PRIMARY");
    let visible = Rc::new(Cell::new(true));
    h.tui.show_overlay(comp(&fallback_capturing), None);
    h.tui
        .show_overlay(comp(&non_capturing_overlay), non_capturing());
    let flag = visible.clone();
    h.tui.show_overlay(
        comp(&primary),
        Some(OverlayOptions {
            visible: Some(Rc::new(move |_, _| flag.get())),
            ..Default::default()
        }),
    );
    assert!(is_focused(&primary));
    visible.set(false);
    h.send_input("x");
    h.render_and_flush();
    assert!(inputs(&primary).is_empty());
    assert!(inputs(&non_capturing_overlay).is_empty());
    assert_eq!(inputs(&fallback_capturing), strings(&["x"]));
    assert!(is_focused(&fallback_capturing));
    h.tui.stop();
}

#[test]
fn active_base_focus_replacement_receives_close_input_before_overlay_restore() {
    let (mut h, editor) = started(80.0, 24.0);
    let replacement = focusable("REPLACEMENT");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    switch_focus_on(&overlay, "b", &handle, &replacement);
    switch_focus_on(&replacement, "\r", &handle, &editor);
    h.tui.show_overlay(comp(&overlay), None);
    assert!(is_focused(&overlay));
    h.send_input("b");
    h.render_and_flush();
    assert!(is_focused(&replacement));

    h.send_input("\r");
    h.render_and_flush();
    assert_eq!(inputs(&replacement), strings(&["\r"]));
    assert_eq!(inputs(&overlay), strings(&["b"]));
    assert!(is_focused(&overlay));

    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&overlay), strings(&["b", "x"]));
    h.tui.stop();
}

#[test]
fn active_replacement_still_receives_input_when_it_is_another_overlay_pre_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let replacement = focusable("REPLACEMENT");
    let passive = focusable("PASSIVE");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    switch_focus_on(&overlay, "b", &handle, &replacement);
    switch_focus_on(&replacement, "\r", &handle, &editor);
    h.tui.set_focus(Some(comp(&replacement)));
    h.tui.show_overlay(comp(&passive), non_capturing());
    h.tui.set_focus(Some(comp(&editor)));
    h.tui.show_overlay(comp(&overlay), None);
    h.send_input("b");
    h.render_and_flush();
    assert!(is_focused(&replacement));

    h.send_input("1");
    h.send_input("\r");
    h.render_and_flush();
    assert_eq!(inputs(&replacement), strings(&["1", "\r"]));
    assert_eq!(inputs(&overlay), strings(&["b"]));
    assert!(is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn blocked_replacement_can_move_focus_internally_before_overlay_restore() {
    let mut h = Harness::new(80.0, 24.0);
    let base = Rc::new(RefCell::new(Container::new()));
    let editor = focusable("EDITOR");
    let first = focusable("FIRST");
    let second = focusable("SECOND");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    switch_focus_on(&overlay, "b", &handle, &first);
    switch_focus_on(&first, "n", &handle, &second);
    {
        let base = base.clone();
        let editor = editor.clone();
        let handle = handle.clone();
        second.borrow_mut().on_input = Some(Box::new(move |data| {
            if data == "\r" {
                base.borrow_mut().clear();
                base.borrow_mut().add_child(editor.clone());
                handle.set_focus(Some(editor.clone()));
            }
        }));
    }
    base.borrow_mut().add_child(comp(&editor));
    base.borrow_mut().add_child(comp(&first));
    base.borrow_mut().add_child(comp(&second));
    h.tui.add_child(base.clone());
    h.tui.set_focus(Some(comp(&editor)));
    h.tui.start();
    h.tui.show_overlay(comp(&overlay), None);
    h.send_input("b");
    h.render_and_flush();
    h.send_input("n");
    h.render_and_flush();
    h.send_input("2");
    h.send_input("\r");
    h.render_and_flush();

    assert_eq!(inputs(&overlay), strings(&["b"]));
    assert_eq!(inputs(&first), strings(&["n"]));
    assert_eq!(inputs(&second), strings(&["2", "\r"]));
    assert!(is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn removed_replacement_restores_overlay_even_when_overlay_pre_focus_differs_from_next_focus() {
    let mut h = Harness::new(80.0, 24.0);
    let base = Rc::new(RefCell::new(Container::new()));
    let editor = focusable("EDITOR");
    let palette = focusable("PALETTE");
    let replacement = focusable("REPLACEMENT");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    switch_focus_on(&overlay, "b", &handle, &replacement);
    {
        let base = base.clone();
        let editor = editor.clone();
        let handle = handle.clone();
        replacement.borrow_mut().on_input = Some(Box::new(move |data| {
            if data == "\r" {
                base.borrow_mut().clear();
                base.borrow_mut().add_child(editor.clone());
                handle.set_focus(Some(editor.clone()));
            }
        }));
    }
    base.borrow_mut().add_child(comp(&editor));
    base.borrow_mut().add_child(comp(&palette));
    base.borrow_mut().add_child(comp(&replacement));
    h.tui.add_child(base.clone());
    h.tui.set_focus(Some(comp(&palette)));
    h.tui.start();
    h.tui.show_overlay(comp(&overlay), None);
    h.send_input("b");
    h.render_and_flush();
    h.send_input("\r");
    h.send_input("x");
    h.render_and_flush();

    assert_eq!(inputs(&overlay), strings(&["b", "x"]));
    assert_eq!(inputs(&replacement), strings(&["\r"]));
    assert!(inputs(&editor).is_empty());
    assert!(is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn unfocus_target_releases_a_blocked_overlay_while_replacement_remains_focused() {
    let mut h = started_without_focus();
    let fallback = focusable("FALLBACK");
    let target = focusable("TARGET");
    let replacement = focusable("REPLACEMENT");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    switch_focus_on(&replacement, "\r", &handle, &fallback);

    let overlay_handle = h.tui.show_overlay(comp(&overlay), None);
    {
        let handle = handle.clone();
        let replacement = comp(&replacement);
        let target = comp(&target);
        overlay.borrow_mut().on_input = Some(Box::new(move |data| {
            if data == "b" {
                handle.set_focus(Some(replacement.clone()));
                handle.push(pixy_tui::tui::TuiCommand::OverlayUnfocus(
                    overlay_handle,
                    Some(OverlayUnfocusOptions {
                        target: Some(target.clone()),
                    }),
                ));
            }
        }));
    }

    h.send_input("b");
    h.render_and_flush();
    assert!(is_focused(&replacement));
    h.send_input("\r");
    h.send_input("x");
    h.render_and_flush();

    assert_eq!(inputs(&overlay), strings(&["b"]));
    assert_eq!(inputs(&replacement), strings(&["\r"]));
    assert!(inputs(&fallback).is_empty());
    assert_eq!(inputs(&target), strings(&["x"]));
    h.tui.stop();
}

#[test]
fn handle_input_restores_focus_to_a_visible_focused_overlay_after_base_focus_steal() {
    let (mut h, editor) = started(80.0, 24.0);
    let replacement = focusable("REPLACEMENT");
    let overlay = focusable("OVERLAY");
    h.tui.show_overlay(comp(&overlay), None);
    assert!(is_focused(&overlay));
    h.tui.set_focus(Some(comp(&replacement)));
    h.tui.set_focus(Some(comp(&editor)));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&overlay), strings(&["x"]));
    assert!(inputs(&editor).is_empty());
    assert!(is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn handle_input_restores_focus_to_explicitly_focused_raw_sub_overlay_after_base_focus_steal() {
    let (mut h, editor) = started(80.0, 24.0);
    let controller = focusable("CONTROLLER");
    let sub_overlay = focusable("SUB");
    h.tui.show_overlay(comp(&controller), None);
    let sub_handle = h.tui.show_overlay(comp(&sub_overlay), non_capturing());
    h.tui.overlay_focus(sub_handle);
    h.tui.set_focus(Some(comp(&editor)));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&sub_overlay), strings(&["x"]));
    assert!(inputs(&controller).is_empty());
    assert!(inputs(&editor).is_empty());
    h.tui.stop();
}

#[test]
fn passive_non_capturing_overlay_does_not_regain_input_after_base_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let passive = focusable("PASSIVE");
    h.tui.show_overlay(comp(&passive), non_capturing());
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&passive).is_empty());
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn explicitly_focused_non_capturing_overlay_regains_input_after_base_focus_steal() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("NC");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_focus(handle);
    h.tui.set_focus(Some(comp(&editor)));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&overlay), strings(&["x"]));
    assert!(inputs(&editor).is_empty());
    h.tui.stop();
}

#[test]
fn unfocus_prevents_visible_overlay_from_regaining_input() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), None);
    h.tui.overlay_unfocus(handle, None);
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&overlay).is_empty());
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn set_focus_null_explicitly_clears_visible_overlay_restore() {
    let mut h = started_without_focus();
    let overlay = focusable("OVERLAY");
    h.tui.show_overlay(comp(&overlay), None);
    h.tui.set_focus(None);
    h.send_input("x");
    h.render_and_flush();
    assert!(inputs(&overlay).is_empty());
    assert!(!is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn blocked_replacement_set_focus_null_resumes_the_visible_overlay() {
    let mut h = started_without_focus();
    let replacement = focusable("REPLACEMENT");
    let overlay = focusable("OVERLAY");
    let handle = h.tui.handle();
    {
        let handle = handle.clone();
        replacement.borrow_mut().on_input = Some(Box::new(move |data| {
            if data == "\r" {
                handle.set_focus(None);
            }
        }));
    }
    switch_focus_on(&overlay, "b", &handle, &replacement);
    h.tui.show_overlay(comp(&overlay), None);
    h.send_input("b");
    h.render_and_flush();
    h.send_input("\r");
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&replacement), strings(&["\r"]));
    assert_eq!(inputs(&overlay), strings(&["b", "x"]));
    assert!(is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn temporarily_invisible_focused_overlay_falls_back_without_losing_restore_eligibility() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let visible = Rc::new(Cell::new(true));
    let flag = visible.clone();
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            visible: Some(Rc::new(move |_, _| flag.get())),
            ..Default::default()
        }),
    );
    h.tui.set_focus(Some(comp(&editor)));
    visible.set(false);
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&overlay).is_empty());
    visible.set(true);
    h.send_input("y");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert_eq!(inputs(&overlay), strings(&["y"]));
    h.tui.stop();
}

#[test]
fn temporarily_invisible_focused_overlay_with_null_pre_focus_restores_when_visible_again() {
    let mut h = started_without_focus();
    let overlay = focusable("OVERLAY");
    let visible = Rc::new(Cell::new(true));
    let flag = visible.clone();
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            visible: Some(Rc::new(move |_, _| flag.get())),
            ..Default::default()
        }),
    );
    visible.set(false);
    h.send_input("x");
    h.render_and_flush();
    assert!(inputs(&overlay).is_empty());
    visible.set(true);
    h.send_input("y");
    h.render_and_flush();
    assert_eq!(inputs(&overlay), strings(&["y"]));
    h.tui.stop();
}

#[test]
fn cyclic_overlay_pre_focus_ancestry_does_not_hang_focus_changes() {
    let mut h = Harness::new(80.0, 24.0);
    let editor = focusable("EDITOR");
    let overlay = focusable("OVERLAY");
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.set_focus(Some(comp(&overlay)));
    h.tui.start();
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_focus(handle);
    h.tui.set_focus(Some(comp(&editor)));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&editor), strings(&["x"]));
    assert!(inputs(&overlay).is_empty());
    h.tui.stop();
}

#[test]
fn handle_input_restores_the_focus_order_top_overlay_after_base_focus_steal() {
    let (mut h, editor) = started(80.0, 24.0);
    let lower = focusable("LOWER");
    let upper = focusable("UPPER");
    let lower_handle = h.tui.show_overlay(comp(&lower), None);
    h.tui.show_overlay(comp(&upper), None);
    h.tui.overlay_focus(lower_handle);
    h.tui.set_focus(Some(comp(&editor)));
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&lower), strings(&["x"]));
    assert!(inputs(&upper).is_empty());
    assert!(inputs(&editor).is_empty());
    h.tui.stop();
}

#[test]
fn hide_overlay_does_not_reassign_focus_when_topmost_overlay_is_non_capturing() {
    let (mut h, _editor) = started(80.0, 24.0);
    let capturing = focusable("CAP");
    let non_capturing_overlay = focusable("NC");
    h.tui.show_overlay(comp(&capturing), None);
    h.tui
        .show_overlay(comp(&non_capturing_overlay), non_capturing());
    assert!(is_focused(&capturing));
    h.tui.hide_overlay();
    h.render_and_flush();
    assert!(is_focused(&capturing));
    h.tui.stop();
}

#[test]
fn multiple_capturing_and_non_capturing_overlays_restore_focus_through_removals() {
    let (mut h, editor) = started(80.0, 24.0);
    let c1 = focusable("C1");
    let n1 = focusable("N1");
    let c2 = focusable("C2");
    let n2 = focusable("N2");
    let c1_handle = h.tui.show_overlay(comp(&c1), None);
    h.tui.show_overlay(comp(&n1), non_capturing());
    let c2_handle = h.tui.show_overlay(comp(&c2), None);
    h.tui.show_overlay(comp(&n2), non_capturing());
    assert!(is_focused(&c2));
    h.tui.overlay_hide(c2_handle);
    h.render_and_flush();
    assert!(is_focused(&c1));
    h.tui.overlay_hide(c1_handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn capturing_overlay_unfocus_on_topmost_capturing_overlay_falls_back_to_pre_focus() {
    let (mut h, editor) = started(80.0, 24.0);
    let capturing = focusable("CAP");
    let handle = h.tui.show_overlay(comp(&capturing), None);
    assert!(is_focused(&capturing));
    h.tui.overlay_unfocus(handle, None);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&capturing));
    h.tui.stop();
}

#[test]
fn focus_on_hidden_overlay_is_a_no_op() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_set_hidden(handle, true);
    h.tui.overlay_focus(handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn focus_after_hide_is_a_no_op() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_hide(handle);
    h.tui.overlay_focus(handle);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn unfocus_when_overlay_does_not_have_focus_is_a_no_op() {
    let (mut h, editor) = started(80.0, 24.0);
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), non_capturing());
    h.tui.overlay_unfocus(handle, None);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&overlay));
    h.tui.stop();
}

#[test]
fn unfocus_with_null_pre_focus_clears_focus_and_does_not_route_input_back_to_overlay() {
    let mut h = started_without_focus();
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), None);
    assert!(is_focused(&overlay));
    h.tui.overlay_unfocus(handle, None);
    assert!(!is_focused(&overlay));
    h.send_input("x");
    h.render_and_flush();
    assert!(inputs(&overlay).is_empty());
    assert!(!h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn toggle_focus_between_non_capturing_overlays_then_unfocus_returns_to_editor() {
    let (mut h, editor) = started(80.0, 24.0);
    let a = focusable("A");
    let b = focusable("B");
    let a_handle = h.tui.show_overlay(comp(&a), non_capturing());
    let b_handle = h.tui.show_overlay(comp(&b), non_capturing());
    h.tui.overlay_focus(a_handle);
    h.tui.overlay_focus(b_handle);
    h.tui.overlay_focus(a_handle);
    h.tui.overlay_unfocus(a_handle, None);
    h.render_and_flush();
    assert!(is_focused(&editor));
    assert!(!is_focused(&a));
    assert!(!is_focused(&b));
    h.tui.stop();
}

#[test]
fn explicit_unfocus_target_supports_cycling_between_three_overlays_and_editor() {
    let (mut h, editor) = started(80.0, 24.0);
    let a = focusable("A");
    let b = focusable("B");
    let c = focusable("C");
    let a_handle = h.tui.show_overlay(comp(&a), None);
    let b_handle = h.tui.show_overlay(comp(&b), None);
    let c_handle = h.tui.show_overlay(comp(&c), None);
    let to_editor = || {
        Some(OverlayUnfocusOptions {
            target: Some(comp(&editor)),
        })
    };

    h.tui.overlay_focus(a_handle);
    h.send_input("a");
    h.render_and_flush();
    h.tui.overlay_focus(b_handle);
    h.send_input("b");
    h.render_and_flush();
    h.tui.overlay_focus(c_handle);
    h.send_input("c");
    h.render_and_flush();
    h.tui.overlay_unfocus(c_handle, to_editor());
    h.send_input("e");
    h.render_and_flush();
    h.tui.overlay_focus(a_handle);
    h.send_input("A");
    h.render_and_flush();
    h.tui.overlay_unfocus(a_handle, to_editor());
    h.send_input("E");
    h.render_and_flush();

    assert_eq!(inputs(&a), strings(&["a", "A"]));
    assert_eq!(inputs(&b), strings(&["b"]));
    assert_eq!(inputs(&c), strings(&["c"]));
    assert_eq!(inputs(&editor), strings(&["e", "E"]));
    assert!(is_focused(&editor));
    h.tui.stop();
}

#[test]
fn explicit_null_unfocus_target_clears_focus_without_restoring_overlays() {
    let mut h = started_without_focus();
    let overlay = focusable("OVERLAY");
    let handle = h.tui.show_overlay(comp(&overlay), None);
    h.tui
        .overlay_unfocus(handle, Some(OverlayUnfocusOptions { target: None }));
    h.send_input("x");
    h.render_and_flush();
    assert!(inputs(&overlay).is_empty());
    assert!(!h.tui.overlay_is_focused(handle));
    h.tui.stop();
}

#[test]
fn hiding_focused_overlay_falls_back_to_next_visual_frontmost_overlay() {
    let (mut h, _editor) = started(80.0, 24.0);
    let a = focusable("A");
    let b = focusable("B");
    let c = focusable("C");
    let a_handle = h.tui.show_overlay(comp(&a), None);
    let b_handle: OverlayHandle = h.tui.show_overlay(comp(&b), None);
    h.tui.show_overlay(comp(&c), None);
    h.tui.overlay_focus(a_handle);
    h.tui.overlay_focus(b_handle);
    h.tui.overlay_set_hidden(b_handle, true);
    h.send_input("x");
    h.render_and_flush();
    assert_eq!(inputs(&a), strings(&["x"]));
    assert!(inputs(&c).is_empty());
    assert!(is_focused(&a));
    h.tui.stop();
}

#[test]
fn focus_on_already_focused_overlay_bumps_visual_order() {
    let (mut h, _editor) = started(20.0, 6.0);
    let a_handle = h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    h.tui.show_overlay(comp(&static_overlay("B")), corner(true));
    h.tui.overlay_focus(a_handle);
    h.tui.show_overlay(comp(&static_overlay("C")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('C'));
    h.tui.overlay_focus(a_handle);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('A'));
    assert!(h.tui.overlay_is_focused(a_handle));
    h.tui.stop();
}

#[test]
fn default_rendering_order_for_overlapping_overlays_follows_creation_order() {
    let mut h = Harness::new(20.0, 6.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.start();
    h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    h.tui.show_overlay(comp(&static_overlay("B")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.stop();
}

#[test]
fn focus_on_lower_overlay_renders_it_on_top() {
    let mut h = Harness::new(20.0, 6.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.start();
    let lower = h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    h.tui.show_overlay(comp(&static_overlay("B")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.overlay_focus(lower);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('A'));
    h.tui.stop();
}

#[test]
fn focusing_middle_overlay_places_it_on_top_while_preserving_others_relative_order() {
    let mut h = Harness::new(20.0, 6.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.start();
    h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    let middle = h.tui.show_overlay(comp(&static_overlay("B")), corner(true));
    let top = h.tui.show_overlay(comp(&static_overlay("C")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('C'));
    h.tui.overlay_focus(middle);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.overlay_hide(middle);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('C'));
    h.tui.overlay_hide(top);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('A'));
    h.tui.stop();
}

#[test]
fn capturing_overlay_hidden_and_shown_again_renders_on_top_after_unhide() {
    let mut h = Harness::new(20.0, 6.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.start();
    h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    let capturing = h
        .tui
        .show_overlay(comp(&static_overlay("B")), corner(false));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.overlay_set_hidden(capturing, true);
    h.tui.show_overlay(comp(&static_overlay("C")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('C'));
    h.tui.overlay_set_hidden(capturing, false);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.stop();
}

#[test]
fn unfocus_does_not_change_visual_order_until_another_overlay_is_focused() {
    let (mut h, _editor) = started(20.0, 6.0);
    let a = h.tui.show_overlay(comp(&static_overlay("A")), corner(true));
    let b = h.tui.show_overlay(comp(&static_overlay("B")), corner(true));
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.overlay_focus(a);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('A'));
    h.tui.overlay_unfocus(a, None);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('A'));
    h.tui.overlay_focus(b);
    h.render_and_flush();
    assert_eq!(first_char(&h), Some('B'));
    h.tui.stop();
}
