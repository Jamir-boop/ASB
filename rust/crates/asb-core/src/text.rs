use crate::js;
use crate::path;

/// The characters that Unicode 17 of Bun and Node.js has and Unicode 16 of the regex crate counts as `\p{C}`.
pub const UNICODE_17: &str = "\u{88f}\u{c5c}\u{cdc}\u{1acf}-\u{1add}\u{1ae0}-\u{1aeb}\u{20c1}\u{2b96}\u{a7ce}-\u{a7cf}\u{a7d2}\u{a7d4}\u{a7f1}\
    \u{fbc3}-\u{fbd2}\u{fd90}-\u{fd91}\u{fdc8}-\u{fdce}\u{10940}-\u{10959}\u{10ec5}-\u{10ec7}\u{10ed0}-\u{10ed8}\u{10efa}-\u{10efb}\
    \u{11b60}-\u{11b67}\u{11db0}-\u{11ddb}\u{11de0}-\u{11de9}\u{16ea0}-\u{16eb8}\u{16ebb}-\u{16ed3}\u{16ff2}-\u{16ff6}\u{187f8}-\u{187ff}\
    \u{18d09}-\u{18d1e}\u{18d80}-\u{18df2}\u{1ccfa}-\u{1ccfc}\u{1ceba}-\u{1ced0}\u{1cee0}-\u{1cef0}\u{1e6c0}-\u{1e6de}\u{1e6e0}-\u{1e6f5}\
    \u{1e6fe}-\u{1e6ff}\u{1f6d8}\u{1f777}-\u{1f77a}\u{1f8d0}-\u{1f8d8}\u{1fa54}-\u{1fa57}\u{1fa8a}\u{1fa8e}\u{1fac8}\u{1facd}\u{1faea}\u{1faef}\
    \u{1fbfa}\u{2b73a}-\u{2b73f}\u{2cea2}-\u{2cead}\u{323b0}-\u{33479}";

/// Each run of white space as one space, with none at the ends.
pub fn compact_inline_text(value: &str) -> String {
    js::trim(&js::collapse_white_space(value)).to_owned()
}

/// At most `max_length` characters on one line, with `...` for a cut. The cut is on code points, so it never splits an emoji.
pub fn truncate_text(value: &str, max_length: usize) -> String {
    let text = compact_inline_text(value);
    if js::utf16_len(&text) <= max_length || text.chars().count() <= max_length {
        return text;
    }
    let mut cut: String = text.chars().take(max_length.saturating_sub(3)).collect();
    cut.push_str("...");
    cut
}

/// The title of a row. For a JSON value that can be no string, give `js::try_string_of(value)?`: the baseline throws for an object with an own
/// `toString`.
pub fn claude_title(value: &str) -> String {
    truncate_text(value, 140)
}

/// The last part of a folder, or `fallback` when there is none.
pub fn project_name_from_cwd<'a>(cwd: &'a str, fallback: &'a str) -> &'a str {
    match path::basename(cwd) {
        "" => fallback,
        name => name,
    }
}

/// `new StringDecoder('utf8')`: gives the text of each chunk, and joins a character that two chunks split.
#[derive(Default)]
pub struct Utf8Decoder {
    /// The bytes that wait for the next chunk.
    pending: Vec<u8>,
}

/// How many bytes at the end wait for the next chunk. As in Node.js, only the first byte says how long a character is, so bytes that can never
/// become a character (`ED A0`, `F5`) wait too.
fn waiting_length(bytes: &[u8]) -> usize {
    let is_first = |byte: &u8| byte & 0xc0 != 0x80;
    let Some(before) = bytes.iter().rev().take(3).position(is_first) else { return 0 };
    let length = match bytes[bytes.len() - 1 - before] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 0,
    };
    if before + 1 < length { before + 1 } else { 0 }
}

impl Utf8Decoder {
    pub fn push(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        self.pending = bytes.split_off(bytes.len() - waiting_length(&bytes));
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The end of the data: the bytes that still wait have the text of a damaged character.
    pub fn finish(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned()
    }
}
