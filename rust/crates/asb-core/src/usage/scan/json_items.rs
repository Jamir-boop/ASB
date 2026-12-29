//! The parts of a large JSON text, so that a reader holds only one part as a `Value`.

use crate::js;

/// The keys (empty in an array) and the JSON texts of the values of an object or array; `None` when the text is neither. It checks only the
/// outer form: the caller must parse each value to know that the whole text is JSON.
pub fn json_items(text: &str) -> Option<(bool, Vec<(String, &str)>)> {
    let mut cursor = Cursor { text, at: 0 };
    let is_object = match cursor.next()? {
        b'{' => true,
        b'[' => false,
        _ => return None,
    };
    let end = if is_object { b'}' } else { b']' };
    let mut items = Vec::new();
    if cursor.peek()? == end {
        cursor.next();
    } else {
        loop {
            let mut key = String::new();
            if is_object {
                let start = cursor.skip_space();
                cursor.string()?;
                key = js::parse(&text[start..cursor.at]).ok()?.as_str()?.to_owned();
                (cursor.next()? == b':').then_some(())?;
            }
            let start = cursor.skip_space();
            cursor.value()?;
            items.push((key, &text[start..cursor.at]));
            match cursor.next()? {
                b',' => {}
                byte if byte == end => break,
                _ => return None,
            }
        }
    }
    (cursor.skip_space() == text.len()).then_some((is_object, items))
}

struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl Cursor<'_> {
    fn skip_space(&mut self) -> usize {
        while matches!(self.text.as_bytes().get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
        self.at
    }

    /// The next byte that is no white space.
    fn peek(&mut self) -> Option<u8> {
        let at = self.skip_space();
        self.text.as_bytes().get(at).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }

    fn string(&mut self) -> Option<()> {
        (self.next()? == b'"').then_some(())?;
        loop {
            // A cut text can end after a backslash: then `at` is past its end.
            let rest = self.text.as_bytes().get(self.at..)?;
            let found = rest.iter().position(|byte| matches!(byte, b'"' | b'\\'))?;
            self.at += found + 1;
            if rest[found] == b'"' {
                return Some(());
            }
            // The escaped character can be of more than one byte only in a text that is no JSON; `value` finds a character border again.
            self.at += 1;
        }
    }

    /// Goes to the comma or the bracket after the value.
    fn value(&mut self) -> Option<()> {
        let mut depth = 0;
        loop {
            match self.text.as_bytes().get(self.at)? {
                b'"' => {
                    self.string()?;
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b',' | b'}' | b']' if depth == 0 => return Some(()),
                b'}' | b']' => depth -= 1,
                _ => {}
            }
            self.at += 1;
        }
    }
}
