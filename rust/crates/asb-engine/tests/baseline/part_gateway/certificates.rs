//! The certificate files of this machine, and the keys that come from them. `oracle.rs` has the damaged files and the PFX files of Node.js.

use asb_core::process::{RunError, RunOptions, RunOutput};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use std::sync::Mutex;

use super::*;

/// A PEM file with these bytes.
pub fn pem(label: &str, der: &[u8]) -> String {
    let text = BASE64_STANDARD.encode(der);
    let lines: Vec<&str> = text.as_bytes().chunks(64).map(|line| std::str::from_utf8(line).unwrap()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

/// `key.pem` and `cert.pem` of a certificate of `http.json`.
pub fn pem_files(name: &str) -> (String, String) {
    let own = identity(&[name]);
    (pem("PRIVATE KEY", own.key.secret_der()), pem("CERTIFICATE", &own.chain[0]))
}

impl Store {
    fn write_tls(&self, name: &str, data: impl AsRef<[u8]>) {
        std::fs::create_dir_all(&self.tls).unwrap();
        std::fs::write(format!("{}/{name}", self.tls), data).unwrap();
    }

    /// The Windows PC of the tests has no `openssl`, so the certificate is there before the start.
    pub fn give_certificate(&self) {
        if cfg!(windows) && !exists(&at(&self.tls, "key.pem")) && !exists(&at(&self.tls, "cert.pem")) {
            let (key, certificate) = pem_files("gateway");
            self.write_tls("key.pem", key);
            self.write_tls("cert.pem", certificate);
        }
    }

    fn read_tls(&self, name: &str) -> String {
        read(&format!("{}/{name}", self.tls))
    }
}

/// One program run: the command, its arguments, and its environment.
type Runs = Arc<Mutex<Vec<(String, Vec<String>, Env)>>>;

/// The options of a gateway on Windows whose PowerShell does this.
fn windows(store: &Store, power_shell: fn(&str) -> Result<(), &'static str>) -> (GatewayOptions, Runs) {
    let runs = Runs::default();
    let own = runs.clone();
    let run = move |command: &str, args: &[&str], options: &RunOptions| {
        let env = options.env.unwrap();
        assert!(options.windows_hide && options.timeout == Some(Duration::from_secs(30)));
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        own.lock().unwrap().push((command.to_owned(), args, env.clone()));
        let done = power_shell(&env["ASB_TLS_DIR"]);
        done.map(|()| RunOutput::default()).map_err(|text| RunError { message: text.into(), ..RunError::default() })
    };
    let env = env(&[("SYNTHETIC", "1")]);
    (GatewayOptions { platform: Platform::Windows, env, run: Arc::new(run), ..store.options() }, runs)
}

/// `test/asb-windows.test.mjs` 40
#[test]
fn on_windows_the_certificate_comes_from_powershell_with_the_folder_and_passphrase_in_the_environment_only() {
    local(async {
        let store = store();
        let (options, runs) = windows(&store, |folder| {
            std::fs::write(format!("{folder}/cert.pfx"), "synthetic pfx").unwrap();
            std::fs::write(format!("{folder}/cert.cer"), &identity(&["gateway"]).chain[0]).unwrap();
            Ok(())
        });
        let gateway = Gateway::new(options).unwrap();
        let credentials = gateway.credentials().await.unwrap();
        assert_eq!(credentials.fingerprint, tls::fingerprint(&identity(&["gateway"]).chain[0]));
        assert_eq!(gateway.identity().await, credentials.fingerprint[..16]);
        let runs = std::mem::take(&mut *runs.lock().unwrap());
        assert_eq!(runs.len(), 1, "the saved files are used again");
        let (command, args, env) = &runs[0];
        assert_eq!(command, "powershell.exe");
        assert_eq!(*args, ["-NoProfile", "-NonInteractive", "-Command", WINDOWS_CERTIFICATE_SCRIPT]);
        assert_eq!((&*env["SYNTHETIC"], &env["ASB_TLS_DIR"]), ("1", &store.tls));
        let passphrase = &env["ASB_PFX_PASS"];
        let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        assert!(passphrase.len() == 64 && passphrase.bytes().all(is_hex));
        assert!(!args.join(" ").contains(&**passphrase));
        assert_eq!(store.read_tls("pfx-pass"), *passphrase);
        #[cfg(unix)]
        assert_eq!(mode(&format!("{}/pfx-pass", store.tls)), 0o600);
        assert_eq!(gateway.reader_positions_key().await, reader_positions_key(passphrase.as_bytes()));
        // The credentials have the bytes of the made-up file. `oracle.rs` has the files that this passphrase opens.
        assert_eq!(credentials.identity().err().as_deref(), Some("not enough data"));
    });
}

/// `test/asb-windows.test.mjs` 72
#[test]
fn a_failed_windows_certificate_leaves_no_partial_files_and_no_identity() {
    local(async {
        let store = store();
        store.write_tls("cert.cer", "old partial file");
        let (options, _) = windows(&store, |folder| {
            std::fs::write(format!("{folder}/cert.pfx"), "partial").unwrap();
            Err("PowerShell failed")
        });
        let gateway =
            Gateway::new(GatewayOptions { list_addresses: Box::new(|| Ok(on_loopback())), ..options }).unwrap();
        assert!(gateway.credentials().await.err().unwrap().message.contains("PowerShell failed"));
        assert_eq!(asb_core::folder::read_dir_sorted(&store.tls).unwrap().len(), 0);
        assert_eq!(gateway.identity().await, "");
        assert!(gateway.reference_scopes().await.is_none() && gateway.reader_positions_key().await.is_none());
        let value = json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": free_port().await });
        let status = gateway.update_settings(value.into()).await.unwrap();
        assert_eq!(status.error, "ASB cannot create the phone certificate. Windows PowerShell failed.");
        assert!(!status.running);
    });
}

/// `test/platform-paths.test.mjs` 173
#[test]
fn the_windows_certificate_script_takes_the_folder_and_passphrase_only_from_the_environment() {
    assert_eq!(tls_files(Platform::Linux), ["key.pem", "cert.pem"]);
    assert_eq!(tls_files(Platform::Windows), ["cert.pfx", "pfx-pass", "cert.cer"]);
    assert!(WINDOWS_CERTIFICATE_SCRIPT.starts_with("$ErrorActionPreference = 'Stop'\n"));
    for part in [
        "-KeyAlgorithm ECDSA_nistP256 -KeyExportPolicy Exportable `\n  -CertStoreLocation Cert:\\CurrentUser\\My",
        "$env:ASB_PFX_PASS",
        "Join-Path $env:ASB_TLS_DIR 'cert.pfx'",
        "Join-Path $env:ASB_TLS_DIR 'cert.cer'",
        "-Type CERT",
        "} finally { Remove-Item -LiteralPath $c.PSPath }",
    ] {
        assert!(WINDOWS_CERTIFICATE_SCRIPT.contains(part), "{part}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The values come from 1.26.0. `test/asb-windows.test.mjs` 90 and `test/session-references.test.mjs` 220.
#[test]
fn the_keys_of_the_identity_follow_the_secret_and_the_configured_folders_and_hold_no_secret_or_path() {
    let key = reader_positions_key(b"passphrase").unwrap();
    assert_eq!(hex(&key), "1b9df9136590265716ac743ea607ac8e28f7da4626fb62e9a4da446224ad9ca1");
    assert_ne!(reader_positions_key(b"other").unwrap(), key);
    assert!(reader_positions_key(b"").is_none() && ReferenceScopes::new(b"").is_none());
    let tag = |secret: &str, provider: &str, data: &str, projects: &str| {
        ReferenceScopes::new(secret.as_bytes()).unwrap().tag(provider, &data.into(), &projects.into(), "/home/a")
    };
    let (secret, claude) = ("c".repeat(64), "claude-desktop-code");
    assert_eq!(tag(&secret, "codex", "/synthetic/codex", ""), "f24eb52b7876e2f525b35971b18363f6");
    assert_eq!(tag(&secret, claude, "/a", "/b"), "ef7e4812f5afd72482f79802443da04a");
    // A secret longer than one block of the hash.
    assert_eq!(tag(&"c".repeat(300), "opencode", "/a", ""), "7772b5aea21d3ec76426af25fd732541");
    let first = tag(&secret, claude, "/a", "/b");
    for other in [
        tag(&secret, claude, "/other", "/b"),
        tag(&secret, claude, "/a", "/other"),
        tag(&secret, "codex", "/a", "/b"),
        tag(&"b".repeat(64), claude, "/a", "/b"),
    ] {
        assert_ne!(other, first);
    }
    let projects = asb_core::path::join(&["/home/a", ".claude", "projects"]);
    assert_eq!(tag(&secret, claude, "/a", ""), tag(&secret, claude, "/a", &projects));
}

/// `test/session-references.test.mjs` 249. The files are there, so nothing makes a certificate.
#[test]
fn the_gateway_keys_scope_tags_with_the_identity_secret_it_already_loads_on_linux_and_windows() {
    local(async {
        let tag = |scopes: &ReferenceScopes| scopes.tag("codex", &"/synthetic/codex".into(), &"".into(), "/home/a");
        // Any bytes are a secret, also when they are no key.
        let (linux, key) = (store(), "synthetic private key");
        linux.write_tls("key.pem", key);
        linux.write_tls("cert.pem", pem_files("gateway").1);
        let options = GatewayOptions { openssl: "/nonexistent/openssl".into(), ..linux.options() };
        let gateway = Gateway::new(options).unwrap();
        let scopes = gateway.reference_scopes().await.unwrap();
        assert_eq!(tag(&scopes), tag(&ReferenceScopes::new(key.as_bytes()).unwrap()));
        assert_eq!(linux.read_tls("key.pem"), key, "the key stays the same");
        // Windows: the PFX passphrase, with no white space.
        let store = store();
        store.write_tls("cert.pfx", "synthetic pfx");
        store.write_tls("pfx-pass", format!("{}\r\n", "c".repeat(64)));
        store.write_tls("cert.cer", &identity(&["gateway"]).chain[0]);
        let (options, runs) = windows(&store, |_| Err("PowerShell failed"));
        let scopes = Gateway::new(options).unwrap().reference_scopes().await.unwrap();
        assert_eq!(tag(&scopes), "f24eb52b7876e2f525b35971b18363f6");
        assert_eq!(runs.lock().unwrap().len(), 0, "no new certificate");
    });
}

/// `test/asb-win32-files.test.mjs` 75
/// Unix only: runs `openssl`.
#[cfg(unix)]
#[test]
fn credentials_are_key_and_cert_on_linux() {
    local(async {
        // The gateway never started, and there is no folder.
        let store = store();
        let credentials = store.gateway().credentials().await.unwrap();
        let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        assert!(credentials.fingerprint.len() == 64 && credentials.fingerprint.bytes().all(is_hex));
        let identity = credentials.identity().unwrap();
        assert_eq!(tls::fingerprint(&identity.chain[0]), credentials.fingerprint);
        assert!(tls::server_config(&identity).is_ok(), "the key is the one of the certificate");
        assert!(store.read_tls("key.pem").starts_with("-----BEGIN PRIVATE KEY-----\n"));
        assert!(store.read_tls("cert.pem").starts_with("-----BEGIN CERTIFICATE-----\n"));
    });
}

/// An `openssl` that ends well and writes no key: the certificate that is there gets the private mode in each case.
/// Unix only: checks POSIX file modes, a symlink, and `/bin/true`.
#[cfg(unix)]
#[test]
fn a_missing_key_does_not_keep_the_certificate_from_its_private_mode() {
    local(async {
        for has_dangling_link in [false, true] {
            let store = store();
            store.write_tls("cert.pem", pem_files("gateway").1);
            let certificate = format!("{}/cert.pem", store.tls);
            std::fs::set_permissions(&certificate, std::fs::Permissions::from_mode(0o644)).unwrap();
            if has_dangling_link {
                std::os::unix::fs::symlink("/nonexistent/key", format!("{}/key.pem", store.tls)).unwrap();
            }
            let gateway = Gateway::new(GatewayOptions { openssl: "/bin/true".into(), ..store.options() }).unwrap();
            assert!(gateway.credentials().await.is_err());
            assert_eq!(mode(&certificate), 0o600);
        }
    });
}

/// Unix only: checks POSIX file modes and runs `openssl`.
#[cfg(unix)]
#[test]
fn owner_only_file_modes_and_the_pinned_tls_1_3_certificate_with_no_tls_1_2() {
    local(async {
        let f = fixture(Setup::default()).await;
        let token = f.token().await;
        let tls = &f.store.tls;
        assert_eq!([mode(&f.store.settings), mode(tls)], [0o600, 0o700]);
        for name in tls_files(Platform::Linux) {
            assert_eq!(mode(&format!("{tls}/{name}")), 0o600);
        }
        let status = f.gateway.status().await.unwrap();
        // Openssl made this certificate, and reads it again.
        let options = RunOptions::default();
        let args =
            ["x509", "-in", &format!("{tls}/cert.pem"), "-noout", "-fingerprint", "-sha256", "-subject", "-text"];
        let text = asb_core::process::run_command("openssl", &args, &options).unwrap().stdout;
        let own = text.lines().find_map(|line| line.split_once("Fingerprint=")).unwrap().1;
        assert_eq!(own.replace(':', "").to_lowercase(), status.fingerprint);
        assert!(text.contains("CN = ASB phone gateway") || text.contains("CN=ASB phone gateway"), "{text}");
        assert!(text.contains("prime256v1") && text.contains("ecdsa-with-SHA256"), "{text}");
        // The client of `ask` takes only this pin and TLS 1.3.
        assert_eq!(f.hello(&token).await["machineId"], json!(status.fingerprint[..16]));
        #[allow(deprecated)]
        let old = tokio_rustls::rustls::ClientConfig::builder_with_protocol_versions(&[
            &tokio_rustls::rustls::version::TLS12,
        ]);
        let old = old.with_root_certificates(tokio_rustls::rustls::RootCertStore::empty()).with_no_client_auth();
        let stream = TcpStream::connect((LOOPBACK, f.port.get())).await.unwrap();
        let connector = TlsConnector::from(Arc::new(old));
        let error = connector.connect(ServerName::try_from("asb").unwrap(), stream).await.unwrap_err();
        assert!(error.to_string().contains("ProtocolVersion"), "{error}");
    });
}

/// Unix only: checks POSIX file modes and `openssl` certificate generation.
#[cfg(unix)]
#[test]
fn existing_certificates_are_reused_and_a_missing_key_replaces_both_files() {
    local(async {
        let f = fixture(Setup::default()).await;
        let store = &f.store;
        let files = || (store.read_tls("key.pem"), store.read_tls("cert.pem"));
        let first = f.gateway.status().await.unwrap().fingerprint;
        let own = files();
        f.gateway.stop().await.unwrap();
        // A saved file gets the private mode again.
        std::fs::set_permissions(format!("{}/key.pem", store.tls), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(f.gateway.start().await.unwrap().fingerprint, first);
        assert_eq!((files(), mode(&format!("{}/key.pem", store.tls))), (own.clone(), 0o600));
        f.gateway.stop().await.unwrap();
        std::fs::remove_file(format!("{}/key.pem", store.tls)).unwrap();
        let status = f.gateway.start().await.unwrap();
        assert!(status.running && status.fingerprint != first);
        assert!(files().0 != own.0 && files().1 != own.1);
    });
}

/// D-51: the listener serves the certificate that has the fingerprint, also when more certificates follow it, and the files keep their bytes.
#[test]
fn the_first_certificate_of_the_file_is_the_one_that_the_listener_serves() {
    local(async {
        let f = fixture(Setup { enabled: false, ..Setup::default() }).await;
        let (key, own) = pem_files("gateway");
        let chain = format!("text before it\n{own}{}", pem_files("member").1);
        f.store.write_tls("key.pem", &key);
        f.store.write_tls("cert.pem", &chain);
        let status = f.enable(json!({})).await;
        assert!(status.running, "{}", status.error);
        assert_eq!(status.fingerprint, tls::fingerprint(&identity(&["gateway"]).chain[0]));
        f.token().await;
        assert_eq!((f.store.read_tls("key.pem"), f.store.read_tls("cert.pem")), (key, chain));
    });
}

/// A certificate with a bad or a wrong key is the identity of this machine: nothing replaces it, and the start fails.
#[test]
fn a_damaged_key_stops_the_start_and_keeps_the_files() {
    local(async {
        let (key, certificate) = pem_files("gateway");
        for (bad_key, text) in [
            ("damaged", "error:1E08010C:DECODER routines::unsupported"),
            ("", "error:1E08010C:DECODER routines::unsupported"),
            (&*pem_files("member").0, "error:05800074:x509 certificate routines::key values mismatch"),
        ] {
            let store = store();
            store.write_settings(&saved(
                json!({ "enabled": true, "bindAddresses": [LOOPBACK], "port": free_port().await }),
            ));
            store.write_tls("key.pem", bad_key);
            store.write_tls("cert.pem", &certificate);
            let options = GatewayOptions { list_addresses: Box::new(|| Ok(on_loopback())), ..store.options() };
            let gateway = Gateway::new(options).unwrap();
            assert_eq!(gateway.start().await.unwrap_err().message, text);
            let status = gateway.status().await.unwrap();
            assert_eq!((status.running, &*status.error, status.fingerprint.len()), (false, "", 64));
            assert_eq!((store.read_tls("key.pem"), store.read_tls("cert.pem")), (bad_key.into(), certificate.clone()));
        }
        // A damaged certificate is no identity.
        let store = store();
        store.write_tls("key.pem", key);
        store.write_tls("cert.pem", "damaged");
        assert_eq!(store.gateway().identity().await, "");
    });
}

/// Unix only: runs `openssl` and a shell-script stub with executable mode.
#[cfg(unix)]
#[test]
fn the_machine_identity_is_the_first_16_fingerprint_characters_also_while_phone_access_is_off() {
    local(async {
        let own = store();
        let gateway = Gateway::new(GatewayOptions { list_addresses: Box::new(|| Ok(on_loopback())), ..own.options() });
        let gateway = gateway.unwrap();
        assert!(!gateway.start().await.unwrap().enabled);
        let id = gateway.identity().await;
        assert!(id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(id, gateway.status().await.unwrap().fingerprint[..16]);
        assert_eq!(gateway.identity().await, id);
        let failing = store();
        let openssl = at(&failing.folder, "openssl");
        std::fs::write(&openssl, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&openssl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let missing = Gateway::new(GatewayOptions { openssl, ..failing.options() }).unwrap();
        missing.start().await.unwrap();
        assert_eq!(missing.identity().await, "");
    });
}

/// OpenSSL takes a private number with missing or more zero bytes at its start, also with no public point. Some programs write such keys.
/// Unix only: runs `openssl req`.
#[cfg(unix)]
#[test]
fn a_p256_number_of_another_length_serves_the_phones() {
    /// A value with less than 256 bytes.
    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        let size = u8::try_from(content.len()).unwrap();
        [&[tag][..], if size < 128 { &[] } else { &[0x81] }, &[size], &content].concat()
    }
    fn key_of(number: &[u8], point: Option<&[u8]>) -> String {
        const P256: &[u8] = b"\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07";
        let point = point.map(|point| der(0xa1, &[&der(3, &[&[0, 4], point])])).unwrap_or_default();
        let inner = der(0x30, &[&[2, 1, 1], &der(4, &[number]), &point]);
        pem("PRIVATE KEY", &der(0x30, &[&[2, 1, 0], &der(0x30, &[P256]), &der(4, &[&inner])]))
    }
    local(async {
        let number: Vec<u8> = (0..32).collect();
        let own = store();
        own.write_tls("key.pem", key_of(&number, None));
        let [key, certificate] = ["key.pem", "cert.pem"].map(|name| format!("{}/{name}", own.tls));
        let args = ["req", "-x509", "-new", "-key", &key, "-out", &certificate, "-days", "9", "-subj", "/CN=made-up"];
        asb_core::process::run_command("openssl", &args, &RunOptions::default()).unwrap();
        let certificate = own.read_tls("cert.pem");
        let text: String = certificate.lines().filter(|line| !line.starts_with('-')).collect();
        let bytes = BASE64_STANDARD.decode(text).unwrap();
        let start = b"\x03\x42\x00\x04";
        let at = bytes.windows(start.len()).position(|part| part == start).unwrap() + start.len();
        let point = &bytes[at..at + 64];
        for number in [number[1..].to_vec(), number.clone(), [&[0], &*number].concat(), [&[0; 8], &*number].concat()] {
            for point in [Some(point), None] {
                let f = fixture(Setup { enabled: false, ..Setup::default() }).await;
                f.store.write_tls("key.pem", key_of(&number, point));
                f.store.write_tls("cert.pem", &certificate);
                let what = format!("{} bytes, point {}", number.len(), point.is_some());
                let status = f.enable(json!({})).await;
                assert!(status.running, "{what}: {}", status.error);
                let reply = f.try_ask("/phone/v1/hello", Ask::default()).await;
                assert_eq!(reply.map(|reply| reply.status).map_err(|error| error.code), Ok(401), "{what}");
            }
        }
        // More than 32 bytes with no zero at the start are another number.
        for (point, text) in [
            (Some(point), "error:1E08010C:DECODER routines::unsupported"),
            (None, "error:05800074:x509 certificate routines::key values mismatch"),
        ] {
            own.write_tls("key.pem", key_of(&[&[1], &*number].concat(), point));
            assert_eq!(own.gateway().credentials().await.unwrap().identity().err().unwrap(), text);
        }
    });
}
