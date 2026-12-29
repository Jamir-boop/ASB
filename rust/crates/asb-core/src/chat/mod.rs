//! The chat of one session, read-only: the newest turns of its transcript or database (contract P1), and one short line for each tool call
//! (contract T). Nothing is cached: the text exists only during the call. The engine runs these readers on a blocking thread.

use std::fmt;
use std::io;

use crate::js::NoPrimitive;
use crate::process::error_code;
use crate::runtime_text::sqlite_message;

pub mod agy;
pub mod claude;
pub mod codex;
pub mod mcode;
pub mod opencode;
pub mod page;
pub mod pi;

/// `Invalid chat cursor.`
pub const INVALID_CHAT_CURSOR: &str = "Invalid chat cursor.";
const NO_CHAT: &str = "No chat for this session.";

/// Why a chat has no reply. No text of a chat is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatError {
    /// `INVALID_CHAT_CURSOR`
    InvalidCursor,
    /// ENOENT: the transcript or database is not there.
    Missing(String),
    /// Each other error. The code is empty when the error of the baseline has none.
    Other { code: String, message: String },
}

impl ChatError {
    fn coded(code: &str, message: impl Into<String>) -> Self {
        Self::Other { code: code.to_owned(), message: message.into() }
    }

    fn new(message: impl Into<String>) -> Self {
        Self::coded("", message)
    }
}

impl fmt::Display for ChatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidCursor => INVALID_CHAT_CURSOR,
            Self::Missing(message) | Self::Other { message, .. } => message,
        })
    }
}

impl std::error::Error for ChatError {}

impl From<io::Error> for ChatError {
    fn from(error: io::Error) -> Self {
        match error_code(&error) {
            code if code == "ENOENT" => Self::Missing(error.to_string()),
            code => Self::Other { code, message: error.to_string() },
        }
    }
}

impl From<rusqlite::Error> for ChatError {
    fn from(error: rusqlite::Error) -> Self {
        Self::coded("ERR_SQLITE_ERROR", sqlite_message(&error))
    }
}

impl From<NoPrimitive> for ChatError {
    fn from(error: NoPrimitive) -> Self {
        Self::new(error.to_string())
    }
}
