//! The helper process of the ASB extension inside Pi or OpenCode: one Bridge receiver for one session.

pub mod host;
pub mod protocol;

pub use host::{
    App, AppHost, AppHostHandle, AppRunConfig, PI_RECEIVER_ERROR, create_app_host, pi_kind, run_app_cli,
    run_app_host_io,
};
pub use protocol::{LineReader, PiKind, PiState, ToExtension, ToHost, encode_to_extension, unavailable};
