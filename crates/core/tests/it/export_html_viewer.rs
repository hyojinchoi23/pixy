use std::{fs, path::Path};

use pixy_ai::{
    types::SystemMessage,
    utils::{get_system_message_text, render_system_message_update},
};
use pixy_codemode::ScriptEvaluator;
use pixy_core::core::{
    export_html::{
        ExportOptions, ExportTheme, RenderedResultHtml, ToolHtmlRenderer, export_from_file,
        export_session_to_html,
    },
    session_environment::SessionEnvironment,
    session_manager::{CURRENT_SESSION_VERSION, SessionManager},
};
use regex::Regex;
use serde_json::{Value, json};

const SHIMS: &str = r#"
var __alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
function atob(input) {
  var text = String(input).replace(/=+$/, '');
  var output = '';
  var bits = 0;
  var value = 0;
  for (var index = 0; index < text.length; index++) {
    value = (value << 6) | __alphabet.indexOf(text[index]);
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      output += String.fromCharCode((value >> bits) & 255);
      value &= (1 << bits) - 1;
    }
  }
  return output;
}
function TextDecoder() {}
TextDecoder.prototype.decode = function (bytes) {
  var output = '';
  for (var index = 0; index < bytes.length; ) {
    var lead = bytes[index++];
    var extra = lead >= 240 ? 3 : lead >= 224 ? 2 : lead >= 192 ? 1 : 0;
    var point = extra === 0 ? lead : lead & (63 >> extra);
    for (var step = 0; step < extra; step++) point = (point << 6) | (bytes[index++] & 63);
    output += String.fromCodePoint(point);
  }
  return output;
};
function URLSearchParams(search) {
  this.values = {};
  String(search).split('&').forEach(function (pair) {
    if (pair) {
      var parts = pair.split('=');
      this.values[parts[0]] = parts.slice(1).join('=');
    }
  }, this);
}
URLSearchParams.prototype.get = function (name) {
  return name in this.values ? this.values[name] : null;
};
var requests = [];
function fetch(url) { requests.push(url); }
function XMLHttpRequest() { requests.push('xhr'); }
var navigator = { sendBeacon: function (url) { requests.push(url); } };
var window = { location: { search: '' }, fetch, XMLHttpRequest, navigator };
"#;

fn template_js() -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/core/export_html/template.js"),
    )
    .unwrap()
}

fn js(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

fn evaluator() -> ScriptEvaluator {
    let evaluator = ScriptEvaluator::new(None, 1024 * 1024).unwrap();
    evaluator.eval(SHIMS, "shims.js").unwrap();
    evaluator
}

fn run(evaluator: &ScriptEvaluator, source: &str) -> String {
    evaluator
        .eval(source, "viewer-test.js")
        .unwrap_or_else(|error| panic!("{error}"))
}

fn theme() -> ExportTheme {
    ExportTheme::default()
}

fn header(id: &str, cwd: &Path) -> Value {
    json!({
        "type": "session", "version": CURRENT_SESSION_VERSION, "id": id,
        "timestamp": "1970-01-01T00:00:00.000Z", "cwd": cwd,
    })
}

async fn export_lines(directory: &Path, lines: &[Value]) -> String {
    let environment = SessionEnvironment::new(directory, directory, |_| None);
    let session_path = directory.join("session.jsonl");
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(&session_path, text).unwrap();
    let theme = theme();
    let mut options = ExportOptions::new(&theme);
    options.output_path = Some(directory.join("out.html"));
    let output = export_from_file(&environment, &session_path, options)
        .await
        .unwrap();
    fs::read_to_string(output).unwrap()
}

struct Viewer {
    session_data: String,
    scripts: Vec<String>,
}

fn viewer_parts(html: &str) -> Viewer {
    let session_data =
        Regex::new(r#"<script id="session-data" type="application/json">([^<]+)</script>"#)
            .unwrap()
            .captures(html)
            .map(|captures| captures[1].to_owned())
            .expect("exported session data");
    let scripts: Vec<String> = Regex::new(r"<script>([\s\S]*?)</script>")
        .unwrap()
        .captures_iter(html)
        .map(|captures| captures[1].to_owned())
        .collect();
    assert!(!scripts.is_empty(), "exported viewer script");
    Viewer {
        session_data,
        scripts,
    }
}

fn load_viewer(
    html: &str,
    marker: &str,
    returned: &str,
    run_vendor_scripts: bool,
) -> ScriptEvaluator {
    let viewer = viewer_parts(html);
    let evaluator = evaluator();
    run(
        &evaluator,
        &format!(
            "var document = {{ getElementById: function () {{ return {{ textContent: {} }}; }}, querySelector: function () {{ return null; }} }};",
            js(&viewer.session_data)
        ),
    );
    let (script, vendors) = viewer.scripts.split_last().unwrap();
    if run_vendor_scripts {
        for vendor in vendors {
            run(&evaluator, vendor);
        }
    }
    assert!(script.contains(marker), "marker {marker}");
    let patched = script.replacen(marker, returned, 1);
    run(
        &evaluator,
        &format!("var __api = (0, eval)({});", js(&patched)),
    );
    evaluator
}

struct ExtensionToolHtml;

impl ToolHtmlRenderer for ExtensionToolHtml {
    fn render_call(&mut self, _id: &str, name: &str, _args: &Value) -> Option<String> {
        Some(format!("<b>Extension call: {name}</b>"))
    }

    fn render_result(
        &mut self,
        _id: &str,
        name: &str,
        _content: &[Value],
        _details: &Value,
        _is_error: bool,
    ) -> Option<RenderedResultHtml> {
        Some(RenderedResultHtml {
            collapsed: None,
            expanded: Some(format!("<b>Extension result: {name}</b>")),
        })
    }
}

#[tokio::test]
async fn export_uses_template_renderers_before_same_named_extension_renderers() {
    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let cases = [
        ("bash", json!({"command": "echo hello"}), "$ echo hello"),
        (
            "read",
            json!({"path": "input"}),
            "<span class=\"tool-name\">read</span>",
        ),
        (
            "write",
            json!({"path": "output", "content": "written text"}),
            "written text",
        ),
        ("edit", json!({"path": "input"}), "<pre>tool result</pre>"),
        ("ls", json!({"path": ".", "limit": 3}), "(limit 3)"),
        ("custom", json!({}), "<b>Extension call: custom</b>"),
    ];
    let calls: Vec<Value> = cases.iter().map(|(name, args, _)| {
        json!({"type": "toolCall", "id": name, "name": name, "arguments": args})
    }).collect();
    let mut lines = vec![
        header("tool-renderers-test", directory.path()),
        json!({
            "type": "message", "id": "assistant", "parentId": null, "timestamp": "1970-01-01T00:00:00.000Z",
            "message": {"role": "assistant", "content": calls, "api": "anthropic-messages",
                "provider": "anthropic", "model": "test-model", "stopReason": "toolUse", "timestamp": 0},
        }),
    ];
    let mut parent = "assistant".to_owned();
    for (name, _, _) in &cases {
        let id = format!("result-{name}");
        lines.push(json!({
            "type": "message", "id": id, "parentId": parent, "timestamp": "1970-01-01T00:00:00.000Z",
            "message": {"role": "toolResult", "toolCallId": name, "toolName": name,
                "content": [{"type": "text", "text": "tool result"}], "isError": false, "timestamp": 0},
        }));
        parent = id;
    }
    let session_path = directory.path().join("session.jsonl");
    fs::write(
        &session_path,
        lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let session = SessionManager::open(&environment, &session_path, None, None).unwrap();
    let theme = theme();
    let mut renderer = ExtensionToolHtml;
    let mut options = ExportOptions::new(&theme);
    options.tool_renderer = Some(&mut renderer);
    let output = export_session_to_html(&environment, &session, None, options)
        .await
        .unwrap();
    let html = fs::read_to_string(output).unwrap();
    let evaluator = load_viewer(
        &html,
        "marked.use({",
        "return { renderToolCall, renderedTools }; marked.use({",
        false,
    );

    let rendered = run(&evaluator, "JSON.stringify(__api.renderedTools)");
    assert_eq!(
        rendered,
        r#"{"custom":{"callHtml":"<b>Extension call: custom</b>","resultHtmlExpanded":"<b>Extension result: custom</b>"}}"#
    );
    for ((name, _, expected), call) in cases.iter().zip(&calls) {
        let rendered = run(&evaluator, &format!("__api.renderToolCall({})", js(call)));
        assert!(rendered.contains(expected), "{name}: {rendered}");
    }
    assert!(
        run(
            &evaluator,
            &format!("__api.renderToolCall({})", js(calls.last().unwrap()))
        )
        .contains("<b>Extension result: custom</b>")
    );
}

#[tokio::test]
async fn exported_message_links_stay_local_without_share_requests() {
    let directory = tempfile::tempdir().unwrap();
    let html = export_lines(
        directory.path(),
        &[header("local-export", directory.path())],
    )
    .await;
    let evaluator = load_viewer(
        &html,
        "function buildLocalMessageUrl(",
        "return (entryId) => { currentLeafId = 'leaf'; return buildLocalMessageUrl(entryId); }; function buildLocalMessageUrl(",
        true,
    );
    let result: Value = serde_json::from_str(&run(
        &evaluator,
        r#"
window.location.href = 'file:///exported-session.html?previous';
function URL(href) {
  this.toString = () => ({ href, params: JSON.parse(this.search) });
}
URLSearchParams = function (params) {
  this.toString = () => JSON.stringify(params);
};
JSON.stringify({ link: __api('entry #1'), requests });
"#,
    ))
    .unwrap();
    assert_eq!(
        result,
        json!({
            "link": {
                "href": "file:///exported-session.html?previous",
                "params": { "leafId": "leaf", "targetId": "entry #1" },
            },
            "requests": [],
        })
    );
    assert!(html.contains(pixy_identity::EXPORT_SIDEBAR_WIDTH_STORAGE_KEY));
}

#[tokio::test]
async fn renders_emphasis_delimited_next_to_cjk_punctuation() {
    let directory = tempfile::tempdir().unwrap();
    let html = export_lines(directory.path(), &[header("cjk-test", directory.path())]).await;
    let evaluator = load_viewer(
        &html,
        "function safeMarkedParse(",
        "return safeMarkedParse; function safeMarkedParse(",
        true,
    );
    let parse = |text: &str| run(&evaluator, &format!("__api({})", js(&text)));
    assert_eq!(
        parse("**这是测试。**后面"),
        "<p><strong>这是测试。</strong>后面</p>\n"
    );
    assert_eq!(
        parse("**一句话说清：**一台机器"),
        "<p><strong>一句话说清：</strong>一台机器</p>\n"
    );
    assert_eq!(
        parse("**要点到此为止。**20 小时"),
        "<p><strong>要点到此为止。</strong>20 小时</p>\n"
    );
    assert_eq!(
        parse("字**「引用」**字"),
        "<p>字<strong>「引用」</strong>字</p>\n"
    );
    assert_eq!(parse("*斜体。*后面"), "<p><em>斜体。</em>后面</p>\n");
}

#[tokio::test]
async fn keeps_commonmark_flanking_rules_for_non_cjk_text() {
    let directory = tempfile::tempdir().unwrap();
    let html = export_lines(directory.path(), &[header("cjk-test", directory.path())]).await;
    let evaluator = load_viewer(
        &html,
        "function safeMarkedParse(",
        "return safeMarkedParse; function safeMarkedParse(",
        true,
    );
    assert_eq!(
        run(&evaluator, &format!("__api({})", js(&"**end.**Then next"))),
        "<p>**end.**Then next</p>\n"
    );
}

#[test]
fn uses_recorded_totals_while_falling_back_to_component_sums_for_old_sessions() {
    let template = template_js();
    let start = template.find("function computeStats(entryList)").unwrap();
    let end = template
        .find("const globalStats = computeStats(entries);")
        .unwrap();
    assert!(end > start);
    let entries = json!([
        {"type": "message", "message": {"role": "assistant", "content": [],
            "usage": {"cost": {"input": 0.1, "output": 0.2, "cacheRead": 0, "cacheWrite": 0, "total": 0.9}}}},
        {"type": "message", "message": {"role": "assistant", "content": [],
            "usage": {"cost": {"input": 0.4, "output": 0.1, "cacheRead": 0, "cacheWrite": 0}}}},
    ]);
    let evaluator = evaluator();
    let cost: Value = serde_json::from_str(&run(
        &evaluator,
        &format!(
            "(function () {{ {} return JSON.stringify(computeStats({}).cost); }})()",
            &template[start..end],
            js(&entries)
        ),
    ))
    .unwrap();
    let close = |key: &str, expected: f64| {
        let actual = cost[key].as_f64().unwrap();
        assert!((actual - expected).abs() < 1e-9, "{key}: {actual}");
    };
    close("input", 0.5);
    close("output", 0.3);
    close("total", 1.4);
}

#[tokio::test]
async fn builds_and_flattens_a_single_child_chain_deeper_than_the_call_stack() {
    let depth = 20_000;
    let directory = tempfile::tempdir().unwrap();
    let mut lines = vec![header("deep-test", directory.path())];
    for index in 0..depth {
        lines.push(json!({
            "type": "message", "id": format!("e{index}"),
            "parentId": if index == 0 { Value::Null } else { json!(format!("e{}", index - 1)) },
            "timestamp": "1970-01-01T00:00:00.000Z",
            "message": {"role": "user", "content": "x", "timestamp": index * 1000},
        }));
    }
    let html = export_lines(directory.path(), &lines).await;
    let evaluator = load_viewer(
        &html,
        "let treeNodeMap = null;",
        "let treeNodeMap = null; return { buildTree, buildActivePathIds, flattenTree, findNewestLeaf, getPath };",
        false,
    );
    let leaf = format!("e{}", depth - 1);
    let result: Value = serde_json::from_str(&run(
        &evaluator,
        &format!(
            "(function () {{ var api = __api; var tree = api.buildTree(); var leaf = {leaf};
            var flat = api.flattenTree(tree, api.buildActivePathIds(leaf));
            var path = api.getPath(leaf);
            return JSON.stringify({{ roots: tree.length, flat: flat.length, last: flat[flat.length - 1].node.entry.id,
              newest: api.findNewestLeaf('e0'), path: path.length, first: path[0].id, tail: path[path.length - 1].id }}); }})()",
            leaf = js(&leaf)
        ),
    ))
    .unwrap();
    assert_eq!(result["roots"], 1);
    assert_eq!(result["flat"], depth);
    assert_eq!(result["last"], leaf);
    assert_eq!(result["newest"], leaf);
    assert_eq!(result["path"], depth);
    assert_eq!(result["first"], "e0");
    assert_eq!(result["tail"], leaf);
}

fn system_messages() -> (Value, Value) {
    let initial = json!({
        "role": "system", "content": "You are a helpful assistant.",
        "sections": {"rules": "<rules>\nbe concise\n</rules>", "project_context": "<project_context>\nv1\n</project_context>"},
        "toolsAdded": [{"name": "read", "description": "Read a file", "parameters": {"type": "object", "properties": {}}}],
        "timestamp": 1,
    });
    let update = json!({
        "role": "system", "content": [{"type": "text", "text": "Extra instructions"}],
        "sections": {"project_context": "<project_context>\nv2\n</project_context>", "rules": null},
        "toolsAdded": [{"name": "bash", "description": "Run a command", "parameters": {"type": "object", "properties": {}}}],
        "toolsRemoved": [{"name": "read"}],
        "timestamp": 2,
    });
    (initial, update)
}

fn system_helpers(entries: &Value) -> ScriptEvaluator {
    let template = template_js();
    let start = template
        .find("function systemContentText(content)")
        .unwrap();
    let end = template.find("const hasSystemEntries").unwrap();
    assert!(end > start);
    let evaluator = evaluator();
    run(
        &evaluator,
        &format!(
            "var entries = {}; var __helpers = (function () {{ const byId = new Map(entries.map(entry => [entry.id, entry])); {} return {{ getSystemMessageText, renderSystemMessageUpdate, isLeadingSystemEntry, describeSystemUpdate }}; }})();",
            js(entries),
            &template[start..end]
        ),
    );
    evaluator
}

fn default_entries(initial: &Value, update: &Value) -> Value {
    json!([
        {"type": "message", "id": "s1", "parentId": null, "message": initial},
        {"type": "message", "id": "u1", "parentId": "s1", "message": {"role": "user", "content": "hi"}},
        {"type": "message", "id": "s2", "parentId": "u1", "message": update},
    ])
}

#[test]
fn renders_system_message_text_the_same_way_the_model_receives_it() {
    let (initial, update) = system_messages();
    let evaluator = system_helpers(&default_entries(&initial, &update));
    let initial_message: SystemMessage = serde_json::from_value(initial.clone()).unwrap();
    let update_message: SystemMessage = serde_json::from_value(update.clone()).unwrap();
    assert_eq!(
        run(
            &evaluator,
            &format!("__helpers.getSystemMessageText({})", js(&initial))
        ),
        get_system_message_text(&initial_message)
    );
    assert_eq!(
        run(
            &evaluator,
            &format!("__helpers.renderSystemMessageUpdate({})", js(&update))
        ),
        render_system_message_update(&update_message)
    );
}

#[test]
fn renders_the_first_system_entry_on_a_branch_as_the_prompt_and_later_ones_as_updates() {
    let (initial, update) = system_messages();
    let entries = default_entries(&initial, &update);
    let evaluator = system_helpers(&entries);
    assert_eq!(
        run(
            &evaluator,
            &format!("__helpers.isLeadingSystemEntry({})", js(&entries[0]))
        ),
        "true"
    );
    assert_eq!(
        run(
            &evaluator,
            &format!("__helpers.isLeadingSystemEntry({})", js(&entries[2]))
        ),
        "false"
    );
    assert_eq!(
        run(
            &evaluator,
            &format!("__helpers.describeSystemUpdate({})", js(&update))
        ),
        "instructions, project_context, -rules, tools +bash -read"
    );
}

#[test]
fn treats_a_compaction_snapshot_as_earlier_system_state() {
    let (initial, update) = system_messages();
    let entries = json!([
        {"type": "compaction", "id": "c1", "parentId": null, "systemMessage": initial},
        {"type": "message", "id": "s2", "parentId": "c1", "message": update},
    ]);
    let evaluator = system_helpers(&entries);
    assert_eq!(
        run(
            &evaluator,
            &format!(
                "__helpers.isLeadingSystemEntry({})",
                js(&json!({"id": "s2", "parentId": "c1"}))
            )
        ),
        "false"
    );
}

#[tokio::test]
async fn formats_read_line_ranges_in_the_viewer_tree_and_transcript() {
    let directory = tempfile::tempdir().unwrap();
    let args = json!({"path": "notes.txt", "offset": "25", "limit": "13"});
    let assistant = json!({
        "type": "message", "id": "assistant", "parentId": null, "timestamp": "1970-01-01T00:00:00.000Z",
        "message": {"role": "assistant",
            "content": [{"type": "toolCall", "id": "call", "name": "read", "arguments": args}],
            "api": "anthropic-messages", "provider": "anthropic", "model": "test-model",
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "toolUse", "timestamp": 0},
    });
    let result = json!({
        "type": "message", "id": "result", "parentId": "assistant", "timestamp": "1970-01-01T00:00:00.000Z",
        "message": {"role": "toolResult", "toolCallId": "call", "toolName": "read", "content": [], "isError": false, "timestamp": 0},
    });
    let html = export_lines(
        directory.path(),
        &[
            header("range-test", directory.path()),
            assistant.clone(),
            result.clone(),
        ],
    )
    .await;
    let evaluator = load_viewer(
        &html,
        "marked.use({",
        "return { formatReadLineRange, getTreeNodeDisplayHtml, renderEntry }; marked.use({",
        true,
    );
    let cases = [
        (json!(25), json!(13), ":25-37"),
        (json!("25"), json!("13"), ":25-37"),
        (json!(null), json!("13"), ":1-13"),
        (json!("25"), json!(null), ":25"),
        (json!(null), json!(null), ""),
        (json!("abc"), json!(13), ""),
        (json!(25), json!(""), ""),
        (json!(25), json!("Infinity"), ""),
    ];
    for (offset, limit, range) in cases {
        let offset = if offset.is_null() {
            "undefined".to_owned()
        } else {
            js(&offset)
        };
        let limit = if limit.is_null() {
            "undefined".to_owned()
        } else {
            js(&limit)
        };
        assert_eq!(
            run(
                &evaluator,
                &format!("__api.formatReadLineRange({offset}, {limit})")
            ),
            range
        );
    }
    assert_eq!(
        run(
            &evaluator,
            &format!("__api.getTreeNodeDisplayHtml({})", js(&result))
        ),
        "<span class=\"tree-role-tool\">[read: notes.txt:25-37]</span>"
    );
    assert!(
        run(
            &evaluator,
            &format!("__api.renderEntry({})", js(&assistant))
        )
        .contains("<span class=\"line-numbers\">:25-37</span>")
    );
}

#[tokio::test]
async fn highlights_read_output_without_its_model_line_prefixes() {
    let directory = tempfile::tempdir().unwrap();
    let source = (20..32)
        .map(|number| format!("{number}|# note\n"))
        .collect::<String>();
    let mut lines = vec![header("read-highlight", directory.path())];
    for (id, name) in [("read-call", "read"), ("bash-call", "bash")] {
        lines.push(json!({
            "type": "message", "id": id, "parentId": null, "timestamp": "1970-01-01T00:00:00.000Z",
            "message": {"role": "toolResult", "toolCallId": id, "toolName": name,
                "content": [{"type": "text", "text": source}], "isError": false, "timestamp": 0},
        }));
    }
    let html = export_lines(directory.path(), &lines).await;
    let evaluator = load_viewer(
        &html,
        "marked.use({",
        "return renderToolCall; marked.use({",
        true,
    );
    let read_html = run(
        &evaluator,
        "__api({id: 'read-call', name: 'read', arguments: {path: 'notes.py'}})",
    );
    assert!(read_html.contains("output-preview"));
    assert!(read_html.contains("output-full"));
    assert_eq!(
        read_html
            .matches(r#"<code class="hljs"><span class="hljs-comment">"#)
            .count(),
        2
    );
    assert_eq!(
        read_html
            .matches(r#"<span class="hljs-comment"># note</span>"#)
            .count(),
        22
    );
    assert!(!read_html.contains("20|"));
    let bash_html = run(&evaluator, "__api({id: 'bash-call', name: 'bash'})");
    assert!(bash_html.contains("20|# note"));
}

#[test]
fn resolves_export_colors_from_the_named_theme_and_falls_back_to_the_system_theme() {
    use pixy_core::modes::interactive::theme::{get_export_theme, theme_exists};

    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let dark = get_export_theme(Some("dark"), &environment).unwrap();
    assert!(dark.colors["text"].starts_with('#'));
    assert!(
        dark.export
            .page_bg
            .as_deref()
            .is_some_and(|color| color.starts_with('#'))
    );
    let system = get_export_theme(None, &environment).unwrap();
    assert_eq!(system.colors["userMessageBg"], "#000000");
    assert!(theme_exists("light", &environment));
    assert!(!theme_exists("missing-theme", &environment));
    assert!(get_export_theme(Some("missing-theme"), &environment).is_err());
}

#[test]
fn template_rendered_tools_match_the_template_tool_switch() {
    let template = template_js();
    let start = template.find("function renderToolCall(").unwrap();
    let body = &template[start..];
    let end = body.find("\n      }\n").unwrap();
    let mut cases: Vec<&str> = Regex::new(r"case '([a-z_]+)':")
        .unwrap()
        .captures_iter(&body[..end])
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect();
    let mut expected = pixy_core::core::export_html::TEMPLATE_RENDERED_TOOLS.to_vec();
    cases.sort_unstable();
    expected.sort_unstable();
    assert_eq!(cases, expected);
}
