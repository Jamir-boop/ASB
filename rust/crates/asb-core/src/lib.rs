//! The shared parts of ASB: paths, JavaScript semantics, SQLite, safe file access, processes, and kitty.
//!
//! This crate is synchronous. Async code calls it in `tokio::task::spawn_blocking`.

pub mod activity;
pub mod agy;
pub mod app_raise;
pub mod bridge_rows;
pub mod chat;
pub mod classification;
pub mod claude;
pub mod codex;
pub mod concurrency;
pub mod connector;
pub mod connector_accounts;
pub mod data_cache;
pub mod focus;
pub mod folder;
pub mod hook_install;
pub mod insights;
pub mod js;
pub mod kitty_paste;
pub mod kitty_window;
pub mod limits;
pub mod linux_system;
pub mod local_http;
#[cfg(windows)]
pub mod loopback;
pub mod machine_group;
pub mod machine_update;
pub mod mcode;
pub mod memory_trim;
pub mod message_text;
pub mod names;
pub mod node_url;
pub mod opencode;
pub mod opencode_app;
pub mod opener;
pub mod package_files;
pub mod path;
pub mod phone_files;
pub mod pi;
pub mod platform;
pub mod platform_paths;
pub mod positions;
pub mod positions_api;
pub mod process;
pub mod program;
pub mod reader;
pub mod references;
pub mod requests;
pub mod resume;
pub mod row;
pub mod runtime_text;
pub mod safe_file;
pub mod sources;
pub mod sqlite;
pub mod text;
pub mod thread;
#[cfg(unix)]
pub mod unix_socket;
pub mod uri;
pub mod usage;
