//! The certificate of this machine: its files, its fingerprint, and the keys that come from it.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::sync::Arc;
use std::time::Duration;

use asb_core::js::{self, Units};
use asb_core::path;
use asb_core::platform::{Env, Platform};
use asb_core::process::{RunError, RunOptions, RunOutput, random_hex, run_command};
use asb_core::references::scope_input;
use asb_core::runtime_text::{SystemCall as _, read_file, remove_file, uninterrupted};
use asb_core::safe_file::{close_file, create_private_dir, set_mode};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use hmac::{Hmac, KeyInit, Mac};
use p12_keystore::Pkcs12Archive;
use p12_keystore::error::Error as PfxError;
use sha2::Sha256;
use tokio_rustls::rustls::crypto::ring::sign::any_ecdsa_type;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio_rustls::rustls::{Error as TlsError, ServerConfig};

use super::{asn1, pem};
use crate::http::tls::{self, BadIdentity, Identity};

/// Runs a program; tests give their own.
pub type RunProgram = dyn Fn(&str, &[&str], &RunOptions) -> Result<RunOutput, RunError> + Send + Sync;

/// The folder and the passphrase come only from the environment, never from the script text.
pub const WINDOWS_CERTIFICATE_SCRIPT: &str = r"$ErrorActionPreference = 'Stop'
$c = New-SelfSignedCertificate -Subject 'CN=ASB' -KeyAlgorithm ECDSA_nistP256 -KeyExportPolicy Exportable `
  -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(10)
try {
  $p = ConvertTo-SecureString -String $env:ASB_PFX_PASS -AsPlainText -Force
  Export-PfxCertificate -Cert $c -FilePath (Join-Path $env:ASB_TLS_DIR 'cert.pfx') -Password $p | Out-Null
  Export-Certificate -Cert $c -FilePath (Join-Path $env:ASB_TLS_DIR 'cert.cer') -Type CERT | Out-Null
} finally { Remove-Item -LiteralPath $c.PSPath }";

/// The files of the machine certificate: openssl PEM files on Linux, PowerShell exports on Windows.
pub fn tls_files(platform: Platform) -> &'static [&'static str] {
    if platform.is_windows() { &["cert.pfx", "pfx-pass", "cert.cer"] } else { &["key.pem", "cert.pem"] }
}

/// HKDF-SHA-256 with an empty salt and 32 bytes. `None` for an empty secret. The key stays in memory.
fn derived_key(secret: &[u8], label: &str) -> Option<[u8; 32]> {
    let mac = |key: &[u8], parts: &[&[u8]]| -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("each key length is good");
        parts.iter().for_each(|part| mac.update(part));
        mac.finalize().into_bytes().into()
    };
    // The key takes only one block.
    (!secret.is_empty()).then(|| mac(&mac(&[0; 32], &[secret]), &[label.as_bytes(), &[1]]))
}

/// `readerPositionsKeyFrom(secret)`: the key of the engine reader positions file.
pub fn reader_positions_key(secret: &[u8]) -> Option<[u8; 32]> {
    derived_key(secret, "asb reader positions v1")
}

/// `referenceScopeTagger(secret)`: the source scope tag of session references, a keyed digest of the configured source folders.
#[derive(Clone)]
pub struct ReferenceScopes([u8; 32]);

impl ReferenceScopes {
    pub fn new(secret: &[u8]) -> Option<Self> {
        derived_key(secret, "asb session reference scope v1").map(Self)
    }

    /// The arguments of `asb_core::references::scope_input`.
    pub fn tag(&self, provider: &str, data_dir: &Units, projects_dir: &Units, home: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("each key length is good");
        mac.update(scope_input(provider, data_dir, projects_dir, home).as_bytes());
        mac.finalize().into_bytes()[..16].iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

#[derive(Clone)]
enum Files {
    Pem { key: Vec<u8>, certificate: Vec<u8> },
    Pfx { data: Vec<u8>, passphrase: String },
}

/// The certificate files as they are on the disk. The fingerprint and the secret do not need a good private key.
#[derive(Clone)]
pub struct Credentials {
    /// The SHA-256 of the certificate: the pin of the phones and of the group.
    pub fingerprint: String,
    files: Files,
}

impl Credentials {
    /// What the keys of the references and of the reader positions come from: the text of `key.pem`, or the passphrase of the PFX.
    pub(super) fn secret(&self) -> &[u8] {
        match &self.files {
            Files::Pem { key, .. } => key,
            Files::Pfx { passphrase, .. } => passphrase.as_bytes(),
        }
    }

    /// The certificate and its key for TLS. The error has the text of Node.js, which the log of the engine shows. A key with a changed number is an
    /// error here: no other side takes its signature.
    pub fn identity(&self) -> Result<Identity, String> {
        let (identity, has_changed_number) = self.read()?;
        if has_changed_number { Err(DAMAGED_KEY.into()) } else { Ok(identity) }
    }

    /// The identity, and if its key is `ONE` in place of one with a changed number.
    fn read(&self) -> Result<(Identity, bool), &'static str> {
        let (key, certificate) = match &self.files {
            Files::Pfx { data, passphrase } => return read_pfx(data, passphrase),
            Files::Pem { key, certificate } => (key, certificate),
        };
        let mut identity = identity_of_one(&pem::certificates(certificate, certificate_fault)?)?;
        let own = &identity.chain[0];
        if let Ok(own) = Identity::from_pem(key, pem_text("CERTIFICATE", own).as_bytes()) {
            identity.key = own.key;
            return Ok((identity, false));
        }
        let own = pem::first_key(key).and_then(|key| repaired_key(&key, own));
        let fault = if pem::has_locked_key(key) { LOCKED_KEY } else { DAMAGED_KEY };
        let has_changed_number;
        (identity.key, has_changed_number) = own.ok_or(fault)??;
        Ok((identity, has_changed_number))
    }

    pub(super) fn server_config(&self) -> Result<Arc<ServerConfig>, String> {
        let config = |identity: &Identity| {
            tls::server_config(identity).map_err(|error| match error {
                TlsError::InconsistentKeys(_) => MISMATCH.into(),
                error => error.to_string(),
            })
        };
        let (mut identity, has_changed_number) = self.read()?;
        if !has_changed_number {
            return config(&identity);
        }
        // OpenSSL does not compare the number of a key with its public point, so the listener starts, and each client refuses its signature.
        let key = any_ecdsa_type(&identity.key).map_err(|error| error.to_string())?;
        let own = SingleCertAndKey::from(CertifiedKey::new(identity.chain.clone(), key));
        let mut certificate = identity.chain[0].to_vec();
        if let Some(at) = point_at(&certificate) {
            certificate[at..at + 64].copy_from_slice(&ONE.1);
        }
        identity.chain = vec![certificate.into()];
        let mut config = ServerConfig::clone(&*config(&identity)?);
        config.cert_resolver = Arc::new(own);
        Ok(Arc::new(config))
    }
}

const DAMAGED_KEY: &str = "error:1E08010C:DECODER routines::unsupported";
const MISMATCH: &str = "error:05800074:x509 certificate routines::key values mismatch";
/// A key with a passphrase, which ASB never sets.
const LOCKED_KEY: &str = "error:1C800064:Provider routines::bad decrypt";

/// The P-256 key with the number 1 and its public point, the generator of the curve.
const ONE: ([u8; 32], [u8; 64]) = {
    let mut number = [0; 32];
    number[31] = 1;
    let point = *b"\x6b\x17\xd1\xf2\xe1\x2c\x42\x47\xf8\xbc\xe6\xe5\x63\xa4\x40\xf2\x77\x03\x7d\x81\x2d\xeb\x33\xa0\xf4\xa1\x39\x45\xd8\x98\xc2\x96\
        \x4f\xe3\x42\xe2\xfe\x1a\x7f\x9b\x8e\xe7\xeb\x4a\x7c\x0f\x9e\x16\x2b\xce\x33\x57\x6b\x31\x5e\xce\xcb\xb6\x40\x68\x37\xbf\x51\xf5";
    (number, point)
};

fn pem_text(label: &str, der: &[u8]) -> String {
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", BASE64_STANDARD.encode(der))
}

/// These certificates with the key `ONE`, after the checks of OpenSSL for the certificates of a server (`ssl_security_cert`).
fn identity_of_one(certificates: &[impl AsRef<[u8]>]) -> Result<Identity, &'static str> {
    if certificates.iter().any(|own| asn1::has_weak_signature(own.as_ref())) {
        return Err("error:0A00018E:SSL routines::ca md too weak");
    }
    let chain: String = certificates.iter().map(|own| pem_text("CERTIFICATE", own.as_ref())).collect();
    let one = pem_text("PRIVATE KEY", p256_key(&ONE.0, &ONE.1).secret_der());
    Identity::from_pem(one.as_bytes(), chain.as_bytes()).map_err(|_| "error:0A00018F:SSL routines::ee key too small")
}

/// Reads the PFX of a Windows export: rustls reads no PKCS#12. The first key counts, with the first certificate that fits it before the others.
fn read_pfx(data: &[u8], passphrase: &str) -> Result<(Identity, bool), &'static str> {
    /// `pbeWithSHAAnd40BitRC2-CBC` and `pbeWithSHAAnd128BitRC2-CBC`, which Node.js refuses and the crate reads.
    const OLD_CIPHERS: [&[u8]; 2] =
        [b"\x2a\x86\x48\x86\xf7\x0d\x01\x0c\x01\x06", b"\x2a\x86\x48\x86\xf7\x0d\x01\x0c\x01\x05"];
    const UNSUPPORTED: &str = "Unsupported PKCS12 PFX data";
    // OpenSSL looks at no byte after the archive, and not at its version.
    let mut data = asn1::first_element(data).map_or(data, |(own, _)| own).to_vec();
    if let Some([2, 1, version]) = data.get_mut(4..7) {
        *version = 3;
    }
    let archive = Pkcs12Archive::from_pkcs12(&data, passphrase).map_err(|error| match error {
        PfxError::MacError(_) => "mac verify failure",
        PfxError::DerError(_) => "not enough data",
        _ => UNSUPPORTED,
    })?;
    if OLD_CIPHERS.iter().any(|cipher| data.windows(cipher.len()).any(|part| part == *cipher)) {
        return Err(UNSUPPORTED);
    }
    let key = archive.keys.into_iter().next().ok_or("Unable to load private key from PFX data")?;
    let mut chain: Vec<CertificateDer> = archive.certs.iter().map(|item| item.cert.as_der().to_vec().into()).collect();
    let fitting = chain.iter().enumerate().find_map(|(at, own)| {
        let whole = || Ok((PrivatePkcs8KeyDer::from(key.key.as_der().to_vec()).into(), false));
        let (key, has_changed_number) = repaired_key(key.key.as_der(), own).unwrap_or_else(whole).ok()?;
        let identity = Identity { chain: vec![own.clone()], key };
        let is_own = has_changed_number || tls::server_config(&identity).is_ok();
        is_own.then_some((at, identity.key, has_changed_number))
    });
    let (at, key, has_changed_number) = fitting.ok_or("Unable to load certificate from PFX data")?;
    chain[..=at].rotate_right(1);
    Ok((Identity { key, ..identity_of_one(&chain)? }, has_changed_number))
}

/// The start of the uncompressed point in the `SubjectPublicKeyInfo` of a P-256 certificate.
const POINT_START: &[u8] = b"\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07\x03\x42\x00\x04";

fn point_at(certificate: &[u8]) -> Option<usize> {
    let at = certificate.windows(POINT_START.len()).position(|part| part == POINT_START)? + POINT_START.len();
    (certificate.len() >= at + 64).then_some(at)
}

/// `PrivateKeyInfo { 0, { ecPublicKey, prime256v1 }, ECPrivateKey { 1, number, [1] point } }`
fn p256_key(number: &[u8], point: &[u8]) -> PrivateKeyDer<'static> {
    const START: &[u8] = b"\x30\x81\x87\x02\x01\x00\x30\x13\x06\x07\x2a\x86\x48\xce\x3d\x02\x01";
    const MIDDLE: &[u8] = b"\x04\x6d\x30\x6b\x02\x01\x01\x04\x20";
    let whole = [START, &POINT_START[..10], MIDDLE, number, b"\xa1\x44\x03\x42\x00\x04", point].concat();
    PrivatePkcs8KeyDer::from(whole).into()
}

/// A P-256 key in the form of ring, which also wants the right version numbers and the public point. An export can leave the point out: OpenSSL makes
/// it from the number, and here it comes from the certificate, only in memory. True: the number has changed, and the key is `ONE`. `None`: it is no
/// P-256 key.
fn repaired_key(key: &[u8], certificate: &[u8]) -> Option<Result<(PrivateKeyDer<'static>, bool), &'static str>> {
    let (number, own_point) = asn1::p256_key(key)?;
    // Some programs leave the zero bytes at the start of the number out, or write more of them.
    let digits = &number[number.iter().take_while(|byte| **byte == 0).count()..];
    let mut padded = [0; 32];
    let number = match padded.len().checked_sub(digits.len()) {
        Some(at) => {
            padded[at..].copy_from_slice(digits);
            &padded
        }
        None => number,
    };
    let point = point_at(certificate).map(|at| &certificate[at..at + 64]);
    let whole = p256_key(number, own_point.as_deref().or(point).unwrap_or_default());
    Some(if any_ecdsa_type(&whole).is_ok() {
        Ok((whole, false))
    } else if own_point.is_none() {
        Err(MISMATCH)
    } else if own_point.as_deref() == point {
        Ok((p256_key(&ONE.0, &ONE.1), true))
    } else {
        Err(DAMAGED_KEY)
    })
}

/// The first certificate of a PEM or DER file (`new X509Certificate(file).raw`), also when its key or a later certificate is not good. The error is the
/// one of the PEM form, also when the file has the other form.
fn first_certificate(file: &[u8]) -> Result<Vec<u8>, &'static str> {
    let read = |der: Vec<u8>, can_be_trusted| match certificate_fault(&der, can_be_trusted) {
        Some(fault) => Err(fault),
        None => asn1::first_element(&der).map(|(own, _)| own.to_vec()),
    };
    pem::first_certificate(file).and_then(|der| read(der, true)).or_else(|fault| {
        read(file.to_vec(), false).map_err(|der_fault| if fault == pem::NO_TEXT { der_fault } else { fault })
    })
}

/// Why OpenSSL reads no certificate from this DER. The first one of a file can have the data of a `TRUSTED CERTIFICATE` after it; what comes after
/// another one does not count.
fn certificate_fault(der: &[u8], can_be_trusted: bool) -> Option<&'static str> {
    // The text for a form that only the port refuses.
    const BAD_CERTIFICATE: &str = "error:068000A8:asn1 encoding routines::wrong tag";
    let (own, rest) = match asn1::first_element(der) {
        Ok(parts) => parts,
        Err(fault) => return Some(fault),
    };
    // An empty key gives this error only for a file with no certificate.
    let is_refused = || Identity::from_pem(&[], own).err() == Some(BadIdentity::Certificate);
    let fault = asn1::certificate_fault(own).or_else(|| is_refused().then_some(BAD_CERTIFICATE));
    fault.or_else(|| asn1::trust_fault(rest).filter(|_| can_be_trusted && !rest.is_empty()))
}

/// The folder of the certificate, and the programs that make one.
pub(super) struct CertificateStore {
    pub dir: String,
    pub platform: Platform,
    pub openssl: String,
    pub env: Env,
    pub run: Arc<RunProgram>,
}

impl CertificateStore {
    /// `certificate()`: the files, which it makes when one is missing. A file that is there and that it cannot read stays as it is: the certificate is
    /// the identity of this machine.
    pub fn load(&self) -> io::Result<Credentials> {
        create_private_dir(&self.dir)?;
        let files: Vec<String> = tls_files(self.platform).iter().map(|name| path::join(&[&self.dir, name])).collect();
        let is_windows = self.platform.is_windows();
        if !is_windows {
            set_mode(&self.dir, 0o700)?;
        }
        let present: Vec<bool> = files.iter().map(|file| exists(file)).collect::<io::Result<_>>()?;
        if present.contains(&false) {
            let made = if is_windows { self.make_windows_files(&files) } else { self.make_pem_files(&files) };
            if let Err(error) = made {
                for_each_file(&files, remove_file)?;
                return Err(error);
            }
        }
        if !is_windows {
            for_each_file(&files, |file| set_mode(file, 0o600))?;
        }
        let first = read_file(&files[0])?;
        let second = read_file(&files[1])?;
        let (certificate, files) = if is_windows {
            let passphrase = js::trim(&String::from_utf8_lossy(&second)).to_owned();
            (read_file(&files[2])?, Files::Pfx { data: first, passphrase })
        } else {
            (second.clone(), Files::Pem { key: first, certificate: second })
        };
        let own = first_certificate(&certificate).map_err(io::Error::other)?;
        Ok(Credentials { fingerprint: tls::fingerprint(&own), files })
    }

    fn make_pem_files(&self, files: &[String]) -> io::Result<()> {
        #[rustfmt::skip]
        let args = [
            "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes",
            "-keyout", &files[0], "-out", &files[1], "-days", "3650", "-subj", "/CN=ASB phone gateway",
        ];
        let options = RunOptions { timeout: Some(Duration::from_secs(20)), ..RunOptions::default() };
        run_command(&self.openssl, &args, &options).map(drop).map_err(io::Error::other)
    }

    fn make_windows_files(&self, files: &[String]) -> io::Result<()> {
        for_each_file(files, remove_file)?;
        let passphrase = random_hex(32);
        write_new(&files[1], passphrase.as_bytes())?;
        let mut env = self.env.clone();
        env.insert("ASB_TLS_DIR".into(), self.dir.clone());
        env.insert("ASB_PFX_PASS".into(), passphrase);
        let options = RunOptions {
            env: Some(&env),
            windows_hide: true,
            timeout: Some(Duration::from_secs(30)),
            ..RunOptions::default()
        };
        let args = ["-NoProfile", "-NonInteractive", "-Command", WINDOWS_CERTIFICATE_SCRIPT];
        (self.run)("powershell.exe", &args, &options).map(drop).map_err(io::Error::other)
    }
}

/// Does this for each file, also after an error, and gives the first error.
fn for_each_file<'a>(files: &'a [String], change: impl Fn(&'a String) -> io::Result<()>) -> io::Result<()> {
    let results: Vec<io::Result<()>> = files.iter().map(change).collect();
    results.into_iter().collect()
}

/// `writeFile(file, bytes, { flag: 'wx', mode: 0o600 })`
fn write_new(file: &str, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut handle = options.open(file).with_path("open", file)?;
    handle.write_all(bytes).with_call("write")?;
    close_file(handle)
}

/// `fs.access(file)`: any error but a missing file goes up, so that nothing replaces a certificate that is there.
fn exists(file: &str) -> io::Result<bool> {
    match uninterrupted(|| fs::metadata(file)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_path("access", file),
    }
}
