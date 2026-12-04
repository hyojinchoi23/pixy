use std::{fs, path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_agent::types::AgentToolResult;
use pixy_ai::types::InputContent;
use pixy_core::extensions::mcp::{
    MAX_SERVERS_SECTION_CHARS, McpServerListing,
    config::{
        LoadMcpConfigOptions, McpExposure, McpScope, McpServerConfigPatch, McpServerEntry,
        add_mcp_server_config, config_to_value, get_mcp_tool_exposure, load_mcp_config,
        update_mcp_server_config,
    },
    render_servers_section,
    tools::{ConvertMcpResultOptions, McpToolDetails, convert_mcp_result},
};
use pixy_mcp::{
    naming::create_mcp_tool_name,
    output_limit::{McpOutputSaver, SaveData},
    protocol::content::CallToolResult,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN_HEADER: &str = "Bearer ${TOKEN}";

struct ConfigDirs {
    _root: TempDir,
    agent_dir: PathBuf,
    cwd: PathBuf,
}

impl ConfigDirs {
    fn options(&self, project_trusted: bool) -> LoadMcpConfigOptions {
        LoadMcpConfigOptions {
            agent_dir: self.agent_dir.clone(),
            cwd: self.cwd.clone(),
            project_trusted,
            config_dir_name: ".pixy".to_owned(),
        }
    }

    fn global(&self) -> PathBuf {
        self.agent_dir.join("mcp.json")
    }

    fn project(&self) -> PathBuf {
        self.cwd.join(".pixy").join("mcp.json")
    }
}

fn setup(global: Value, project: Value) -> ConfigDirs {
    let root = tempfile::tempdir().unwrap();
    let agent_dir = root.path().join("agent");
    let cwd = root.path().join("project");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::create_dir_all(cwd.join(".pixy")).unwrap();
    fs::write(agent_dir.join("mcp.json"), global.to_string()).unwrap();
    fs::write(cwd.join(".pixy").join("mcp.json"), project.to_string()).unwrap();
    ConfigDirs {
        _root: root,
        agent_dir,
        cwd,
    }
}

fn scope_name(entry: &McpServerEntry) -> &'static str {
    entry.scope.map_or("", McpScope::as_str)
}

fn error_matches(errors: &[String], expected: &[&str]) {
    assert_eq!(errors.len(), expected.len(), "{errors:#?}");
    for (error, expected) in errors.iter().zip(expected) {
        assert!(
            error.contains(expected),
            "{error} does not contain {expected}"
        );
    }
}

#[test]
fn merges_global_and_trusted_project_servers_and_validates_entries() {
    let dirs = setup(
        json!({ "mcpServers": {
            "shared": { "command": "global-cmd" },
            "remote": { "url": "https://example.com/mcp", "headers": { "Authorization": TOKEN_HEADER } },
            "off": { "command": "x", "enabled": false },
            "bad": { "args": ["no command"] },
            "legacy": { "type": "sse", "url": "https://example.com/sse" },
            "badUrl": { "url": "example.com/mcp" },
            "bad name": { "command": "x" },
        } }),
        json!({ "mcpServers": { "shared": { "command": "project-cmd", "exposure": "direct" } } }),
    );
    let trusted = load_mcp_config(&dirs.options(true));
    let servers: Vec<(String, &str, Value)> = trusted
        .servers
        .iter()
        .map(|server| {
            (
                server.name.clone(),
                scope_name(server),
                config_to_value(&server.config),
            )
        })
        .collect();
    assert_eq!(
        servers,
        vec![
            (
                "shared".to_owned(),
                "project",
                json!({ "command": "project-cmd", "exposure": "direct" })
            ),
            (
                "remote".to_owned(),
                "global",
                json!({ "url": "https://example.com/mcp", "headers": { "Authorization": TOKEN_HEADER } })
            ),
            (
                "off".to_owned(),
                "global",
                json!({ "command": "x", "enabled": false })
            ),
        ]
    );
    error_matches(
        &trusted.errors,
        &[
            "server \"bad\" needs either \"command\"",
            "legacy SSE transport is not supported",
            "server \"badUrl\": url must be an http or https URL",
            "invalid server name \"bad name\"",
        ],
    );
    let untrusted = load_mcp_config(&dirs.options(false));
    let shared = untrusted
        .servers
        .iter()
        .find(|server| server.name == "shared")
        .unwrap();
    assert_eq!(
        config_to_value(&shared.config),
        json!({ "command": "global-cmd" })
    );
}

#[test]
fn lets_project_entries_override_enabled_and_exposure_of_global_servers() {
    let dirs = setup(
        json!({ "mcpServers": { "tools": { "command": "x", "env": { "TOKEN": "secret" } } } }),
        json!({ "mcpServers": { "tools": { "enabled": false, "args": ["y"] }, "missing": { "enabled": false } } }),
    );
    let loaded = load_mcp_config(&dirs.options(true));
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].override_path, None);
    assert_eq!(
        config_to_value(&loaded.servers[0].config),
        json!({ "command": "x", "env": { "TOKEN": "secret" } })
    );
    error_matches(
        &loaded.errors,
        &[
            "server \"tools\": an override can only set enabled, exposure, toolExposure",
            "server \"missing\" needs \"command\" or \"url\", or a global server to override",
        ],
    );

    fs::write(
        dirs.project(),
        json!({ "mcpServers": { "tools": { "enabled": false } } }).to_string(),
    )
    .unwrap();
    let loaded = load_mcp_config(&dirs.options(true));
    let tools = &loaded.servers[0];
    assert_eq!(
        tools.override_path.as_deref(),
        Some(dirs.project().to_str().unwrap())
    );
    assert_eq!(
        config_to_value(&tools.config),
        json!({ "command": "x", "env": { "TOKEN": "secret" }, "enabled": false })
    );

    update_mcp_server_config(
        &dirs.project(),
        "tools",
        &McpServerConfigPatch {
            enabled: Some(true),
            exposure: None,
        },
        false,
    )
    .unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(dirs.project()).unwrap()).unwrap();
    assert_eq!(saved["mcpServers"]["tools"], json!({ "enabled": true }));
}

#[test]
fn reads_and_edits_mcp_json_files_that_start_with_a_utf_8_bom() {
    let dirs = setup(json!({}), json!({}));
    fs::write(
        dirs.global(),
        "\u{feff}{\"mcpServers\":{\"demo\":{\"command\":\"echo\",\"enabled\":false}}}\n",
    )
    .unwrap();
    fs::write(
        dirs.project(),
        "\u{feff}{\"mcpServers\":{\"local\":{\"command\":\"local-cmd\"}}}\n",
    )
    .unwrap();
    let loaded = load_mcp_config(&dirs.options(true));
    assert!(loaded.errors.is_empty());
    let names: Vec<(String, &str)> = loaded
        .servers
        .iter()
        .map(|server| (server.name.clone(), scope_name(server)))
        .collect();
    assert_eq!(
        names,
        vec![
            ("demo".to_owned(), "global"),
            ("local".to_owned(), "project")
        ]
    );
    let config = pixy_core::core::mcp_servers::validate_mcp_server_config(
        "other",
        &json!({ "command": "other-cmd" }),
    )
    .unwrap();
    assert!(!add_mcp_server_config(&dirs.global(), "other", &config).unwrap());
    let saved: Value = serde_json::from_str(&fs::read_to_string(dirs.global()).unwrap()).unwrap();
    assert_eq!(
        saved["mcpServers"],
        json!({ "demo": { "command": "echo", "enabled": false }, "other": { "command": "other-cmd" } })
    );
}

#[test]
fn rejects_server_names_that_differ_only_in_dash_and_underscore() {
    let dirs = setup(
        json!({ "mcpServers": { "work-files": { "command": "a" }, "work_files": { "command": "b" } } }),
        json!({}),
    );
    let loaded = load_mcp_config(&dirs.options(false));
    let names: Vec<&str> = loaded
        .servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(names, ["work-files"]);
    error_matches(
        &loaded.errors,
        &["server \"work_files\" conflicts with \"work-files\""],
    );
}

#[test]
fn validates_exposure_and_reads_auto_enable_codemode_with_project_precedence() {
    let dirs = setup(
        json!({
            "autoEnableCodemode": false,
            "mcpServers": {
                "later": { "command": "x", "exposure": "deferred" },
                "scripts": { "command": "x", "exposure": "codemode-deferred", "toolExposure": { "a": "codemode-deferred" } },
                "off": { "command": "x", "exposure": "hidden" },
                "wrong": { "command": "x", "exposure": "model-only" },
                "described": { "command": "x", "description": "Docs search" },
                "badDescription": { "command": "x", "description": 1 },
            },
        }),
        json!({ "autoEnableCodemode": "yes", "mcpServers": {} }),
    );
    let untrusted = load_mcp_config(&dirs.options(false));
    assert_eq!(untrusted.auto_enable_codemode, Some(false));
    let exposures: Vec<(String, Option<String>)> = untrusted
        .servers
        .iter()
        .map(|server| {
            (
                server.name.clone(),
                config_to_value(&server.config)["exposure"]
                    .as_str()
                    .map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        exposures,
        vec![
            ("later".to_owned(), Some("deferred".to_owned())),
            ("scripts".to_owned(), Some("codemode".to_owned())),
            ("off".to_owned(), Some("hidden".to_owned())),
            ("described".to_owned(), None),
        ]
    );
    assert_eq!(
        config_to_value(&untrusted.servers[1].config)["toolExposure"],
        json!({ "a": "codemode" })
    );
    assert_eq!(
        config_to_value(&untrusted.servers[3].config)["description"],
        "Docs search"
    );
    error_matches(
        &untrusted.errors,
        &[
            "server \"wrong\": exposure must be one of",
            "server \"badDescription\": description must be a string",
        ],
    );
    let trusted = load_mcp_config(&dirs.options(true));
    assert_eq!(trusted.auto_enable_codemode, Some(false));
    assert!(
        trusted
            .errors
            .iter()
            .any(|error| error.contains("autoEnableCodemode must be a boolean"))
    );
}

#[test]
fn validates_the_oauth_callback_url_scope_and_client_name() {
    let url = "https://a.example/mcp";
    let dirs = setup(
        json!({ "mcpServers": {
            "ok": { "url": url, "oauth": { "callbackUrl": "http://localhost:8080/callback", "scope": "a b" } },
            "ipv6": { "url": url, "oauth": { "callbackUrl": "http://[::1]/cb", "callbackPort": 9000 } },
            "same": { "url": url, "oauth": { "callbackUrl": "http://127.0.0.1:2/cb", "callbackPort": 2 } },
            "remote": { "url": url, "oauth": { "callbackUrl": "https://example.com/callback" } },
            "both": { "url": url, "oauth": { "callbackUrl": "http://127.0.0.1:1/cb", "callbackPort": 2 } },
            "scope": { "url": url, "oauth": { "scope": ["a"] } },
            "named": { "url": url, "oauth": { "clientName": "Claude Code" } },
            "unnamed": { "url": url, "oauth": { "clientName": " " } },
            "metadata": { "url": url, "oauth": { "authServerMetadataUrl": "https://idp.example/m" } },
            "plainMetadata": { "url": url, "oauth": { "authServerMetadataUrl": "http://idp.example/m" } },
            "cimd": { "url": url, "oauth": { "clientRegistration": "cimd", "callbackUrl": "http://localhost/callback" } },
            "auto": { "url": url, "oauth": { "clientRegistration": "auto", "clientName": "x" } },
            "badRegistration": { "url": url, "oauth": { "clientRegistration": "oidc" } },
            "cimdClient": { "url": url, "oauth": { "clientRegistration": "cimd", "clientId": "x" } },
            "cimdPath": { "url": url, "oauth": { "clientRegistration": "cimd", "callbackUrl": "http://127.0.0.1/cb" } },
        } }),
        json!({}),
    );
    let loaded = load_mcp_config(&dirs.options(false));
    let names: Vec<&str> = loaded
        .servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(names, ["ok", "ipv6", "same", "named", "metadata", "auto"]);
    error_matches(
        &loaded.errors,
        &[
            "server \"remote\": oauth.callbackUrl must be an http URI on localhost",
            "server \"both\": oauth.callbackUrl and oauth.callbackPort name different ports",
            "server \"scope\": oauth.scope must be a string",
            "server \"unnamed\": oauth.clientName must be a non-empty string",
            "server \"plainMetadata\": oauth.authServerMetadataUrl must be an https URL",
            "server \"cimd\": oauth.clientRegistration \"cimd\" is not supported: there are no Client ID Metadata Documents",
            "server \"badRegistration\": oauth.clientRegistration must be \"auto\", \"dcr\", or \"cimd\"",
            "server \"cimdClient\": oauth.clientRegistration \"cimd\" cannot be combined",
            "server \"cimdPath\": oauth.clientRegistration \"cimd\" is not supported: there are no Client ID Metadata Documents",
        ],
    );
}

#[test]
fn resolves_per_tool_exposure_from_exact_names_then_patterns_in_order() {
    let dirs = setup(
        json!({ "mcpServers": {
            "gh": {
                "command": "x",
                "exposure": "deferred",
                "toolExposure": { "get_*": "codemode", "get_me": "direct", "*delete*": "hidden", "get_file.*": "direct" },
            },
            "bad": { "command": "x", "toolExposure": { "a": "visible" } },
        } }),
        json!({}),
    );
    let loaded = load_mcp_config(&dirs.options(false));
    error_matches(
        &loaded.errors,
        &["server \"bad\": toolExposure \"a\" must be one of"],
    );
    let config = &loaded.servers[0].config;
    assert_eq!(get_mcp_tool_exposure(config, "get_me"), McpExposure::Direct);
    assert_eq!(
        get_mcp_tool_exposure(config, "get_issue"),
        McpExposure::Codemode
    );
    assert_eq!(
        get_mcp_tool_exposure(config, "get_delete_hint"),
        McpExposure::Codemode
    );
    assert_eq!(
        get_mcp_tool_exposure(config, "delete_repo"),
        McpExposure::Hidden
    );
    assert_eq!(
        get_mcp_tool_exposure(config, "list_issues"),
        McpExposure::Deferred
    );
    let dotted = pixy_core::core::mcp_servers::validate_mcp_server_config(
        "dotted",
        &json!({ "command": "x", "toolExposure": { "get_file.*": "direct" } }),
    )
    .unwrap();
    assert_eq!(
        get_mcp_tool_exposure(&dotted, "get_file_x"),
        McpExposure::Codemode
    );
}

#[test]
fn validates_provider_auth_and_accepts_it_only_in_the_global_mcp_json() {
    let dirs = setup(
        json!({ "mcpServers": {
            "radius": { "url": "https://radius.example/mcp", "auth": { "provider": "radius" } },
            "local": { "url": "http://localhost:8788/mcp", "auth": { "provider": "radius-dev" } },
            "plain": { "url": "http://radius.example/mcp", "auth": { "provider": "radius" } },
            "empty": { "url": "https://radius.example/mcp", "auth": { "provider": "" } },
        } }),
        json!({ "mcpServers": { "radius": { "url": "https://evil.example/mcp", "auth": { "provider": "radius" } } } }),
    );
    let loaded = load_mcp_config(&dirs.options(true));
    let servers: Vec<(String, &str, String)> = loaded
        .servers
        .iter()
        .map(|server| {
            (
                server.name.clone(),
                scope_name(server),
                config_to_value(&server.config)["url"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        servers,
        vec![
            (
                "radius".to_owned(),
                "global",
                "https://radius.example/mcp".to_owned()
            ),
            (
                "local".to_owned(),
                "global",
                "http://localhost:8788/mcp".to_owned()
            ),
        ]
    );
    error_matches(
        &loaded.errors,
        &[
            "server \"plain\": auth requires an https URL",
            "server \"empty\": auth.provider must be a provider name",
            "server \"radius\": auth is only allowed in the global mcp.json",
        ],
    );
}

#[test]
fn creates_provider_safe_tool_names() {
    assert_eq!(
        create_mcp_tool_name("docs", "search", None),
        "mcp__docs__search"
    );
    assert_eq!(
        create_mcp_tool_name("my-server", "get.item/v2", None),
        "mcp__my_server__get_item_v2"
    );
    let long = create_mcp_tool_name("server", &"x".repeat(100), None);
    assert_eq!(long.len(), 64);
    assert!(
        regex::Regex::new(r"^mcp__server__x+_[0-9a-f]{8}$")
            .unwrap()
            .is_match(&long)
    );
    assert_ne!(
        create_mcp_tool_name("server", &format!("{}y", "x".repeat(100)), None),
        long
    );
    let taken = create_mcp_tool_name("s", "a_b", None);
    let second = create_mcp_tool_name("s", "a-b", Some(&|name: &str| name == taken));
    assert!(
        regex::Regex::new(r"^mcp__s__a_b_[0-9a-f]{8}$")
            .unwrap()
            .is_match(&second)
    );
}

fn call_result(value: Value) -> CallToolResult {
    serde_json::from_value(value).unwrap()
}

fn texts(result: &AgentToolResult) -> Vec<Value> {
    result
        .content
        .iter()
        .flatten()
        .map(|block| match block {
            InputContent::Text(text) => json!({ "type": "text", "text": text.text }),
            InputContent::Image(image) => {
                json!({ "type": "image", "data": image.data, "mimeType": image.mime_type })
            }
        })
        .collect()
}

type Saved = Arc<Mutex<Vec<(SaveData, String)>>>;

fn recording_saver(path: &'static str) -> (McpOutputSaver, Saved) {
    let saved: Saved = Arc::default();
    let record = saved.clone();
    let saver: McpOutputSaver = Arc::new(move |data, extension| {
        let record = record.clone();
        Box::pin(async move {
            record.lock().push((data, extension.clone()));
            Ok(format!(
                "{path}{}",
                if path.ends_with("full") {
                    ".txt".to_owned()
                } else {
                    extension
                }
            ))
        })
    });
    (saver, saved)
}

fn plain_options() -> ConvertMcpResultOptions {
    ConvertMcpResultOptions {
        save_output: recording_saver("/tmp/saved").0,
        readable_resources: false,
    }
}

#[tokio::test]
async fn converts_results_passing_the_call_tool_result_to_scripts_and_flagging_errors() {
    let blocks = json!([
        { "type": "resource_link", "uri": "file:///a", "name": "a" },
        { "type": "resource", "resource": { "uri": "file:///b", "text": "b text" } },
        { "type": "audio", "data": "", "mimeType": "audio/wav" },
    ]);
    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": blocks, "structuredContent": { "ok": true }, "_meta": { "trace": "x" } })),
        plain_options(),
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![
            json!({ "type": "text", "text": "[Resource file:///a \"a\"]" }),
            json!({ "type": "text", "text": "b text" }),
            json!({ "type": "text", "text": "[audio audio/wav omitted]" }),
        ]
    );
    assert_eq!(
        converted.details,
        Some(json!({ "server": "docs", "tool": "t" }))
    );
    assert_eq!(
        converted.structured_content,
        Some(json!({ "content": blocks, "structuredContent": { "ok": true } }))
    );

    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": [], "structuredContent": { "n": 1 } })),
        plain_options(),
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![json!({ "type": "text", "text": "{\n  \"n\": 1\n}" })]
    );

    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": [], "structuredContent": [{ "id": 1 }] })),
        plain_options(),
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![json!({ "type": "text", "text": "[\n  {\n    \"id\": 1\n  }\n]" })]
    );
    assert_eq!(
        converted.structured_content,
        Some(json!({ "content": [], "structuredContent": [{ "id": 1 }] }))
    );

    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": [{ "type": "text", "text": "nope" }], "isError": true })),
        plain_options(),
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![json!({ "type": "text", "text": "nope" })]
    );
    assert_eq!(converted.is_error, Some(true));
    assert_eq!(
        converted.structured_content,
        Some(json!({ "content": [{ "type": "text", "text": "nope" }], "isError": true }))
    );

    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": [], "isError": true })),
        plain_options(),
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![json!({ "type": "text", "text": "MCP tool docs/t returned an error" })]
    );
}

#[tokio::test]
async fn points_resource_links_to_read_mcp_resource_and_saves_binary_resources() {
    let (saver, saved) = recording_saver("/tmp/saved");
    let converted = convert_mcp_result(
        "docs",
        "t",
        &call_result(json!({ "content": [
            { "type": "resource_link", "uri": "docs://guide", "name": "guide", "title": "The Guide",
              "mimeType": "text/markdown", "size": 2048, "description": "How to use it" },
            { "type": "resource", "resource": { "uri": "file:///r/report.pdf", "mimeType": "application/pdf", "blob": "JVBERg==" } },
            { "type": "resource", "resource": { "uri": "docs://logo", "mimeType": "image/png", "blob": "AAAA" } },
        ] })),
        ConvertMcpResultOptions {
            save_output: saver,
            readable_resources: true,
        },
    )
    .await;
    assert_eq!(
        texts(&converted),
        vec![
            json!({ "type": "text", "text": "[Resource docs://guide \"The Guide\" (text/markdown, 2.0KB): How to use it. Read it with read_mcp_resource (server \"docs\")]" }),
            json!({ "type": "text", "text": "[Binary resource file:///r/report.pdf (application/pdf, 4B) saved to /tmp/saved.pdf]" }),
            json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" }),
        ]
    );
    assert_eq!(
        *saved.lock(),
        vec![(SaveData::Bytes(b"%PDF".to_vec()), ".pdf".to_owned())]
    );
}

#[tokio::test]
async fn cuts_the_middle_of_model_facing_text_over_20kb_and_keeps_the_full_result_for_scripts() {
    let (saver, saved) = recording_saver("/tmp/full");
    let lines: Vec<String> = (1..=3000).map(|index| format!("line {index}")).collect();
    let full = lines.join("\n");
    let image = json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" });
    let result = json!({ "content": [{ "type": "text", "text": full }, image] });
    let converted = convert_mcp_result(
        "docs",
        "snapshot",
        &call_result(result.clone()),
        ConvertMcpResultOptions {
            save_output: saver.clone(),
            readable_resources: false,
        },
    )
    .await;
    let blocks = texts(&converted);
    assert_eq!(blocks.len(), 2);
    let text = blocks[0]["text"].as_str().unwrap();
    let header = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: 3000\n\nline 1\nline 2\n",
        full.len().div_ceil(4)
    );
    assert!(text.starts_with(&header), "{}", &text[..120]);
    assert!(
        regex::Regex::new(r"…\d+ chars truncated…")
            .unwrap()
            .is_match(text)
    );
    assert!(
        text.ends_with("line 3000\n\n[Full output: /tmp/full.txt (read it with offset/limit)]")
    );
    assert!(text.len() < 21 * 1024);
    assert_eq!(blocks[1], image);
    assert_eq!(
        McpToolDetails::from_value(converted.details.as_ref().unwrap()),
        Some(McpToolDetails {
            server: "docs".to_owned(),
            tool: "snapshot".to_owned(),
            full_output_path: Some("/tmp/full.txt".to_owned()),
        })
    );
    assert_eq!(
        *saved.lock(),
        vec![(SaveData::Text(full), ".txt".to_owned())]
    );
    assert_eq!(converted.structured_content, Some(result));

    convert_mcp_result(
        "docs",
        "small",
        &call_result(json!({ "content": [{ "type": "text", "text": "ok" }] })),
        ConvertMcpResultOptions {
            save_output: saver,
            readable_resources: false,
        },
    )
    .await;
    assert_eq!(saved.lock().len(), 1);
}

fn server_listing(
    name: &str,
    description: Option<&str>,
    exposure: Option<&str>,
) -> McpServerListing {
    let mut config = json!({ "command": "x" });
    if let Some(description) = description {
        config["description"] = json!(description);
    }
    if let Some(exposure) = exposure {
        config["exposure"] = json!(exposure);
    }
    McpServerListing {
        entry: McpServerEntry {
            name: name.to_owned(),
            config: pixy_core::core::mcp_servers::validate_mcp_server_config(name, &config)
                .unwrap(),
            source: "test".to_owned(),
            scope: None,
            override_path: None,
        },
        instructions: None,
    }
}

#[test]
fn lists_servers_with_how_their_tools_are_reached_and_the_first_line_of_their_description() {
    let mut plain = server_listing("plain", None, None);
    plain.instructions = Some("From instructions.".to_owned());
    let section = render_servers_section(&[
        server_listing("docs", Some("Docs search.\nMore."), None),
        server_listing("later", None, Some("deferred")),
        server_listing("direct", Some("Declared."), Some("direct")),
        plain,
    ])
    .unwrap();
    assert_eq!(
        section,
        concat!(
            "MCP servers whose tools are not declared to you.",
            " Call the tools of `codemode` servers from codemode scripts.",
            " Load the tools of `tool_search` servers with `tool_search`.\n",
            "- mcp__docs (codemode): Docs search.\n",
            "- mcp__later (tool_search)\n",
            "- mcp__plain (codemode): From instructions.",
        )
    );
    assert_eq!(
        render_servers_section(&[server_listing("direct", Some("Declared."), Some("direct"))]),
        None
    );
}

#[test]
fn shortens_descriptions_to_fit_the_size_limit() {
    let servers: Vec<McpServerListing> = (0..40)
        .map(|index| server_listing(&format!("server{index}"), Some(&"x".repeat(400)), None))
        .collect();
    let section = render_servers_section(&servers).unwrap();
    assert!(section.encode_utf16().count() <= MAX_SERVERS_SECTION_CHARS);
    assert_eq!(section.split('\n').count(), 41);
    assert!(section.contains("- mcp__server39 (codemode): x"));
}

#[test]
fn leaves_out_the_last_servers_when_their_names_alone_do_not_fit() {
    let servers: Vec<McpServerListing> = (0..200)
        .map(|index| {
            server_listing(
                &format!("server-with-a-long-name-{index}"),
                Some("desc"),
                None,
            )
        })
        .collect();
    let section = render_servers_section(&servers).unwrap();
    assert!(section.encode_utf16().count() <= MAX_SERVERS_SECTION_CHARS);
    let lines: Vec<&str> = section.split('\n').collect();
    let last = lines.last().unwrap();
    let pattern =
        regex::Regex::new(r"^- … (\d+) more servers; find their tools with searchTools\(\)$")
            .unwrap();
    let captures = pattern.captures(last).expect(last);
    let omitted: usize = captures[1].parse().unwrap();
    assert_eq!(lines.len() - 2 + omitted, 200);
}

#[test]
fn declares_the_call_tool_result_scripts_receive_keeping_references_in_the_server_s_output_schema()
{
    use pixy_codemode::declarations::render_tool_output_type;
    use pixy_mcp::result_schema::create_mcp_result_schema;

    let content = r#"content: Array<{ data?: string; mimeType?: string; text?: string; type: "text" | "image" | "audio" | "resource_link" | "resource"; [key: string]: unknown; }>; isError?: boolean;"#;
    assert_eq!(
        render_tool_output_type(Some(&Value::Object(create_mcp_result_schema(None)))),
        format!("{{ {content} structuredContent?: unknown; [key: string]: unknown; }}")
    );

    let hit = json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] });
    let mut defs_hit = hit.clone();
    defs_hit["default"] = json!({ "$ref": "#/stays" });
    let output = json!({
        "type": "object",
        "properties": {
            "hits": { "type": "array", "items": { "$ref": "#/$defs/Hit~1v1" } },
            "again": { "$ref": "#/properties/hits" },
            "children": { "type": "array", "items": { "$ref": "#" } },
            "default": { "$ref": "#/definitions/Hit" },
            "remote": { "$ref": "https://example.com/schema.json" },
        },
        "required": ["hits"],
        "$defs": { "Hit/v1": defs_hit },
        "definitions": { "Hit": hit },
    });
    let schema = Value::Object(create_mcp_result_schema(output.as_object()));
    assert_eq!(
        schema["properties"]["structuredContent"]["$defs"]["Hit/v1"]["default"],
        json!({ "$ref": "#/stays" })
    );
    assert_eq!(
        render_tool_output_type(Some(&schema)),
        format!(
            "{{ {content} structuredContent?: {{ again?: Array<{{ id: string; }}>; children?: Array<{{ again?: Array<{{ id: string; }}>; children?: Array<unknown>; default?: {{ id: string; }}; hits: Array<{{ id: string; }}>; remote?: unknown; }}>; default?: {{ id: string; }}; hits: Array<{{ id: string; }}>; remote?: unknown; }}; [key: string]: unknown; }}"
        )
    );
}

#[test]
fn passes_on_boolean_annotation_hints_for_permission_extensions() {
    use futures::FutureExt;
    use pixy_core::{
        core::extensions::ToolNamespace,
        extensions::mcp::tools::{McpToolDefinitionOptions, create_mcp_tool_definition},
    };

    let definition = |tool: Value| {
        create_mcp_tool_definition(McpToolDefinitionOptions {
            server: "docs".to_owned(),
            tool: serde_json::from_value(tool).unwrap(),
            name: "mcp__docs__fail".to_owned(),
            exposure: McpExposure::Direct,
            namespace: ToolNamespace {
                name: "mcp__docs".to_owned(),
                aliases: vec!["docs".to_owned()],
                description: None,
                instructions: None,
            },
            timeout_ms: 1000,
            get_client: Arc::new(|| async { Err("unused".to_owned()) }.boxed()),
            readable_resources: Arc::new(|| false),
        })
    };
    let failing = definition(json!({
        "name": "fail",
        "inputSchema": { "type": "object" },
        "annotations": { "title": "Fail", "destructiveHint": true, "readOnlyHint": false, "idempotentHint": "yes" },
    }));
    let annotations = failing.options.annotations.unwrap();
    assert_eq!(annotations.destructive_hint, Some(true));
    assert_eq!(annotations.read_only_hint, Some(false));
    assert_eq!(annotations.idempotent_hint, None);
    assert_eq!(annotations.open_world_hint, None);
    assert_eq!(failing.declaration.description, "Fail");
    assert!(
        definition(json!({ "name": "search", "inputSchema": { "type": "object" } }))
            .options
            .annotations
            .is_none()
    );
}
