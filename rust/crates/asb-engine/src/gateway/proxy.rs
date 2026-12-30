//! One request with its reply, and the way to the loopback server.

use std::io::Write as _;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::local_http::accepts_gzip;
use asb_core::uri::encode_component;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::json;

use super::{Caller, Gateway};
use crate::http::{Bytes, Call, ClientError, Limits, Reply, Request, Response, Sent, Target, send};

/// The headers of a reply with their order, before its status is known.
type Headers = Vec<(&'static str, String)>;

const JSON: &str = "application/json; charset=utf-8";
/// Far above the largest reply (the usage of a year has some megabytes): it only stops a broken server.
const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;

/// A request of a phone or of a member with what its reply needs.
pub(super) struct Exchange {
    pub gateway: Gateway,
    pub address: String,
    /// Each refusal of the pair route counts for the throttle.
    pub is_pairing: bool,
    pub response: Response,
    accept_encoding: Option<String>,
    if_none_match: Option<String>,
}

/// The package of an update has some megabytes, so this does not run on the thread of the server.
async fn gzip(data: Vec<u8>) -> Vec<u8> {
    let work = move || {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&data).and_then(|()| encoder.finish()).expect("a write to the memory")
    };
    crate::tasks::blocking(work).await
}

/// A request to the loopback server.
pub(super) struct Forward {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Vec<u8>>,
    /// They replace the usual headers of a POST.
    pub headers: Headers,
    pub limit: Duration,
}

impl Exchange {
    pub fn new(gateway: Gateway, address: String, request: &Request, response: Response) -> Self {
        Self {
            gateway,
            address,
            is_pairing: false,
            response,
            accept_encoding: request.header("accept-encoding"),
            // JavaScript takes an empty text for no header.
            if_none_match: request.header("if-none-match").filter(|tag| !tag.is_empty()),
        }
    }

    /// The client left, or the listeners changed since the request came.
    pub fn is_over(&self, generation: u64) -> bool {
        self.response.is_closed() || self.gateway.state().generation != generation
    }

    pub fn accepts_gzip(&self) -> bool {
        accepts_gzip(self.accept_encoding.as_deref())
    }

    pub fn if_none_match(&self) -> Option<String> {
        self.if_none_match.clone()
    }

    fn reply(status: u16, headers: Headers) -> Reply {
        let own = Reply::new(status).header("cache-control", "no-store").header("x-content-type-options", "nosniff");
        headers.into_iter().fold(own, |reply, (name, value)| reply.header(name, &value))
    }

    fn send(self, status: u16, headers: Headers, body: impl Into<Vec<u8>>) -> Sent {
        self.response.send(Self::reply(status, headers).chunked(body))
    }

    pub fn json(self, status: u16, body: &Lossless) -> Sent {
        self.json_with(Vec::new(), status, js::stringify_lossless(body))
    }

    fn json_with(self, mut headers: Headers, status: u16, body: String) -> Sent {
        match headers.iter_mut().find(|(name, _)| *name == "content-type") {
            Some((_, value)) => *value = JSON.into(),
            None => headers.push(("content-type", JSON.into())),
        }
        self.send(status, headers, body)
    }

    /// `reject(code, message)`: an error reply. The connection reads the rest of the body away.
    pub fn refuse(self, status: u16, message: &str) {
        self.refuse_with(Vec::new(), status, message);
    }

    pub fn refuse_method(self, allowed: &str) {
        self.refuse_with(vec![("allow", allowed.into())], 405, "Method not allowed.");
    }

    pub fn refuse_with(self, mut headers: Headers, status: u16, message: &str) {
        if status == 401 || self.is_pairing {
            self.gateway.count_failure(&self.address);
        }
        // A stopped body (too large, or too slow) must also end the connection: the client cannot keep sending on it. The reply goes first.
        if matches!(status, 408 | 413) {
            headers.push(("connection", "close".into()));
        }
        self.json_with(headers, status, js::stringify(&json!({ "error": message })));
    }

    /// A text that is JSON already, with a tag, as one reply or with gzip. The body of a 304 stays here.
    pub async fn tagged(self, status: u16, tag: &str, body: impl Into<Vec<u8>>) {
        let mut headers: Headers = vec![("vary", "Accept-Encoding".into())];
        if !tag.is_empty() {
            headers.push(("etag", tag.into()));
        }
        if status == 304 {
            self.send(304, headers, String::new());
            return;
        }
        headers.push(("content-type", JSON.into()));
        if status != 200 || !self.accepts_gzip() {
            self.send(status, headers, body);
            return;
        }
        headers.push(("content-encoding", "gzip".into()));
        let bytes = gzip(body.into()).await;
        self.send(status, headers, bytes);
    }

    /// `proxy`: sends the request to the loopback server, and its reply to the phone. The phone gets a whole reply or an error.
    pub async fn forward(self, caller: &Caller, forward: Forward) {
        let Forward { method, path, body, headers: extra, limit } = forward;
        let port = self.gateway.options().local_port;
        let mut headers: Headers = vec![("host", format!("127.0.0.1:{port}"))];
        if method == "POST" {
            headers.push(("origin", format!("http://127.0.0.1:{port}")));
            headers.push(("content-type", "application/json".into()));
        }
        for (name, value) in extra {
            match headers.iter_mut().find(|(own, _)| *own == name) {
                Some((_, old)) => *old = value,
                None => headers.push((name, value)),
            }
        }
        headers.push(("x-asb-phone-device-id", caller.id.clone()));
        headers.push(("x-asb-phone-device-name", encode_component(&caller.name.to_string_lossy())));
        headers.extend(self.if_none_match().map(|tag| ("if-none-match", tag)));
        let limits = Limits { idle: Some(limit), ..Limits::default() };
        let call = Call { method, path, headers, body: body.map(Bytes::from), limits };
        let target = Target::loopback(port);
        let read = async {
            let mut reply = send(&target, call).await?;
            let body = reply.bytes(MAX_REPLY_BYTES).await?;
            Ok::<_, ClientError>((reply.status, reply.header("etag").unwrap_or_default(), body))
        };
        let read = tokio::select! {
            () = self.response.closed() => return,
            read = read => read,
        };
        match read {
            Ok((status, tag, body)) => self.tagged(status, &tag, body).await,
            Err(error) if error.code == "too-large" => self.refuse(502, "The ASB reply is too large."),
            Err(_) => self.refuse(502, "ASB is not answering."),
        }
    }
}
