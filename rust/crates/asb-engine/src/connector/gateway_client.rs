//! One request to the phone gateway. It goes out only after the certificate matches the fingerprint, so the token never
//! reaches another server. `sent` means the gateway can have the request: it is set once the certificate matched.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use asb_core::js::{self, Lossless};

use crate::http::tls;
use crate::http::{Call, ClientError, Limits, Security, Target, send};

/// The gateway of one label. `Debug` leaves out the token.
#[derive(Clone)]
pub struct Gateway {
    pub addresses: Vec<String>,
    /// Above 65535 it gives the error of Node.js.
    pub port: u32,
    pub fingerprint: String,
    pub token: String,
}

impl fmt::Debug for Gateway {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Gateway")
            .field("addresses", &self.addresses)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

pub struct GatewayReply {
    pub status: u16,
    pub body: Option<Lossless>,
}

#[derive(Clone, Debug)]
pub struct GatewayError {
    pub message: String,
    pub code: String,
    /// The certificate matched, so the request is not tried on another address.
    pub sent: bool,
}

impl fmt::Display for GatewayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GatewayError {}

pub struct GatewayCall {
    pub method: &'static str,
    pub body: Option<Lossless>,
    pub timeout_ms: u64,
    pub max_bytes: usize,
}

impl Default for GatewayCall {
    fn default() -> Self {
        Self { method: "GET", body: None, timeout_ms: 20_000, max_bytes: 8 * 1024 * 1024 }
    }
}

fn explain(error: ClientError) -> GatewayError {
    let message = match error.code.as_str() {
        "pin-mismatch" => "The certificate of this address is not the certificate of ASB.".to_owned(),
        "timeout" => "ASB did not answer in time.".to_owned(),
        "too-large" => "The ASB reply is too large.".to_owned(),
        _ => error.message.clone(),
    };
    GatewayError { message, code: error.code, sent: error.handed_off }
}

/// Tries the addresses in order. A request that went out is never sent again.
pub async fn gateway_request(gateway: &Gateway, route: &str, call: &GatewayCall) -> Result<GatewayReply, GatewayError> {
    let mut last = GatewayError { message: "ASB has no phone address.".into(), code: String::new(), sent: false };
    let config = tls::pinned_client(None).map_err(|error| GatewayError {
        message: error.to_string(),
        code: "EPROTO".into(),
        sent: false,
    })?;
    for address in &gateway.addresses {
        match once(gateway, address, &config, route, call).await {
            Ok(reply) => return Ok(reply),
            Err(error) => {
                let sent = error.sent;
                last = error;
                if sent {
                    break;
                }
            }
        }
    }
    Err(last)
}

async fn once(
    gateway: &Gateway,
    address: &str,
    config: &Arc<tokio_rustls::rustls::ClientConfig>,
    route: &str,
    call: &GatewayCall,
) -> Result<GatewayReply, GatewayError> {
    let body = call.body.as_ref().map(|value| js::stringify_lossless(value).into_bytes());
    let mut headers = Vec::new();
    if !gateway.token.is_empty() {
        headers.push(("authorization", format!("Bearer {}", gateway.token)));
    }
    if body.is_some() {
        headers.push(("content-type", "application/json".into()));
    }
    let target = Target {
        host: address.to_owned(),
        port: gateway.port,
        security: Security::Pinned { config: config.clone(), fingerprint: gateway.fingerprint.clone() },
    };
    // `setTimeout` starts once the TCP connection is open, so it does not cover the connect (the baseline does not either).
    let limits = Limits { idle: Some(Duration::from_millis(call.timeout_ms)), ..Limits::default() };
    let request = Call { method: call.method, path: route.to_owned(), headers, body: body.map(Into::into), limits };
    let mut reply = send(&target, request).await.map_err(explain)?;
    let bytes = reply.bytes(call.max_bytes).await.map_err(explain)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(GatewayReply { status: reply.status, body: js::parse_lossless(&text).ok() })
}

/// `gatewayRequest`, or the one of a test.
pub type GatewayFn =
    Rc<dyn Fn(Gateway, String, GatewayCall) -> Pin<Box<dyn Future<Output = Result<GatewayReply, GatewayError>>>>>;

/// What the gateway says about the device of a label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Device {
    Ok,
    /// HTTP 401
    Gone,
    Unknown,
}

/// The inbox tools and the events use local files, so a device that the owner revoked separately would still work. They ask the gateway first with
/// the token of the label and fail closed: only a 2xx reply lets the call through. A 2xx counts for 10 s, for all of them. A failure is never kept.
pub(super) struct DeviceCheck {
    pub request: GatewayFn,
    pub now: Rc<dyn Fn() -> f64>,
    /// By label: the token and the end of the 10 s.
    pub verified: RefCell<HashMap<String, (String, f64)>>,
}

impl DeviceCheck {
    pub async fn ask(&self, label: &str, gateway: &Gateway) -> Device {
        let start = (self.now)();
        let is_verified = |(token, until): &(String, f64)| *token == gateway.token && *until > start;
        if self.verified.borrow().get(label).is_some_and(is_verified) {
            return Device::Ok;
        }
        self.verified.borrow_mut().remove(label);
        let call = GatewayCall { timeout_ms: 5_000, ..GatewayCall::default() };
        match (self.request)(gateway.clone(), "/phone/v1/hello".into(), call).await {
            Ok(reply) if (200..300).contains(&reply.status) => {
                self.verified.borrow_mut().insert(label.to_owned(), (gateway.token.clone(), start + 10_000.0));
                Device::Ok
            }
            Ok(reply) if reply.status == 401 => Device::Gone,
            // No answer (ASB stopped, no network, a timeout) means that the device is not known.
            _ => Device::Unknown,
        }
    }
}
