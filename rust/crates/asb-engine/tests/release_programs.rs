//! The archives of `rust/release/build-programs.sh`, read as the group update reads them. `rust/release/check-programs.sh` starts the ignored test and
//! names the archives, and `sha256.json` when it is there, one on each line of `ASB_RELEASE_FILES`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;

use asb_core::machine_group::AsbVersion;
use asb_core::machine_update::{
    PROGRAM_HASHES, PROGRAM_SYSTEMS, archive_hash, program_archive, program_system, sha256_hex, unpack_program,
};
use asb_core::package_files::{RUNTIME_FILES, program_names};
use asb_core::platform::{Env, Platform};
use asb_engine::group::GroupUpdater as _;
use asb_engine::update::{MachineUpdate, UpdateOptions};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

/// An engine of 1.x takes at most 32 MiB (C-06 and C-11 of the allowed differences). The rest is a reserve.
const MAX_REPLY_BYTES: usize = 30 * 1024 * 1024;
const BLOCK: usize = 512;

fn names(system: &str) -> &'static [&'static str] {
    // shortcut: `program_names` has no names for a Mac; delete this line when it has them.
    if system.starts_with("darwin-") { &["asb"] } else { program_names(system) }
}

/// Checks each file of the archive: a plain name in the order of `program_names`, mode 0755, owner 0 with no name, time 0, and type `ustar`.
fn check_form(system: &str, archive: &[u8]) -> Result<(), String> {
    let mut tar = Vec::new();
    GzDecoder::new(archive).read_to_end(&mut tar).map_err(|error| error.to_string())?;
    // The time and the flags of the gzip header: a name or a time there changes the bytes of each build.
    if archive[3..8] != [0; 5] {
        return Err("the gzip header has a name or a time".into());
    }
    let mut found = Vec::new();
    let mut rest = &tar[..];
    while rest.first().is_some_and(|byte| *byte != 0) {
        let (header, after) = rest.split_at_checked(BLOCK).ok_or("a cut header")?;
        let field = |from: usize, to: usize| {
            let text = header[from..to].split(|byte| *byte == 0).next().unwrap_or_default();
            String::from_utf8_lossy(text).into_owned()
        };
        let number = |from, to| u64::from_str_radix(field(from, to).trim(), 8).map_err(|_| "a bad number");
        let name = field(0, 100);
        let numbers = [number(100, 108)?, number(108, 116)?, number(116, 124)?, number(136, 148)?];
        if numbers != [0o755, 0, 0, 0] || header[265..329] != [0; 64] || !header[257..].starts_with(b"ustar\x0000") {
            return Err(format!("{name} is no plain ustar file with mode 755, owner 0, and time 0"));
        }
        let size = number(124, 136)? as usize;
        if size == 0 || unpack_program(archive, &name).map_err(|error| error.to_string())?.len() != size {
            return Err(format!("{name} is empty or cut"));
        }
        found.push(name);
        rest = after.get(size.next_multiple_of(BLOCK)..).ok_or("a cut file")?;
    }
    if found == names(system) { Ok(()) } else { Err(format!("the files are {found:?}")) }
}

/// The size of the real reply of an engine to a machine with this system.
fn reply_bytes(system: &str, archive: &[u8]) -> usize {
    let folder = tempfile::tempdir().unwrap();
    let write = |file: &str, bytes: &[u8]| {
        let file = folder.path().join("package").join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    };
    for file in RUNTIME_FILES {
        write(file, &fs::read(format!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../{}"), file)).unwrap());
    }
    let hash = sha256_hex(archive);
    let hashes: BTreeMap<_, _> = PROGRAM_SYSTEMS.into_iter().map(|system| (system, &hash)).collect();
    write(PROGRAM_HASHES, serde_json::to_string_pretty(&hashes).unwrap().as_bytes());
    write(&program_archive(system), archive);
    let asb = AsbVersion { version: "2.0.0".into(), build: "b".repeat(40), build_at_ms: 1_800_000_000_000 };
    let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
    let options = UpdateOptions::new(asb, &path("package"), &Env::new(), Platform::Linux, &path("home"));
    let query = vec![("system".into(), system.into())];
    let reply = async { MachineUpdate::new(options).package(query).await };
    let reply = asb_engine::runtime().unwrap().block_on(tokio::task::LocalSet::new().run_until(reply)).unwrap();
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.body.len()
}

/// `files`: the archives by system, and the text of `sha256.json`.
fn faults(archives: &BTreeMap<String, Vec<u8>>, hashes: Option<&[u8]>) -> Vec<String> {
    let mut faults = Vec::new();
    for (system, archive) in archives {
        if let Err(error) = check_form(system, archive) {
            faults.push(format!("{system}: {error}"));
        }
        if program_system(system).is_some() {
            let size = reply_bytes(system, archive);
            println!("{system}: {:.1} MiB in a group update", size as f64 / 1024.0 / 1024.0);
            if size > MAX_REPLY_BYTES {
                faults.push(format!("{system}: a group update has {size} bytes, more than 30 MiB"));
            }
        }
        if hashes.is_some_and(|hashes| archive_hash(hashes, system) != Some(sha256_hex(archive))) {
            faults.push(format!("{system}: sha256.json has another hash"));
        }
    }
    let missing = PROGRAM_SYSTEMS.into_iter().filter(|system| hashes.is_some() && !archives.contains_key(*system));
    faults.extend(missing.map(|system| format!("{system}: there is no archive")));
    faults
}

#[test]
#[ignore = "rust/release/check-programs.sh starts it with finished programs"]
fn the_finished_archives_have_the_form_and_the_size_of_a_package() {
    let mut archives = BTreeMap::new();
    let mut hashes = None;
    for file in std::env::var("ASB_RELEASE_FILES").unwrap().lines() {
        let bytes = fs::read(file).unwrap();
        let name = Path::new(file).file_name().unwrap().to_str().unwrap();
        match name.strip_suffix(".tar.gz") {
            Some(system) => drop(archives.insert(system.to_owned(), bytes)),
            None => hashes = Some(bytes),
        }
    }
    assert!(!archives.is_empty());
    assert_eq!(faults(&archives, hashes.as_deref()), <[String; 0]>::default());
}

/// A made-up archive: `(name, mode, user name)`.
fn packed(files: &[(&str, &str, &str)], program: &[u8]) -> Vec<u8> {
    let mut archive = GzEncoder::new(Vec::new(), Compression::none());
    for (name, mode, user) in files {
        let mut header = [0; BLOCK];
        let size = format!("{:011o}", program.len());
        let fields =
            [(0, *name), (100, mode), (108, "0"), (116, "0"), (124, &size), (136, "0"), (156, "0"), (265, user)];
        for (at, text) in fields.into_iter().chain([(257, "ustar\x0000")]) {
            header[at..at + text.len()].copy_from_slice(text.as_bytes());
        }
        archive.write_all(&header).unwrap();
        archive.write_all(program).unwrap();
        archive.write_all(&vec![0; program.len().next_multiple_of(BLOCK) - program.len()]).unwrap();
    }
    archive.write_all(&[0; 2 * BLOCK]).unwrap();
    archive.finish().unwrap()
}

#[test]
fn a_wrong_archive_is_a_fault() {
    let good = [("asb", "755", ""), ("asb-board", "755", ""), ("asb-tray", "755", "")];
    let faults_of = |files: &[(&str, &str, &str)], program: &[u8]| {
        faults(&[("linux-x64-musl".to_owned(), packed(files, program))].into(), None)
    };
    assert_eq!(faults_of(&good, b"program"), <[String; 0]>::default());
    let [asb, board, tray] = good;
    // The field of the group name is behind the 32 bytes of the user name.
    let group = "\0".repeat(32) + "root";
    for (files, text) in [
        (&[board, asb, tray][..], "the files are"),
        (&good[..2], "the files are"),
        (&[asb, board, tray, ("asb-musl", "755", "")], "the files are"),
        (&[asb, board, ("./asb-tray", "755", "")], "the files are"),
        (&[asb, board, ("asb-tray", "644", "")], "no plain ustar"),
        (&[asb, board, ("asb-tray", "755", "a")], "no plain ustar"),
        (&[asb, board, ("asb-tray", "755", &group)], "no plain ustar"),
    ] {
        let found = faults_of(files, b"program");
        assert!(found.len() == 1 && found[0].contains(text), "{found:?}");
    }
    assert!(faults_of(&good, b"")[0].contains("is empty or cut"));

    // Bytes that gzip cannot make smaller.
    let mut program = vec![0; 8 * 1024 * 1024];
    getrandom::fill(&mut program).unwrap();
    let found = faults_of(&good, &program);
    assert!(found.len() == 1 && found[0].contains("more than 30 MiB"), "{found:?}");
}

#[test]
fn the_list_of_the_hashes_has_each_system() {
    let archive = packed(&[("asb.exe", "755", ""), ("asb-board.exe", "755", ""), ("asb-tray.exe", "755", "")], b"x");
    let archives = [("win32-x64".to_owned(), archive.clone())].into();
    let list = |hash: &str| serde_json::json!({ "win32-x64": hash }).to_string();
    let found = faults(&archives, Some(list(&sha256_hex(&archive)).as_bytes()));
    assert_eq!(found.len(), PROGRAM_SYSTEMS.len() - 1, "{found:?}");
    assert!(found.iter().all(|fault| fault.ends_with("there is no archive")));
    let found = faults(&archives, Some(list("0").as_bytes()));
    assert!(found.contains(&"win32-x64: sha256.json has another hash".to_owned()), "{found:?}");
}
