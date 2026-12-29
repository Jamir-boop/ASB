//! The parts of DER that a certificate and a key have. Another form of BER is `None` everywhere.

use std::iter::Peekable;
use std::vec::IntoIter;

pub(super) const BOOLEAN: u8 = 1;
pub(super) const INTEGER: u8 = 2;
pub(super) const BIT_STRING: u8 = 3;
pub(super) const OCTET_STRING: u8 = 4;
const NULL: u8 = 5;
pub(super) const OBJECT: u8 = 6;
const UTF8: u8 = 12;
pub(super) const UTC_TIME: u8 = 23;
pub(super) const GENERALIZED_TIME: u8 = 24;
pub(super) const UNIVERSAL: u8 = 28;
pub(super) const BMP: u8 = 30;
pub(super) const SEQUENCE: u8 = 0x30;
pub(super) const SET: u8 = 0x31;
/// A value with a list of others.
const CONSTRUCTED: u8 = 0x20;
/// The tag of the field `[0]`.
pub(super) const CONTEXT: u8 = 0x80;
/// The same for a field with a list.
pub(super) const CONTEXT_LIST: u8 = CONTEXT | CONSTRUCTED;

/// More levels than a certificate has.
const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) struct Element<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub whole: &'a [u8],
}

fn items(mut input: &[u8]) -> Option<Vec<Element<'_>>> {
    let mut items = Vec::new();
    while !input.is_empty() {
        let (item, rest) = Element::first(input)?;
        items.push(item);
        input = rest;
    }
    Some(items)
}

/// If a certificate looks like one but is no DER: OpenSSL also reads other forms of BER, for example a length with more bytes than it needs.
pub(super) fn has_other_form(certificate: &[u8]) -> bool {
    let is_der = Element::first(certificate).is_some_and(|(whole, _)| whole.is_good());
    let head = 2 + certificate.get(1).filter(|size| **size > 0x80).map_or(0, |size| usize::from(size & 0x7f));
    !is_der && certificate.first() == Some(&SEQUENCE) && certificate.get(head) == Some(&SEQUENCE)
}

impl<'a> Element<'a> {
    /// The first value, and what follows it.
    pub fn first(input: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let (&[tag, size], rest) = input.split_first_chunk()?;
        let (length, rest) = match size {
            0..=0x7f => (usize::from(size), rest),
            // 0x80 is a value with no length.
            0x81..=0x84 => {
                let (digits, rest) = rest.split_at_checked(usize::from(size & 0x7f))?;
                let length = digits.iter().fold(0, |length, byte| length << 8 | usize::from(*byte));
                (digits[0] != 0 && length >= 0x80).then_some((length, rest))?
            }
            _ => return None,
        };
        let (content, rest) = rest.split_at_checked(length)?;
        // A tag with more bytes.
        (tag & 0x1f != 0x1f).then_some(())?;
        Some((Self { tag, content, whole: &input[..input.len() - rest.len()] }, rest))
    }

    /// The one value of a text.
    pub fn only(input: &'a [u8]) -> Option<Self> {
        Self::first(input).filter(|(_, rest)| rest.is_empty()).map(|(only, _)| only)
    }

    /// If each value inside has a good form.
    pub fn is_good(&self) -> bool {
        self.is_good_at(0)
    }

    fn is_good_at(&self, depth: usize) -> bool {
        match self.tag {
            tag if tag & CONSTRUCTED != 0 => {
                depth < MAX_DEPTH
                    && items(self.content).is_some_and(|items| items.iter().all(|item| item.is_good_at(depth + 1)))
            }
            BOOLEAN => self.boolean().is_some(),
            INTEGER => self.integer().is_some(),
            BIT_STRING => self.bits().is_some(),
            NULL => self.content.is_empty(),
            OBJECT => self.object().is_some(),
            UTF8 => str::from_utf8(self.content).is_ok(),
            UNIVERSAL => self.content.len().is_multiple_of(4),
            BMP => self.content.len().is_multiple_of(2),
            _ => true,
        }
    }

    pub fn boolean(&self) -> Option<bool> {
        matches!(self.content, [_]).then(|| self.content != [0])
    }

    /// The bytes of a number; the first bit is the sign.
    pub fn integer(&self) -> Option<&'a [u8]> {
        match self.content {
            [] | [0, 0..0x80, ..] | [0xff, 0x80..=0xff, ..] => None,
            bytes => Some(bytes),
        }
    }

    pub fn object(&self) -> Option<&'a [u8]> {
        let is_start = |at: usize| at == 0 || self.content[at - 1] & 0x80 == 0;
        let is_padded = self.content.iter().enumerate().any(|(at, byte)| *byte == 0x80 && is_start(at));
        (self.content.last()? & 0x80 == 0 && !is_padded).then_some(self.content)
    }

    /// The bytes of a `BIT STRING`. The bits at its end that do not count are 0.
    pub fn bits(&self) -> Option<Vec<u8>> {
        let (&unused, bytes) = self.content.split_first().filter(|(unused, _)| **unused < 8)?;
        let mut bytes = bytes.to_vec();
        if let Some(last) = bytes.last_mut() {
            *last &= 0xff << unused;
        }
        Some(bytes)
    }

    /// The values of a list with this tag.
    pub fn list(&self, tag: u8) -> Option<Vec<Self>> {
        if self.tag == tag { items(self.content) } else { None }
    }

    pub fn fields(&self, tag: u8) -> Option<Fields<'a>> {
        Some(Fields(self.list(tag)?.into_iter().peekable()))
    }
}

/// The parts of a `SEQUENCE`, in order.
pub(super) struct Fields<'a>(Peekable<IntoIter<Element<'a>>>);

impl<'a> Fields<'a> {
    /// The next part, if it has this tag.
    pub fn take(&mut self, tag: u8) -> Option<Element<'a>> {
        self.0.next_if(|item| item.tag == tag)
    }

    pub fn next(&mut self) -> Option<Element<'a>> {
        self.0.next()
    }

    /// `None` when a part is left.
    pub fn end(mut self) -> Option<()> {
        self.0.next().is_none().then_some(())
    }
}
