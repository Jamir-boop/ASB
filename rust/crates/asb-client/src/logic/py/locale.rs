//! Texts of the system in the encoding of the locale.

#[cfg(unix)]
use std::ffi::CStr;
use std::io;

/// `strerror(code)`, as Python shows it.
pub fn strerror(code: i32) -> String {
    #[cfg(unix)]
    if let Some(text) = c_error_text(code) {
        return text;
    }
    let text = io::Error::from_raw_os_error(code).to_string();
    let text = text.strip_suffix(&format!(" (os error {code})")).unwrap_or(&text);
    // Python cuts this end from the texts of Windows.
    if cfg!(windows) { text.trim_end_matches(|char: char| char <= ' ' || char == '.') } else { text }.into()
}

/// The text of std has U+FFFD for each letter that is not UTF-8.
#[cfg(unix)]
#[allow(unsafe_code)]
fn c_error_text(code: i32) -> Option<String> {
    let mut text = [0u8; 512];
    // The call gets the length of `text`, and writes a text that ends with 0. An unknown number also has a text, and an error as the result.
    unsafe { libc::strerror_r(code, text.as_mut_ptr().cast(), text.len()) };
    locale_text(CStr::from_bytes_until_nul(&text).ok()?)
}

/// The text of bytes from the system, as Python reads them: in the encoding of the locale, and in UTF-8 in the `C` locale. `None` when the bytes
/// are no text in it.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn locale_text(bytes: &CStr) -> Option<String> {
    // No used crate has this function.
    unsafe extern "C" {
        fn mbstowcs(text: *mut libc::wchar_t, bytes: *const libc::c_char, size: usize) -> usize;
    }
    // `nl_langinfo` gives a text that ends with 0, which is read before another call can change it.
    let charset = unsafe { CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    // The last three are the `C` locale, of glibc, musl, and macOS.
    if matches!(charset.to_bytes(), b"UTF-8" | b"ANSI_X3.4-1968" | b"ASCII" | b"US-ASCII") {
        return bytes.to_str().ok().map(str::to_owned);
    }
    // No text has more characters than bytes.
    let mut text: Vec<libc::wchar_t> = vec![0; bytes.count_bytes() + 1];
    // `bytes` ends with 0, and the call gets the length of `text`.
    let length = unsafe { mbstowcs(text.as_mut_ptr(), bytes.as_ptr(), text.len()) };
    // The error value of `mbstowcs` is above each length.
    text.get(..length)?.iter().map(|unit| char::from_u32(*unit as u32)).collect()
}
