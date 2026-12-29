//! The cases of `make-bridge-install.mjs`: the texts with their placeholders, and the files of a case. The unit tests of `bridge_install/registry.rs`
//! use it too.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::sync::LazyLock;

use asb_core::folder::read_dir_sorted;
use asb_core::js;
use asb_core::machine_update::sha256_hex;
use regex::{Captures, Regex};
use serde_json::{Value, json};

pub static FIXTURE: LazyLock<Value> = LazyLock::new(|| {
    let own = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bridge-install.json");
    let file = std::env::var("ASB_BRIDGE_INSTALL").unwrap_or_else(|_| own.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// A long text of the fixture, by its number.
pub fn text_of(number: &Value) -> &'static str {
    FIXTURE["texts"][number.as_u64().unwrap() as usize].as_str().unwrap()
}

pub type Tree = BTreeMap<String, String>;
pub type Hashes = HashMap<String, String>;

pub struct Place {
    pub folder: String,
    pub root: String,
    /// The folder of the private copies.
    pub copies: String,
}

impl Place {
    pub fn fill(&self, text: &str) -> String {
        text.replace("<D>", &self.folder).replace("<R>", &self.root)
    }

    pub fn placeholders(&self, text: &str) -> String {
        static COPY: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"<D>[^\s\x22|]*/asb-bridge/bin/[0-9.]+-[0-9a-f]{12}/asb").unwrap());
        static RANDOM: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("(asb-bridge-(?:version|sessions)-)[A-Za-z0-9]{6}").unwrap());
        let cwd = std::env::current_dir().unwrap();
        let of_windows = self.folder.replace('/', r"\\");
        let text = text
            .replace(&self.folder, "<D>")
            .replace(&of_windows, "<D>")
            .replace(&self.root, "<R>")
            .replace(cwd.to_str().unwrap(), "<CWD>");
        RANDOM.replace_all(&COPY.replace_all(&text, "<BUN>"), "$1<X>").into_owned()
    }

    pub fn write_state(&self, files: &Value) {
        for (name, value) in files.as_object().unwrap() {
            let file = self.fill(name);
            if let Some(kind @ ("dir" | "private")) = value.as_str() {
                fs::create_dir_all(&file).unwrap();
                if kind == "private" {
                    fs::set_permissions(&file, Permissions::from_mode(0o700)).unwrap();
                }
                continue;
            }
            fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
            if let Some(target) = value["link"].as_str() {
                symlink(self.fill(target), file).unwrap();
                continue;
            }
            let text = value.as_str().or(value["text"].as_str()).unwrap_or_else(|| text_of(&value["text"]));
            let mode = value["mode"].as_u64().unwrap_or(0o644) as u32;
            let mut handle = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(file).unwrap();
            handle.write_all(self.fill(text).as_bytes()).unwrap();
        }
    }

    /// Each path below the folder with its kind, mode, and content, but not the private copies.
    pub fn snapshot(&self, hashes: &mut Hashes) -> Tree {
        let (mut tree, mut texts) = (Tree::new(), Vec::new());
        let mut waiting = vec![self.folder.clone()];
        while let Some(folder) = waiting.pop() {
            for name in read_dir_sorted(&folder).unwrap() {
                let file = format!("{folder}/{name}");
                let key = self.placeholders(&file);
                if key == "<D>/calls" || file == self.copies {
                    continue;
                }
                let info = fs::symlink_metadata(&file).unwrap();
                let mode = info.mode() & 0o7777;
                if info.is_symlink() {
                    let target = fs::read_link(&file).unwrap();
                    tree.insert(key, format!("link {}", self.placeholders(target.to_str().unwrap())));
                } else if info.is_dir() {
                    tree.insert(key, format!("dir {mode:o}"));
                    waiting.push(file);
                } else {
                    let bytes = fs::read(&file).unwrap();
                    let text = self.placeholders(&String::from_utf8_lossy(&bytes));
                    hashes.insert(sha256_hex(&bytes), sha256_hex(text.as_bytes()));
                    texts.push((key, mode, text));
                }
            }
        }
        for (key, mode, text) in texts {
            tree.insert(key, format!("file {mode:o} {}", &sha256_hex(with_hashes(&text, hashes).as_bytes())[..12]));
        }
        tree
    }
}

pub fn with_hashes(text: &str, hashes: &Hashes) -> String {
    static HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new("[0-9a-f]{64}").unwrap());
    let known = |hash: &Captures| hashes.get(&hash[0]).cloned().unwrap_or_else(|| hash[0].to_owned());
    HASH.replace_all(text, known).into_owned()
}

pub fn changes(before: &Tree, after: &Tree) -> BTreeMap<String, Value> {
    let gone = before.keys().filter(|key| !after.contains_key(*key)).map(|key| (key.clone(), Value::Null));
    let new = after.iter().filter(|(key, value)| before.get(*key) != Some(value));
    gone.chain(new.map(|(key, value)| (key.clone(), json!(value)))).collect()
}
