//! The requests of the Windows tray to the engine on this PC.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use asb_core::js;
use asb_core::runtime_text::read_text;
use serde_json::Value;

const LIMIT: Duration = Duration::from_secs(10);

/// `Invoke-Engine`: `System::post` with the port and the token of the runtime file, which it reads again each time.
pub fn post(runtime_file: &Path, route: &str, body: &str) -> Result<Value, String> {
    post_with_limit(runtime_file, route, body, LIMIT)
}

/// [`post`] with another time limit.
pub fn post_with_limit(runtime_file: &Path, route: &str, body: &str, limit: Duration) -> Result<Value, String> {
    let (status, text) = exchange(runtime_file, route, body, limit).ok_or_else(String::new)?;
    result_of(status, text)
}

/// As `Invoke-RestMethod`: a body that is no JSON is a text, and an error only with a status that is no success.
pub fn result_of(status: u16, text: String) -> Result<Value, String> {
    if (200..300).contains(&status) { Ok(js::parse(&text).unwrap_or(Value::String(text))) } else { Err(text) }
}

/// The status and the body of the reply. `None` when there is none, also with no valid runtime file.
fn exchange(runtime_file: &Path, route: &str, body: &str, limit: Duration) -> Option<(u16, String)> {
    let runtime = js::parse(&read_text(runtime_file).ok()?).ok()?;
    let port: u16 = js::string_of(&runtime["port"]).parse().ok()?;
    let token = js::string_of(&runtime["sourceToken"]);
    if token.contains(['\r', '\n']) {
        return None;
    }
    // With HTTP/1.0, the engine sends the body in one piece and then closes the connection.
    let request = format!(
        "POST {route} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nX-ASB-Source-Token: {token}\r\nOrigin: http://127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let reply = send(port, request.as_bytes(), limit).ok()?;
    let start = reply.windows(4).position(|end| end == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&reply[..start]).ok()?;
    let status = head.strip_prefix("HTTP/1.")?.split(' ').nth(1)?.trim_end().parse().ok()?;
    Some((status, String::from_utf8_lossy(&reply[start + 4..]).into_owned()))
}

/// The complete reply. The limit is for all steps together.
fn send(port: u16, request: &[u8], limit: Duration) -> io::Result<Vec<u8>> {
    let start = Instant::now();
    let rest = || {
        let rest = limit.saturating_sub(start.elapsed());
        if rest.is_zero() { Err(io::Error::from(io::ErrorKind::TimedOut)) } else { Ok(rest) }
    };
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), rest()?)?;
    stream.set_write_timeout(Some(rest()?))?;
    stream.write_all(request)?;
    let (mut reply, mut part) = (Vec::new(), [0; 4096]);
    loop {
        stream.set_read_timeout(Some(rest()?))?;
        match stream.read(&mut part)? {
            0 => return Ok(reply),
            count => reply.extend_from_slice(&part[..count]),
        }
    }
}
