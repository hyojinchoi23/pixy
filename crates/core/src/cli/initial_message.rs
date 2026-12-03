use pixy_ai::types::ImageContent;

use super::args::Args;

pub struct InitialMessageInput<'a> {
    pub parsed: &'a mut Args,
    pub file_text: Option<&'a str>,
    pub file_images: Option<Vec<ImageContent>>,
    pub stdin_content: Option<&'a str>,
}

pub struct InitialMessageResult {
    pub initial_message: Option<String>,
    pub initial_images: Option<Vec<ImageContent>>,
}

pub fn build_initial_message(input: InitialMessageInput<'_>) -> InitialMessageResult {
    let mut message = input.stdin_content.map(str::to_owned);
    if let Some(text) = input.file_text.filter(|text| !text.is_empty()) {
        message.get_or_insert_default().push_str(text);
    }
    if !input.parsed.messages.is_empty() {
        message
            .get_or_insert_default()
            .push_str(&input.parsed.messages.remove(0));
    }
    InitialMessageResult {
        initial_message: message,
        initial_images: input.file_images.filter(|images| !images.is_empty()),
    }
}
