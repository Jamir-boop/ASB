//! The connector files (`scripts/asb-connector.mjs`, `src/connector-inbox.mjs`): the config, the inbox, and the usage.
//!
//! Synchronous. The inbox lock sleeps in the caller, on a blocking thread, never on the engine runtime thread.

mod config;
mod inbox;
mod store;
mod usage;

pub use config::{
    ConfigError, connector_path, https_origin, read_config, save_config, tested_text, upgrade_config, valid_config,
    valid_entry, write_config,
};
pub use inbox::{
    Field, INBOX_DROP_MS, INBOX_PAGE_SIZE, InboxError, InboxMessage, LockWait, MAX_INBOX_FROM, MAX_INBOX_MESSAGES,
    MAX_INBOX_TEXT, ack_inbox, connector_inbox_dir, connector_inbox_summary, fields_of, inbox_tail, message_fields,
    queue_inbox_message, read_inbox, remove_inbox,
};
pub use store::write_exclusive;
pub use usage::{UsageUpdate, client_name, forget_usage, read_usage, record_use, usage_of, usage_path, write_usage};
