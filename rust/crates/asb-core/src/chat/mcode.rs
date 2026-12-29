//! The chat of one MiniMax Code session file (`src/mcode-chat.mjs`): Pi messages in the `message` of each line.

use super::ChatError;
use super::page::{ChatOptions, ChatPage};
use super::pi::read_message_file;

/// `readMcodeChat`
pub fn read_mcode_chat(file: &str, options: &ChatOptions) -> Result<ChatPage, ChatError> {
    read_message_file(file, options, |entry| &entry["message"])
}
