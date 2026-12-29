//! `new URL(text, base)` of Node.js, for each text that ASB did not write itself: a request target, the address of a server or repository, and a key
//! of another program. The `url` crate alone gives another result or none for some of them.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use url::Url;

/// The schemes with rules of their own.
const SPECIAL: [&str; 6] = ["http", "https", "ws", "wss", "ftp", "file"];

/// `new URL(target, base)`. The marks stand for the text where the crate and Node.js differ.
pub struct NodeUrl {
    /// Read each part of it with `text`.
    pub url: Url,
    marks: [(String, &'static str); 3],
    /// `url` then has another scheme and host.
    pub is_file: bool,
}

impl NodeUrl {
    /// A part of `url` with the text of the marks.
    pub fn text(&self, part: &str) -> String {
        self.marks.iter().fold(part.to_owned(), |part, (mark, text)| part.replace(mark, text))
    }

    /// `None` where `new URL` throws.
    pub fn parse(target: &str, base: Option<&Url>) -> Option<Self> {
        static DRIVE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"([/\\:][A-Za-z])([:|])").expect("a fixed pattern"));
        // The crate checks the Punycode of a host, also with percent escapes, and Node.js does so only for a host with a letter that is
        // not ASCII.
        static PUNYCODE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("(?i)((?:x|%[57]8)(?:n|%[46]e))(?:-|%2d){2}").expect("a fixed pattern"));
        static NOT_ASCII_HOST: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?i)^([a-z]+:)?[/\\]*([^/\\?#]*@)?[^/\\?#@]*(%[89a-f]|[^\x00-\x7f/\\?#@])[^/\\?#@]*([/\\?#]|$)",
            )
            .expect("a fixed pattern")
        });
        // The crate takes a user with no host for a scheme that it does not know.
        static USER_WITH_NO_HOST: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]*://[^/?#]*@([/?#]|$)").expect("a fixed pattern"));
        let join = |target: &str| Url::options().base_url(base).parse(target);
        let base_scheme = base.map_or("", Url::scheme);
        // A URL has no space or control character at its ends, and no tab or line break: the patterns must see it without them.
        let target = target.trim_matches(|char| char <= ' ').replace(['\t', '\n', '\r'], "");
        // The crate finds no host after three slashes, and the standard skips them.
        let slashes = target.len() - target.trim_start_matches(['/', '\\']).len();
        let target = &target[slashes.saturating_sub(2)..];
        let file = target.get(..5).filter(|scheme| scheme.eq_ignore_ascii_case("file:"));
        let file = file.map(|scheme| file_as_https(&target[scheme.len()..]));
        let target = match &file {
            Some(url) => url.as_deref()?,
            None => target,
        };
        let (start, tail) = target.split_at(target.find(['?', '#']).unwrap_or(target.len()));
        // No target has the marks. They are short: a target can need one in each segment.
        let taken: HashSet<&str> = target.match_indices("asb").filter_map(|(at, _)| target.get(at..at + 11)).collect();
        let mark = (0..).map(|number| format!("asb{number:08}")).find(|mark| !taken.contains(&**mark))?;
        let [colon, bar, hyphens] = ["c", "b", "h"].map(|name| format!("{mark}{name}"));
        // The crate keeps `C:` and `C|` in `/C:/..` for each scheme, and the standard only for `file:`.
        let start_of_path = StartOfPath::new(start, base_scheme);
        let drives = DRIVE.replace_all(start, |found: &Captures| {
            let letter = found.get(2).map_or(0, |mark| mark.start()) - 1;
            let is_segment = start[letter + 2..].starts_with(['/', '\\']);
            if is_segment && start_of_path.is_before(letter) {
                format!("{}{}", &found[1], if &found[2] == ":" { &colon } else { &bar })
            } else {
                found[0].to_owned()
            }
        });
        let url = match join(&format!("{drives}{tail}")) {
            Err(_) if !NOT_ASCII_HOST.is_match(&drives) => {
                let host = PUNYCODE.replace_all(&drives, format!("${{1}}{hyphens}"));
                join(&format!("{host}{tail}"))
            }
            result => result,
        };
        let url = url.ok()?;
        if !SPECIAL.contains(&url.scheme()) && USER_WITH_NO_HOST.is_match(target) {
            return None;
        }
        Some(Self { url, marks: [(colon, ":"), (bar, "|"), (hyphens, "--")], is_file: file.is_some() })
    }
}

/// A `file:` target, with no scheme, as an `https:` one with the same path: the crate drops empty segments of `file:` and keeps drive
/// letters at more places. `None` for a host with a port or a user.
fn file_as_https(target: &str) -> Option<String> {
    const SLASHES: [char; 2] = ['/', '\\'];
    let is_drive = |part: &str| matches!(part.as_bytes(), [letter, b':' | b'|'] if letter.is_ascii_alphabetic());
    let (rest, tail) = target.split_at(target.find(['?', '#']).unwrap_or(target.len()));
    let after = rest.strip_prefix(SLASHES).and_then(|rest| rest.strip_prefix(SLASHES));
    let host_and_path = after.map(|after| after.split_at(after.find(SLASHES).unwrap_or(after.len())));
    let (host, path) = match (host_and_path, after) {
        // `file://C:/x` has no host.
        (Some((host, _)), Some(after)) if is_drive(host) => ("", after),
        (Some(parts), _) => parts,
        _ => ("", rest),
    };
    if host.contains('@') || (host.contains(':') && !(host.starts_with('[') && host.ends_with(']'))) {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    let mut parts = path.strip_prefix(SLASHES).unwrap_or(path).split(SLASHES).peekable();
    while let Some(part) = parts.next() {
        let is_up = match &*part.to_ascii_lowercase().replace("%2e", ".") {
            "." => false,
            ".." => true,
            _ if segments.is_empty() && is_drive(part) => {
                segments.push(format!("{}:", &part[..1]));
                continue;
            }
            _ => {
                segments.push(part.into());
                continue;
            }
        };
        // A drive letter at the start stays.
        if is_up && !(segments.len() == 1 && is_drive(&segments[0]) && segments[0].ends_with(':')) {
            segments.pop();
        }
        if parts.peek().is_none() {
            segments.push(String::new());
        }
    }
    Some(format!("https://{}/{}{tail}", if host.is_empty() { "h" } else { host }, segments.join("/")))
}

/// The scheme and the slashes at the start of a target.
struct StartOfPath<'a> {
    target: &'a str,
    slashes: Range<usize>,
    kind: Scheme,
}

enum Scheme {
    None,
    /// The one of the base.
    Same,
    Special,
    Other,
}

impl<'a> StartOfPath<'a> {
    fn new(target: &'a str, base_scheme: &str) -> Self {
        static START: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(?:([A-Za-z][A-Za-z0-9+.-]*):)?([/\\]*)").expect("a fixed pattern"));
        let found = START.captures(target);
        let part = |index: usize| found.as_ref().and_then(|found| found.get(index));
        let kind = match part(1).map(|scheme| scheme.as_str().to_ascii_lowercase()).as_deref() {
            None => Scheme::None,
            Some(scheme) if scheme == base_scheme => Scheme::Same,
            Some(scheme) if SPECIAL.contains(&scheme) => Scheme::Special,
            Some(_) => Scheme::Other,
        };
        Self { target, slashes: part(2).map_or(0..0, |slashes| slashes.range()), kind }
    }

    /// If the segment at this place is in the path, and not the host.
    fn is_before(&self, segment: usize) -> bool {
        let slashes = &self.target[self.slashes.start..self.slashes.end.min(segment)];
        segment > self.slashes.end
            || match self.kind {
                Scheme::None => slashes.len() == 1,
                Scheme::Same => slashes.len() < 2,
                Scheme::Special => false,
                Scheme::Other => slashes != "//",
            }
    }
}
