//! The upload of a phone file.

use std::time::Duration;

use asb_core::js;
use asb_core::phone_files::{MAX_FILE_BYTES, PhoneFileError, UPLOAD_TIMEOUT_MS};
use serde_json::json;

use crate::gateway::{Right, read_file_body};

use super::list::device_id;
use super::message::SWITCH_OFF;
use super::routes::{Answer, Exchange};
use super::{Inner, blocking};

impl Inner {
    /// `POST /api/files`
    pub(super) async fn upload(&self, exchange: &mut Exchange) -> Answer {
        let Some(files) = self.options.phone.as_ref().and_then(|phone| phone.files()) else {
            return Answer::no_route();
        };
        if super::message::Caller::of(exchange) != super::message::Caller::Board && !(self.options.message_ready)() {
            return Answer::error(404, SWITCH_OFF);
        }
        let device_id = device_id(exchange);
        if let Some(denial) = self.denial(&device_id, Right::Message) {
            return Answer::error(403, denial);
        }
        let limit = Duration::from_millis(UPLOAD_TIMEOUT_MS.unsigned_abs());
        let file = match read_file_body(&mut exchange.request, limit, MAX_FILE_BYTES).await {
            Ok(file) => file,
            Err(refusal) => return Answer::error(refusal.status, refusal.message),
        };
        match blocking(move || files.receive(&device_id, &file.name, &file.data)).await {
            Ok(Ok(file)) => {
                let size = js::number(file.size as f64);
                Answer::json(200, &json!({ "fileId": file.file_id, "name": file.name, "size": size }))
            }
            Ok(Err(PhoneFileError::Refused(refusal))) => Answer::error(refusal.status, refusal.message),
            Ok(Err(PhoneFileError::Io(_))) | Err(_) => Answer::error(500, "Cannot save the file."),
        }
    }
}
