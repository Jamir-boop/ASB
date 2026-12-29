//! One request with its reply, and the way to the loopback server.

use std::io::Write as _;
use std::time::Duration;

use asb_core::js::{self, Lossless, UriMalformed};
use asb_core::local_http::accepts_gzip;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::json;
use tokio::time::timeout;

use super::{Caller, Gateway};
use crate::http::{
    Bytes, Call, ClientError, IncomingReply, Limits, Reply, Request, Response, Sent, Target, send, stream,
};

/// The headers of a reply with their order, before its status is known.
type Headers = Vec<(&'static str, String)>;

const JSON: &str = "application/json; charset=utf-8";
const TOO_LARGE_REPLY: &str = "The ASB reply is too large.";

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

/// How the reply of the loopback server goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplyForm {
    AsItIs,
    /// With gzip when the phone takes it.
    Gzip,
    /// Read whole: a longer reply is refused with a 502.
    AtMost(usize),
    /// `AtMost`, and then a 200 goes with gzip when the phone takes it. The limit counts the text before gzip.
    GzipAtMost(usize),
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
    pub form: ReplyForm,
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

    fn send(self, status: u16, headers: Headers, body: String) -> Sent {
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
    pub async fn tagged(self, status: u16, tag: &str, body: String) {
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
        let bytes = gzip(body.into_bytes()).await;
        self.response.send(Self::reply(status, headers).chunked(bytes));
    }

    /// `proxy`: sends the request to the loopback server, and its reply to the phone. It waits until the reply is done.
    pub async fn forward(self, caller: &Caller, forward: Forward) -> Result<(), (Self, UriMalformed)> {
        let Forward { method, path, body, form, headers: extra, limit } = forward;
        let device_name = match caller.name.encode_uri_component() {
            Ok(name) => name,
            Err(error) => return Err((self, error)),
        };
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
        headers.push(("x-asb-phone-device-name", device_name));
        let takes_gzip = form == ReplyForm::Gzip && self.accepts_gzip();
        if takes_gzip {
            headers.push(("accept-encoding", "gzip".into()));
        }
        headers.extend(self.if_none_match().map(|tag| ("if-none-match", tag)));
        let limits = Limits { idle: Some(limit), ..Limits::default() };
        let call = Call { method, path, headers, body: body.map(Bytes::from), limits };
        let target = Target::loopback(port);
        let reply = tokio::select! {
            () = self.response.closed() => return Ok(()),
            reply = send(&target, call) => reply,
        };
        match reply {
            Ok(reply) => self.pass_on(reply, form, takes_gzip, limit).await,
            Err(_) => self.unavailable(Vec::new()).await,
        }
        Ok(())
    }

    async fn unavailable(self, headers: Headers) {
        let body = js::stringify(&json!({ "error": "ASB is not answering." }));
        self.json_with(headers, 502, body).done().await;
    }

    async fn pass_on(self, mut reply: IncomingReply, form: ReplyForm, takes_gzip: bool, limit: Duration) {
        let status = reply.status;
        let mut headers: Headers =
            ["content-type", "etag"].into_iter().filter_map(|name| Some((name, reply.header(name)?))).collect();
        if form == ReplyForm::Gzip {
            headers.push(("vary", "Accept-Encoding".into()));
        }
        if let ReplyForm::AtMost(max_bytes) | ReplyForm::GzipAtMost(max_bytes) = form {
            let body = tokio::select! {
                () = self.response.closed() => return,
                body = reply.bytes(max_bytes) => body,
            };
            match body {
                Ok(mut body) => {
                    let is_gzip = matches!(form, ReplyForm::GzipAtMost(_)) && status == 200 && self.accepts_gzip();
                    if is_gzip && !body.is_empty() {
                        headers.extend([("content-encoding", "gzip".into()), ("vary", "Accept-Encoding".into())]);
                        body = gzip(body).await;
                    }
                    self.response.send(Self::reply(status, headers).sized(body)).done().await;
                }
                Err(error) if error.code == "too-large" => {
                    drop(reply);
                    headers.retain(|(name, _)| *name != "etag");
                    let body = js::stringify(&json!({ "error": TOO_LARGE_REPLY }));
                    self.json_with(headers, 502, body).done().await;
                }
                Err(_) => self.unavailable(headers).await,
            }
            return;
        }
        let is_gzip = takes_gzip && status == 200;
        let has_gzip = reply.header("content-encoding").as_deref() == Some("gzip");
        if is_gzip {
            headers.push(("content-encoding", "gzip".into()));
        }
        let encoder = (is_gzip && !has_gzip).then(|| GzEncoder::new(Vec::new(), Compression::default()));
        let mut source = Source { reply, encoder };
        // The head waits for the first byte: a reply that breaks before it is a 502, and an empty one has a length.
        let first = tokio::select! {
            () = self.response.closed() => return,
            first = source.next() => first,
        };
        let first = match first {
            Ok(Some(first)) => first,
            Ok(None) => {
                self.response.send(Self::reply(status, headers).sized(Vec::new())).done().await;
                return;
            }
            // A gzip reply that began has no other end than the cut of its connection.
            Err(_) if is_gzip => return self.response.destroy(),
            Err(_) => return self.unavailable(headers).await,
        };
        let (writer, body) = stream();
        let sent = self.response.send(Self::reply(status, headers).stream(body));
        writer.write(first);
        loop {
            // As in Node.js, what came in one packet goes on in one step, so the end of the listener cannot come between its parts.
            // `Limits::idle` counts only while this side reads. A phone that takes nothing for that time loses its connection too.
            if !source.reply.has_chunk() && timeout(limit, writer.drained()).await.is_err() {
                return;
            }
            let part = tokio::select! {
                () = writer.closed() => return,
                part = source.next() => part,
            };
            match part {
                Ok(Some(part)) => writer.write(part),
                Ok(None) => break,
                // The writer goes away with no end, so the phone sees that the reply is not complete.
                Err(_) => return,
            };
        }
        writer.end();
        sent.done().await;
    }
}

/// The body of a reply, with gzip when it needs one.
struct Source {
    reply: IncomingReply,
    encoder: Option<GzEncoder<Vec<u8>>>,
}

impl Source {
    async fn next(&mut self) -> Result<Option<Bytes>, ClientError> {
        loop {
            let chunk = self.reply.chunk().await?;
            let Some(encoder) = &mut self.encoder else { return Ok(chunk) };
            let bytes = match chunk {
                Some(chunk) => encoder.write_all(&chunk).map(|()| std::mem::take(encoder.get_mut())),
                None => self.encoder.take().map_or_else(|| Ok(Vec::new()), GzEncoder::finish),
            };
            let bytes = bytes.expect("a write to the memory");
            if !bytes.is_empty() {
                return Ok(Some(bytes.into()));
            }
        }
    }
}
