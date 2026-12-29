//! Shared terminal host for agy and MiniMax Code (`bridge/src/agy-host.ts`):
//! pure screen parsing (`screen`) and the queue / mailbox / kitty / console host (`host`).

pub mod host;
pub mod screen;
pub mod tools;

pub use host::{
    AGY_QUEUE_MAX_MS, AGY_RECEIVER_ERROR, CLAIM_MS, CONSOLE_RETRY_MS, ConsoleInputFn, ExecFn, FocusFn,
    MCODE_RECEIVER_ERROR, NowFn, PROOF_MS, ReadRecordFn, TYPE_SETTLE_MS, TerminalHost, TerminalHostConfig, WaitFn,
    WithdrawnReason, agy_runtime, clean_agy_mailbox, kitty,
};
pub use screen::{
    PromptLayout, Provider, file_list_open, is_prompt_border, prompt_layout, prompt_zone, same_above_tail,
};
