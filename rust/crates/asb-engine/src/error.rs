//! An error with the HTTP status of its reply.

use std::fmt;

/// `Object.assign(new Error(message), { statusCode, expose })`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpError {
    pub status_code: u16,
    pub message: String,
    /// The reply can have the message.
    pub expose: bool,
}

impl HttpError {
    pub fn new(status_code: u16, message: impl Into<String>) -> Self {
        Self { status_code, message: message.into(), expose: false }
    }

    pub fn exposed(self) -> Self {
        Self { expose: true, ..self }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}
