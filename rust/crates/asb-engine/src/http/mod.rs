//! The HTTP servers and clients of ASB, with the limits and the connection rules of Node.js 24.
//!
//! The messages are read and written here, because hyper has other rules than the parser of Node.js: what a good message is, the
//! errors, the time limits, the end of a connection, and the framing of a reply. Only the types `Bytes`, `StatusCode`, and `Response`
//! come from hyper.
//!
//! All of it runs on one thread, inside a `tokio::task::LocalSet`.

mod certificate;
mod chain;
mod client;
mod connection;
mod der;
mod flag;
mod lookup;
mod message;
mod name_constraints;
mod parser;
mod server;
mod target;
pub mod tls;

pub use client::{
    Address, Call, ClientError, ClientReply, IncomingReply, KeptConnections, Limits, MemberCall, Security, Target,
    address_order, fetch, gunzip, request_member, send,
};
pub use hyper::body::Bytes;
pub use message::{
    Aborted, BytesError, JsonError, Peer, Reply, Request, RequestBody, Response, Sent, StreamBody, StreamSender, stream,
};
pub use server::{Server, ServerSettings};
pub use target::RequestUrl;
