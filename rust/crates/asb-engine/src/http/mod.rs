//! The HTTP servers and clients of ASB. The time limits, the pin of a certificate, and the end of a connection are here.
//!
//! All of it runs on one thread, inside a `tokio::task::LocalSet`.

mod certificate;
mod chain;
mod client;
mod der;
mod flag;
mod message;
mod name_constraints;
// The next change of the client removes it.
#[allow(dead_code)]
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
