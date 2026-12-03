use std::sync::{Arc, Mutex};

use pixy_mcp::output_limit::{MCP_OUTPUT_MAX_BYTES, McpOutputSaver, SaveData, limit_mcp_content};
use pixy_mcp::protocol::content::LlmContent;

fn image() -> LlmContent {
    LlmContent::Image {
        data: "AAAA".into(),
        mime_type: "image/png".into(),
    }
}

fn text_of(content: &[LlmContent]) -> String {
    match content.first() {
        Some(LlmContent::Text { text }) => text.clone(),
        _ => panic!("expected a text block first"),
    }
}

type Saved = Arc<Mutex<Vec<(SaveData, String)>>>;

fn saver(saved: &Saved, outcome: Result<String, String>) -> McpOutputSaver {
    let saved = saved.clone();
    Arc::new(move |data, extension| {
        saved.lock().expect("saved").push((data, extension));
        let outcome = outcome.clone();
        Box::pin(async move { outcome })
    })
}

#[tokio::test]
async fn returns_content_within_the_limit_as_it_is_without_saving() {
    let content = vec![LlmContent::text("x".repeat(MCP_OUTPUT_MAX_BYTES)), image()];
    let saved: Saved = Arc::default();
    let save = saver(&saved, Ok("/tmp/full.txt".into()));
    let limited = limit_mcp_content(content.clone(), Some(&save)).await;
    assert_eq!(limited.content, content);
    assert_eq!(limited.full_output_path, None);
    assert!(saved.lock().expect("saved").is_empty());
}

#[tokio::test]
async fn cuts_the_middle_of_longer_text_saves_the_full_text_and_keeps_images() {
    let full = (0..3000)
        .map(|index| format!("line {}", index + 1))
        .collect::<Vec<_>>()
        .join("\n");
    let split = 100 + full[100..].find('\n').expect("newline");
    let saved: Saved = Arc::default();
    let save = saver(&saved, Ok("/tmp/full.txt".into()));
    let limited = limit_mcp_content(
        vec![
            LlmContent::text(full[..split].to_owned()),
            image(),
            LlmContent::text(full[split + 1..].to_owned()),
        ],
        Some(&save),
    )
    .await;
    assert_eq!(
        *saved.lock().expect("saved"),
        vec![(SaveData::Text(full.clone()), ".txt".to_owned())]
    );
    assert_eq!(limited.full_output_path.as_deref(), Some("/tmp/full.txt"));
    assert_eq!(limited.content.len(), 2);
    assert_eq!(limited.content[1], image());
    let text = text_of(&limited.content);
    let header = format!(
        "Warning: truncated output (original token count: {})\nTotal output lines: 3000\n\nline 1\nline 2\n",
        full.len().div_ceil(4)
    );
    assert!(text.starts_with(&header), "{}", &text[..120]);
    assert!(text.contains("chars truncated…"));
    assert!(
        text.ends_with("line 3000\n\n[Full output: /tmp/full.txt (read it with offset/limit)]")
    );
    assert!(text.len() < MCP_OUTPUT_MAX_BYTES + 1024);
}

#[tokio::test]
async fn reports_a_failed_save_and_names_no_file_without_a_saver() {
    let content = vec![LlmContent::text("y".repeat(MCP_OUTPUT_MAX_BYTES + 1))];
    let saved: Saved = Arc::default();
    let failing = saver(&saved, Err("disk full".into()));
    let failed = limit_mcp_content(content.clone(), Some(&failing)).await;
    assert_eq!(failed.full_output_path, None);
    assert!(text_of(&failed.content).ends_with("\n\n[Could not save the full output: disk full]"));

    let unsaved = limit_mcp_content(content, None).await;
    assert_eq!(unsaved.full_output_path, None);
    let text = text_of(&unsaved.content);
    assert!(text.starts_with("Warning: truncated output "));
    assert!(text.contains("chars truncated…y"));
    assert!(text.ends_with('y'));
}

#[tokio::test]
async fn cuts_multi_byte_text_only_at_character_boundaries() {
    let text = format!("a{}end", "é".repeat(20_000));
    let limited = text_of(
        &limit_mcp_content(vec![LlmContent::text(text.clone())], None)
            .await
            .content,
    );
    assert!(!limited.contains('\u{FFFD}'));
    assert!(limited.ends_with("end"));
    let body = &limited[limited.find("\n\n").expect("blank line") + 2..];
    let start = body.find('…').expect("marker start");
    let after = &body[start + '…'.len_utf8()..];
    let digits = after
        .find(|c: char| !c.is_ascii_digit())
        .expect("digits end");
    let removed: usize = after[..digits].parse().expect("count");
    let marker = format!("…{removed} chars truncated…");
    let (head, tail) = body.split_once(&marker).expect("marker");
    assert!(head.len() <= MCP_OUTPUT_MAX_BYTES / 2);
    assert!(tail.len() <= MCP_OUTPUT_MAX_BYTES / 2);
    assert_eq!(
        head.chars().count() + tail.chars().count() + removed,
        text.chars().count()
    );
}
