use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::components::h_stack::HStack;
use pixy_tui::components::scroll_view::{ScrollView, ScrollViewFollow, ScrollViewOptions};
use pixy_tui::components::stack::{StackChild, StackEntry, StackEntryOptions, StackOptions};
use pixy_tui::components::text::{StyleFn, Text};
use pixy_tui::components::v_stack::VStack;
use pixy_tui::layout::{LayoutFrame, render_layout_frame};
use pixy_tui::layout_node::{RenderCallback, ScrollbarMode, StackAlign, StackBasis};
use pixy_tui::terminal_image::{
    KittyEncodeOptions, KittyImageMetadata, TerminalImages, encode_kitty,
};
use pixy_tui::tui::ComponentRef;
use pixy_tui::utils::strip_terminal_sequences;

use crate::components_support::{shared, visible_lines};
use crate::virtual_terminal::from_fn;

fn no_render() -> RenderCallback {
    Rc::new(|| {})
}

fn frame_of(root: &ComponentRef, width: i64, height: i64) -> LayoutFrame {
    render_layout_frame(
        &TerminalImages::new(),
        root,
        width,
        height,
        no_render(),
        None,
    )
}

fn plain(content: &str) -> ComponentRef {
    shared(Text::new(content, 0, 0, None)).1
}

fn entry(component: ComponentRef, options: StackEntryOptions) -> StackChild {
    StackChild::Entry(StackEntry { component, options })
}

fn sized(basis: Option<StackBasis>, grow: Option<i64>, shrink: Option<i64>) -> StackEntryOptions {
    StackEntryOptions {
        basis,
        grow,
        shrink,
        ..StackEntryOptions::default()
    }
}

fn vstack(children: Vec<StackChild>, options: StackOptions) -> ComponentRef {
    shared(VStack::new(children, options)).1
}

fn child_heights(frame: &LayoutFrame) -> Vec<i64> {
    frame
        .root
        .children
        .iter()
        .map(|child| child.rect.height)
        .collect()
}

fn scroll(
    content: ComponentRef,
    options: ScrollViewOptions,
) -> (Rc<RefCell<ScrollView>>, ComponentRef) {
    shared(ScrollView::new(content, options))
}

fn strings(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| (*line).to_string()).collect()
}

fn stripped(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| strip_terminal_sequences(line).into_owned())
        .collect()
}

fn has_scrollbar_glyph(lines: &[String]) -> bool {
    stripped(lines)
        .iter()
        .any(|line| line.contains('│') || line.contains('┃'))
}

fn last_index_of(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    haystack
        .match_indices(needle)
        .map(|(index, _)| index)
        .filter(|index| *index <= from)
        .last()
}

#[test]
fn allocates_vertical_grow_space_deterministically() {
    let root = vstack(
        vec![
            entry(
                plain("top"),
                sized(Some(StackBasis::Fixed(1)), None, Some(0)),
            ),
            entry(
                plain("body"),
                sized(Some(StackBasis::Fixed(0)), Some(1), None),
            ),
        ],
        StackOptions::default(),
    );
    let frame = frame_of(&root, 10, 4);

    assert_eq!(child_heights(&frame), vec![1, 3]);
    assert_eq!(visible_lines(&frame.lines), vec!["top", "body", "", ""]);
}

#[test]
fn reuses_earlier_frame_output_without_accumulating_widths() {
    let widths = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&widths);
    let component = from_fn(move |width| {
        recorded.borrow_mut().push(width);
        vec!["line".to_string()]
    });
    let images = TerminalImages::new();
    let first = render_layout_frame(&images, &component, 10, 2, no_render(), None);
    let reused = render_layout_frame(
        &images,
        &component,
        10,
        2,
        no_render(),
        Some(&first.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10]);

    let narrower = render_layout_frame(
        &images,
        &component,
        8,
        2,
        no_render(),
        Some(&reused.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10, 8]);
    assert_eq!(narrower.render_cache.widths(&component), vec![8]);

    render_layout_frame(
        &images,
        &component,
        10,
        2,
        no_render(),
        Some(&narrower.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10, 8, 10]);
}

#[test]
fn does_not_render_fixed_basis_scroll_content_during_stack_measurement() {
    let render_count = Rc::new(Cell::new(0));
    let counter = Rc::clone(&render_count);
    let content = from_fn(move |_| {
        counter.set(counter.get() + 1);
        strings(&["one", "two", "three"])
    });
    let (_, transcript) = scroll(content, ScrollViewOptions::default());
    let root = vstack(
        vec![
            entry(transcript, sized(Some(StackBasis::Fixed(0)), Some(1), None)),
            entry(plain("dock"), sized(Some(StackBasis::Auto), None, None)),
        ],
        StackOptions::default(),
    );
    frame_of(&root, 10, 3);
    assert_eq!(render_count.get(), 1);
}

#[test]
fn paints_only_clipped_rows_from_very_large_scroll_content() {
    let line_count = 1_000_000;
    let lines = Rc::new({
        let mut lines = vec![String::new(); line_count];
        lines[line_count - 4] = "before".to_string();
        lines[line_count - 3] = "visible 1".to_string();
        lines[line_count - 2] = "visible 2".to_string();
        lines[line_count - 1] = "visible 3".to_string();
        lines
    });
    let content = from_fn({
        let lines = Rc::clone(&lines);
        move |_| lines.as_ref().clone()
    });
    let (_, transcript) = scroll(
        content,
        ScrollViewOptions {
            follow: Some(ScrollViewFollow::End),
            ..ScrollViewOptions::default()
        },
    );

    let frame = frame_of(&transcript, 10, 3);
    assert_eq!(
        visible_lines(&frame.lines),
        vec!["visible 1", "visible 2", "visible 3"]
    );
}

#[test]
fn shrinks_entries_to_their_minimum_sizes() {
    let root = vstack(
        vec![
            entry(
                plain("a1\na2\na3"),
                StackEntryOptions {
                    shrink: Some(1),
                    min_size: Some(1),
                    ..StackEntryOptions::default()
                },
            ),
            entry(plain("b1\nb2\nb3"), sized(None, None, Some(0))),
        ],
        StackOptions::default(),
    );
    let frame = frame_of(&root, 10, 4);

    assert_eq!(child_heights(&frame), vec![1, 3]);
    assert_eq!(visible_lines(&frame.lines), vec!["a1", "b1", "b2", "b3"]);
}

#[test]
fn includes_nested_minimum_sizes_in_intrinsic_stack_measurement() {
    let min = |min_size: i64| StackEntryOptions {
        min_size: Some(min_size),
        ..StackEntryOptions::default()
    };
    let dock = vstack(
        vec![
            StackChild::Component(plain("top1\ntop2\ntop3")),
            entry(plain("selector"), min(3)),
            StackChild::Component(plain("below")),
            entry(plain("footer"), min(1)),
        ],
        StackOptions::default(),
    );
    let root = vstack(
        vec![
            entry(
                plain("body"),
                StackEntryOptions {
                    basis: Some(StackBasis::Fixed(0)),
                    grow: Some(1),
                    min_size: Some(1),
                    ..StackEntryOptions::default()
                },
            ),
            entry(
                dock,
                StackEntryOptions {
                    basis: Some(StackBasis::Auto),
                    min_size: Some(1),
                    ..StackEntryOptions::default()
                },
            ),
        ],
        StackOptions::default(),
    );
    let frame = frame_of(&root, 10, 9);

    assert_eq!(
        visible_lines(&frame.lines),
        vec![
            "body", "top1", "top2", "top3", "selector", "", "", "below", "footer"
        ]
    );
}

#[test]
fn omits_gaps_around_invisible_entries() {
    let stack = vstack(
        vec![
            StackChild::Component(plain("one")),
            entry(
                plain("hidden"),
                StackEntryOptions {
                    visible: Some(Rc::new(|_| false)),
                    ..StackEntryOptions::default()
                },
            ),
            StackChild::Component(plain("two")),
        ],
        StackOptions {
            gap: Some(1),
            align: None,
        },
    );
    let lines = stack.borrow_mut().render(10);
    assert_eq!(
        lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
        vec!["one", "", "two"]
    );
}

#[test]
fn crops_kitty_images_at_a_scroll_views_lower_boundary() {
    let image_id = 124;
    let image_line = encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(3.0),
            image_id: Some(image_id),
            move_cursor: Some(false),
        },
    );
    let mut images = TerminalImages::new();
    images.register_kitty_image_metadata(KittyImageMetadata {
        image_id,
        columns: 2.0,
        rows: 3.0,
        width_px: 100.0,
        height_px: 100.0,
    });
    let content = from_fn(move |_| {
        vec![
            "one".to_string(),
            "two".to_string(),
            image_line.clone(),
            String::new(),
            String::new(),
        ]
    });
    let (_, transcript) = scroll(content, ScrollViewOptions::default());
    let root = vstack(
        vec![
            entry(transcript, sized(Some(StackBasis::Fixed(0)), Some(1), None)),
            StackChild::Component(plain("dock")),
        ],
        StackOptions::default(),
    );
    let frame = render_layout_frame(&images, &root, 20, 4, no_render(), None);

    assert!(frame.lines[2].contains("y=0,h=34,r=1"));
}

#[test]
fn composes_horizontal_children_at_allocated_widths() {
    let root = shared(HStack::new(
        vec![
            entry(
                plain("left"),
                sized(Some(StackBasis::Fixed(6)), None, Some(0)),
            ),
            entry(
                plain("right"),
                sized(Some(StackBasis::Fixed(6)), None, Some(0)),
            ),
        ],
        StackOptions::default(),
    ))
    .1;
    let frame = frame_of(&root, 12, 1);
    assert_eq!(visible_lines(&frame.lines), vec!["left  right"]);
}

#[test]
fn does_not_paint_zero_width_horizontal_children() {
    let root = shared(HStack::new(
        vec![
            entry(
                plain("hidden"),
                sized(Some(StackBasis::Fixed(0)), None, Some(0)),
            ),
            entry(
                plain("shown"),
                sized(Some(StackBasis::Fixed(0)), Some(1), None),
            ),
        ],
        StackOptions::default(),
    ))
    .1;
    let frame = frame_of(&root, 5, 1);
    assert_eq!(visible_lines(&frame.lines), vec!["shown"]);
}

#[test]
fn tracks_follow_end_state_and_returns_unused_scroll_delta() {
    let (view, root) = scroll(
        plain("1\n2\n3\n4\n5\n6"),
        ScrollViewOptions {
            follow: Some(ScrollViewFollow::End),
            primary: Some(true),
            ..ScrollViewOptions::default()
        },
    );
    frame_of(&root, 10, 3);
    assert_eq!(view.borrow().scroll_top(), 3);
    assert!(view.borrow().is_following_end());

    assert_eq!(view.borrow().scroll_by(-2), 0);
    assert_eq!(view.borrow().scroll_top(), 1);
    assert!(!view.borrow().is_following_end());
    assert_eq!(view.borrow().scroll_by(-3), -2);
    assert_eq!(view.borrow().scroll_top(), 0);
    assert_eq!(view.borrow().scroll_by(10), 7);
    assert_eq!(view.borrow().scroll_top(), 3);
    assert!(view.borrow().is_following_end());
}

#[test]
fn renders_a_proportional_glyph_scrollbar_with_an_expanded_active_thumb() {
    let source_lines = [
        "abcd界", "abcde2", "abcde3", "abcde4", "abcde5", "abcde6", "abcde7", "abcde8",
    ];
    let joined = source_lines.join("\n");
    let content_background = "\x1b[42m";
    let track_color = "\x1b[38;5;2m";
    let thumb_color = "\x1b[38;5;1m";
    let track_style: StyleFn = Rc::new(move |text| format!("{track_color}{text}\x1b[39m"));
    let thumb_style: StyleFn = Rc::new(move |text| format!("{thumb_color}{text}\x1b[39m"));
    let background: StyleFn = Rc::new(move |text| format!("{content_background}{text}\x1b[49m"));
    let now = Rc::new(Cell::new(0.0));
    let clock = {
        let now = Rc::clone(&now);
        Rc::new(move || now.get())
    };
    let content = plain_styled(&joined, Some(background));
    let (view, root) = scroll(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_track_style: Some(Rc::clone(&track_style)),
            scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
            scrollbar_hide_delay_ms: Some(10.0),
            clock: Some(clock),
            ..ScrollViewOptions::default()
        },
    );
    let render = || frame_of(&root, 6, 4).lines;
    let flags = |lines: &[String], color: &str| -> Vec<bool> {
        lines.iter().map(|line| line.contains(color)).collect()
    };

    let mut lines = render();
    assert_eq!(stripped(&lines), source_lines[..4].to_vec());

    view.borrow().scroll_by(2);
    lines = render();
    assert_eq!(
        stripped(&lines),
        vec!["abcde│", "abcde┃", "abcde┃", "abcde│"]
    );
    assert_eq!(flags(&lines, track_color), vec![true, false, false, true]);
    assert_eq!(flags(&lines, thumb_color), vec![false, true, true, false]);

    view.borrow().set_scrollbar_active(true);
    lines = render();
    assert_eq!(
        stripped(&lines),
        vec!["abcde│", "abcde█", "abcde█", "abcde│"]
    );
    assert_eq!(flags(&lines, thumb_color), vec![false, true, true, false]);
    assert!(lines[1].rfind(content_background) < lines[1].rfind(thumb_color));

    view.borrow().set_scrollbar_active(false);
    now.set(30.0);
    view.borrow().poll(now.get());
    lines = render();
    assert_eq!(stripped(&lines), source_lines[2..6].to_vec());

    view.borrow().scroll_to_end();
    lines = render();
    assert_eq!(
        stripped(&lines),
        vec!["abcde│", "abcde│", "abcde┃", "abcde┃"]
    );

    view.borrow().scroll_to_start();
    lines = render();
    assert_eq!(stripped(&lines)[0], "abcd ┃");

    let followed_content = shared(Text::new(&joined, 0, 0, None));
    let (followed, followed_root) = scroll(
        followed_content.1.clone(),
        ScrollViewOptions {
            follow: Some(ScrollViewFollow::End),
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_track_style: Some(Rc::clone(&track_style)),
            scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
            ..ScrollViewOptions::default()
        },
    );
    frame_of(&followed_root, 6, 4);
    assert_eq!(followed.borrow().scroll_top(), 4);
    followed_content
        .0
        .borrow_mut()
        .set_text(&format!("{joined}\nabcde9"));
    let growth_frame = frame_of(&followed_root, 6, 4);
    assert_eq!(followed.borrow().scroll_top(), 5);
    assert!(!has_scrollbar_glyph(&growth_frame.lines));

    let fitting_content = shared(Text::new("1\n2", 0, 0, None)).1;
    let (automatic, automatic_root) = scroll(
        Rc::clone(&fitting_content),
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
            ..ScrollViewOptions::default()
        },
    );
    frame_of(&automatic_root, 6, 4);
    automatic.borrow().scroll_by(1);
    assert!(!has_scrollbar_glyph(&frame_of(&automatic_root, 6, 4).lines));

    let (_, always_fitting_root) = scroll(
        fitting_content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Always),
            scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
            ..ScrollViewOptions::default()
        },
    );
    let always_fitting_frame = frame_of(&always_fitting_root, 6, 4);
    assert_eq!(always_fitting_frame.root.children[0].rect.width, 5);
    assert!(
        stripped(&always_fitting_frame.lines)
            .iter()
            .all(|line| line.ends_with('┃'))
    );

    let (_, always_overflowing_root) = scroll(
        plain_styled(
            &joined,
            Some(Rc::new(move |text| {
                format!("{content_background}{text}\x1b[49m")
            })),
        ),
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Always),
            scrollbar_track_style: Some(Rc::clone(&track_style)),
            scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
            ..ScrollViewOptions::default()
        },
    );
    let always_overflowing_frame = frame_of(&always_overflowing_root, 6, 4);
    assert_eq!(always_overflowing_frame.root.children[0].rect.width, 5);
    let visible = stripped(&always_overflowing_frame.lines);
    assert_eq!(visible.iter().filter(|line| line.ends_with('┃')).count(), 2);
    assert_eq!(visible.iter().filter(|line| line.ends_with('│')).count(), 2);
    for line in &always_overflowing_frame.lines {
        let scrollbar_style_index = line
            .rfind(track_color)
            .into_iter()
            .chain(line.rfind(thumb_color))
            .max()
            .expect("scrollbar style present");
        let reset_index = last_index_of(line, "\x1b[0m\x1b]8;;\x07", scrollbar_style_index)
            .expect("reserved column reset present");
        assert!(Some(reset_index) > line.rfind(content_background));
    }

    let thumb_height_for = |content_height: usize| {
        let body = vec!["x"; content_height].join("\n");
        let (sized_view, sized_root) = scroll(
            plain(&body),
            ScrollViewOptions {
                scrollbar: Some(ScrollbarMode::Auto),
                scrollbar_thumb_style: Some(Rc::clone(&thumb_style)),
                ..ScrollViewOptions::default()
            },
        );
        frame_of(&sized_root, 6, 20);
        sized_view.borrow().scroll_by(1);
        stripped(&frame_of(&sized_root, 6, 20).lines)
            .iter()
            .filter(|line| line.ends_with('┃'))
            .count()
    };
    assert_eq!(thumb_height_for(21), 19);
    assert_eq!(thumb_height_for(40), 10);
    assert_eq!(thumb_height_for(100), 4);
    assert_eq!(thumb_height_for(400), 2);
}

fn plain_styled(content: &str, background: Option<StyleFn>) -> ComponentRef {
    shared(Text::new(content, 0, 0, background)).1
}

#[test]
fn preserves_only_the_underlying_background_beneath_overlay_scrollbar_glyphs() {
    let background = "\x1b[42m";
    let border_foreground = "\x1b[31m";
    let content = from_fn(move |width| {
        (0..8)
            .map(|_| {
                format!(
                    "{background}{}{border_foreground}│\x1b[39m\x1b[49m",
                    "x".repeat(width as usize - 1)
                )
            })
            .collect()
    });
    let identity_style: StyleFn = Rc::new(|text| text.to_string());
    let (view, root) = scroll(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_track_style: Some(Rc::clone(&identity_style)),
            scrollbar_thumb_style: Some(identity_style),
            ..ScrollViewOptions::default()
        },
    );
    frame_of(&root, 6, 4);
    view.borrow().scroll_by(1);
    let frame = frame_of(&root, 6, 4);

    assert_eq!(
        stripped(&frame.lines),
        vec!["xxxxx│", "xxxxx┃", "xxxxx┃", "xxxxx│"]
    );
    for line in &frame.lines {
        assert!(line.contains(background));
        assert!(!line.contains(border_foreground));
        assert!(line.contains(&format!("\x1b[0m\x1b]8;;\x07{background}")));
    }
}

#[test]
fn updates_reserved_scrollbar_layout_at_runtime() {
    let (view, scroll_root) = scroll(
        plain("123456"),
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Always),
            ..ScrollViewOptions::default()
        },
    );
    let render = || {
        let root = shared(HStack::new(
            vec![StackChild::Component(Rc::clone(&scroll_root))],
            StackOptions {
                gap: None,
                align: Some(StackAlign::Start),
            },
        ))
        .1;
        frame_of(&root, 6, 2)
    };
    let always = render();
    assert_eq!(visible_lines(&always.lines), vec!["12345┃", "6    ┃"]);
    assert_eq!(always.root.children[0].rect.width, 6);
    assert_eq!(always.root.children[0].children[0].rect.width, 5);

    view.borrow().set_scrollbar(ScrollbarMode::Hidden);
    assert_eq!(render().root.children[0].children[0].rect.width, 6);
    assert!(!view.borrow().is_scrollbar_visible());
}

#[test]
fn measures_nested_scroll_content_from_constrained_child_geometry() {
    let (inner, inner_root) = scroll(plain("1\n2\n3\n4\n5\n6"), ScrollViewOptions::default());
    let tail = vstack(
        vec![
            entry(inner_root, sized(Some(StackBasis::Fixed(2)), None, None)),
            StackChild::Component(plain("tail")),
        ],
        StackOptions::default(),
    );
    let (outer, outer_root) = scroll(tail, ScrollViewOptions::default());
    frame_of(&outer_root, 10, 2);

    assert_eq!(inner.borrow().viewport_height(), 2);
    assert_eq!(outer.borrow().scroll_by(10), 9);
    assert_eq!(outer.borrow().scroll_top(), 1);
}

#[test]
fn rebuilds_geometry_after_content_changes() {
    let (text, text_ref) = shared(Text::new("one", 0, 0, None));
    let root = vstack(
        vec![StackChild::Component(text_ref)],
        StackOptions::default(),
    );
    let first = frame_of(&root, 10, 4);
    text.borrow_mut().set_text("one\ntwo\nthree");
    let second = frame_of(&root, 10, 4);

    assert_eq!(
        first.root.children[0]
            .lines
            .as_ref()
            .map(|lines| lines.len()),
        Some(1)
    );
    assert_eq!(
        second.root.children[0]
            .lines
            .as_ref()
            .map(|lines| lines.len()),
        Some(3)
    );
}
