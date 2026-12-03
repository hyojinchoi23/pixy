use std::{collections::HashMap, path::PathBuf};

use serde_json::{Map, Value};

use super::ansi_to_html::{ansi_lines_to_html, strip_ansi_escapes};
use crate::utils::text::trim_js;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderedResultHtml {
    pub collapsed: Option<String>,
    pub expanded: Option<String>,
}

pub trait ToolHtmlRenderer {
    fn render_call(&mut self, tool_call_id: &str, tool_name: &str, args: &Value) -> Option<String>;

    fn render_result(
        &mut self,
        tool_call_id: &str,
        tool_name: &str,
        result: &[Value],
        details: &Value,
        is_error: bool,
    ) -> Option<RenderedResultHtml>;
}

pub struct ToolRenderContext<'a> {
    pub args: Option<&'a Value>,
    pub tool_call_id: &'a str,
    pub state: &'a mut Value,
    pub cwd: &'a std::path::Path,
    pub execution_started: bool,
    pub args_complete: bool,
    pub is_partial: bool,
    pub expanded: bool,
    pub show_images: bool,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
    pub output_pad: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct ToolResultRenderOptions {
    pub expanded: bool,
    pub is_partial: bool,
}

pub struct ToolRenderResult<'a> {
    pub content: &'a [Value],
    pub details: &'a Value,
    pub is_error: bool,
}

pub trait ToolRenderers {
    fn render_call(
        &self,
        args: &Value,
        context: &mut ToolRenderContext<'_>,
        width: usize,
    ) -> Option<Vec<String>>;

    fn render_result(
        &self,
        result: &ToolRenderResult<'_>,
        options: ToolResultRenderOptions,
        context: &mut ToolRenderContext<'_>,
        width: usize,
    ) -> Option<Vec<String>>;
}

pub trait ToolRendererSource {
    fn get_tool_renderers(&self, name: &str) -> Option<&dyn ToolRenderers>;
}

pub struct ToolHtmlRendererDeps<'a> {
    pub source: &'a dyn ToolRendererSource,
    pub cwd: PathBuf,
    pub width: usize,
}

impl<'a> ToolHtmlRendererDeps<'a> {
    pub fn new(source: &'a dyn ToolRendererSource, cwd: PathBuf) -> Self {
        Self {
            source,
            cwd,
            width: 100,
        }
    }
}

fn is_blank_rendered_line(line: &str) -> bool {
    trim_js(&strip_ansi_escapes(line)).is_empty()
}

fn trim_rendered_result_lines(lines: &[String]) -> &[String] {
    let mut start = 0;
    let mut end = lines.len();
    while start < end && is_blank_rendered_line(&lines[start]) {
        start += 1;
    }
    while end > start && is_blank_rendered_line(&lines[end - 1]) {
        end -= 1;
    }
    &lines[start..end]
}

pub struct DefaultToolHtmlRenderer<'a> {
    deps: ToolHtmlRendererDeps<'a>,
    rendered_states: HashMap<String, Value>,
    rendered_args: HashMap<String, Value>,
}

pub fn create_tool_html_renderer(deps: ToolHtmlRendererDeps<'_>) -> DefaultToolHtmlRenderer<'_> {
    DefaultToolHtmlRenderer {
        deps,
        rendered_states: HashMap::new(),
        rendered_args: HashMap::new(),
    }
}

impl DefaultToolHtmlRenderer<'_> {
    fn render_result_lines(
        &mut self,
        tool_call_id: &str,
        renderers: &dyn ToolRenderers,
        result: &ToolRenderResult<'_>,
        expanded: bool,
        is_error: bool,
    ) -> Option<Vec<String>> {
        let state = self
            .rendered_states
            .entry(tool_call_id.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let mut context = ToolRenderContext {
            args: self.rendered_args.get(tool_call_id),
            tool_call_id,
            state,
            cwd: &self.deps.cwd,
            execution_started: true,
            args_complete: true,
            is_partial: false,
            expanded,
            show_images: false,
            is_error,
            duration_ms: None,
            output_pad: 1,
        };
        renderers.render_result(
            result,
            ToolResultRenderOptions {
                expanded,
                is_partial: false,
            },
            &mut context,
            self.deps.width,
        )
    }
}

impl ToolHtmlRenderer for DefaultToolHtmlRenderer<'_> {
    fn render_call(&mut self, tool_call_id: &str, tool_name: &str, args: &Value) -> Option<String> {
        self.rendered_args
            .insert(tool_call_id.to_owned(), args.clone());
        let source = self.deps.source;
        let renderers = source.get_tool_renderers(tool_name)?;
        let state = self
            .rendered_states
            .entry(tool_call_id.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let mut context = ToolRenderContext {
            args: self.rendered_args.get(tool_call_id),
            tool_call_id,
            state,
            cwd: &self.deps.cwd,
            execution_started: true,
            args_complete: true,
            is_partial: true,
            expanded: false,
            show_images: false,
            is_error: false,
            duration_ms: None,
            output_pad: 1,
        };
        let lines = renderers.render_call(args, &mut context, self.deps.width)?;
        Some(ansi_lines_to_html(&lines))
    }

    fn render_result(
        &mut self,
        tool_call_id: &str,
        tool_name: &str,
        result: &[Value],
        details: &Value,
        is_error: bool,
    ) -> Option<RenderedResultHtml> {
        let source = self.deps.source;
        let renderers = source.get_tool_renderers(tool_name)?;
        let result = ToolRenderResult {
            content: result,
            details,
            is_error,
        };
        let collapsed_lines =
            self.render_result_lines(tool_call_id, renderers, &result, false, is_error)?;
        let collapsed = ansi_lines_to_html(trim_rendered_result_lines(&collapsed_lines));
        let expanded_lines =
            self.render_result_lines(tool_call_id, renderers, &result, true, is_error)?;
        let expanded = ansi_lines_to_html(trim_rendered_result_lines(&expanded_lines));
        Some(RenderedResultHtml {
            collapsed: (!collapsed.is_empty() && collapsed != expanded).then_some(collapsed),
            expanded: Some(expanded),
        })
    }
}
