//! One request to the outbox socket of a bridge receiver (Linux), next to its inbox `<name>.sock` (`bridge/src/platform.ts`).

use std::fmt;
#[cfg(unix)]
use std::{fs, io, time::Duration};

#[cfg(unix)]
use asb_core::js::{self, Lossless};
#[cfg(unix)]
use asb_core::path::posix;
#[cfg(unix)]
use asb_core::platform::Platform;
#[cfg(unix)]
use asb_core::runtime_text::{SystemCall as _, call_message, uninterrupted};
#[cfg(unix)]
use asb_core::safe_file::{mode, owned};
#[cfg(unix)]
use asb_core::{process, unix_socket};
#[cfg(unix)]
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
#[cfg(unix)]
use tokio::net::UnixStream;

#[cfg(unix)]
use super::checks::applied_count;

/// Why a receipt is not proved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxError {
    pub message: String,
    /// Nothing was written.
    pub is_unsent: bool,
}

impl OutboxError {
    pub(super) fn unsent(message: impl Into<String>) -> Self {
        Self { message: message.into(), is_unsent: true }
    }

    pub(super) fn written(message: impl Into<String>) -> Self {
        Self { message: message.into(), is_unsent: false }
    }
}

impl fmt::Display for OutboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for OutboxError {}

/// The entry itself is of this kind, and only this user has rights on it.
#[cfg(unix)]
fn check_private(file: &str, is_kind: impl Fn(fs::FileType) -> bool) -> io::Result<()> {
    let info = uninterrupted(|| fs::symlink_metadata(file)).with_path("lstat", file)?;
    if !is_kind(info.file_type()) || !owned(&info, Platform::CURRENT) || mode(&info) & 0o077 != 0 {
        return Err(io::Error::other("The outbox is not private."));
    }
    Ok(())
}

/// The reply is the `applied` count. The connect is the border of `is_unsent`, not the end of the write.
#[cfg(unix)]
pub async fn write_outbox(inbox: &str, request: &Lossless, limit: Duration) -> Result<u64, OutboxError> {
    const MAX_REPLY_BYTES: usize = 64 * 1024;
    use std::os::unix::fs::FileTypeExt as _;
    let started = tokio::time::Instant::now();
    let name =
        inbox.strip_suffix(".sock").filter(|_| inbox.starts_with('/') && !inbox.split('/').any(|part| part == ".."));
    let outbox = format!("{}.out", name.ok_or_else(|| OutboxError::unsent("Invalid outbox path."))?);
    let connect = {
        let outbox = outbox.clone();
        tokio::task::spawn_blocking(move || {
            check_private(posix::dirname(&outbox), |kind| kind.is_dir())
                .and_then(|()| check_private(&outbox, |kind| kind.is_socket()))
                .map_err(|error| error.to_string())?;
            let stream = unix_socket::connect(&outbox)
                .map_err(|error| format!("connect {} {outbox}", process::error_code(&error)))?;
            stream.set_nonblocking(true).map(|()| stream).map_err(|error| error.to_string())
        })
    };
    let stream = connect.await.unwrap_or_else(|error| Err(error.to_string())).map_err(OutboxError::unsent)?;
    let mut stream = UnixStream::from_std(stream).map_err(|error| OutboxError::unsent(error.to_string()))?;
    let failed = |call: &str, error: &io::Error| OutboxError::written(call_message(error, call));
    let exchange = async {
        let line = format!("{}\n", js::stringify_lossless(request));
        stream.write_all(line.as_bytes()).await.map_err(|error| failed("write", &error))?;
        let (mut reply, mut part) = (Vec::new(), [0; 4096]);
        loop {
            let count = stream.read(&mut part).await.map_err(|error| failed("read", &error))?;
            if count == 0 {
                return Err(OutboxError::written("The outbox closed."));
            }
            reply.extend_from_slice(&part[..count]);
            if let Some(end) = reply.iter().position(|byte| *byte == b'\n') {
                let value = js::read_lossless(&String::from_utf8_lossy(&reply[..end])).ok();
                let applied = value.as_ref().and_then(applied_count);
                return applied
                    .map(|count| count as u64)
                    .ok_or_else(|| OutboxError::written("The outbox sent an invalid reply."));
            }
            if reply.len() > MAX_REPLY_BYTES {
                return Err(OutboxError::written("The outbox reply is too large."));
            }
        }
    };
    let left = limit.saturating_sub(started.elapsed());
    tokio::time::timeout(left, exchange)
        .await
        .unwrap_or_else(|_| Err(OutboxError::written("The outbox did not answer.")))
}
