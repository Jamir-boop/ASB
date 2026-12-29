//! The address of the engine that the board gets.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::logic::py;

const NOT_LOCAL: &str = "Use the local ASB address: http://127.0.0.1:<port>.";

/// The address without the slash at its end. An address that Python cannot parse has the error text of `urllib.parse`.
pub fn local_base_url(value: &str) -> Result<String, String> {
    // Python removes these at the start, and then each tab and line break.
    let url = value.trim_start_matches(|char| char <= ' ').replace(['\t', '\r', '\n'], "");
    let (scheme, rest) = split_scheme(&url);
    let (server, rest) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len())),
        None => ("", rest),
    };
    check_server(server)?;
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (user, host) = server.rsplit_once('@').unwrap_or(("", server));
    let (host, port) = host.split_once(':').unwrap_or((host, ""));
    // A bad port has its own text only for the local host.
    let is_local = scheme.eq_ignore_ascii_case("http")
        && host == "127.0.0.1"
        && port_number(port)? != 0
        && matches!(user, "" | ":")
        && matches!(path, "" | "/")
        && query.is_empty()
        && fragment.is_empty();
    if is_local { Ok(value.trim_end_matches('/').into()) } else { Err(NOT_LOCAL.into()) }
}

fn split_scheme(url: &str) -> (&str, &str) {
    let is_scheme = |scheme: &str| {
        scheme.starts_with(|char: char| char.is_ascii_alphabetic())
            && scheme.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    };
    url.split_once(':').filter(|(scheme, _)| is_scheme(scheme)).unwrap_or(("", url))
}

/// The port, or 0 for no port.
fn port_number(port: &str) -> Result<u16, String> {
    if port.is_empty() {
        return Ok(0);
    }
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("Port could not be cast to integer value as {}", py::repr_text(port)));
    }
    if port.len() > py::MAX_INTEGER_DIGITS {
        return Err(py::too_many_digits(port.len()));
    }
    let digits = port.trim_start_matches('0');
    if digits.is_empty() { Ok(0) } else { digits.parse().map_err(|_| "Port out of range 0-65535".into()) }
}

/// The checks of `urlsplit` for the part with the user, the host, and the port.
fn check_server(server: &str) -> Result<(), String> {
    const NOT_IPV6: &str = "Invalid IPv6 URL";
    if server.contains('[') != server.contains(']') {
        return Err(NOT_IPV6.into());
    }
    if server.contains('[') {
        let host = server.rsplit_once('@').map_or(server, |(_, host)| host);
        let host = match host.split_once('[') {
            Some((before, bracketed)) => {
                let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                if !before.is_empty() || !(port.is_empty() || port.starts_with(':')) {
                    return Err(NOT_IPV6.into());
                }
                host
            }
            None => host.split_once(':').map_or(host, |(host, _)| host),
        };
        check_bracketed_host(host)?;
    }
    // The characters with a compatibility form that has one of `/?#@:`
    const HIDDEN_SEPARATORS: &str = "⁇⁈⁉℀℁℅℆⩴︓︖﹕﹖﹟﹫＃／：？＠";
    if server.contains(|char| HIDDEN_SEPARATORS.contains(char)) {
        return Err(format!("netloc '{server}' contains invalid characters under NFKC normalization"));
    }
    Ok(())
}

fn check_bracketed_host(host: &str) -> Result<(), String> {
    if let Some(future) = host.strip_prefix('v') {
        let is_valid = future.split_once('.').is_some_and(|(version, rest)| {
            !version.is_empty()
                && version.bytes().all(|byte| byte.is_ascii_hexdigit())
                && rest.starts_with(|char| char != '\n')
                && !rest.contains('\n')
        });
        return if is_valid { Ok(()) } else { Err("IPvFuture address is invalid".into()) };
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Err("An IPv4 address cannot be in brackets".into());
    }
    let (address, zone) = host.split_once('%').unwrap_or((host, "zone"));
    if address.parse::<Ipv6Addr>().is_err() || zone.is_empty() || zone.contains('%') {
        return Err(format!("{} does not appear to be an IPv4 or IPv6 address", py::repr_text(host)));
    }
    Ok(())
}
