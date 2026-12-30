//! The ported tests of the baseline, one module for each baseline test file. One program for all of them keeps the link time short.

mod support;

mod antigravity_data;
mod antigravity_focus;
mod app_raise;
mod asb_runtime;
mod claude_data;
mod claude_hook;
mod claude_registry;
mod codex_asb_reader;
mod connector_inbox;
mod data_cache;
mod detached;
mod folder;
mod kitty_paste;
mod leaves;
mod leaves_app_raise;
mod leaves_small;
mod linux_system;
mod local_http;
mod machine_group;
mod memory_trim;
mod node_values;
mod opencode_rune;
mod part_agy_mcode;
mod part_chat;
mod part_claude;
mod part_claude_cli;
mod part_codex;
mod part_opencode_pi;
mod part_programs;
#[cfg(unix)]
mod part_sources;
mod part_usage;
mod part_usage_service;
mod phone_files;
mod platform_paths;
mod process;
mod program;
mod reader_types;
#[cfg(target_os = "linux")]
mod runtime_text;
mod session_messages;
mod session_references;
mod units;
mod usage_scan_cache;
