use pixy_core::core::exec::MAX_STRING_LENGTH;
use serde_json::json;

use crate::plugin_support::{Plugins, tool_details};

const EXEC_PLUGIN: &str = r#"
export default function (pixy) {
  pixy.registerTool({
    name: "exec",
    label: "exec",
    description: "exec",
    parameters: { type: "object", properties: {} },
    async execute(_id, params) {
      const options = {};
      if (params.maxBuffer !== undefined) options.maxBuffer = Number(params.maxBuffer);
      try {
        const result = await pixy.exec(params.command, params.args ?? [], options);
        return { content: [], details: { ok: result } };
      } catch (error) {
        return { content: [], details: { error: { name: error.name, message: error.message } } };
      }
    },
  });
}
"#;

async fn assert_rejected(max_buffer: &str) {
    let plugins = Plugins::new();
    let runner = plugins.load(&[EXEC_PLUGIN]);
    let details = tool_details(
        &runner,
        "exec",
        json!({ "command": "pixy-command-that-does-not-exist-11360", "maxBuffer": max_buffer }),
    )
    .await;
    assert!(details.get("ok").is_none(), "{details}");
    assert_eq!(details["error"]["name"], "RangeError", "{details}");
    assert!(
        details["error"]["message"]
            .as_str()
            .unwrap()
            .contains("maxBuffer must be an integer between 0 and"),
        "{details}"
    );
}

#[tokio::test]
async fn rejects_invalid_max_buffer_negative_one() {
    assert_rejected("-1").await;
}

#[tokio::test]
async fn rejects_invalid_max_buffer_fraction() {
    assert_rejected("0.5").await;
}

#[tokio::test]
async fn rejects_invalid_max_buffer_nan() {
    assert_rejected("NaN").await;
}

#[tokio::test]
async fn rejects_invalid_max_buffer_infinity() {
    assert_rejected("Infinity").await;
}

#[tokio::test]
async fn rejects_invalid_max_buffer_negative_infinity() {
    assert_rejected("-Infinity").await;
}

#[tokio::test]
async fn rejects_invalid_max_buffer_above_the_string_limit() {
    assert_rejected(&(MAX_STRING_LENGTH + 1).to_string()).await;
}

#[tokio::test]
async fn executes_with_the_default_cap_when_the_runtime_string_limit_is_below_the_default() {
    use pixy_core::core::extensions::{ExecOptions, ExecRequest};

    let plugins = Plugins::new();
    let result = pixy_core::core::exec::exec_command(
        &plugins.environment(),
        ExecRequest {
            command: "sh".to_owned(),
            args: vec!["-c".to_owned(), "printf ok".to_owned()],
            options: ExecOptions::default(),
        },
    )
    .await
    .unwrap();

    assert_eq!(result.stdout, "ok");
    assert_eq!(result.code, 0);
    assert!(!result.killed && !result.truncated);
}
