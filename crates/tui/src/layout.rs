//! Viewport layout: lays a component tree out into a grid of rows and paints one frame.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use crate::layout_node::{
    LayoutNode, LayoutViewport, RenderCallback, ScrollViewRef, StackAlign, StackBasis, StackKind,
    StackLayoutEntry,
};
use crate::terminal_image::{TerminalImages, is_image_line};
use crate::tui::{
    CURSOR_MARKER, ComponentRef, RenderedLines, cell_width, composite_tui_line,
    strip_osc133_zone_prefix,
};
use crate::utils::{
    extract_ansi_code, get_active_background_ansi, get_grapheme_cell_range, slice_by_column,
};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

#[derive(Clone)]
pub struct LayoutBox {
    pub component: ComponentRef,
    pub rect: LayoutRect,
    pub clip: LayoutRect,
    pub children: Vec<LayoutBox>,
    pub lines: Option<RenderedLines>,
    pub line_offset: usize,
    pub scroll_view: Option<ScrollViewRef>,
    pub scroll_content_lines: Option<RenderedLines>,
    pub layer: i64,
}

struct CachedComponent {
    component: ComponentRef,
    widths: BTreeMap<i64, RenderedLines>,
}

/// Component output by width, as rendered for one layout frame.
#[derive(Default)]
pub struct LayoutRenderCache {
    entries: HashMap<usize, CachedComponent>,
}

fn component_key(component: &ComponentRef) -> usize {
    Rc::as_ptr(component).cast::<()>() as usize
}

impl LayoutRenderCache {
    pub fn widths(&self, component: &ComponentRef) -> Vec<i64> {
        self.entries
            .get(&component_key(component))
            .filter(|entry| Rc::ptr_eq(&entry.component, component))
            .map(|entry| entry.widths.keys().copied().collect())
            .unwrap_or_default()
    }

    fn get(&self, component: &ComponentRef, width: i64) -> Option<RenderedLines> {
        self.entries
            .get(&component_key(component))
            .and_then(|entry| entry.widths.get(&width))
            .cloned()
    }
}

pub struct LayoutFrame {
    pub root: LayoutBox,
    pub width: i64,
    pub height: i64,
    pub lines: Vec<String>,
    pub primary_scroll_view: Option<ScrollViewRef>,
    pub render_cache: LayoutRenderCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbarGeometry {
    pub column: i64,
    pub track_top: i64,
    pub track_height: i64,
    pub thumb_top: i64,
    pub thumb_height: i64,
    pub max_scroll_top: i64,
}

struct LayoutContext<'a> {
    viewport: LayoutViewport,
    render_cache: LayoutRenderCache,
    reusable_output: Option<&'a LayoutRenderCache>,
    request_render: RenderCallback,
    primary_scroll_view: Option<ScrollViewRef>,
}

fn intersect(a: LayoutRect, b: LayoutRect) -> LayoutRect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    LayoutRect {
        x,
        y,
        width: (right - x).max(0),
        height: (bottom - y).max(0),
    }
}

fn render_cached(
    context: &mut LayoutContext,
    component: &ComponentRef,
    width: i64,
) -> RenderedLines {
    let safe_width = width.max(1);
    if let Some(lines) = context.render_cache.get(component, safe_width) {
        return lines;
    }
    let lines = context
        .reusable_output
        .and_then(|reusable| reusable.get(component, safe_width))
        .unwrap_or_else(|| component.borrow_mut().render(safe_width));
    context
        .render_cache
        .entries
        .entry(component_key(component))
        .or_insert_with(|| CachedComponent {
            component: Rc::clone(component),
            widths: BTreeMap::new(),
        })
        .widths
        .insert(safe_width, Rc::clone(&lines));
    lines
}

fn measure_height(context: &mut LayoutContext, component: &ComponentRef, width: i64) -> i64 {
    render_cached(context, component, width).len() as i64
}

fn measure_width(context: &mut LayoutContext, component: &ComponentRef, width: i64) -> i64 {
    render_cached(context, component, width)
        .iter()
        .map(|line| cell_width(line))
        .max()
        .unwrap_or(0)
}

fn translate_box(layout_box: &mut LayoutBox, delta_y: i64) {
    layout_box.rect.y += delta_y;
    for child in &mut layout_box.children {
        translate_box(child, delta_y);
    }
}

fn update_clips(layout_box: &mut LayoutBox, parent_clip: LayoutRect) {
    layout_box.clip = intersect(parent_clip, layout_box.rect);
    let clip = layout_box.clip;
    for child in &mut layout_box.children {
        update_clips(child, clip);
    }
}

pub fn visible_stack_entries(
    entries: &[StackLayoutEntry],
    viewport: LayoutViewport,
) -> Vec<StackLayoutEntry> {
    entries
        .iter()
        .filter(|entry| {
            entry
                .visible
                .as_ref()
                .is_none_or(|visible| visible(viewport))
        })
        .cloned()
        .collect()
}

fn clamp_size(size: i64, entry: &StackLayoutEntry) -> i64 {
    let min = entry.min_size.unwrap_or(0).max(0);
    let max = entry.max_size.unwrap_or(MAX_SAFE_INTEGER).max(min);
    min.max(max.min(size.max(0)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DistributeMode {
    Grow,
    Shrink,
}

fn distribute(sizes: &mut [i64], entries: &[StackLayoutEntry], amount: i64, mode: DistributeMode) {
    let mut remaining = amount;
    while remaining > 0 {
        let candidates: Vec<usize> = (0..entries.len())
            .filter(|index| {
                let entry = &entries[*index];
                match mode {
                    DistributeMode::Grow => {
                        entry.grow.unwrap_or(0) > 0
                            && sizes[*index] < entry.max_size.unwrap_or(MAX_SAFE_INTEGER)
                    }
                    DistributeMode::Shrink => {
                        entry.shrink.unwrap_or(1) > 0 && sizes[*index] > entry.min_size.unwrap_or(0)
                    }
                }
            })
            .collect();
        if candidates.is_empty() {
            return;
        }

        let weight_of = |index: usize, sizes: &[i64]| -> i64 {
            let entry = &entries[index];
            match mode {
                DistributeMode::Grow => entry.grow.unwrap_or(0),
                DistributeMode::Shrink => entry.shrink.unwrap_or(1) * sizes[index].max(1),
            }
        };
        let total_weight: i64 = candidates
            .iter()
            .map(|index| weight_of(*index, sizes))
            .sum();
        let mut distributed = 0;
        for index in candidates {
            if remaining <= 0 {
                break;
            }
            let entry = &entries[index];
            let weight = weight_of(index, sizes);
            let proposed =
                1.max(((remaining * weight) as f64 / total_weight as f64).floor() as i64);
            let capacity = match mode {
                DistributeMode::Grow => entry.max_size.unwrap_or(MAX_SAFE_INTEGER) - sizes[index],
                DistributeMode::Shrink => sizes[index] - entry.min_size.unwrap_or(0),
            };
            let delta = remaining.min(proposed).min(capacity);
            if delta <= 0 {
                continue;
            }
            match mode {
                DistributeMode::Grow => sizes[index] += delta,
                DistributeMode::Shrink => sizes[index] -= delta,
            }
            remaining -= delta;
            distributed += delta;
        }
        if distributed == 0 {
            return;
        }
    }
}

pub fn allocate_stack_sizes(
    entries: &[StackLayoutEntry],
    intrinsic_sizes: &[i64],
    available_size: Option<i64>,
    gap: i64,
) -> Vec<i64> {
    let mut sizes: Vec<i64> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let base = match entry.basis {
                None | Some(StackBasis::Auto) => intrinsic_sizes.get(index).copied().unwrap_or(0),
                Some(StackBasis::Fixed(basis)) => basis,
            };
            clamp_size(base, entry)
        })
        .collect();
    let Some(available_size) = available_size else {
        return sizes;
    };

    let content_size = (available_size - (entries.len() as i64 - 1).max(0) * gap).max(0);
    let total: i64 = sizes.iter().sum();
    if total < content_size {
        distribute(
            &mut sizes,
            entries,
            content_size - total,
            DistributeMode::Grow,
        );
    } else if total > content_size {
        distribute(
            &mut sizes,
            entries,
            total - content_size,
            DistributeMode::Shrink,
        );
    }
    sizes
}

fn layout_component(
    context: &mut LayoutContext,
    component: &ComponentRef,
    x: i64,
    y: i64,
    width: i64,
    height: Option<i64>,
    clip: LayoutRect,
) -> LayoutBox {
    let safe_width = width.max(1);
    let node = component.borrow().layout_node();
    let Some(node) = node else {
        let lines = render_cached(context, component, safe_width);
        let allocated_height = match height {
            None => lines.len() as i64,
            Some(height) => height.max(0),
        };
        let mut line_offset = 0;
        if lines.len() as i64 > allocated_height && allocated_height > 0 {
            let cursor_line = lines.iter().position(|line| line.contains(CURSOR_MARKER));
            if let Some(cursor_line) = cursor_line
                && cursor_line as i64 >= allocated_height
            {
                line_offset = (cursor_line as i64 - allocated_height + 1) as usize;
            }
        }
        let rect = LayoutRect {
            x,
            y,
            width: safe_width,
            height: allocated_height,
        };
        return LayoutBox {
            component: Rc::clone(component),
            rect,
            clip: intersect(clip, rect),
            children: Vec::new(),
            lines: Some(lines),
            line_offset,
            scroll_view: None,
            scroll_content_lines: None,
            layer: 0,
        };
    };

    match node {
        LayoutNode::Scroll(scroll) => {
            let previous_scroll_top = scroll.state.borrow().scroll_top();
            let content_width = scroll.state.borrow().content_width(safe_width);
            let mut child_box = layout_component(
                context,
                &scroll.component,
                x,
                y - previous_scroll_top,
                content_width,
                None,
                clip,
            );
            let content_height = child_box.rect.height;
            let viewport_height = match height {
                None => content_height,
                Some(height) => height.max(0),
            };
            scroll.state.borrow_mut().update_layout(
                content_height,
                viewport_height,
                Rc::clone(&context.request_render),
            );
            let scroll_top = scroll.state.borrow().scroll_top();
            translate_box(&mut child_box, previous_scroll_top - scroll_top);
            let primary = scroll.state.borrow().primary();
            if primary || context.primary_scroll_view.is_none() {
                context.primary_scroll_view = Some(Rc::clone(&scroll.state));
            }
            let rect = LayoutRect {
                x,
                y,
                width: safe_width,
                height: viewport_height,
            };
            let child_clip = intersect(clip, rect);
            update_clips(&mut child_box, child_clip);
            LayoutBox {
                component: Rc::clone(component),
                rect,
                clip: child_clip,
                children: vec![child_box],
                lines: None,
                line_offset: 0,
                scroll_view: Some(Rc::clone(&scroll.state)),
                scroll_content_lines: Some(render_cached(
                    context,
                    &scroll.component,
                    content_width,
                )),
                layer: 0,
            }
        }
        LayoutNode::Stack(node) => {
            let entries = visible_stack_entries(&node.entries, context.viewport);
            let gap_total = (entries.len() as i64 - 1).max(0) * node.gap;
            if node.kind == StackKind::VStack {
                let intrinsic_heights: Vec<i64> = entries
                    .iter()
                    .map(|entry| match entry.basis {
                        Some(StackBasis::Fixed(basis)) => basis,
                        _ => measure_height(context, &entry.component, safe_width),
                    })
                    .collect();
                let sizes = allocate_stack_sizes(&entries, &intrinsic_heights, height, node.gap);
                let natural_height = sizes.iter().sum::<i64>() + gap_total;
                let allocated_height = match height {
                    None => natural_height,
                    Some(height) => height.max(0),
                };
                let rect = LayoutRect {
                    x,
                    y,
                    width: safe_width,
                    height: allocated_height,
                };
                let box_clip = intersect(clip, rect);
                let mut children = Vec::new();
                let mut child_y = y;
                for (index, entry) in entries.iter().enumerate() {
                    children.push(layout_component(
                        context,
                        &entry.component,
                        x,
                        child_y,
                        safe_width,
                        Some(sizes[index]),
                        box_clip,
                    ));
                    child_y += sizes[index] + node.gap;
                }
                return LayoutBox {
                    component: Rc::clone(component),
                    rect,
                    clip: box_clip,
                    children,
                    lines: None,
                    line_offset: 0,
                    scroll_view: None,
                    scroll_content_lines: None,
                    layer: 0,
                };
            }

            let intrinsic_widths: Vec<i64> = entries
                .iter()
                .map(|entry| match entry.basis {
                    Some(StackBasis::Fixed(basis)) => basis,
                    _ => measure_width(context, &entry.component, safe_width),
                })
                .collect();
            let widths =
                allocate_stack_sizes(&entries, &intrinsic_widths, Some(safe_width), node.gap);
            let intrinsic_heights: Vec<i64> = entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    measure_height(context, &entry.component, widths[index].max(1))
                })
                .collect();
            let allocated_height = match height {
                None => intrinsic_heights.iter().copied().max().unwrap_or(0),
                Some(height) => height.max(0),
            };
            let rect = LayoutRect {
                x,
                y,
                width: safe_width,
                height: allocated_height,
            };
            let box_clip = intersect(clip, rect);
            let mut children = Vec::new();
            let mut child_x = x;
            for (index, entry) in entries.iter().enumerate() {
                let natural_child_height = intrinsic_heights[index];
                let child_height = if node.align == StackAlign::Stretch {
                    allocated_height
                } else {
                    allocated_height.min(natural_child_height)
                };
                let mut child_y = y;
                if node.align == StackAlign::Center {
                    child_y += (allocated_height - child_height).div_euclid(2);
                } else if node.align == StackAlign::End {
                    child_y += allocated_height - child_height;
                }
                let child_width = widths[index];
                if child_width == 0 {
                    children.push(LayoutBox {
                        component: Rc::clone(&entry.component),
                        rect: LayoutRect {
                            x: child_x,
                            y: child_y,
                            width: 0,
                            height: child_height,
                        },
                        clip: LayoutRect {
                            x: child_x,
                            y: child_y,
                            width: 0,
                            height: 0,
                        },
                        children: Vec::new(),
                        lines: None,
                        line_offset: 0,
                        scroll_view: None,
                        scroll_content_lines: None,
                        layer: 0,
                    });
                } else {
                    children.push(layout_component(
                        context,
                        &entry.component,
                        child_x,
                        child_y,
                        child_width,
                        Some(child_height),
                        box_clip,
                    ));
                }
                child_x += child_width + node.gap;
            }
            LayoutBox {
                component: Rc::clone(component),
                rect,
                clip: box_clip,
                children,
                lines: None,
                line_offset: 0,
                scroll_view: None,
                scroll_content_lines: None,
                layer: 0,
            }
        }
    }
}

fn replace_scrollbar_cell(
    line: &str,
    column: i64,
    total_width: i64,
    replacement: &str,
    preserve_target_background: bool,
) -> String {
    if is_image_line(line) {
        return line.to_string();
    }

    let grapheme_range = get_grapheme_cell_range(line, column as f64);
    let start = grapheme_range.map_or(column, |range| range.start as i64);
    let end = grapheme_range.map_or(column + 1, |range| range.end as i64);
    let before = slice_by_column(line, 0.0, start as f64, true);
    let target = slice_by_column(line, start as f64, (end - start) as f64, true);
    let after = slice_by_column(line, end as f64, (total_width - end).max(0) as f64, true);

    let mut target_prefix = String::new();
    let mut target_index = 0;
    while target_index < target.len() {
        let Some(ansi) = extract_ansi_code(&target, target_index as f64) else {
            break;
        };
        target_prefix.push_str(ansi.code);
        target_index += ansi.length;
    }
    let before_padding = " ".repeat((start - cell_width(&before)).max(0) as usize);
    let cell_padding_before = " ".repeat((column - start).max(0) as usize);
    let cell_padding_after = " ".repeat((end - column - 1).max(0) as usize);
    let target_style = format!(
        "\x1b[0m\x1b]8;;\x07{}",
        if preserve_target_background {
            get_active_background_ansi(&target_prefix)
        } else {
            String::new()
        }
    );
    format!(
        "{before}{before_padding}{target_style}{cell_padding_before}{replacement}{cell_padding_after}{after}"
    )
}

pub fn get_scrollbar_geometry(
    layout_box: &LayoutBox,
    include_hidden_auto: bool,
) -> Option<ScrollbarGeometry> {
    let scroll_view = layout_box.scroll_view.as_ref()?;
    if layout_box.rect.width <= 0 || layout_box.rect.height <= 0 {
        return None;
    }
    let scroll_view = scroll_view.borrow();

    let content_height = layout_box
        .children
        .first()
        .map(|child| child.rect.height)
        .or_else(|| {
            layout_box
                .scroll_content_lines
                .as_ref()
                .map(|lines| lines.len() as i64)
        })
        .unwrap_or(0);
    let track_height = layout_box.rect.height;
    let can_reveal_hidden_auto = include_hidden_auto
        && scroll_view.scrollbar() == crate::layout_node::ScrollbarMode::Auto
        && content_height > track_height;
    if !scroll_view.is_scrollbar_visible() && !can_reveal_hidden_auto {
        return None;
    }

    let min_thumb_height = 2.min(track_height);
    let thumb_height = min_thumb_height.max(track_height.min(js_round(
        (track_height * track_height) as f64 / content_height as f64,
    )));
    let max_scroll_top = (content_height - track_height).max(0);
    let max_thumb_top = track_height - thumb_height;
    let thumb_offset = if max_scroll_top == 0 {
        0
    } else {
        js_round(scroll_view.scroll_top() as f64 / max_scroll_top as f64 * max_thumb_top as f64)
    };
    let column = layout_box.rect.x + layout_box.rect.width - 1;
    if column < layout_box.clip.x || column >= layout_box.clip.x + layout_box.clip.width {
        return None;
    }

    Some(ScrollbarGeometry {
        column,
        track_top: layout_box.rect.y,
        track_height,
        thumb_top: layout_box.rect.y + thumb_offset,
        thumb_height,
        max_scroll_top,
    })
}

fn js_round(value: f64) -> i64 {
    crate::js::round(value) as i64
}

fn paint_scrollbar(layout_box: &LayoutBox, screen: &mut [String], total_width: i64) {
    let Some(geometry) = get_scrollbar_geometry(layout_box, false) else {
        return;
    };
    let Some(scroll_view) = &layout_box.scroll_view else {
        return;
    };
    let scroll_view = scroll_view.borrow();

    for offset in 0..geometry.track_height {
        let row = geometry.track_top + offset;
        if row < layout_box.clip.y
            || row >= layout_box.clip.y + layout_box.clip.height
            || row < 0
            || row >= screen.len() as i64
        {
            continue;
        }
        let is_thumb =
            row >= geometry.thumb_top && row < geometry.thumb_top + geometry.thumb_height;
        let replacement = if is_thumb {
            scroll_view.scrollbar_thumb_style(if scroll_view.is_scrollbar_active() {
                "█"
            } else {
                "┃"
            })
        } else {
            scroll_view.scrollbar_track_style("│")
        };
        let existing = std::mem::take(&mut screen[row as usize]);
        screen[row as usize] = replace_scrollbar_cell(
            &existing,
            geometry.column,
            total_width,
            &replacement,
            scroll_view.scrollbar() != crate::layout_node::ScrollbarMode::Always,
        );
    }
}

fn paint_box(
    images: &TerminalImages,
    layout_box: &LayoutBox,
    screen: &mut [String],
    total_width: i64,
) {
    if let Some(lines) = &layout_box.lines {
        let offset = layout_box.line_offset as i64;
        let first_row = layout_box.rect.y.max(layout_box.clip.y).max(0);
        let last_row = (layout_box.rect.y + layout_box.rect.height)
            .min(layout_box.clip.y + layout_box.clip.height)
            .min(screen.len() as i64);
        for row in first_row..last_row {
            let source_index = offset + row - layout_box.rect.y;
            let Some(source_line) = usize::try_from(source_index)
                .ok()
                .and_then(|i| lines.get(i))
            else {
                continue;
            };
            let mut line = strip_osc133_zone_prefix(source_line).to_string();
            if let Some(metadata) = images.get_kitty_image_metadata(&line) {
                let clip_bottom =
                    (screen.len() as i64).min(layout_box.clip.y + layout_box.clip.height);
                let visible_rows = (metadata.rows as i64).min(clip_bottom - row);
                if (visible_rows as f64) < metadata.rows {
                    line = images.crop_kitty_image_line(&line, 0.0, visible_rows as f64);
                }
            }
            let slot = &mut screen[row as usize];
            if layout_box.rect.x == 0
                && layout_box.rect.width >= total_width
                && (is_image_line(&line) || slot.is_empty())
            {
                *slot = line;
            } else {
                *slot = composite_tui_line(
                    slot,
                    &line,
                    layout_box.rect.x,
                    layout_box.rect.width,
                    total_width,
                );
            }
        }
    }
    for child in &layout_box.children {
        paint_box(images, child, screen, total_width);
    }

    if let (Some(scroll_view), Some(content_lines)) =
        (&layout_box.scroll_view, &layout_box.scroll_content_lines)
    {
        let scroll_top = scroll_view.borrow().scroll_top();
        if scroll_top > 0 && layout_box.rect.height > 0 {
            let min_row = (scroll_top as f64 - images.get_max_kitty_image_rows()).max(0.0) as i64;
            let mut image_row = scroll_top - 1;
            while image_row >= min_row {
                let image_line = usize::try_from(image_row)
                    .ok()
                    .and_then(|i| content_lines.get(i))
                    .map_or("", String::as_str);
                if !is_image_line(image_line) {
                    image_row -= 1;
                    continue;
                }
                let Some(metadata) = images.get_kitty_image_metadata(image_line) else {
                    image_row -= 1;
                    continue;
                };
                let hidden_rows = scroll_top - image_row;
                if (hidden_rows as f64) < metadata.rows {
                    let visible_rows =
                        (layout_box.rect.height as f64).min(metadata.rows - hidden_rows as f64);
                    let cropped =
                        images.crop_kitty_image_line(image_line, hidden_rows as f64, visible_rows);
                    if layout_box.rect.x == 0
                        && layout_box.rect.width >= total_width
                        && let Some(slot) = usize::try_from(layout_box.rect.y)
                            .ok()
                            .and_then(|i| screen.get_mut(i))
                    {
                        *slot = cropped;
                    }
                }
                break;
            }
        }
    }

    paint_scrollbar(layout_box, screen, total_width);
}

/// Lay out and paint one frame.
///
/// `reusable_output` is an earlier frame's `render_cache`; its output is used instead of calling
/// `render()`. Pass it only when no component changed since that frame, e.g. when only a scroll
/// position moved. Each frame keeps only the output it used, so reuse never accumulates.
pub fn render_layout_frame(
    images: &TerminalImages,
    root: &ComponentRef,
    width: i64,
    height: i64,
    request_render: RenderCallback,
    reusable_output: Option<&LayoutRenderCache>,
) -> LayoutFrame {
    let mut frame = layout_frame(root, width, height, request_render, reusable_output);
    paint_frame(images, &mut frame);
    frame
}

/// Like [`render_layout_frame`], for components that borrow the shared image state while they render.
pub fn render_layout_frame_shared(
    images: &RefCell<TerminalImages>,
    root: &ComponentRef,
    width: i64,
    height: i64,
    request_render: RenderCallback,
    reusable_output: Option<&LayoutRenderCache>,
) -> LayoutFrame {
    let mut frame = layout_frame(root, width, height, request_render, reusable_output);
    paint_frame(&images.borrow(), &mut frame);
    frame
}

fn layout_frame(
    root: &ComponentRef,
    width: i64,
    height: i64,
    request_render: RenderCallback,
    reusable_output: Option<&LayoutRenderCache>,
) -> LayoutFrame {
    let safe_width = width.max(1);
    let safe_height = height.max(1);
    let mut context = LayoutContext {
        viewport: LayoutViewport {
            width: safe_width,
            height: safe_height,
        },
        render_cache: LayoutRenderCache::default(),
        reusable_output,
        request_render,
        primary_scroll_view: None,
    };
    let root_box = layout_component(
        &mut context,
        root,
        0,
        0,
        safe_width,
        Some(safe_height),
        LayoutRect {
            x: 0,
            y: 0,
            width: safe_width,
            height: safe_height,
        },
    );
    LayoutFrame {
        root: root_box,
        width: safe_width,
        height: safe_height,
        lines: vec![String::new(); safe_height as usize],
        primary_scroll_view: context.primary_scroll_view,
        render_cache: context.render_cache,
    }
}

fn paint_frame(images: &TerminalImages, frame: &mut LayoutFrame) {
    paint_box(images, &frame.root, &mut frame.lines, frame.width);
}

fn contains_point(rect: &LayoutRect, x: i64, y: i64) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
}

/// Return the visual hit path from the deepest component to the layout root.
pub fn get_layout_boxes_at(frame: &LayoutFrame, x: i64, y: i64) -> Vec<&LayoutBox> {
    fn visit<'a>(
        layout_box: &'a LayoutBox,
        depth: i64,
        x: i64,
        y: i64,
        result: &mut Vec<(&'a LayoutBox, i64)>,
    ) {
        if !contains_point(&layout_box.clip, x, y) {
            return;
        }
        result.push((layout_box, depth));
        for child in &layout_box.children {
            visit(child, depth + 1, x, y, result);
        }
    }
    let mut result = Vec::new();
    visit(&frame.root, 0, x, y, &mut result);
    result.sort_by(|a, b| b.0.layer.cmp(&a.0.layer).then(b.1.cmp(&a.1)));
    result
        .into_iter()
        .map(|(layout_box, _)| layout_box)
        .collect()
}

pub fn get_scroll_view_box<'a>(
    frame: &'a LayoutFrame,
    scroll_view: &ScrollViewRef,
) -> Option<&'a LayoutBox> {
    fn visit<'a>(layout_box: &'a LayoutBox, scroll_view: &ScrollViewRef) -> Option<&'a LayoutBox> {
        if layout_box
            .scroll_view
            .as_ref()
            .is_some_and(|candidate| Rc::ptr_eq(candidate, scroll_view))
        {
            return Some(layout_box);
        }
        layout_box
            .children
            .iter()
            .find_map(|child| visit(child, scroll_view))
    }
    visit(&frame.root, scroll_view)
}

pub fn get_scroll_views_at(frame: &LayoutFrame, x: i64, y: i64) -> Vec<ScrollViewRef> {
    fn visit(
        layout_box: &LayoutBox,
        depth: i64,
        x: i64,
        y: i64,
        result: &mut Vec<(ScrollViewRef, i64)>,
    ) {
        if !contains_point(&layout_box.clip, x, y) {
            return;
        }
        if let Some(scroll_view) = &layout_box.scroll_view
            && contains_point(&layout_box.rect, x, y)
        {
            result.push((Rc::clone(scroll_view), depth));
        }
        for child in &layout_box.children {
            visit(child, depth + 1, x, y, result);
        }
    }
    let mut result = Vec::new();
    visit(&frame.root, 0, x, y, &mut result);
    result.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    result
        .into_iter()
        .map(|(scroll_view, _)| scroll_view)
        .collect()
}
