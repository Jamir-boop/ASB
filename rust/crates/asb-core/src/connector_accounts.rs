//! The AI accounts of `asb connector`: their apps and titles (`src/connector-accounts.mjs`).

use std::sync::LazyLock;

use regex::Regex;

use crate::text::compact_inline_text;

/// The ID and the name of each app.
pub const CONNECTOR_APPS: [(&str, &str); 3] =
    [("claude-duet", "Claude Duet"), ("chatgpt", "ChatGPT"), ("other", "AI account")];

/// A title of 1 to 40 code points on one line, or `None`.
pub fn check_connector_title(value: &str) -> Option<String> {
    static BAD_CHAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u{2028}\u{2029}]").expect("a constant pattern"));
    if BAD_CHAR.is_match(value) {
        return None;
    }
    let title = compact_inline_text(value);
    (1..=40).contains(&title.chars().count()).then_some(title)
}

pub fn valid_connector_app(app: &str) -> bool {
    CONNECTOR_APPS.iter().any(|(id, _)| *id == app)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectorAccount {
    pub label: String,
    pub app: &'static str,
    pub app_name: &'static str,
    pub title: String,
}

/// The account of a label and its saved entry (`accountOf`, `connectorIdentity`). An entry with a bad or no `app` is Claude Duet, and one
/// with a bad or no `title` has its label as the title. A saved value that is no text counts as none.
pub fn account_of(label: &str, app: Option<&str>, title: Option<&str>) -> ConnectorAccount {
    let (app, app_name) = CONNECTOR_APPS.into_iter().find(|(id, _)| Some(*id) == app).unwrap_or(CONNECTOR_APPS[0]);
    let title = title.and_then(check_connector_title).unwrap_or_else(|| label.to_owned());
    ConnectorAccount { label: label.to_owned(), app, app_name, title }
}
