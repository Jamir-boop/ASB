//! The chat readers and the messages between sessions. All data is made up.

mod activity_messages;
mod agy_chat;
#[cfg(unix)]
mod chat_values;
mod claude_chat;
mod claude_messages;
mod codex_chat;
mod mcode_chat;
mod opencode_chat;
mod pi_chat;

use std::fs;
use std::path::Path;

use asb_core::chat::page::{ChatOptions, ChatPage, valid_chat_reply};
use asb_core::js::{self, Lossless};
use serde_json::Value;

/// A time in the made-up minute.
fn iso(second: usize) -> String {
    format!("2026-11-01T00:00:{second:02}.000Z")
}

fn ms(second: usize) -> i64 {
    js::date_parse("2026-11-01T00:00:00.000Z").unwrap() + second as i64 * 1000
}

fn jsonl(records: impl IntoIterator<Item = Value>) -> String {
    records.into_iter().map(|record| js::stringify(&record) + "\n").collect()
}

fn write(file: impl AsRef<Path>, records: impl IntoIterator<Item = Value>) {
    fs::write(file, jsonl(records)).unwrap();
}

fn append(file: impl AsRef<Path>, text: &str) {
    use std::io::Write;
    fs::OpenOptions::new().append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
}

const PLAIN: ChatOptions = ChatOptions { limit: 30, tools: false, before: None };
const TOOLS: ChatOptions = ChatOptions { limit: 30, tools: true, before: None };

fn limit(limit: usize) -> ChatOptions<'static> {
    ChatOptions { limit, ..PLAIN }
}

fn before(page: &ChatPage) -> ChatOptions<'_> {
    ChatOptions { before: page.older.as_deref(), ..PLAIN }
}

/// The page, which must pass the check of a member reply.
#[track_caller]
fn valid(page: ChatPage) -> ChatPage {
    assert!(valid_chat_reply(&Lossless::from(page.reply("codex-thread-1"))));
    page
}

fn field<'a>(page: &'a ChatPage, name: &str) -> Vec<&'a str> {
    page.turns.iter().map(|turn| turn[name].as_str().unwrap_or("-")).collect()
}

/// `role: text` of each turn.
fn roles(page: &ChatPage) -> Vec<String> {
    field(page, "role").iter().zip(field(page, "text")).map(|(role, text)| format!("{role}: {text}")).collect()
}

/// `Turn <first>`, and the next ones.
fn numbered(first: usize, count: usize) -> Vec<String> {
    (first..first + count).map(|number| format!("Turn {number}")).collect()
}

fn json_text(page: &ChatPage) -> String {
    js::stringify(&page.to_value())
}

#[track_caller]
fn assert_hidden(page: &ChatPage, markers: &[&str]) {
    let text = json_text(page);
    for marker in markers {
        assert!(!text.contains(marker), "{marker}");
    }
}
