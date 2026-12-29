//! Requests to the engine that do not stop the windows.

use std::io;
use std::thread::JoinHandle;

use gtk::glib;
use serde_json::Value;

use super::callback::in_thread;
use crate::net::request::{Body, Method, Reply, Request, RequestError};

/// Sends a request in its own thread. `done` gets the reply and its tag in the GTK thread. An error when the system gives no thread.
///
/// A request with headers, a ready body, or lossless JSON uses `callback::in_thread` with a `Request`.
pub fn request_async(
    base: String,
    route: String,
    method: Method,
    body: Option<Value>,
    mut etag: Option<String>,
    priority: glib::Priority,
    done: impl FnOnce(Result<Reply, RequestError>, Option<String>) + 'static,
) -> io::Result<JoinHandle<()>> {
    let work = move || {
        let request = Request { body: Body::Json(body.as_ref()), ..Request::new(&base, &route, method) };
        (request.send(Some(&mut etag)), etag)
    };
    in_thread(priority, work, |(reply, etag)| done(reply, etag))
}
