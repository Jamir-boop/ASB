//! The address of the engine that the board gets.

use std::num::NonZeroU16;

/// The address without the slash at its end
pub fn local_base_url(value: &str) -> Result<String, String> {
    let port = value.trim_end_matches('/').strip_prefix("http://127.0.0.1:").and_then(|port| port.parse().ok());
    let port: NonZeroU16 = port.ok_or("Use the local ASB address: http://127.0.0.1:<port>.")?;
    Ok(format!("http://127.0.0.1:{port}"))
}
