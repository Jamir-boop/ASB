//! The files of an update that the engine and the updater share: the saved state (`src/machine-update.mjs`), and the packed programs of each system
//! (C-11 of the allowed differences).

use std::fs::{self, File};
use std::io::{self, Read, Write as _};
use std::path::Path;

use flate2::bufread::GzDecoder;
use sha2::{Digest, Sha256};

use crate::js::{self, Lossless, Units};
use crate::machine_group::text_of;
use crate::path;
use crate::platform::{Env, Platform, env_text};
use crate::platform_paths::state_dir;
use crate::runtime_text::{SystemCall as _, read_text, uninterrupted};
use crate::safe_file::{close_file, create_private_dir};

/// The object of a file with `schema: 1`; an empty one for another schema and for a file that ASB cannot read.
pub fn read_update_file(file: &str) -> Lossless {
    let value = read_text(file).ok().and_then(|text| js::parse_lossless(&text).ok());
    let is_known = |value: &Lossless| value.get("schema") == Some(&Lossless::Number(1.0));
    value.filter(is_known).unwrap_or_else(|| crate::machine_group::object([]))
}

/// Writes `{ schema: 1, ...value }`. The temporary file has a fixed name, and one that is there is written again and keeps its mode.
pub fn write_update_file(file: &str, value: &Lossless) -> io::Result<()> {
    let start = [(Units::from("schema"), Lossless::Number(1.0))];
    let entries = if let Lossless::Object(entries) = value { entries.clone() } else { Default::default() };
    let text = js::stringify_lossless(&Lossless::Object(start.into_iter().chain(entries).collect())) + "\n";
    replace_state_file(file, &format!("{file}.tmp"), text.as_bytes(), || Ok(()))
}

/// `mkdir`, `writeFile(temporary, ..., { mode: 0o600 })`, `before_rename`, and `rename`. The name of `temporary` is the same at each write, and a file
/// or a link that is there is written again: with `TemporaryFile`, which needs a new name, a file that a killed engine left would stop each write. So a
/// write that fails also leaves its file.
pub fn replace_state_file(
    file: &str,
    temporary: &str,
    bytes: &[u8],
    before_rename: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    create_private_dir(path::dirname(file))?;
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut handle = uninterrupted(|| options.open(temporary)).with_path("open", temporary)?;
    let written = handle.write_all(bytes).with_call("write");
    let closed = close_file(handle);
    written.and(closed)?;
    before_rename()?;
    rename(temporary, file)
}

/// `rename` of `node:fs/promises`
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    uninterrupted(|| fs::rename(from, to)).with_paths("rename", from, to)
}

/// `{ schema: 1, state, build, from, startedAtMs, error }`: `build` is the new build, and `from` is the build before the update.
/// The engine writes `running`, and the updater writes the result.
fn state_file(directory: &str) -> String {
    path::join(&[directory, "state.json"])
}

pub fn read_update_state(directory: &str) -> Lossless {
    read_update_file(&state_file(directory))
}

pub fn write_update_state(directory: &str, value: &Lossless) -> io::Result<()> {
    write_update_file(&state_file(directory), value)
}

/// The word before the JSON argument of the updater: `asb asb-update <json>`.
pub const UPDATER_COMMAND: &str = "asb-update";

/// The systems with packed programs.
pub const PROGRAM_SYSTEMS: [&str; 5] = ["linux-x64", "linux-arm64", "linux-x64-musl", "linux-arm64-musl", "win32-x64"];
/// The folder of the packed programs in a package.
pub const PROGRAMS_FOLDER: &str = "programs";
/// `{ "<system>": "<SHA-256 of its archive>" }` in a package.
pub const PROGRAM_HASHES: &str = "programs/sha256.json";
/// The programs of a system together need less.
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;

/// The system whose programs run on `system`, or `None` when ASB has none for it.
pub fn program_system(system: &str) -> Option<&'static str> {
    let system = if system == "win32-arm64" { "win32-x64" } else { system };
    PROGRAM_SYSTEMS.into_iter().find(|known| *known == system)
}

/// The archive of a system in a package: a gzip file of a `ustar` archive, which Node.js 20 can unpack too.
pub fn program_archive(system: &str) -> String {
    format!("{PROGRAMS_FOLDER}/{system}.tar.gz")
}

/// The SHA-256 of the archive of a system in the text of `PROGRAM_HASHES`.
pub fn archive_hash(hashes: &[u8], system: &str) -> Option<String> {
    let hashes = js::read_lossless(&String::from_utf8_lossy(hashes)).ok()?;
    text_of(hashes.get(system))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The file with this name in the archive of a system.
pub fn unpack_program(archive: &[u8], name: &str) -> io::Result<Vec<u8>> {
    const BLOCK: usize = 512;
    let mut reader = GzDecoder::new(archive).take(MAX_UNPACKED_BYTES);
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "The package has no program for this system.");
    let field = |bytes: &[u8]| {
        let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
    };
    loop {
        let mut header = [0; BLOCK];
        reader.read_exact(&mut header)?;
        if header[0] == 0 {
            return Err(invalid());
        }
        let size = u64::from_str_radix(&field(&header[124..136]), 8).map_err(|_| invalid())?;
        // A file has the type `0` or, in old archives, a zero.
        if field(&header[..100]) == name && matches!(header[156], b'0' | 0) {
            let mut program = Vec::new();
            reader.by_ref().take(size).read_to_end(&mut program)?;
            return if program.len() as u64 == size { Ok(program) } else { Err(invalid()) };
        }
        let padded = size.div_ceil(BLOCK as u64).saturating_mul(BLOCK as u64);
        io::copy(&mut reader.by_ref().take(padded), &mut io::sink())?;
    }
}

/// The programs of the other systems, for the other machines of the group, in one folder for each build. It is outside the release folder, because an
/// installed release never changes.
pub fn systems_dir(env: &Env, platform: Platform, home: &str) -> String {
    if platform.is_windows() {
        return path::win32::join(&[&state_dir(env, platform, home), "..", "systems"]);
    }
    let data_home = match env_text(env, "XDG_DATA_HOME") {
        "" => path::posix::join(&[home, ".local", "share"]),
        folder => folder.to_owned(),
    };
    path::posix::join(&[&data_home, "asb", "systems"])
}
