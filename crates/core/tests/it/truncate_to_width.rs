use pixy_tui::utils::{truncate_to_width, visible_width};

fn truncate(message: &str, max_width: f64) -> String {
    truncate_to_width(message, max_width, "...", false).unwrap()
}

#[test]
fn should_truncate_messages_with_unicode_characters_correctly() {
    let message = "✔ script to run › dev $ concurrently \"vite\" \"node --import tsx ./";
    let max_width = 67.0 - 2.0;
    assert!(visible_width(&truncate(message, max_width)) <= max_width);
}

#[test]
fn should_handle_emoji_characters() {
    let message = "🎉 Celebration! 🚀 Launch 📦 Package ready for deployment now";
    let max_width = 40.0 - 2.0;
    assert!(visible_width(&truncate(message, max_width)) <= max_width);
}

#[test]
fn should_handle_mixed_ascii_and_wide_characters() {
    let message = "Hello 世界 Test 你好 More text here that is long";
    let max_width = 30.0 - 2.0;
    assert!(visible_width(&truncate(message, max_width)) <= max_width);
}

#[test]
fn should_not_truncate_messages_that_fit() {
    let message = "Short message";
    let max_width = 50.0 - 2.0;
    let truncated = truncate(message, max_width);
    assert_eq!(truncated, message);
    assert!(visible_width(&truncated) <= max_width);
}

#[test]
fn should_add_ellipsis_when_truncating() {
    let message = "This is a very long message that needs to be truncated";
    let max_width = 30.0 - 2.0;
    let truncated = truncate(message, max_width);
    assert!(truncated.contains("..."));
    assert!(visible_width(&truncated) <= max_width);
}

#[test]
fn should_handle_the_exact_crash_case_from_issue_report() {
    let message = "✔ script to run › dev $ concurrently \"vite\" \"node --import tsx ./server.ts\"";
    let terminal_width = 67.0;
    let cursor_width = 2.0;
    let truncated = truncate(message, terminal_width - cursor_width);
    assert!(visible_width(&truncated) + cursor_width <= terminal_width);
}
