//! The certificates of `cert.pem` as OpenSSL reads them (`crypto/pem/pem_lib.c`): the same parts of a damaged file, and the same error text.

use base64::Engine as _;
use base64::alphabet::STANDARD;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};

use super::asn1;

const NO_START_LINE: &str = "error:0480006C:PEM routines::no start line";
const BAD_END_LINE: &str = "error:04800066:PEM routines::bad end line";
const BAD_BASE64: &str = "error:04800064:PEM routines::bad base64 decode";
const NOT_PROC_TYPE: &str = "error:0480006B:PEM routines::not proc type";
/// OpenSSL stops with no error of its own, so Node.js shows the name of the function.
pub(super) const NO_TEXT: &str = "SSL_CTX_use_certificate_chain";

/// The most bytes that OpenSSL reads as one line.
const MAX_LINE: usize = 254;
/// The most characters in a line that follows a header.
const MAX_DATA_LINE: usize = 64;

/// The parts of a PEM file, one after the other.
pub(super) struct Parts<'a>(&'a [u8]);

pub(super) struct Part<'a> {
    label: &'a [u8],
    header: Vec<u8>,
    data: Vec<u8>,
}

/// `SSL_CTX_use_certificate_chain` of Node.js: the first certificate and each other one, or the first fault. `fault` says why the data is no
/// certificate; its second argument is true for the first one, which can be a `TRUSTED CERTIFICATE`.
pub(super) fn certificates(
    file: &[u8],
    fault: impl Fn(&[u8], bool) -> Option<&'static str>,
) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut parts = Parts(file);
    let mut chain: Vec<Vec<u8>> = Vec::new();
    loop {
        let is_first = chain.is_empty();
        match parts.certificate(is_first) {
            Err(NO_START_LINE) if !is_first => return Ok(chain),
            next => {
                let der = next?;
                fault(&der, is_first).map_or(Ok(()), Err)?;
                chain.push(der);
            }
        }
    }
}

/// The first certificate, also when a later part of the file is not good.
pub(super) fn first_certificate(file: &[u8]) -> Result<Vec<u8>, &'static str> {
    Parts(file).certificate(true)
}

/// The first key in the form that `openssl req` and Windows write.
pub(super) fn first_key(file: &[u8]) -> Option<Vec<u8>> {
    let mut parts = Parts(file);
    std::iter::from_fn(|| parts.next().ok()).find(|part| part.label == b"PRIVATE KEY").map(|part| part.data)
}

/// If the file has a key with a passphrase, in the new or the old form.
pub(super) fn has_locked_key(file: &[u8]) -> bool {
    let mut parts = Parts(file);
    std::iter::from_fn(|| parts.next().ok()).any(|part| {
        part.header.starts_with(b"Proc-Type: 4,ENCRYPTED\nDEK-Info: ")
            || (part.label == b"ENCRYPTED PRIVATE KEY" && asn1::locked_key_fault(&part.data).is_none())
    })
}

impl<'a> Parts<'a> {
    /// `PEM_read_bio_X509_AUX` for the first one, `PEM_read_bio_X509` for the others.
    fn certificate(&mut self, is_first: bool) -> Result<Vec<u8>, &'static str> {
        loop {
            let part = self.next()?;
            match part.label {
                b"CERTIFICATE" | b"X509 CERTIFICATE" => {}
                b"TRUSTED CERTIFICATE" if is_first => {}
                _ => continue,
            }
            // shortcut: a certificate with a passphrase gives no text of its own, until a person has such a file.
            return match &*part.header {
                [] => Ok(part.data),
                header if header.starts_with(b"Proc-Type:") => Err(NO_TEXT),
                _ => Err(NOT_PROC_TYPE),
            };
        }
    }

    /// `PEM_read_bio_ex`
    fn next(&mut self) -> Result<Part<'a>, &'static str> {
        let label = self.start_line().ok_or(NO_START_LINE)?;
        let (header, data) = self.header_and_data(label)?;
        Ok(Part { label, header, data: decode(&data)? })
    }

    /// `BIO_gets`
    fn line(&mut self) -> Option<&'a [u8]> {
        let limit = self.0.len().min(MAX_LINE);
        let end = self.0[..limit].iter().position(|byte| *byte == b'\n').map_or(limit, |at| at + 1);
        let (line, rest) = self.0.split_at(end);
        self.0 = rest;
        (!line.is_empty()).then_some(line)
    }

    /// `get_name`: the label of the next part.
    fn start_line(&mut self) -> Option<&'a [u8]> {
        let mark = &b"\xef\xbb\xbf"[..];
        let first = self.line()?;
        let mut line = first.strip_prefix(mark).filter(|line| !line.is_empty()).unwrap_or(first);
        loop {
            let label = trim_end(line).strip_prefix(b"-----BEGIN ").and_then(|line| line.strip_suffix(b"-----"));
            if label.is_some() {
                return label;
            }
            line = self.line()?;
        }
    }

    /// `get_header_and_data`: the lines up to the end line. Text before a blank line is a header.
    fn header_and_data(&mut self, label: &[u8]) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
        #[derive(PartialEq)]
        enum Header {
            Unknown,
            Open,
            Closed,
        }
        let (mut header, mut before, mut after) = (Header::Unknown, Vec::new(), Vec::new());
        let (mut is_partial, mut is_last) = (false, false);
        loop {
            let line = self.line().ok_or(BAD_END_LINE)?;
            let follows_partial = std::mem::replace(&mut is_partial, line.len() == MAX_LINE && !line.ends_with(b"\n"));
            if header == Header::Unknown && line.contains(&b':') {
                header = Header::Open;
            }
            let line = trim_end(line);
            if line.is_empty() {
                if follows_partial {
                    continue;
                }
                if header == Header::Closed {
                    return Err(BAD_END_LINE);
                }
                header = Header::Closed;
                continue;
            }
            if let Some(end) = line.strip_prefix(b"-----END ") {
                if end.strip_suffix(b"-----") != Some(label) {
                    return Err(BAD_END_LINE);
                }
                return Ok(if header == Header::Unknown { (after, before) } else { (before, after) });
            }
            if is_last {
                return Err(BAD_END_LINE);
            }
            let is_data = header == Header::Closed;
            let text = if is_data { &mut after } else { &mut before };
            // It is a C text: the line and its end stop at a zero byte.
            match line.iter().position(|byte| *byte == 0) {
                Some(end) => text.extend_from_slice(&line[..end]),
                None => text.extend(line.iter().chain(b"\n")),
            }
            if is_data {
                if line.len() > MAX_DATA_LINE {
                    return Err(NO_TEXT);
                }
                is_last = line.len() < MAX_DATA_LINE;
            }
        }
    }
}

/// `sanitize_line` with `PEM_FLAG_EAY_COMPATIBLE`: a byte above 127 is negative there, so it goes away as white space does.
fn trim_end(line: &[u8]) -> &[u8] {
    let end = line.iter().rposition(|byte| matches!(byte, b'!'..=0x7f)).map_or(0, |at| at + 1);
    &line[..end]
}

/// `EVP_DecodeUpdate` and `EVP_DecodeFinal`: a `-` ends the data.
fn decode(text: &[u8]) -> Result<Vec<u8>, &'static str> {
    let text = text.split(|byte| *byte == b'-').next().unwrap_or_default();
    let text: Vec<u8> = text.iter().copied().filter(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n')).collect();
    let config = GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true);
    let data = GeneralPurpose::new(&STANDARD, config).decode(text).map_err(|_| BAD_BASE64)?;
    if data.is_empty() { Err(NO_TEXT) } else { Ok(data) }
}
