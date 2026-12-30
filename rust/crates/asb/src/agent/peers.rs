//! `asb agent peers`: the live Claude Code sessions and Codex tasks of this PC with the app source of each one.

use std::io;

use asb_core::claude::registry::{ClaudeRegistry, LiveRecord, RegistryIo};
use asb_core::folder::{is_file, read_dir_sorted};
use asb_core::js;
use asb_core::process::process_start;
use asb_core::{path, runtime_text};
use serde_json::{Value, json};

use super::{Failure, canonical};

const CODEX: &str = "codex";
const CLAUDE: &str = "claude-desktop-code";

/// The home folder of the app of a source.
struct Store<'a> {
    name: Option<&'a Value>,
    home: String,
}

struct Peer {
    record: LiveRecord,
    /// The name of the source; `None` for a source without a name.
    instance: Option<Value>,
    /// `<instance>/<name>`
    address: String,
}

impl Peer {
    fn to_json(&self, is_duplicate: bool) -> Value {
        let Self { record, instance, address } = self;
        let mut peer = json!({
            "name": record.name.to_string_lossy(),
            "address": address,
            "sessionId": record.session_id,
            "pid": record.pid,
            "status": record.status,
            "cwd": record.cwd,
            "kind": record.kind,
            "entrypoint": record.entrypoint,
            "duplicate": is_duplicate
        });
        if let Some(instance) = instance {
            peer["instance"] = instance.clone();
        }
        peer
    }
}

/// The two home variables of another process.
#[derive(Default)]
struct Homes {
    claude: Option<String>,
    codex: Option<String>,
}

/// Keeps only the two home variables; the rest of the environment of the process is never decoded.
fn process_homes(pid: u32) -> Option<Homes> {
    let mut bytes = runtime_text::read_file(format!("/proc/{pid}/environ")).ok()?;
    let homes = homes_in(&bytes);
    bytes.fill(0);
    // Else the compiler could leave out a write that nothing reads.
    std::hint::black_box(&bytes);
    Some(homes)
}

fn homes_in(environment: &[u8]) -> Homes {
    let mut homes = Homes::default();
    for variable in environment.split(|byte| *byte == 0) {
        for (name, home) in [("CLAUDE_CONFIG_DIR=", &mut homes.claude), ("CODEX_HOME=", &mut homes.codex)] {
            if let Some(value) = variable.strip_prefix(name.as_bytes()) {
                *home = Some(String::from_utf8_lossy(value).into_owned());
            }
        }
    }
    homes
}

/// The folder with the settings of a Claude Code profile.
fn profile_of(source: &Value) -> Option<String> {
    let projects_dir = source["projectsDir"].as_str().filter(|folder| !folder.is_empty())?;
    (source["provider"] == CLAUDE).then(|| path::dirname(projects_dir).to_owned())
}

fn stores_of<'a>(sources: &'a [Value], folder_of: impl Fn(&Value) -> Option<String>) -> io::Result<Vec<Store<'a>>> {
    let stores = sources.iter().filter_map(|source| Some((source.get("name"), folder_of(source)?)));
    stores.map(|(name, folder)| Ok(Store { name, home: canonical(&folder)? })).collect()
}

/// A home of an app that is no source of ASB.
type OtherHome = (&'static str, String);

fn peer_of(
    record: LiveRecord,
    homes: Option<Homes>,
    home: &str,
    codex: &[Store],
    claude: &[Store],
) -> io::Result<(Peer, Option<OtherHome>)> {
    let is_codex = record.entrypoint.as_deref() == Some("codex-asb-bridge");
    let (stores, default_folder) = if is_codex { (codex, ".codex") } else { (claude, ".claude") };
    let own_home = match homes.map(|homes| if is_codex { homes.codex } else { homes.claude }) {
        Some(None) => Some(canonical(&path::join(&[home, default_folder]))?),
        // This command cannot resolve a relative path against the folder of another process.
        Some(Some(folder)) if path::is_absolute(&folder) => Some(canonical(&folder)?),
        _ => None,
    };
    let mut instance = Some(Value::from("unknown"));
    let mut other_home = None;
    if let Some(own_home) = own_home {
        let found: Vec<_> = stores.iter().filter(|store| store.home == own_home).collect();
        match found[..] {
            [store] => instance = store.name.cloned(),
            [] if !is_codex => other_home = Some((CLAUDE, own_home)),
            _ => {}
        }
    }
    let shown = instance.as_ref().map_or("undefined".into(), js::string_of);
    let address = format!("{shown}/{}", record.name.to_string_lossy());
    Ok((Peer { record, instance, address }, other_home))
}

pub(super) fn list(sources: &[Value], home: &str) -> Result<Value, Failure> {
    let codex = stores_of(sources, |source| {
        source["dataDir"].as_str().filter(|_| source["provider"] == CODEX).map(str::to_owned)
    })?;
    let claude = stores_of(sources, profile_of)?;
    let mut folders: Vec<_> =
        sources.iter().filter_map(profile_of).map(|profile| path::join(&[&profile, "sessions"])).collect();
    folders.push(path::join(&[home, ".claude", "sessions"]));
    let folders: Vec<_> = folders.iter().map(String::as_str).collect();
    let mut peers = Vec::new();
    let mut other_homes = Vec::new();
    for record in ClaudeRegistry::default().read_live(&folders, false, &RegistryIo::system())? {
        let homes = process_homes(record.pid);
        if process_start(record.pid).as_ref() != Some(&record.proc_start) {
            continue;
        }
        let (peer, other_home) = peer_of(record, homes, home, &codex, &claude)?;
        peers.push(peer);
        other_homes.extend(other_home);
    }
    peers.sort_by(|left, right| {
        js::utf16_compare(&left.address, &right.address).then(left.record.pid.cmp(&right.record.pid))
    });
    for entry in read_dir_sorted(home).unwrap_or_default().iter().filter(|entry| entry.starts_with(".codex")) {
        let folder = path::join(&[home, entry]);
        if !is_file(&path::join(&[&folder, "config.toml"])) {
            continue;
        }
        let folder = canonical(&folder)?;
        if codex.iter().all(|store| store.home != folder) {
            other_homes.push((CODEX, folder));
        }
    }
    other_homes.sort_by(|left, right| left.0.cmp(right.0).then_with(|| js::utf16_compare(&left.1, &right.1)));
    other_homes.dedup();
    let is_duplicate = |peer: &Peer| peers.iter().filter(|other| other.record.name == peer.record.name).count() > 1;
    let shown: Vec<_> = peers.iter().map(|peer| peer.to_json(is_duplicate(peer))).collect();
    let other_homes: Vec<_> =
        other_homes.iter().map(|(provider, home)| json!({ "provider": provider, "home": home })).collect();
    Ok(json!({ "ok": true, "command": "peers", "peers": shown, "notInAsb": other_homes }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_home_variables_of_an_environment_are_read() {
        let homes = homes_in(b"SECRET=x\0XCODEX_HOME=/x\0CODEX_HOME=/a=b\0CLAUDE_CONFIG_DIR=/one\0CLAUDE_CONFIG_DIR=/\xff\0CODEX_HOMES=/y\0");
        assert_eq!((homes.codex.as_deref(), homes.claude.as_deref()), (Some("/a=b"), Some("/\u{fffd}")));
        let homes = homes_in(b"PATH=/bin\0NOTE=CODEX_HOME=/x\0CLAUDE_CONFIG_DIR");
        assert_eq!((homes.codex, homes.claude), (None, None));
        let homes = homes_in(b"CODEX_HOME=");
        assert_eq!((homes.codex.as_deref(), homes.claude), (Some(""), None));
    }
}
