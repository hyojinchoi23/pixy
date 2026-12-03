#![forbid(unsafe_code)]

use pixy_tui::keys::{self, Keyboard, TerminalEnvironment};
use serde_json::Value;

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

fn codepoint_string(codepoint: u32) -> Option<Value> {
    let units = match u16::try_from(codepoint) {
        Ok(unit) => vec![unit],
        Err(_) => char::from_u32(codepoint)?
            .encode_utf16(&mut [0; 2])
            .to_vec(),
    };
    Some(crate::js::utf16_string(&units))
}

pub fn decode_kitty_printable(data: String) -> Result<Option<Value>, String> {
    Ok(keys::decode_kitty_printable_codepoint(&data).and_then(codepoint_string))
}

pub fn decode_printable_key(data: String) -> Result<Option<Value>, String> {
    Ok(keys::decode_printable_key_codepoint(&data).and_then(codepoint_string))
}
