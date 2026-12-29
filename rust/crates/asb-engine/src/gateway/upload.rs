//! The body of a file upload.

use std::time::Duration;

use asb_core::phone_files::{BROKEN_UPLOAD, FileRefusal, FileUpload, SLOW_UPLOAD};
use tokio::time::timeout;

use crate::http::Request;

/// An upload that is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadedFile {
    pub name: String,
    /// The name as the header has it.
    pub raw_name: String,
    pub data: Vec<u8>,
}

/// `readFileBody(request)`: checks the headers before any body byte, and gives the body `limit` time. `max_bytes` is `MAX_FILE_BYTES` outside tests.
pub async fn read_file_body(
    request: &mut Request,
    limit: Duration,
    max_bytes: usize,
) -> Result<UploadedFile, FileRefusal> {
    let raw_name = request.header("x-asb-file-name");
    let mut upload = FileUpload::begin(raw_name.as_deref(), request.header("content-length").as_deref(), max_bytes)?;
    let body = async {
        // As in `Gateway::read_body`: also a complete body comes at a later turn.
        crate::tasks::next_turn().await;
        while let Some(chunk) = request.body.chunk().await {
            upload.push(&chunk.map_err(|_| BROKEN_UPLOAD)?)?;
        }
        upload.finish()
    };
    let (name, data) = timeout(limit, body).await.unwrap_or(Err(SLOW_UPLOAD))?;
    Ok(UploadedFile { name, raw_name: raw_name.unwrap_or_default(), data })
}
