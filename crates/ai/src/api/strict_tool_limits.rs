pub(super) fn is_strict_tool_limit_error(message: &str) -> bool {
    [
        "The compiled grammar is too large",
        "Too many strict tools (",
        "Schemas contains too many parameters with union types (",
    ]
    .iter()
    .any(|limit| message.contains(limit))
}
