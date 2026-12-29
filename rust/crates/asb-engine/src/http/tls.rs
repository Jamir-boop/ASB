//! TLS as the servers and clients of the baseline use it: TLS 1.3 with a certificate that ASB pins, and the usual check for public servers.

use std::fmt::{self, Write as _};
use std::io;
use std::sync::Arc;

use asb_core::platform::{Env, env_text};
use asb_core::runtime_text::read_text;
use sha2::{Digest, Sha256};
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::client::{Resumption, verify_server_cert_signed_by_trust_anchor};
use tokio_rustls::rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms, ring};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer, ServerName, TrustAnchor,
    UnixTime,
};
use tokio_rustls::rustls::server::ParsedCertificate;
use tokio_rustls::rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use tokio_rustls::rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio_rustls::rustls::version::TLS13;
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, InconsistentKeys, InvalidMessage,
    RootCertStore, ServerConfig, SignatureScheme,
};

use super::certificate::{Certificate, PublicKey};
use super::chain;
use super::der::{CONTEXT_LIST, Element, OCTET_STRING, SEQUENCE, has_other_form};

/// A server of Node.js takes only this protocol. One that also takes h2 changes the phone to HTTP/2.
pub(super) const PROTOCOL: &[u8] = b"http/1.1";

/// The certificate of this machine and its key.
#[derive(Debug)]
pub struct Identity {
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

/// Why the files `key.pem` and `cert.pem` give no listener. The gateway of 1.26.0 has another result for each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadIdentity {
    /// `new X509Certificate(cert)` fails: `cert.pem` does not start with a certificate.
    Certificate,
    /// `https.createServer` fails: a bad key, a key of another certificate, or a weak or a later certificate that is not right. Also a key that ring
    /// does not have (D-41).
    Server,
}

impl Identity {
    /// The files `key.pem` and `cert.pem`. The first certificate is the one that the listener serves, and that has the fingerprint.
    /// `server_config` checks that the key is the one of this certificate.
    pub fn from_pem(key: &[u8], certificate: &[u8]) -> Result<Self, BadIdentity> {
        let certificates = plain_pem(certificate, &["X509 CERTIFICATE", "TRUSTED CERTIFICATE"]);
        let mut certificates =
            CertificateDer::pem_slice_iter(&certificates).map(|item| Certificate::parse(&item.ok()?));
        // `X509Certificate` also reads a file with no PEM, but a server does not.
        let first = certificates.next().flatten().ok_or_else(|| match Certificate::parse(certificate) {
            Some(_) => BadIdentity::Server,
            None => BadIdentity::Certificate,
        })?;
        let chain = [Some(first)].into_iter().chain(certificates).map(|own| own_certificate(own?));
        let chain = chain.collect::<Option<Vec<_>>>().ok_or(BadIdentity::Server)?;
        let key = PrivateKeyDer::pem_slice_iter(&plain_pem(key, &[])).flatten().find_map(|key| own_key(&key));
        Ok(Self { chain, key: key.ok_or(BadIdentity::Server)? })
    }

    fn certified_key(&self, provider: &CryptoProvider) -> Result<CertifiedKey, Error> {
        let key = provider.key_provider.load_private_key(self.key.clone_key())?;
        let own = self.chain.first().and_then(|own| Certificate::parse(own));
        let own = own.ok_or(BAD_CERTIFICATE)?;
        let public = key.public_key().and_then(|info| PublicKey::parse(&Element::only(&info)?));
        if public.as_ref() != Some(&own.key) {
            return Err(Error::InconsistentKeys(InconsistentKeys::KeyMismatch));
        }
        Ok(CertifiedKey::new(self.chain.clone(), key))
    }
}

/// A PEM file in the form that `pki-types` reads. OpenSSL also takes a byte order mark before each part, other bytes at the end of a line, and
/// these labels for a certificate. For it, a line does not end with only a carriage return.
fn plain_pem(text: &[u8], labels: &[&str]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(text.len());
    // The first line that OpenSSL reads for a part: the one of the file, and the one after the end of another part.
    let (mut is_first, mut is_in_part) = (true, false);
    for line in text.split(|byte| *byte == b'\n') {
        let line = line.strip_prefix(b"\xef\xbb\xbf").filter(|_| is_first).unwrap_or(line);
        is_first = is_in_part && line.starts_with(b"-----END ");
        is_in_part = !is_first && (is_in_part || line.starts_with(b"-----BEGIN "));
        let end = line.iter().rposition(|byte| matches!(byte, b'!'..=0x7f)).map_or(0, |at| at + 1);
        let label = labels.iter().find(|label| {
            let rest =
                [&b"-----BEGIN "[..], b"-----END "].into_iter().find_map(|start| line[..end].strip_prefix(start));
            rest.and_then(|rest| rest.strip_suffix(b"-----")) == Some(label.as_bytes())
        });
        match label {
            Some(_) if line.starts_with(b"-----B") => plain.extend_from_slice(b"-----BEGIN CERTIFICATE-----"),
            Some(_) => plain.extend_from_slice(b"-----END CERTIFICATE-----"),
            None => plain.extend(line[..end].iter().map(|byte| if *byte == b'\r' { b' ' } else { *byte })),
        }
        plain.push(b'\n');
    }
    plain
}

/// `ssl_security_cert`: a weak key or a weak signature is refused.
fn own_certificate(own: Certificate) -> Option<CertificateDer<'static>> {
    let is_weak = own.key.is_weak() || (own.has_weak_signature() && !own.is_self_signed());
    (!is_weak).then(|| own.der.into())
}

/// A key that ring takes. Bytes after it do not count.
fn own_key(key: &PrivateKeyDer<'_>) -> Option<PrivateKeyDer<'static>> {
    let whole = Element::first(key.secret_der())?.0;
    let bytes = whole.whole.to_vec();
    let own: PrivateKeyDer<'static> = match key {
        PrivateKeyDer::Pkcs1(_) => PrivatePkcs1KeyDer::from(bytes).into(),
        // The old form must name its curve. The new one can also have the old label.
        PrivateKeyDer::Sec1(_) => match whole.list(SEQUENCE)?.get(2)?.tag {
            CONTEXT_LIST => PrivateSec1KeyDer::from(bytes).into(),
            OCTET_STRING => PrivatePkcs8KeyDer::from(bytes).into(),
            _ => return None,
        },
        _ => PrivatePkcs8KeyDer::from(bytes).into(),
    };
    provider().key_provider.load_private_key(own.clone_key()).ok().map(|_| own)
}

/// The SHA-256 of a certificate (DER) in lower case hex: the pin.
pub fn fingerprint(certificate: &[u8]) -> String {
    Sha256::digest(certificate).iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// The crate marks ring as old because it has no post-quantum key exchange. The other provider needs CMake and a C compiler.
#[allow(deprecated)]
pub(super) fn provider() -> Arc<CryptoProvider> {
    use ring::kx_group::{SECP256R1, SECP384R1, X25519};
    // A client sends the key of the first group. A server of Node.js asks one more time when it is P-384, which is the first one of the crate.
    Arc::new(CryptoProvider { kx_groups: vec![X25519, SECP256R1, SECP384R1], ..ring::default_provider() })
}

/// The listener of the gateway: TLS 1.3 only. It asks for a client certificate, and takes none and each one; the member routes check it.
pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>, Error> {
    let provider = provider();
    let own = SingleCertAndKey::from(identity.certified_key(&provider)?);
    let any = Arc::new(AnyCertificate(provider.signature_verification_algorithms));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(any)
        .with_cert_resolver(Arc::new(own));
    config.alpn_protocols = vec![PROTOCOL.to_vec()];
    Ok(Arc::new(config))
}

/// A client that takes each certificate, for `Security::Pinned`: the pin check comes before the first byte of the request. A member
/// sends its own certificate. Each connection makes a full handshake, so the check reads the certificate that the server sends now.
pub fn pinned_client(identity: Option<&Identity>) -> Result<Arc<ClientConfig>, Error> {
    let provider = provider();
    let own = identity.map(|identity| identity.certified_key(&provider)).transpose()?;
    let any = Arc::new(AnyCertificate(provider.signature_verification_algorithms));
    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(any);
    let mut config = match own {
        Some(own) => builder.with_client_cert_resolver(Arc::new(SingleCertAndKey::from(own))),
        None => builder.with_no_client_auth(),
    };
    config.resumption = Resumption::disabled();
    Ok(Arc::new(config))
}

/// A client for public servers. As in Node.js, the check of the certificate comes after the handshake, so a fault of the handshake goes
/// before one of the certificate.
#[derive(Clone, Debug)]
pub struct WebClient {
    pub(super) config: Arc<ClientConfig>,
    /// The same roots two times: for `webpki`, and for the faults of Node.js.
    roots: Arc<RootCertStore>,
    trusted: Arc<[Certificate]>,
}

/// A client for public servers: the built-in roots and those of `NODE_EXTRA_CA_CERTS`. Node.js ignores a file that it cannot read, and all
/// that comes after the first bad certificate. One that only the port cannot read does not stop the file (D-46). The other variables of Node.js
/// for this have no effect here (D-06).
pub fn web_client(env: &Env) -> Result<Arc<WebClient>, Error> {
    let text = read_text(env_text(env, "NODE_EXTRA_CA_CERTS")).unwrap_or_default();
    let text = plain_pem(text.as_bytes(), &["X509 CERTIFICATE"]);
    let extra = CertificateDer::pem_slice_iter(&text).map_while(|item| {
        let der = item.ok()?;
        let own = Certificate::parse(&der);
        (own.is_some() || has_other_form(&der)).then_some(own)
    });
    checking_client(extra.flatten().collect(), webpki_roots::TLS_SERVER_ROOTS)
}

/// `https.request` with `ca`.
pub fn client_with_ca(certificates: &[CertificateDer<'_>]) -> Result<Arc<WebClient>, Error> {
    checking_client(certificates.iter().filter_map(|der| Certificate::parse(der)).collect(), &[])
}

fn checking_client(extra: Vec<Certificate>, built_in: &[TrustAnchor<'static>]) -> Result<Arc<WebClient>, Error> {
    let provider = provider();
    let any = Arc::new(AnyCertificate(provider.signature_verification_algorithms));
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(any)
        .with_no_client_auth();
    config.resumption = Resumption::disabled();
    let mut roots = RootCertStore { roots: built_in.to_vec() };
    roots.add_parsable_certificates(extra.iter().map(|own| CertificateDer::from(&*own.der)));
    let trusted = extra.into_iter().chain(built_in.iter().filter_map(Certificate::of_anchor)).collect();
    Ok(Arc::new(WebClient { config: Arc::new(config), roots: Arc::new(roots), trusted }))
}

impl WebClient {
    /// The same client that names its protocol.
    pub(super) fn with_protocol(&self) -> Self {
        let mut config = ClientConfig::clone(&self.config);
        config.alpn_protocols = vec![PROTOCOL.to_vec()];
        Self { config: Arc::new(config), ..self.clone() }
    }

    /// The usual check: a chain is good when `webpki` takes it and `chain::check` finds no fault of Node.js. Only `chain::check` compares the
    /// name of the host, as `tls.checkServerIdentity` does.
    pub(super) fn check(&self, sent: &[CertificateDer<'_>], name: &ServerName<'_>) -> Result<(), TlsFault> {
        let now = UnixTime::now();
        let algorithms = &self.config.crypto_provider().signature_verification_algorithms;
        let read: Option<Vec<_>> = sent.iter().map(|der| Certificate::parse(der)).collect();
        let now_ms = i64::try_from(now.as_secs()).unwrap_or(i64::MAX / 1000) * 1000;
        let read = read.unwrap_or_default();
        let chain = chain::check(&read, &self.trusted, name, now_ms, algorithms)?;
        // Of all that a server can send, the search of `webpki` gets only the chain, and only as far as it looks: with more, it can take seconds.
        let chain: Vec<_> = chain.iter().take(1 + MAX_MIDDLES).map(|own| CertificateDer::from(&*own.der)).collect();
        let Some((leaf, middles)) = chain.split_first() else { return Ok(()) };
        let by_webpki = || {
            let own = ParsedCertificate::try_from(leaf)?;
            verify_server_cert_signed_by_trust_anchor(&own, &self.roots, middles, now, algorithms.all)
        };
        by_webpki().map_err(|_: Error| TlsFault::OTHER)
    }
}

/// `webpki` refuses a chain with more middle certificates.
const MAX_MIDDLES: usize = 6;

const BAD_CERTIFICATE: Error = Error::InvalidCertificate(CertificateError::BadEncoding);

/// OpenSSL reads each certificate before it looks at anything else.
fn read_all(own: &CertificateDer<'_>, others: &[CertificateDer<'_>]) -> Result<(), Error> {
    let is_good = |der: &CertificateDer<'_>| Certificate::parse(der).is_some_and(|read| read.der.len() == der.len());
    if is_good(own) && others.iter().all(is_good) { Ok(()) } else { Err(BAD_CERTIFICATE) }
}

fn verify_handshake(
    algorithms: &WebPkiSupportedAlgorithms,
    is_1_3: bool,
    message: &[u8],
    certificate: &[u8],
    signed: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    Certificate::parse(certificate)
        .filter(|own| own.check_handshake(algorithms, is_1_3, signed.scheme, message, signed.signature()))
        .map(|_| HandshakeSignatureValid::assertion())
        .ok_or(Error::InvalidCertificate(CertificateError::BadSignature))
}

/// Takes each certificate, and still checks that the other side has its key.
#[derive(Debug)]
struct AnyCertificate(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        own: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        read_all(own, others).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_handshake(&self.0, false, message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_handshake(&self.0, true, message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

impl ClientCertVerifier for AnyCertificate {
    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        own: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        read_all(own, others).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_handshake(&self.0, false, message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_handshake(&self.0, true, message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A TLS error as Node.js names it. For a fault of the protocol, `message` is only the reason of OpenSSL (T-05).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsFault {
    pub code: &'static str,
    pub message: &'static str,
}

impl TlsFault {
    pub(super) const OTHER: Self = Self::of_protocol("EPROTO");
    /// The answer of a server that a warning alert 100 gives; OpenSSL ends the handshake there, and the crate goes on.
    pub(super) const NO_RENEGOTIATION: Self = Self::of_protocol("no renegotiation");

    const fn of_protocol(message: &'static str) -> Self {
        Self { code: "EPROTO", message }
    }

    /// The fault of a handshake. `None` for an error of the socket.
    pub fn of(error: &io::Error) -> Option<Self> {
        let error = error.get_ref()?;
        if let Some(fault) = error.downcast_ref::<Self>() {
            return Some(*fault);
        }
        let error = error.downcast_ref::<Error>()?;
        let reason = match error {
            Error::AlertReceived(alert) => alert_reason(u8::from(*alert)),
            // The bytes are no TLS.
            Error::InvalidMessage(InvalidMessage::InvalidContentType | InvalidMessage::UnknownProtocolVersion) => {
                Some("wrong version number")
            }
            _ => None,
        };
        Some(reason.map_or(Self::OTHER, Self::of_protocol))
    }

    /// The code of an alert that comes after the handshake.
    pub(super) fn late_code(&self) -> String {
        if *self == Self::OTHER {
            return self.code.into();
        }
        format!("ERR_SSL_{}", self.message.to_ascii_uppercase().replace(' ', "_"))
    }
}

impl fmt::Display for TlsFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}

impl std::error::Error for TlsFault {}

/// The reasons of OpenSSL 3 for an alert of the other side.
fn alert_reason(alert: u8) -> Option<&'static str> {
    Some(match alert {
        10 => "ssl/tls alert unexpected message",
        20 => "ssl/tls alert bad record mac",
        21 => "tlsv1 alert decryption failed",
        22 => "tlsv1 alert record overflow",
        30 => "ssl/tls alert decompression failure",
        40 => "ssl/tls alert handshake failure",
        41 => "ssl/tls alert no certificate",
        42 => "ssl/tls alert bad certificate",
        43 => "ssl/tls alert unsupported certificate",
        44 => "ssl/tls alert certificate revoked",
        45 => "ssl/tls alert certificate expired",
        46 => "ssl/tls alert certificate unknown",
        47 => "ssl/tls alert illegal parameter",
        48 => "tlsv1 alert unknown ca",
        49 => "tlsv1 alert access denied",
        50 => "tlsv1 alert decode error",
        51 => "tlsv1 alert decrypt error",
        60 => "tlsv1 alert export restriction",
        70 => "tlsv1 alert protocol version",
        71 => "tlsv1 alert insufficient security",
        80 => "tlsv1 alert internal error",
        86 => "tlsv1 alert inappropriate fallback",
        90 => "tlsv1 alert user cancelled",
        100 => "tlsv1 alert no renegotiation",
        109 => "tlsv13 alert missing extension",
        110 => "tlsv1 unsupported extension",
        111 => "tlsv1 certificate unobtainable",
        112 => "tlsv1 unrecognized name",
        113 => "tlsv1 bad certificate status response",
        114 => "tlsv1 bad certificate hash value",
        115 => "tlsv1 alert unknown psk identity",
        116 => "tlsv13 alert certificate required",
        120 => "tlsv1 alert no application protocol",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use base64::prelude::{BASE64_STANDARD, Engine as _};
    use serde_json::{Value, json};

    use super::*;

    fn table() -> Value {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/http.json");
        let file = std::env::var("ASB_HTTP_VALUES").unwrap_or_else(|_| file.into());
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn chain(table: &Value, names: &Value) -> Vec<CertificateDer<'static>> {
        let der = |name: &Value| table["certificates"][name.as_str().unwrap()]["cert"].as_str().unwrap();
        names.as_array().unwrap().iter().map(|name| BASE64_STANDARD.decode(der(name)).unwrap().into()).collect()
    }

    fn check(client: &WebClient, sent: &[CertificateDer<'_>]) -> Value {
        let name = ServerName::try_from("localhost").unwrap();
        match client.check(sent, &name) {
            Ok(()) => json!(200),
            Err(TlsFault { code, message }) => json!([code, message]),
        }
    }

    /// `tests/baseline/http.rs` has the same rows with a real handshake, but not for each key of a server.
    /// Node.js and OpenSSL send this key first, so a server of Node.js needs no second hello.
    #[test]
    fn a_client_sends_a_key_that_each_server_takes() {
        use tokio_rustls::rustls::NamedGroup;
        assert_eq!(provider().kx_groups[0].name(), NamedGroup::X25519);
    }

    #[test]
    fn a_chain_has_the_fault_of_node_also_with_a_built_in_root() {
        let table = table();
        let is_plain_root = |name: &Value| ["root", "rsa-root", "renewed-root"].iter().any(|root| name == root);
        let mut failures = Vec::new();
        for row in table["checks"].as_array().unwrap() {
            let (sent, trusted) = (chain(&table, &row[0]), chain(&table, &row[1]));
            // An allowed difference has its own result after the one of Node.js.
            let wanted = row.get(3).unwrap_or(&row[2]);
            let wanted = if wanted["status"] == 200 { json!(200) } else { json!([wanted["code"], wanted["message"]]) };
            let mut compare = |kind: &str, got: Value| {
                if got != wanted {
                    failures.push(format!("{} {} {kind}: got {got}, wanted {wanted}", row[0], row[1]));
                }
            };
            // A built-in root has only its name and its key.
            if row[1].as_array().unwrap().iter().all(is_plain_root) {
                let mut roots = RootCertStore::empty();
                roots.add_parsable_certificates(trusted.clone());
                compare("built in", check(&checking_client(Vec::new(), &roots.roots).unwrap(), &sent));
            }
            compare("extra", check(&client_with_ca(&trusted).unwrap(), &sent));
        }
        assert!(failures.is_empty(), "{}\n{}", failures.len(), failures.join("\n"));
    }

    #[test]
    fn a_chain_with_one_changed_byte_is_never_good() {
        let table = table();
        let client = client_with_ca(&chain(&table, &json!(["root"]))).unwrap();
        let sent = chain(&table, &json!(["deep", "middle"]));
        assert_eq!(check(&client, &sent), 200);
        for place in 0..sent.len() {
            for at in 0..sent[place].len() {
                for change in [1, 0x80, 0xff] {
                    let mut changed = sent.clone();
                    let mut bytes = changed[place].to_vec();
                    bytes[at] ^= change;
                    changed[place] = bytes.into();
                    assert_ne!(check(&client, &changed), 200, "{place} {at} {change}");
                }
            }
        }
    }

    #[test]
    fn a_file_with_one_bad_certificate_gives_no_identity() {
        let table = table();
        let key = table["certificates"]["good"]["key"].as_str().unwrap();
        let key = format!("-----BEGIN PRIVATE KEY-----\n{key}\n-----END PRIVATE KEY-----\n");
        for row in table["pems"].as_array().unwrap() {
            let identity = Identity::from_pem(key.as_bytes(), row[1].as_str().unwrap().as_bytes());
            assert_eq!(identity.is_ok_and(|identity| server_config(&identity).is_ok()), row[2], "{}", row[0]);
        }
    }
}
