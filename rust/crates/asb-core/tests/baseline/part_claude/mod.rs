//! The Claude reader (part 1A): the oracle, and one module for each baseline test file.

mod asb_data_performance;
mod asb_runtime;
mod claude_data;
mod claude_lifecycle_cache;
mod claude_registry;
pub(crate) mod fixture;
mod metadata_cache_fields;
mod model_effort;
mod next_step_answer;
mod oracle;
mod platform_paths;
mod process_ended;
mod question_text;
mod reader_positions;
mod session_messages;
mod switchboard;
mod usage_limits;
mod view;
