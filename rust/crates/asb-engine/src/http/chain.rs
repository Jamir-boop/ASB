//! The fault that Node.js 24 shows for a chain of certificates (`X509_verify_cert` of OpenSSL 3.5). `rustls-webpki` decides if a chain is good
//! (`WebClient::check`); it knows fewer faults, and takes some roots and uses of a key that OpenSSL refuses.

use tokio_rustls::rustls::crypto::WebPkiSupportedAlgorithms;
use tokio_rustls::rustls::pki_types::ServerName;

use super::certificate::Certificate;
use super::tls::TlsFault;

const fn fault(code: &'static str, message: &'static str) -> TlsFault {
    TlsFault { code, message }
}

/// OpenSSL looks for an issuer until the chain has more certificates than this. Its fault "certificate chain too long" never stays: one more
/// always comes after it.
const MAX_CHAIN: usize = 101;

/// `build_chain`: the server certificate, its issuer, and so on; a trusted issuer goes before one that the server sent. It also gives how
/// many of them come from the server, and if the chain ends at a trusted root.
fn build<'c>(
    leaf: &'c Certificate,
    others: &'c [Certificate],
    trusted: &'c [Certificate],
    now_ms: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> (Vec<&'c Certificate>, usize, bool) {
    let mut chain = vec![leaf];
    let mut sent_count = 1;
    while let Some(&last) = chain.last().filter(|_| chain.len() <= MAX_CHAIN) {
        // The first one that is valid now, or the one that ends last.
        let best = |mut found: Vec<&'c Certificate>| {
            // A built-in root has no key ID, so its key must say if it is the issuer.
            found.sort_by_key(|other| !(other.der.is_empty() && last.is_signed_by(other, algorithms) == Some(true)));
            let valid = found.iter().find(|other| other.is_valid_at(now_ms)).copied();
            let is_later = |other: &Certificate, first: &Certificate| {
                other.not_after_ms.zip(first.not_after_ms).is_some_and(|(other, first)| other > first)
            };
            valid
                .or_else(|| found.into_iter().reduce(|first, other| if is_later(other, first) { other } else { first }))
        };
        let has_trusted = sent_count < chain.len();
        let is_root = last.is_self_signed();
        match best(trusted.iter().filter(|other| other.has_issued(last)).collect()) {
            // A trusted certificate with the same name as a self-signed one must be the same.
            Some(issuer) if is_root => {
                if issuer.der == last.der {
                    chain.pop();
                    chain.push(issuer);
                    return (chain, sent_count - 1, true);
                }
            }
            Some(issuer) => {
                chain.push(issuer);
                if issuer.is_self_signed() {
                    return (chain, sent_count, true);
                }
                continue;
            }
            None => {}
        }
        if has_trusted || is_root {
            break;
        }
        let is_new = |other: &&Certificate| chain.iter().all(|used| used.der != other.der);
        let Some(issuer) = best(others.iter().filter(|other| other.has_issued(last)).filter(is_new).collect()) else {
            break;
        };
        chain.push(issuer);
        sent_count += 1;
    }
    (chain, sent_count, false)
}

/// The usual fault. OpenSSL goes on after a fault, and the last one stays. A signature that ring cannot check is the only fault with no name.
fn chain_fault(
    chain: &[&Certificate],
    sent_count: usize,
    is_trusted: bool,
    now_ms: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Option<TlsFault> {
    let top = chain.len() - 1;
    let mut is_unknown = false;
    let mut last = None;
    if !is_trusted {
        last = Some(match (chain[top].is_self_signed(), top) {
            (true, 0) => fault("DEPTH_ZERO_SELF_SIGNED_CERT", "self-signed certificate"),
            (true, _) => fault("SELF_SIGNED_CERT_IN_CHAIN", "self-signed certificate in certificate chain"),
            _ if sent_count <= top => fault("UNABLE_TO_GET_ISSUER_CERT", "unable to get issuer certificate"),
            _ => fault("UNABLE_TO_GET_ISSUER_CERT_LOCALLY", "unable to get local issuer certificate"),
        });
    }
    // `check_extensions`
    let mut path_length = 0;
    for (index, certificate) in chain.iter().enumerate() {
        if certificate.has_unknown_critical {
            last = Some(fault("UNSPECIFIED", "unhandled critical extension"));
        }
        if certificate.is_proxy {
            last = Some(fault("UNSPECIFIED", "proxy certificates not allowed, please set the appropriate flag"));
        }
        let authority = certificate.authority();
        if index > 0 && (authority == 0 || (index < top && authority != 1)) {
            last = Some(fault("INVALID_CA", "invalid CA certificate"));
        }
        // OpenSSL does not judge the use of a certificate that it cannot read.
        if !certificate.is_broken && !certificate.fits_purpose(index > 0) {
            last = Some(fault("INVALID_PURPOSE", "unsuitable certificate purpose"));
        }
        if index > 1 && certificate.path_length().is_some_and(|limit| path_length > limit) {
            last = Some(fault("PATH_LENGTH_EXCEEDED", "path length constraint exceeded"));
        }
        // A certificate that issued itself does not count.
        path_length += u64::from(index > 0 && certificate.subject != certificate.issuer);
    }
    // `check_auth_level`
    for (index, certificate) in chain.iter().enumerate() {
        if index > 0 && certificate.key.is_weak() {
            last = Some(fault("UNSPECIFIED", "CA certificate key too weak"));
        }
        if index < top && certificate.has_weak_signature() {
            last = Some(fault("UNSPECIFIED", "CA signature digest algorithm too weak"));
        }
    }
    // `internal_verify`: from the top to the server certificate. The dates of a top that is no root do not count.
    let has_root = chain[top].is_self_signed();
    for (index, certificate) in chain.iter().enumerate().rev().skip(usize::from(!has_root && top > 0)) {
        match chain.get(index + 1) {
            Some(issuer) => {
                if !issuer.can_sign() {
                    last = Some(fault("UNSPECIFIED", "key usage does not include certificate signing"));
                }
                match certificate.is_signed_by(issuer, algorithms) {
                    Some(true) => {}
                    Some(false) => last = Some(fault("CERT_SIGNATURE_FAILURE", "certificate signature failure")),
                    None => is_unknown = true,
                }
            }
            None if !has_root => {
                last = Some(fault("UNABLE_TO_VERIFY_LEAF_SIGNATURE", "unable to verify the first certificate"));
            }
            None => {}
        }
        match certificate.not_before_ms {
            None => {
                let message = "format error in certificate's notBefore field";
                last = Some(fault("ERROR_IN_CERT_NOT_BEFORE_FIELD", message));
            }
            Some(at) if now_ms < at => last = Some(fault("CERT_NOT_YET_VALID", "certificate is not yet valid")),
            Some(_) => {}
        }
        match certificate.not_after_ms {
            None => {
                let message = "format error in certificate's notAfter field";
                last = Some(fault("ERROR_IN_CERT_NOT_AFTER_FIELD", message));
            }
            Some(at) if now_ms >= at => last = Some(fault("CERT_HAS_EXPIRED", "certificate has expired")),
            Some(_) => {}
        }
    }
    for (index, certificate) in chain.iter().enumerate().rev() {
        for issuer in chain[index + 1..].iter().rev() {
            last = certificate.breaks_constraints(issuer, index == 0).or(last);
        }
    }
    last.or(is_unknown.then_some(TlsFault::OTHER))
}

/// The fault of the certificates of a server. `trusted` has the certificates of `ca`, and then the built-in roots. `sent` starts with the one of
/// the server.
///
/// It gives the certificates of the server that the chain has: `webpki` must take these too. With none, Node.js takes the chain and `webpki`
/// cannot, so the checks here are the only ones. This list is closed (D-46): a certificate of the server that is itself trusted, also with
/// `CA:TRUE`, and the critical extensions of `is_only_for_node`.
pub(super) fn check<'c>(
    sent: &'c [Certificate],
    trusted: &'c [Certificate],
    name: &ServerName<'_>,
    now_ms: i64,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<Vec<&'c Certificate>, TlsFault> {
    let (leaf, others) = sent.split_first().ok_or(TlsFault::OTHER)?;
    let (mut chain, sent_count, is_trusted) = build(leaf, others, trusted, now_ms, algorithms);
    if let Some(fault) = chain_fault(&chain, sent_count, is_trusted, now_ms, algorithms) {
        return Err(fault);
    }
    if !leaf.is_for(name) {
        return Err(fault("ERR_TLS_CERT_ALTNAME_INVALID", "Hostname/IP does not match certificate's altnames"));
    }
    let is_leaf_trusted = trusted.iter().any(|own| own.der == leaf.der);
    let is_only_for_node =
        is_leaf_trusted || chain[..chain.len() - 1].iter().any(|certificate| certificate.has_critical_for_node);
    chain.truncate(if is_only_for_node { 0 } else { sent_count });
    Ok(chain)
}
