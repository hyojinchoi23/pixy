//! Program Resume Protocol (OSC 7577): a program tells the terminal which command brings it back after the
//! terminal restarts. Reports are authenticated with a token the terminal puts in the environment, so output
//! that merely passes through the terminal (`cat`, logs, `ssh`) cannot register commands.
//!
//! Spec: <https://www.superlogical.com/rex/docs/build/program-resume>

use std::collections::HashMap;
use std::fmt::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use crate::js;
use crate::node_path::is_absolute;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramResumeCommand {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgramResumeSender {
    pub token: String,
    pub pid: u32,
    pub time: f64,
}

const PROGRAM_RESUME_TOKEN_ENV: &str = "OSC7577_TOKEN";

pub fn take_program_resume_token(env: &mut HashMap<String, String>) -> Option<String> {
    env.remove(PROGRAM_RESUME_TOKEN_ENV)
        .filter(|token| !token.is_empty())
}

const MAX_SEQUENCE_BYTES: usize = 2048;
const MAX_ARGV_ELEMENTS: usize = 64;

pub fn format_program_resume(
    command: &ProgramResumeCommand,
    sender: &ProgramResumeSender,
) -> Option<String> {
    if !is_reportable_command(command) {
        return None;
    }
    let argv = command
        .argv
        .iter()
        .map(|argument| encode_text(argument))
        .collect::<Vec<_>>()
        .join(",");
    let mut pairs = vec![format!("argv={argv}")];
    if let Some(cwd) = &command.cwd {
        pairs.push(format!("cwd={}", encode_text(cwd)));
    }
    let sequence = format_report(&pairs, sender);
    (sequence.len() <= MAX_SEQUENCE_BYTES).then_some(sequence)
}

pub fn format_program_resume_clear(sender: &ProgramResumeSender) -> String {
    format_report(&["clear=1".to_string()], sender)
}

fn format_report(pairs: &[String], sender: &ProgramResumeSender) -> String {
    let mut parts = vec![
        format!("pid={}", sender.pid),
        format!("time={}", js::number_string(sender.time)),
    ];
    parts.extend(pairs.iter().cloned());
    let body = parts.join(":");
    let digest = Sha256::digest(format!("{body}:{}", sender.token).as_bytes());
    let mut mac = String::with_capacity(64);
    for byte in digest {
        let _ = write!(mac, "{byte:02x}");
    }
    format!("\x1b]7577;{body}:mac={mac}\x1b\\")
}

fn is_reportable_text(text: &str) -> bool {
    !text
        .chars()
        .any(|ch| matches!(ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
}

fn is_reportable_command(command: &ProgramResumeCommand) -> bool {
    let Some(program) = command.argv.first() else {
        return false;
    };
    if command.argv.len() > MAX_ARGV_ELEMENTS {
        return false;
    }
    let is_bare_name =
        !program.is_empty() && !program.starts_with('-') && !program.contains(['\\', '/']);
    if !is_bare_name && !is_absolute(program) {
        return false;
    }
    if let Some(cwd) = &command.cwd
        && !(is_absolute(cwd) && is_reportable_text(cwd))
    {
        return false;
    }
    command
        .argv
        .iter()
        .all(|argument| is_reportable_text(argument))
}

fn encode_text(text: &str) -> String {
    STANDARD.encode(text)
}
