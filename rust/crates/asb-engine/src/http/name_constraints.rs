//! `GeneralNames`, and the hosts and addresses that an authority can sign for (`nameConstraints`).

use super::der::{BIT_STRING, BMP, CONTEXT, CONTEXT_LIST, Element, OBJECT, SEQUENCE, UNIVERSAL};
use super::tls::TlsFault;

/// The tag of a name, and its content.
pub(super) type General = (u8, Vec<u8>);

pub(super) const DNS: u8 = CONTEXT | 2;
pub(super) const DIRECTORY: u8 = CONTEXT_LIST | 4;
pub(super) const ADDRESS: u8 = CONTEXT | 7;
/// A base with a limit of its depth.
const WITH_DEPTH: u8 = 0;

/// `None` for a name with no good form.
fn general(element: &Element<'_>) -> Option<General> {
    const OTHER: u8 = CONTEXT_LIST;
    const PARTY: u8 = CONTEXT_LIST | 5;
    const REGISTERED_ID: u8 = CONTEXT | 8;
    let is_text = |element: Element<'_>| matches!(element.tag, 12 | 19 | 20 | UNIVERSAL | BMP).then_some(());
    match element.tag {
        // E-mail address, host, X.400 address, URI, and IP address
        0x81 | DNS | 0xa3 | 0x86 | ADDRESS => {}
        OTHER => {
            let mut fields = element.fields(OTHER)?;
            fields.take(OBJECT)?;
            Element::only(fields.take(CONTEXT_LIST)?.content)?;
            fields.end()?;
        }
        DIRECTORY => drop(attributes(&Element::only(element.content)?)?),
        PARTY => {
            let mut fields = element.fields(PARTY)?;
            if let Some(assigner) = fields.take(CONTEXT_LIST) {
                is_text(Element::only(assigner.content)?)?;
            }
            is_text(Element::only(fields.take(CONTEXT_LIST | 1)?.content)?)?;
            fields.end()?;
        }
        REGISTERED_ID => drop(element.object()?),
        _ => return None,
    }
    Some((element.tag, element.content.to_vec()))
}

pub(super) fn general_names(element: &Element<'_>, tag: u8) -> Option<Vec<General>> {
    element.list(tag)?.iter().map(general).collect()
}

/// The attributes of a distinguished name: the ID, and the value.
pub(super) fn attributes<'a>(name: &Element<'a>) -> Option<Vec<(&'a [u8], Element<'a>)>> {
    let sets = name.list(SEQUENCE)?.into_iter().map(|set| set.list(super::der::SET)).collect::<Option<Vec<_>>>()?;
    let attribute = |pair: Element<'a>| {
        let mut fields = pair.fields(SEQUENCE)?;
        let (id, value) = (fields.take(OBJECT)?.content, fields.next()?);
        fields.end()?;
        // `B_ASN1_PRINTABLE`
        matches!(value.tag, BIT_STRING | 12 | 18 | 19 | 20 | 22 | SEQUENCE | UNIVERSAL | BMP).then_some((id, value))
    };
    sets.into_iter().flatten().map(attribute).collect()
}

/// `permittedSubtrees` and `excludedSubtrees`
#[derive(Clone, Debug, Default)]
pub(super) struct NameConstraints {
    permitted: Vec<General>,
    excluded: Vec<General>,
}

impl NameConstraints {
    pub fn parse(element: &Element<'_>) -> Option<Self> {
        let base = |subtree: Element<'_>| {
            let mut fields = subtree.fields(SEQUENCE)?;
            let base = general(&fields.next()?)?;
            let mut limits = [CONTEXT, CONTEXT | 1].into_iter().filter_map(|tag| fields.take(tag)).peekable();
            let has_limit = limits.peek().is_some();
            limits.all(|limit| limit.integer().is_some()).then_some(())?;
            fields.end()?;
            Some(if has_limit { (WITH_DEPTH, base.1) } else { base })
        };
        let mut fields = element.fields(SEQUENCE)?;
        let mut subtrees = |tag| match fields.take(tag) {
            Some(list) => list.list(tag)?.into_iter().map(base).collect(),
            None => Some(Vec::new()),
        };
        let constraints = Self { permitted: subtrees(CONTEXT_LIST)?, excluded: subtrees(CONTEXT_LIST | 1)? };
        fields.end()?;
        Some(constraints)
    }

    /// The fault of the names of a certificate below this authority. As in `webpki`, a name of another kind than a host or an address may not
    /// have a limit.
    pub fn check(&self, names: &[General]) -> Option<TlsFault> {
        let fault = |message| Some(TlsFault { code: "UNSPECIFIED", message });
        let all = || self.permitted.iter().chain(&self.excluded);
        // So many names would need too much time.
        if names.len() * all().count() > 1 << 20
            || all().any(|(tag, _)| {
                !matches!(*tag, DNS | ADDRESS) && (*tag == WITH_DEPTH || names.iter().any(|name| name.0 == *tag))
            })
        {
            return Some(TlsFault::OTHER);
        }
        for name in names {
            let has_sizes = |base: &General| matches!((name.1.len(), base.1.len()), (4 | 16, 8 | 32));
            if name.0 == ADDRESS && all().any(|base| base.0 == ADDRESS && !has_sizes(base)) {
                return fault("unsupported or invalid name syntax");
            }
            let mut permitted = self.permitted.iter().filter(|base| base.0 == name.0).peekable();
            if permitted.peek().is_some() && !permitted.any(|base| contains(base, name)) {
                return fault("permitted subtree violation");
            }
            if self.excluded.iter().any(|base| base.0 == name.0 && contains(base, name)) {
                return fault("excluded subtree violation");
            }
        }
        None
    }
}

/// An address has 4 or 16 bytes, and its base has two times as many.
fn contains((tag, base): &General, (_, name): &General) -> bool {
    if *tag == ADDRESS {
        let (network, mask) = base.split_at(base.len() / 2);
        return name.len() == mask.len() && (0..name.len()).all(|at| name[at] & mask[at] == network[at] & mask[at]);
    }
    let Some(start) = name.len().checked_sub(base.len()) else { return false };
    name[start..].eq_ignore_ascii_case(base)
        && (start == 0 || base.first().is_none_or(|first| *first == b'.') || name[start - 1] == b'.')
}
