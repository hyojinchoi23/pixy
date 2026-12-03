#![forbid(unsafe_code)]

use pixy_tui::keys::{self, Keyboard, TerminalEnvironment};

pub fn is_kitty_protocol_active() -> Result<bool, String> {
    Ok(Keyboard::default().is_kitty_protocol_active())
}

pub fn is_key_release(data: String) -> Result<bool, String> {
    Ok(keys::is_key_release(&data))
}

pub fn is_key_repeat(data: String) -> Result<bool, String> {
    Ok(keys::is_key_repeat(&data))
}

pub fn parse_key(data: String) -> Result<Option<String>, String> {
    Ok(Keyboard::default().parse_key(&data, TerminalEnvironment::default()))
}

pub fn decode_kitty_printable(data: String) -> Result<Option<String>, String> {
    Ok(keys::decode_kitty_printable(&data).map(String::from))
}

pub fn decode_printable_key(data: String) -> Result<Option<String>, String> {
    Ok(keys::decode_printable_key(&data).map(String::from))
}
