//! What `chain.rs` and the handshake need of a certificate, and `tls.checkServerIdentity`. ring checks each signature.

use std::net::IpAddr;

use asb_core::js;
use tokio_rustls::rustls::SignatureScheme;
use tokio_rustls::rustls::crypto::WebPkiSupportedAlgorithms;
use tokio_rustls::rustls::pki_types::{ServerName, SignatureVerificationAlgorithm, TrustAnchor};

use super::der::{
    BIT_STRING, BMP, BOOLEAN, CONTEXT, CONTEXT_LIST, Element, GENERALIZED_TIME, INTEGER, OBJECT, OCTET_STRING,
    SEQUENCE, UNIVERSAL, UTC_TIME,
};
use super::name_constraints::{ADDRESS, DIRECTORY, DNS, General, NameConstraints, attributes, general_names};
use super::tls::TlsFault;

/// The parts of a certificate that the checks use. A name and an algorithm are the content of their DER value.
#[derive(Clone, Debug, Default)]
pub(super) struct Certificate {
    /// All of it. Empty for a root of the built-in list, which has only a name, a key, and constraints.
    pub der: Vec<u8>,
    signed: Vec<u8>,
    /// The algorithm of the signature. The one in the signed part is the same, or `has_other_algorithm` is true.
    algorithm: Vec<u8>,
    has_other_algorithm: bool,
    signature: Vec<u8>,
    is_version_1: bool,
    serial: Option<Vec<u8>>,
    pub issuer: Vec<u8>,
    pub subject: Vec<u8>,
    /// `None` for a date that is none.
    pub not_before_ms: Option<i64>,
    pub not_after_ms: Option<i64>,
    pub key: PublicKey,
    /// `basicConstraints`: `CA`, and the path length.
    constraints: Option<(bool, Option<u64>)>,
    /// The first byte of `keyUsage`.
    key_usage: Option<u8>,
    /// The first byte of `nsCertType`.
    old_type: Option<u8>,
    /// `extendedKeyUsage` with the use for a server, or without it.
    serves: Option<bool>,
    key_id: Option<Vec<u8>>,
    /// `authorityKeyIdentifier`
    issuer_key_id: Option<Vec<u8>>,
    issuer_serial: Option<Vec<u8>>,
    /// The issuer of the issuer.
    issuer_issuer: Option<Vec<u8>>,
    /// `subjectAltName`
    other_names: Vec<General>,
    name_constraints: Option<NameConstraints>,
    pub is_proxy: bool,
    pub has_unknown_critical: bool,
    /// A critical extension of `is_only_for_node`.
    pub has_critical_for_node: bool,
    /// An extension that OpenSSL cannot read.
    pub is_broken: bool,
    names: Names,
}

#[derive(Clone, Debug, Default)]
struct Names {
    dns: Vec<String>,
    addresses: Vec<IpAddr>,
    common: Vec<String>,
}

const DIGITAL_SIGNATURE: u8 = 0x80;
const KEY_CERT_SIGN: u8 = 0x04;
/// `digitalSignature`, `keyEncipherment`, or `keyAgreement`.
const KEY_FOR_TLS: u8 = DIGITAL_SIGNATURE | 0x20 | 0x08;
const OLD_SSL_SERVER: u8 = 0x40;
const OLD_SSL_AUTHORITY: u8 = 0x04;

const COMMON_NAME: &[u8] = &[0x55, 4, 3];

/// The ID of an algorithm of PKCS #1, for a signature or a key.
fn is_rsa(algorithm: &[u8]) -> bool {
    algorithm.starts_with(&[6, 9, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1])
}

/// The ID of an algorithm of ANSI X9.62, which has the elliptic curves.
fn is_elliptic(algorithm: &[u8]) -> bool {
    matches!(algorithm, [6, _, 0x2a, 0x86, 0x48, 0xce, 0x3d, ..])
}

/// Ed25519 and Ed448, whose signatures and keys have the same ID.
fn edwards_id(algorithm: &[u8]) -> Option<&[u8]> {
    algorithm.get(..5).filter(|id| matches!(id, [6, 3, 0x2b, 0x65, 0x70 | 0x71]))
}

/// `SubjectPublicKeyInfo`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PublicKey {
    algorithm: Vec<u8>,
    bits: Vec<u8>,
}

impl PublicKey {
    pub fn parse(info: &Element<'_>) -> Option<Self> {
        let mut fields = info.fields(SEQUENCE)?;
        let algorithm = algorithm(&fields.next()?)?.to_vec();
        let bits = fields.take(BIT_STRING)?.bits()?;
        fields.end()?;
        Some(Self { algorithm, bits })
    }

    /// The bits of the modulus of an RSA key, and the bytes of its exponent.
    fn rsa(&self) -> Option<(usize, usize)> {
        let key = Element::only(&self.bits).filter(|_| is_rsa(&self.algorithm))?;
        let mut fields = key.fields(SEQUENCE)?;
        let modulus = fields.take(INTEGER)?.integer()?;
        let digits = modulus.strip_prefix(&[0]).unwrap_or(modulus);
        let bits = digits.len() * 8 - digits.first()?.leading_zeros() as usize;
        Some((bits, fields.take(INTEGER)?.content.len()))
    }

    /// An RSA key below 112 bits of strength, as OpenSSL rounds it.
    pub fn is_weak(&self) -> bool {
        self.rsa().is_some_and(|(bits, _)| bits < 1963)
    }

    /// If ring can check a signature with this key: no short RSA key or long exponent, and only the usual form of a point.
    fn is_for_ring(&self) -> bool {
        self.rsa().is_none_or(|(bits, exponent)| (2041..=8192).contains(&bits) && exponent < 5)
            && (!is_elliptic(&self.algorithm) || self.bits.first() == Some(&4))
    }

    fn verify(&self, ring: &dyn SignatureVerificationAlgorithm, data: &[u8], signature: &[u8]) -> bool {
        *ring.public_key_alg_id() == *self.algorithm && ring.verify_signature(&self.bits, data, signature).is_ok()
    }
}

/// The times that `X509_cmp_time` takes: `YYMMDDHHMMSSZ` (years 1950 to 2049) and `YYYYMMDDHHMMSSZ`. The outer `None` is for a value that is
/// no time at all.
fn time_ms(element: &Element<'_>) -> Option<Option<i64>> {
    let text = element.content;
    if !matches!((element.tag, text.len()), (UTC_TIME, 13..) | (GENERALIZED_TIME, 15..)) {
        return None;
    }
    let parse = || {
        let digits = text.strip_suffix(b"Z").filter(|digits| digits.iter().all(u8::is_ascii_digit))?;
        let digits = str::from_utf8(digits).ok()?;
        let full = match (element.tag, digits.len()) {
            (UTC_TIME, 12) => format!("{}{digits}", if digits < "50" { "20" } else { "19" }),
            (GENERALIZED_TIME, 14) => digits.to_owned(),
            _ => return None,
        };
        let part = |from: usize, to: usize| full[from..to].parse::<i64>().ok();
        let (year, month, day) = (part(0, 4)?, part(4, 6)?, part(6, 8)?);
        let (hour, minute, second) = (part(8, 10)?, part(10, 12)?, part(12, 14)?);
        let start = |month| js::utc_ms(year, month - 1, 1, 0, 0, 0, 0);
        let days = (start(month + 1) - start(month)) / 86_400_000;
        let is_good = (1..=12).contains(&month) && (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60;
        is_good.then(|| js::utc_ms(year, month - 1, day, hour, minute, second, 0))
    };
    Some(parse())
}

/// If OpenSSL takes this extension as a critical one (`X509_supported_extension`).
fn is_supported(id: &[u8]) -> bool {
    matches!(
        id,
        [0x55, 0x1d, 15 | 17 | 19 | 30..=33 | 36 | 37 | 54]
            | [0x60, 0x86, 0x48, 1, 0x86, 0xf8, 0x42, 1, 1]
            | [0x2b, 6, 1, 5, 5, 7, 1, 7 | 8 | 14]
            | [0x2b, 6, 1, 5, 5, 7, 48, 1, 5]
    )
}

/// Those of them that Node.js takes with no look at the value, and `webpki` refuses (D-46): `certificatePolicies`, `policyMappings`,
/// `policyConstraints`, `inhibitAnyPolicy`, and `id-pkix-ocsp-nocheck`.
fn is_only_for_node(id: &[u8]) -> bool {
    matches!(id, [0x55, 0x1d, 32 | 33 | 36 | 54] | [0x2b, 6, 1, 5, 5, 7, 48, 1, 5])
}

/// The ID of an algorithm, and one parameter or none.
fn algorithm<'a>(element: &Element<'a>) -> Option<&'a [u8]> {
    let mut fields = element.fields(SEQUENCE)?;
    fields.take(OBJECT)?;
    fields.next();
    fields.end()?;
    Some(element.content)
}

impl Certificate {
    /// RFC 5280: `Certificate { tbsCertificate { [0] version, serial, algorithm, issuer, validity, subject, key, ..., [3] extensions },
    /// algorithm, signature }`. What follows it does not count.
    pub fn parse(input: &[u8]) -> Option<Self> {
        let (whole, _) = Element::first(input).filter(|(whole, _)| whole.is_good())?;
        let mut parts = whole.fields(SEQUENCE)?;
        let signed = parts.take(SEQUENCE)?;
        let outer = algorithm(&parts.next()?)?;
        let signature = parts.take(BIT_STRING)?;
        parts.end()?;

        let mut body = signed.fields(SEQUENCE)?;
        let version = match body.take(CONTEXT_LIST) {
            Some(version) => Element::only(version.content).filter(|version| version.tag == INTEGER)?.content,
            None => &[0],
        };
        let serial = body.take(INTEGER)?.content.to_vec();
        let inner = algorithm(&body.next()?)?;
        let issuer = body.next()?;
        attributes(&issuer)?;
        let mut times = body.take(SEQUENCE)?.fields(SEQUENCE)?;
        let (not_before_ms, not_after_ms) = (time_ms(&times.next()?)?, time_ms(&times.next()?)?);
        times.end()?;
        let subject = body.next()?;
        let common = attributes(&subject)?.into_iter().filter(|(id, _)| *id == COMMON_NAME);
        let key = PublicKey::parse(&body.next()?)?;
        for tag in [CONTEXT | 1, CONTEXT | 2] {
            if let Some(id) = body.take(tag) {
                id.bits()?;
            }
        }
        let extensions = body.take(CONTEXT_LIST | 3);
        body.end()?;

        let mut certificate = Self {
            der: whole.whole.to_vec(),
            signed: signed.whole.to_vec(),
            algorithm: outer.to_vec(),
            has_other_algorithm: inner != outer || signature.content[0] != 0,
            signature: signature.bits()?,
            is_version_1: version == [0],
            serial: Some(serial),
            issuer: issuer.content.to_vec(),
            subject: subject.content.to_vec(),
            not_before_ms,
            not_after_ms,
            key,
            ..Self::default()
        };
        certificate.names.common = common.filter_map(|(_, value)| common_name(&value)).collect();
        if let Some(extensions) = extensions {
            certificate.read_extensions(&Element::only(extensions.content)?)?;
        }
        Some(certificate)
    }

    fn read_extensions(&mut self, list: &Element<'_>) -> Option<()> {
        let mut seen = Vec::new();
        for extension in list.list(SEQUENCE)? {
            let mut fields = extension.fields(SEQUENCE)?;
            let id = fields.take(OBJECT)?.content;
            let is_critical = fields.take(BOOLEAN).is_some_and(|flag| flag.boolean() == Some(true));
            let value = fields.take(OCTET_STRING)?.content;
            fields.end()?;
            self.has_unknown_critical |= is_critical && !is_supported(id);
            self.has_critical_for_node |= is_critical && is_only_for_node(id);
            if is_known(id) {
                let value = Element::first(value).map(|(value, _)| value).filter(Element::is_good);
                self.is_broken |= seen.contains(&id) || value.and_then(|value| self.read(id, &value)).is_none();
            }
            seen.push(id);
        }
        Some(())
    }

    /// Reads an extension that `is_known`; `None` when it is not right.
    fn read(&mut self, id: &[u8], value: &Element<'_>) -> Option<()> {
        match id {
            // `basicConstraints`
            [.., 19] => {
                let mut fields = value.fields(SEQUENCE)?;
                let is_authority = fields.take(BOOLEAN).and_then(|flag| flag.boolean()).unwrap_or_default();
                let length = fields.take(INTEGER).map(|length| length.content);
                fields.end()?;
                if length.is_some_and(|length| length[0] >= 0x80) {
                    return None;
                }
                // A larger number is no limit.
                let length = length.filter(|length| length.len() <= 8);
                let length = length.map(|length| length.iter().fold(0, |sum, byte| sum << 8 | u64::from(*byte)));
                self.constraints = Some((is_authority, length));
            }
            // `keyUsage`
            [.., 15] => {
                let bits = Some(value).filter(|value| value.tag == BIT_STRING)?.bits()?;
                bits.iter().take(2).any(|byte| *byte != 0).then_some(())?;
                self.key_usage = Some(bits[0]);
            }
            // `extendedKeyUsage`
            [.., 37] => {
                // `serverAuth`, and the old `msSGC` and `nsSGC`, which `webpki` refuses.
                const FOR_A_SERVER: [&[u8]; 3] = [
                    &[0x2b, 6, 1, 5, 5, 7, 3, 1],
                    &[0x2b, 6, 1, 4, 1, 0x82, 0x37, 10, 3, 3],
                    &[0x60, 0x86, 0x48, 1, 0x86, 0xf8, 0x42, 4, 1],
                ];
                let ids = value.list(SEQUENCE)?;
                self.serves = Some(ids.iter().any(|id| FOR_A_SERVER.contains(&id.content)));
                return ids.iter().all(|id| id.tag == OBJECT).then_some(());
            }
            // `subjectKeyIdentifier`
            [0x55, 0x1d, 14] => {
                self.key_id = Some(Some(value).filter(|value| value.tag == OCTET_STRING)?.content.to_vec());
            }
            // `authorityKeyIdentifier`
            [.., 35] => {
                let mut fields = value.fields(SEQUENCE)?;
                self.issuer_key_id = fields.take(CONTEXT).map(|id| id.content.to_vec());
                if let Some(names) = fields.take(CONTEXT_LIST | 1) {
                    let names = general_names(&names, CONTEXT_LIST | 1)?;
                    let issuer = names.iter().find(|name| name.0 == DIRECTORY);
                    self.issuer_issuer = issuer.and_then(|name| Some(Element::only(&name.1)?.content.to_vec()));
                }
                if let Some(serial) = fields.take(CONTEXT | 2) {
                    self.issuer_serial = Some(serial.integer()?.to_vec());
                }
                fields.end()?;
            }
            // `subjectAltName`
            [.., 17] => {
                self.other_names = general_names(value, SEQUENCE)?;
                for (tag, name) in &self.other_names {
                    match *tag {
                        DNS => self.names.dns.push(name.iter().copied().map(char::from).collect()),
                        ADDRESS => self.names.addresses.extend(address(name)),
                        _ => {}
                    }
                }
            }
            // `nameConstraints`
            [.., 30] => self.name_constraints = Some(NameConstraints::parse(value)?),
            // `nsCertType`
            [.., 1] => {
                let bits = Some(value).filter(|value| value.tag == BIT_STRING)?.bits()?;
                self.old_type = Some(bits.first().copied().unwrap_or_default());
            }
            // `proxyCertInfo`
            _ => self.is_proxy = true,
        }
        Some(())
    }

    /// A root of the built-in list is a good one at each time.
    pub fn of_anchor(anchor: &TrustAnchor<'_>) -> Option<Self> {
        fn list(content: &[u8]) -> Element<'_> {
            Element { tag: SEQUENCE, content, whole: content }
        }
        let name_constraints = match &anchor.name_constraints {
            Some(constraints) => Some(NameConstraints::parse(&list(constraints))?),
            None => None,
        };
        Some(Self {
            issuer: anchor.subject.to_vec(),
            subject: anchor.subject.to_vec(),
            not_before_ms: Some(i64::MIN),
            not_after_ms: Some(i64::MAX),
            key: PublicKey::parse(&list(&anchor.subject_public_key_info))?,
            constraints: Some((true, None)),
            name_constraints,
            ..Self::default()
        })
    }

    /// `ossl_x509_likely_issued`
    pub fn has_issued(&self, other: &Self) -> bool {
        let fits = |own: &Option<Vec<u8>>, wanted: &Option<Vec<u8>>| {
            own.as_ref().zip(wanted.as_ref()).is_none_or(|(own, wanted)| own == wanted)
        };
        let (signature, key) = (&other.algorithm, &self.key.algorithm);
        !self.is_broken
            && !other.is_broken
            && self.subject == other.issuer
            && fits(&self.key_id, &other.issuer_key_id)
            && fits(&self.serial, &other.issuer_serial)
            && other.issuer_issuer.as_ref().is_none_or(|issuer| *issuer == self.issuer)
            && (!is_rsa(signature) || is_rsa(key))
            && (!is_elliptic(signature) || is_elliptic(key))
            && edwards_id(signature).is_none_or(|id| edwards_id(key) == Some(id))
    }

    pub fn is_self_signed(&self) -> bool {
        // A built-in root has no signature here.
        self.der.is_empty() || self.has_issued(self)
    }

    /// `ossl_x509_check_cert_time`: the end of the last second does not count.
    pub fn is_valid_at(&self, now_ms: i64) -> bool {
        self.not_before_ms.is_some_and(|at| at <= now_ms) && self.not_after_ms.is_some_and(|at| now_ms < at)
    }

    /// `None` for an algorithm or a key that ring does not have. Such a chain is refused.
    pub fn is_signed_by(&self, issuer: &Self, known: &WebPkiSupportedAlgorithms) -> Option<bool> {
        let mut fitting = known.all.iter().filter(|ring| *ring.signature_alg_id() == *self.algorithm);
        let ring = fitting.find(|ring| *ring.public_key_alg_id() == *issuer.key.algorithm)?;
        if self.has_other_algorithm {
            return Some(false);
        }
        let is_good = issuer.key.verify(*ring, &self.signed, &self.signature);
        (is_good || issuer.key.is_for_ring()).then_some(is_good)
    }

    /// RSA with MD5, and RSA and ECDSA with SHA-1.
    pub fn has_weak_signature(&self) -> bool {
        let id = Element::first(&self.algorithm).map_or(&[][..], |(id, _)| id.content);
        matches!(id, [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 4 | 5] | [0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 1])
    }

    /// Checks the signature of a handshake. The functions of rustls for it refuse some certificates that Node.js takes.
    pub fn check_handshake(
        &self,
        algorithms: &WebPkiSupportedAlgorithms,
        is_1_3: bool,
        scheme: SignatureScheme,
        message: &[u8],
        signature: &[u8],
    ) -> bool {
        use SignatureScheme as Scheme;
        if is_1_3 && matches!(scheme, Scheme::RSA_PKCS1_SHA256 | Scheme::RSA_PKCS1_SHA384 | Scheme::RSA_PKCS1_SHA512) {
            return false;
        }
        // `ssl_check_srvr_ecc_cert_and_alg`
        if !is_1_3
            && is_elliptic(&self.key.algorithm)
            && self.key_usage.is_some_and(|usage| usage & DIGITAL_SIGNATURE == 0)
        {
            return false;
        }
        let fitting =
            algorithms.mapping.iter().find(|(item, _)| *item == scheme).map_or(&[][..], |(_, fitting)| *fitting);
        // In TLS 1.3 a scheme names its curve, which is the first one.
        let count = if is_1_3 { 1 } else { fitting.len() };
        fitting.iter().take(count).any(|ring| self.key.verify(*ring, message, signature))
    }

    /// `ossl_x509_signing_allowed`
    pub fn can_sign(&self) -> bool {
        self.key_usage.is_none_or(|usage| usage & KEY_CERT_SIGN != 0)
    }

    pub fn path_length(&self) -> Option<u64> {
        self.constraints?.1
    }

    /// `X509_check_ca`: 0 for no authority, 1 for one that says so, and another number for an old kind of certificate.
    pub fn authority(&self) -> u8 {
        match (self.key_usage, self.constraints) {
            (Some(usage), _) if usage & KEY_CERT_SIGN == 0 => 0,
            (_, Some((is_authority, _))) => is_authority.into(),
            (None, None) if self.is_version_1 && self.is_self_signed() => 3,
            (Some(_), None) => 4,
            _ if self.old_type.is_some_and(|kinds| kinds & OLD_SSL_AUTHORITY != 0) => 5,
            _ => 0,
        }
    }

    /// `check_purpose_ssl_server`
    pub fn fits_purpose(&self, is_issuer: bool) -> bool {
        self.serves != Some(false)
            && if is_issuer {
                self.authority() != 0
            } else {
                self.old_type.is_none_or(|kinds| kinds & OLD_SSL_SERVER != 0)
                    && self.key_usage.is_none_or(|usage| usage & KEY_FOR_TLS != 0)
            }
    }

    /// The fault of the names of this certificate below one of its issuers.
    pub fn breaks_constraints(&self, issuer: &Self, is_leaf: bool) -> Option<TlsFault> {
        let constraints = issuer.name_constraints.as_ref()?;
        let mut names = self.other_names.clone();
        if !self.subject.is_empty() {
            names.push((DIRECTORY, Vec::new()));
        }
        // `cn2dnsid`: a common name that looks like a host counts when there is no DNS name.
        if is_leaf && self.names.dns.is_empty() {
            let is_host = |name: &&String| {
                name.contains('.') && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            };
            names.extend(self.names.common.iter().filter(is_host).map(|name| (DNS, name.clone().into())));
        }
        constraints.check(&names)
    }

    /// `tls.checkServerIdentity`
    pub fn is_for(&self, name: &ServerName<'_>) -> bool {
        self.names.fit(name)
    }
}

/// The extensions that `Certificate::read` reads.
fn is_known(id: &[u8]) -> bool {
    matches!(
        id,
        [0x55, 0x1d, 14 | 15 | 17 | 19 | 30 | 35 | 37]
            | [0x60, 0x86, 0x48, 1, 0x86, 0xf8, 0x42, 1, 1]
            | [0x2b, 6, 1, 5, 5, 7, 1, 14]
    )
}

/// The letters of a common name; those of a text in UTF-8 as Latin-1, so only ASCII is right.
fn common_name(value: &Element<'_>) -> Option<String> {
    let size = match value.tag {
        UNIVERSAL => 4,
        BMP => 2,
        _ => 1,
    };
    let letters = value.content.chunks(size).map(|part| part.iter().fold(0, |sum, byte| sum << 8 | u32::from(*byte)));
    letters.map(char::from_u32).collect()
}

fn address(bytes: &[u8]) -> Option<IpAddr> {
    let v4 = <[u8; 4]>::try_from(bytes).map(IpAddr::from);
    v4.or_else(|_| <[u8; 16]>::try_from(bytes).map(IpAddr::from)).ok()
}

impl Names {
    /// `tls.checkServerIdentity`
    fn fit(&self, name: &ServerName<'_>) -> bool {
        let host = match name {
            ServerName::IpAddress(address) => return self.addresses.contains(&IpAddr::from(*address)),
            ServerName::DnsName(host) => host.as_ref().to_ascii_lowercase(),
            _ => return false,
        };
        // The common name counts only when there is no DNS name.
        let patterns = if self.dns.is_empty() { &self.common } else { &self.dns };
        patterns.iter().any(|pattern| fits_pattern(host.strip_suffix('.').unwrap_or(&host), pattern))
    }
}

/// `check` of `tls.js`
fn fits_pattern(host: &str, pattern: &str) -> bool {
    let pattern = pattern.strip_suffix('.').unwrap_or(pattern).to_ascii_lowercase();
    let (host, parts): (Vec<&str>, Vec<&str>) = (host.split('.').collect(), pattern.split('.').collect());
    let is_bad = |part: &&str| part.is_empty() || !part.bytes().all(|byte| matches!(byte, 0x21..=0x7f));
    if host.len() != parts.len() || parts.iter().any(is_bad) || host[1..] != parts[1..] {
        return false;
    }
    match parts[0].split_once('*') {
        Some((start, end)) if !parts[0].contains("xn--") => {
            !end.contains('*')
                && parts.len() > 2
                && start.len() + end.len() <= host[0].len()
                && host[0].starts_with(start)
                && host[0].ends_with(end)
        }
        _ => host[0] == parts[0],
    }
}

#[cfg(test)]
mod tests {
    use base64::prelude::{BASE64_STANDARD, Engine as _};
    use serde_json::Value;
    use tokio_rustls::rustls::pki_types::ServerName;

    use super::super::der::{Element, OCTET_STRING};
    use super::{Certificate, Names};

    fn table() -> Value {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/http.json");
        let file = std::env::var("ASB_HTTP_VALUES").unwrap_or_else(|_| file.into());
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn values(value: &Value) -> impl Iterator<Item = &str> {
        value.as_array().unwrap().iter().map(|item| item.as_str().unwrap())
    }

    #[test]
    fn a_signature_of_a_handshake_needs_the_scheme_of_the_key_and_of_the_version() {
        let table = table();
        let algorithms = super::super::tls::provider().signature_verification_algorithms;
        let text = "text ".repeat(40);
        for row in table["signatures"].as_array().unwrap() {
            let [name, _, is_1_3, signature, wanted] = &row.as_array().unwrap()[..] else { panic!("{row}") };
            let der = BASE64_STANDARD
                .decode(table["certificates"][name.as_str().unwrap()]["cert"].as_str().unwrap())
                .unwrap();
            let scheme = u16::try_from(row[1].as_u64().unwrap()).unwrap().into();
            let mut signature = BASE64_STANDARD.decode(signature.as_str().unwrap()).unwrap();
            let certificate = Certificate::parse(&der).unwrap();
            let check = |signature: &[u8], text: &str| {
                certificate.check_handshake(&algorithms, *is_1_3 == true, scheme, text.as_bytes(), signature)
            };
            assert_eq!(check(&signature, &text), *wanted, "{row}");
            assert!(!check(&signature, &text[1..]), "{row}");
            *signature.last_mut().unwrap() ^= 1;
            assert!(!check(&signature, &text), "{row}");
        }
    }

    #[test]
    fn a_certificate_has_the_names_that_node_takes() {
        let table = table();
        let rows = table["names"].as_array().unwrap();
        assert!(rows.len() > 100);
        for row in rows {
            let names = Names {
                dns: values(&row[1]).map(str::to_owned).collect(),
                addresses: values(&row[2]).map(|address| address.parse().unwrap()).collect(),
                common: values(&row[3]).map(str::to_owned).collect(),
            };
            let host = ServerName::try_from(row[0].as_str().unwrap()).unwrap();
            assert_eq!(names.fit(&host), row[4], "{row}");
        }
        let good = BASE64_STANDARD.decode(table["certificates"]["good"]["cert"].as_str().unwrap()).unwrap();
        let names = Certificate::parse(&good).unwrap().names;
        assert_eq!((&*names.dns, &*names.common), (&["localhost".into()][..], &["good".into()][..]));
        assert_eq!(names.addresses, ["127.0.0.1".parse::<std::net::IpAddr>().unwrap()]);
        // A cut certificate gives no panic.
        for size in 0..good.len() {
            assert!(Certificate::parse(&good[..size]).is_none());
        }
    }

    type Change<'a> = &'a dyn Fn(&mut Vec<u8>);

    /// The same values with a change of the one at `at`, and right sizes around it. It also looks into the text of an extension.
    fn changed(input: &[u8], at: &mut Option<usize>, change: Change<'_>) -> Vec<u8> {
        let mut output = Vec::new();
        let mut rest = input;
        while let Some((item, after)) = Element::first(rest) {
            let is_list = item.tag & 0x20 != 0 || (item.tag == OCTET_STRING && Element::only(item.content).is_some());
            let mut content = if is_list { changed(item.content, at, change) } else { item.content.to_vec() };
            if *at == Some(0) {
                change(&mut content);
            }
            *at = at.and_then(|at| at.checked_sub(1));
            output.push(item.tag);
            match content.len() {
                size @ 0..0x80 => output.push(size as u8),
                size @ 0x80..0x100 => output.extend([0x81, size as u8]),
                size => output.extend([0x82, (size >> 8) as u8, size as u8]),
            }
            output.extend(content);
            rest = after;
        }
        output
    }

    #[test]
    fn a_damaged_certificate_gives_no_panic() {
        let table = table();
        let algorithms = super::super::tls::provider().signature_verification_algorithms;
        let read = |name: &str| BASE64_STANDARD.decode(table["certificates"][name]["cert"].as_str().unwrap()).unwrap();
        let host = ServerName::try_from("localhost").unwrap();
        let changes: [Change<'_>; 7] = [
            &|content| content.clear(),
            &|content| content.truncate(1),
            &|content| content.truncate(content.len().saturating_sub(1)),
            &|content| content.push(0),
            &|content| content.insert(0, 0xff),
            &|content| content.fill(0xff),
            &|content| content.fill(b'9'),
        ];
        let mut count = 0;
        for row in table["checks"].as_array().unwrap() {
            let sent: Vec<_> = values(&row[0]).map(read).collect();
            let trusted: Vec<_> = values(&row[1]).filter_map(|name| Certificate::parse(&read(name))).collect();
            let check = |sent: &[Vec<u8>]| {
                let sent: Option<Vec<_>> = sent.iter().map(|der| Certificate::parse(der)).collect();
                sent.map(|sent| {
                    super::super::chain::check(&sent, &trusted, &host, 1_800_000_000_000, &algorithms).is_ok()
                })
            };
            for place in 0..sent.len().min(2) {
                for change in changes {
                    for number in 0.. {
                        let mut at = Some(number);
                        let mut sent = sent.clone();
                        sent[place] = changed(&sent[place], &mut at, change);
                        if at.is_some() {
                            break;
                        }
                        count += usize::from(check(&sent).is_some());
                    }
                }
            }
        }
        assert!(count > 10_000, "{count}");
    }
}
