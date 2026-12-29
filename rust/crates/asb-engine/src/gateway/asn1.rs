//! Why OpenSSL reads no certificate from these bytes (`crypto/asn1/tasn_dec.c`): it stops at the first value that is not the one of its table, and the
//! log of the engine shows the text of this fault. Also the parts of a P-256 key, which OpenSSL reads with fewer checks than ring.

type Fault = &'static str;

const WRONG_TAG: Fault = "error:068000A8:asn1 encoding routines::wrong tag";
const TOO_LONG: Fault = "error:0680009B:asn1 encoding routines::too long";
const HEADER_TOO_LONG: Fault = "error:0680007B:asn1 encoding routines::header too long";
const TOO_SMALL: Fault = "error:068000E0:asn1 encoding routines::too small";
const MISSING_END: Fault = "error:06800089:asn1 encoding routines::missing eoc";
const UNEXPECTED_END: Fault = "error:0680009F:asn1 encoding routines::unexpected eoc";
const FIELD_MISSING: Fault = "error:06800079:asn1 encoding routines::field missing";
const LENGTH_MISMATCH: Fault = "error:06800094:asn1 encoding routines::sequence length mismatch";
const NOT_CONSTRUCTED: Fault = "error:06800095:asn1 encoding routines::sequence not constructed";
const OUTER_LENGTH_MISMATCH: Fault = "error:06800077:asn1 encoding routines::explicit length mismatch";
const OUTER_NOT_CONSTRUCTED: Fault = "error:06800078:asn1 encoding routines::explicit tag not constructed";
const NOT_UNIVERSAL: Fault = "error:0680008B:asn1 encoding routines::mstring not universal";
const TEXT_WRONG_TAG: Fault = "error:0680008C:asn1 encoding routines::mstring wrong tag";
const NOT_PRIMITIVE: Fault = "error:068000C3:asn1 encoding routines::type not primitive";
const NOT_IN_PARTS: Fault = "error:0680009C:asn1 encoding routines::type not constructed";
const NESTED_TEXT: Fault = "error:068000C5:asn1 encoding routines::nested asn1 string";
const NULL_LENGTH: Fault = "error:06800090:asn1 encoding routines::null is wrong length";
const BMP_LENGTH: Fault = "error:068000D6:asn1 encoding routines::bmpstring is wrong length";
const UNIVERSAL_LENGTH: Fault = "error:068000D7:asn1 encoding routines::universalstring is wrong length";
const BOOLEAN_LENGTH: Fault = "error:0680006A:asn1 encoding routines::boolean is wrong length";
const ZERO_CONTENT: Fault = "error:068000DE:asn1 encoding routines::illegal zero content";
const PADDING: Fault = "error:068000DD:asn1 encoding routines::illegal padding";
const TOO_SHORT: Fault = "error:06800098:asn1 encoding routines::string too short";
const BITS_LEFT: Fault = "error:068000DC:asn1 encoding routines::invalid bit string bits left";
const BAD_OBJECT: Fault = "error:068000D8:asn1 encoding routines::invalid object encoding";
const BAD_UTF8: Fault = "error:06800086:asn1 encoding routines::invalid utf8string";
const UTC_TOO_SHORT: Fault = "error:068000E9:asn1 encoding routines::utctime is too short";
const TIME_TOO_SHORT: Fault = "error:068000E8:asn1 encoding routines::generalizedtime is too short";

const BOOLEAN: u8 = 1;
const INTEGER: u8 = 2;
const BIT_STRING: u8 = 3;
const OCTET_STRING: u8 = 4;
const NULL: u8 = 5;
const OBJECT: u8 = 6;
const ENUMERATED: u8 = 10;
const UTF8: u8 = 12;
const SEQUENCE: u8 = 16;
const SET: u8 = 17;
const UTC_TIME: u8 = 23;
const GENERALIZED_TIME: u8 = 24;
const UNIVERSAL: u8 = 28;
const BMP: u8 = 30;
const CONSTRUCTED: u8 = 0x20;
const CONTEXT: u8 = 0x80;

enum Kind {
    /// A value with this tag, which has the content of this type.
    Value(u8, u8),
    Any,
    /// `MSTRING`: one of these types, one bit for each.
    OneOf(u32),
    /// The parts, and if a part can be missing.
    Sequence(&'static [(bool, Kind)]),
    List(u8, &'static Kind),
    /// `EXPLICIT`
    Inside(u8, &'static Kind),
}

const fn value(tag: u8) -> Kind {
    Kind::Value(tag, tag)
}

const fn types(list: &[u8]) -> u32 {
    let (mut bits, mut at) = (0, 0);
    while at < list.len() {
        bits |= 1 << list[at];
        at += 1;
    }
    bits
}

const ALGORITHM: Kind = Kind::Sequence(&[(false, value(OBJECT)), (true, Kind::Any)]);
/// `B_ASN1_PRINTABLE`
const NAME_TEXT: Kind = Kind::OneOf(types(&[3, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 19, 20, 22, 28, 29, 30]));
const NAME: Kind =
    Kind::List(SEQUENCE, &Kind::List(SET, &Kind::Sequence(&[(false, value(OBJECT)), (false, NAME_TEXT)])));
const TIME: Kind = Kind::OneOf(types(&[UTC_TIME, GENERALIZED_TIME]));
const EXTENSION: Kind = Kind::Sequence(&[(false, value(OBJECT)), (true, value(BOOLEAN)), (false, value(OCTET_STRING))]);
const SIGNED: Kind = Kind::Sequence(&[
    (true, Kind::Inside(CONTEXT, &value(INTEGER))),
    (false, value(INTEGER)),
    (false, ALGORITHM),
    (false, NAME),
    (false, Kind::Sequence(&[(false, TIME), (false, TIME)])),
    (false, NAME),
    (false, Kind::Sequence(&[(false, ALGORITHM), (false, value(BIT_STRING))])),
    (true, Kind::Value(CONTEXT | 1, BIT_STRING)),
    (true, Kind::Value(CONTEXT | 2, BIT_STRING)),
    (true, Kind::Inside(CONTEXT | 3, &Kind::List(SEQUENCE, &EXTENSION))),
]);
const CERTIFICATE: Kind = Kind::Sequence(&[(false, SIGNED), (false, ALGORITHM), (false, value(BIT_STRING))]);

/// Why these bytes do not start with a certificate, or `None` when each of its values has the right form.
pub(super) fn certificate_fault(der: &[u8]) -> Option<Fault> {
    read(der, &CERTIFICATE, false).err()
}

/// The same for an `EncryptedPrivateKeyInfo`.
pub(super) fn locked_key_fault(der: &[u8]) -> Option<Fault> {
    const LOCKED_KEY: Kind = Kind::Sequence(&[(false, ALGORITHM), (false, value(OCTET_STRING))]);
    read(der, &LOCKED_KEY, false).err()
}

/// The same for what a `TRUSTED CERTIFICATE` has after its certificate (`X509_CERT_AUX`): the uses, the refused uses, a name, a key ID, and others.
pub(super) fn trust_fault(der: &[u8]) -> Option<Fault> {
    const TRUST: Kind = Kind::Sequence(&[
        (true, Kind::List(SEQUENCE, &value(OBJECT))),
        (true, Kind::List(CONTEXT, &value(OBJECT))),
        (true, value(UTF8)),
        (true, value(OCTET_STRING)),
        (true, Kind::List(CONTEXT | 1, &ALGORITHM)),
    ]);
    read(der, &TRUST, false).err()
}

/// The first value, and what follows it.
pub(super) fn first_element(input: &[u8]) -> Result<(&[u8], &[u8]), Fault> {
    let element = Element::first(input)?;
    Ok((&input[..input.len() - element.rest.len()], element.rest))
}

struct Element<'a> {
    /// The class and the number. A number above 30 is 31, which no value of a certificate has.
    tag: u8,
    is_constructed: bool,
    /// The length is not known: the content goes to an end mark, and `content` has all that follows.
    is_open: bool,
    content: &'a [u8],
    rest: &'a [u8],
}

impl<'a> Element<'a> {
    /// `ASN1_get_object`
    fn first(input: &'a [u8]) -> Result<Self, Fault> {
        let (tag, mut rest) = input.split_first().ok_or(TOO_SMALL)?;
        if tag & 0x1f == 0x1f {
            let end = rest.iter().position(|byte| byte & 0x80 == 0).ok_or(HEADER_TOO_LONG)?;
            rest = &rest[end + 1..];
        }
        let (size, rest) = rest.split_first().ok_or(HEADER_TOO_LONG)?;
        let is_constructed = tag & CONSTRUCTED != 0;
        if *size == 0x80 {
            let open = Self { tag: tag & !CONSTRUCTED, is_constructed, is_open: true, content: rest, rest: &[] };
            return is_constructed.then_some(open).ok_or(HEADER_TOO_LONG);
        }
        let (length, rest) = if *size < 0x80 {
            (u64::from(*size), rest)
        } else {
            let (digits, rest) = rest.split_at_checked(usize::from(size & 0x7f)).ok_or(HEADER_TOO_LONG)?;
            let digits = &digits[digits.iter().position(|digit| *digit != 0).unwrap_or(digits.len())..];
            let length = digits.iter().fold(0, |length, digit| length << 8 | u64::from(*digit));
            (digits.len() <= 8 && length <= i64::MAX as u64).then_some((length, rest)).ok_or(HEADER_TOO_LONG)?
        };
        let (content, rest) =
            usize::try_from(length).ok().and_then(|length| rest.split_at_checked(length)).ok_or(TOO_LONG)?;
        Ok(Self { tag: tag & !CONSTRUCTED, is_constructed, is_open: false, content, rest })
    }

    /// What follows this value, when `left` is what its parts leave of its content.
    fn end(&self, left: &'a [u8], fault: Fault) -> Result<&'a [u8], Fault> {
        if self.is_open {
            return left.strip_prefix(&[0, 0]).ok_or(MISSING_END);
        }
        if left.is_empty() { Ok(self.rest) } else { Err(fault) }
    }
}

fn is_end_mark(input: &[u8]) -> bool {
    input.starts_with(&[0, 0])
}

/// What follows the value. `None`: the value is missing, and it can be.
fn read<'a>(input: &'a [u8], kind: &Kind, can_be_missing: bool) -> Result<Option<&'a [u8]>, Fault> {
    let own = Element::first(input)?;
    let rest = match kind {
        Kind::Value(tag, _) | Kind::List(tag, _) | Kind::Inside(tag, _) if own.tag != *tag => {
            return if can_be_missing { Ok(None) } else { Err(WRONG_TAG) };
        }
        Kind::Sequence(_) if own.tag != SEQUENCE => return if can_be_missing { Ok(None) } else { Err(WRONG_TAG) },
        Kind::Value(_, form) => check(*form, &own)?,
        Kind::Any => check(own.tag, &own)?,
        Kind::OneOf(_) if own.tag & 0xc0 != 0 => return Err(NOT_UNIVERSAL),
        Kind::OneOf(bits) if bits & 1 << own.tag == 0 => return Err(TEXT_WRONG_TAG),
        // OpenSSL compares names in UTF-8, so it reads their texts.
        Kind::OneOf(_) if own.tag == UTF8 && !own.is_constructed && str::from_utf8(own.content).is_err() => {
            return Err(BAD_UTF8);
        }
        Kind::OneOf(_) => check(own.tag, &own)?,
        Kind::Sequence(_) if !own.is_constructed => return Err(NOT_CONSTRUCTED),
        Kind::Sequence(parts) => {
            let mut content = own.content;
            let mut parts = parts.iter().peekable();
            while let Some((is_optional, part)) = parts.next_if(|_| !content.is_empty() && !is_end_mark(content)) {
                content = read(content, part, *is_optional && parts.peek().is_some())?.unwrap_or(content);
            }
            if is_end_mark(content) && !own.is_open && parts.peek().is_some() {
                return Err(UNEXPECTED_END);
            }
            let rest = own.end(content, LENGTH_MISMATCH)?;
            if parts.any(|(is_optional, _)| !is_optional) {
                return Err(FIELD_MISSING);
            }
            rest
        }
        Kind::List(_, item) => {
            let mut content = own.content;
            while !content.is_empty() && !is_end_mark(content) {
                content = read(content, item, false)?.unwrap_or_default();
            }
            own.end(content, UNEXPECTED_END)?
        }
        Kind::Inside(..) if !own.is_constructed => return Err(OUTER_NOT_CONSTRUCTED),
        Kind::Inside(_, inner) => {
            let left = read(own.content, inner, false)?.unwrap_or_default();
            own.end(left, OUTER_LENGTH_MISMATCH)?
        }
    };
    Ok(Some(rest))
}

/// `asn1_collect`: the end of a text in parts.
fn collect<'a>(own: &Element<'a>, depth: u8) -> Result<&'a [u8], Fault> {
    let mut parts = own.content;
    while !parts.is_empty() && !is_end_mark(parts) {
        let part = Element::first(parts)?;
        parts = match part.is_constructed {
            true if depth == 5 => return Err(NESTED_TEXT),
            true => collect(&part, depth + 1)?,
            false => part.rest,
        };
    }
    own.end(parts, UNEXPECTED_END)
}

/// `asn1_d2i_ex_primitive`: a value of this type, and what follows it.
fn check<'a>(form: u8, own: &Element<'a>) -> Result<&'a [u8], Fault> {
    let content = own.content;
    let is_start = |at: usize| at == 0 || content[at - 1] & 0x80 == 0;
    let fault = match (form, content) {
        (BOOLEAN | INTEGER | NULL | OBJECT | ENUMERATED, _) if own.is_constructed => NOT_PRIMITIVE,
        (SEQUENCE | SET, _) if !own.is_constructed => NOT_IN_PARTS,
        (SEQUENCE | SET | 0x40.., _) if !own.is_open => return Ok(own.rest),
        _ if own.is_constructed => return collect(own, 0),
        (BOOLEAN, content) if content.len() != 1 => BOOLEAN_LENGTH,
        (NULL, [_, ..]) => NULL_LENGTH,
        (INTEGER | ENUMERATED, []) => ZERO_CONTENT,
        (INTEGER | ENUMERATED, [0, 0..0x80, ..] | [0xff, 0x80..=0xff, ..]) => PADDING,
        (BIT_STRING, []) => TOO_SHORT,
        (BIT_STRING, [8..=0xff, ..]) => BITS_LEFT,
        (OBJECT, [] | [.., 0x80..=0xff]) => BAD_OBJECT,
        (OBJECT, _) if (0..content.len()).any(|at| content[at] == 0x80 && is_start(at)) => BAD_OBJECT,
        (UTC_TIME, content) if content.len() < 13 => UTC_TOO_SHORT,
        (GENERALIZED_TIME, content) if content.len() < 15 => TIME_TOO_SHORT,
        (BMP, content) if !content.len().is_multiple_of(2) => BMP_LENGTH,
        (UNIVERSAL, content) if !content.len().is_multiple_of(4) => UNIVERSAL_LENGTH,
        _ => return Ok(own.rest),
    };
    Err(fault)
}

/// `ssl_security_cert_sig`: a signature with less than 112 bits of strength, or one that OpenSSL does not know. Only the certificate of another issuer
/// has this check.
pub(super) fn has_weak_signature(certificate: &[u8]) -> bool {
    fn parts(list: &[u8]) -> Option<Vec<&[u8]>> {
        let mut rest = Element::first(list).ok()?.content;
        let mut parts = Vec::new();
        while !rest.is_empty() {
            let (part, after) = first_element(rest).ok()?;
            parts.push(part);
            rest = after;
        }
        Some(parts)
    }
    let is_weak = || {
        let own = parts(certificate)?;
        let signed = parts(own.first()?)?;
        // The version can be missing.
        let first = usize::from(signed.first()?[0] == CONTEXT | CONSTRUCTED);
        let algorithm = Element::first(parts(own.get(1)?)?.first()?).ok()?.content;
        // The list comes from a run with each algorithm that OpenSSL has.
        let is_strong = matches!(
            algorithm,
            [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 10..=14]
                | [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 2 | 3]
                | [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 1..=4]
                | [0x60, 0x86, 0x48, 1, 0x65, 3, 4, 3, 1 | 2 | 9..=31]
                | [0x2b, 0x81, 4, 1, 11 | 14, 0..=3]
                | [0x2b, 0x65, 0x70 | 0x71]
                | [0x2a, 0x81, 0x1c, 0xcf, 0x55, 1, 0x83, 0x75]
        );
        Some(!is_strong && signed.get(first + 2)? != signed.get(first + 4)?)
    };
    is_weak().unwrap_or(false)
}

/// The private number of a P-256 key (`PrivateKeyInfo`), and its public point (x and y), which can be missing. As OpenSSL, it does not look at the
/// version of the inner key.
pub(super) fn p256_key(der: &[u8]) -> Option<(&[u8], Option<Vec<u8>>)> {
    /// The next value, when it starts with this byte.
    fn take<'a>(input: &mut &'a [u8], start: u8) -> Option<&'a [u8]> {
        let own = Element::first(input).ok().filter(|own| input[0] == start && !own.is_open)?;
        *input = own.rest;
        Some(own.content)
    }
    const LIST: u8 = SEQUENCE | CONSTRUCTED;
    const CURVE: u8 = CONTEXT | CONSTRUCTED;
    const P256: &[u8] = b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07";
    let key = &mut take(&mut &*der, LIST)?;
    let is_known = matches!(take(key, INTEGER)?, [0 | 1]) && take(key, LIST)? == P256;
    let inner = &mut take(&mut take(key, OCTET_STRING).filter(|_| is_known)?, LIST)?;
    take(inner, INTEGER)?;
    let number = take(inner, OCTET_STRING)?;
    take(inner, CURVE).is_none_or(|curve| *curve == P256[9..]).then_some(())?;
    let mut point = match take(inner, CURVE | 1) {
        Some(mut bits) => take(&mut bits, BIT_STRING).filter(|_| bits.is_empty())?,
        None if inner.is_empty() => return Some((number, None)),
        None => return None,
    };
    let unused = point.split_off_first().filter(|unused| **unused < 8)?;
    let (form, point) = point.split_first()?;
    let mut point = point.to_vec();
    let last = point.last_mut()?;
    *last &= 0xff << unused;
    // The form 4, or 6 and 7, which also have the last bit of y.
    (point.len() == 64 && (*form == 4 || *form == 6 | (point[63] & 1))).then_some((number, Some(point)))
}
