//! Claude Code's side of the local peer transport: the session registry in `<config folder>/sessions`, and the lines that the inbox socket of a session
//! takes. Neither is a published API. The wire format follows PeterSR's reverse engineering, checked against the documented behavior.
//! https://code.claude.com/docs/en/cross-session-messaging#the-sessions-inbox-socket
//! https://github.com/PeterSR/claude-code-socket-transport/tree/480bd83c0bf1c63161c5afdb0976bbff849c926b

mod frame;
mod inbox;
mod registration;
mod registry;
mod send;

pub use frame::{
    Frame, FrameKind, MAX_LINE_LENGTH, Sender, frame_schema, hop_chain, peer_address, phone_input_frame, sender_mode,
    serialize_frame, socket_path, user_frame, verify_phone_input,
};
pub use inbox::{Inbox, authorized, inbox};
pub use registration::{
    NameBase, RegisterIdentity, Registration, register, remove_peer_key, remove_receiver_files, remove_stale_receivers,
    write_peer_key,
};
pub(crate) use registry::only_one;
pub use registry::{
    Peer, PeerProcess, bridge_name_base, codex_name_base, find_peer, find_peer_process, is_connector_name,
    is_known_mode, named_session, native_peer, peers, supports_phone_input, unique_name,
};
pub(crate) use send::auth_line;
pub use send::{SendError, SendOptions, SendRefused, account_receipt, peer_key, send_frames};
