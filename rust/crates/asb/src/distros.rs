//! The Linux families and their packages (port of `src/linux-distros.mjs`): one source for `asb doctor`, the README, and CI.
//!
//! 2.0.0 needs no Node.js, sqlite3, or Python, so their packages and the ways to a newer Node.js are gone (decision R-10).

use std::io;

use asb_core::js;
use asb_core::runtime_text::read_text;
use indexmap::IndexMap;

/// Something that ASB needs, in the order of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Openssl,
    Xdg,
    Gtk,
    Adw,
    Sound,
    /// The last three are only for CI.
    Xvfb,
    Dbus,
    Font,
}

impl Need {
    pub const ALL: [Self; 8] =
        [Self::Openssl, Self::Xdg, Self::Gtk, Self::Adw, Self::Sound, Self::Xvfb, Self::Dbus, Self::Font];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Openssl => "openssl",
            Self::Xdg => "xdg",
            Self::Gtk => "gtk",
            Self::Adw => "adw",
            Self::Sound => "sound",
            Self::Xvfb => "xvfb",
            Self::Dbus => "dbus",
            Self::Font => "font",
        }
    }
}

type Words = &'static [&'static str];

/// `install` and `ci` have no root prefix. No package for a need of CI means that CI does not run this family.
#[derive(Debug, PartialEq, Eq)]
pub struct Family {
    pub name: &'static str,
    /// The values of `ID`, and the words of `ID_LIKE`.
    pub ids: Words,
    pub install: Option<Words>,
    pub ci: Option<Words>,
    /// In the order of `Need::ALL`.
    pub packages: Option<[Words; 8]>,
}

// The names of the GTK and Libadwaita libraries are not proved yet for 2.0.0: CI proves them (C-10 point 5). `libgtk-4-1` and `libadwaita-1-0` (Debian and
// openSUSE) are new; the others are the names of 1.26.0.
pub static FAMILIES: [Family; 9] = [
    Family {
        name: "debian",
        ids: &["debian", "ubuntu"],
        install: Some(&["apt", "install"]),
        ci: Some(&["apt-get", "install", "-y"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            &["libgtk-4-1"],
            &["libadwaita-1-0"],
            &["pipewire-bin"],
            &["xvfb", "xauth"],
            &["dbus"],
            &["fonts-dejavu-core"],
        ]),
    },
    Family {
        name: "fedora",
        ids: &["fedora", "rhel", "centos"],
        install: Some(&["dnf", "install"]),
        ci: Some(&["dnf", "install", "-y"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            // libglvnd-gles: GTK 4.20 aborts in libepoxy without libGLESv2.so.2, and the gtk4 package does not require it.
            &["gtk4", "libglvnd-gles"],
            &["libadwaita"],
            &["pipewire-utils"],
            &["xorg-x11-server-Xvfb"],
            &["dbus-daemon"],
            &["dejavu-sans-fonts"],
        ]),
    },
    Family {
        name: "opensuse",
        ids: &["opensuse", "suse"],
        install: Some(&["zypper", "install"]),
        ci: Some(&["zypper", "--non-interactive", "install"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            &["libgtk-4-1"],
            &["libadwaita-1-0"],
            &["pipewire-tools"],
            &["xvfb-run"],
            &["dbus-1-daemon"],
            &["dejavu-fonts"],
        ]),
    },
    Family {
        name: "arch",
        ids: &["arch", "artix"],
        install: Some(&["pacman", "-S", "--needed"]),
        ci: Some(&["pacman", "-S", "--needed", "--noconfirm"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            &["gtk4"],
            &["libadwaita"],
            &["pipewire-audio"],
            &["xorg-server-xvfb"],
            &["dbus"],
            &["ttf-dejavu"],
        ]),
    },
    Family {
        name: "alpine",
        ids: &["alpine"],
        install: Some(&["apk", "add"]),
        ci: Some(&["apk", "add"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            &["gtk4.0"],
            &["libadwaita"],
            &["pipewire-tools"],
            &["xvfb-run"],
            &["dbus"],
            &["font-dejavu"],
        ]),
    },
    Family {
        name: "void",
        ids: &["void"],
        install: Some(&["xbps-install", "-S"]),
        ci: Some(&["xbps-install", "-S", "-y"]),
        packages: Some([
            &["openssl"],
            &["xdg-utils"],
            &["gtk4"],
            &["libadwaita"],
            &["pipewire"],
            &["xorg-server-xvfb", "xvfb-run"],
            &["dbus"],
            &["dejavu-fonts-ttf"],
        ]),
    },
    Family {
        name: "gentoo",
        ids: &["gentoo"],
        install: Some(&["emerge", "--ask", "--noreplace"]),
        ci: None,
        packages: Some([
            &["dev-libs/openssl"],
            &["x11-misc/xdg-utils"],
            &["gui-libs/gtk"],
            &["gui-libs/libadwaita"],
            &["media-video/pipewire"],
            &[],
            &[],
            &[],
        ]),
    },
    Family {
        name: "solus",
        ids: &["solus"],
        install: Some(&["eopkg", "install"]),
        ci: None,
        packages: Some([&["openssl"], &["xdg-utils"], &["libgtk-4"], &["libadwaita"], &["pipewire"], &[], &[], &[]]),
    },
    // The flake brings everything.
    Family { name: "nixos", ids: &["nixos"], install: None, ci: None, packages: None },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    /// The packages are for the next start of the system.
    Transactional,
    /// The system takes no packages.
    Readonly,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Transactional => "transactional",
            Self::Readonly => "readonly",
        }
    }
}

/// `/etc/os-release`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsRelease {
    pub values: IndexMap<String, String>,
    /// The words of `ID_LIKE`, which is not in `values`.
    pub id_like: Vec<String>,
}

impl OsRelease {
    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }
}

/// One os-release(5) value with the shell quotes removed. The text is never run.
fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut quote = None;
    let mut chars = value.chars().peekable();
    while let Some(char) = chars.next() {
        match (quote, char) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => out.push(char),
            (_, '\\') if chars.peek().is_some_and(|next| quote.is_none() || "$\"\\`".contains(*next)) => {
                out.extend(chars.next());
            }
            (None, '"' | '\'') => quote = Some(char),
            (Some('"'), '"') => quote = None,
            _ => out.push(char),
        }
    }
    out
}

pub fn parse_os_release(text: &str) -> OsRelease {
    let mut release = OsRelease::default();
    // Comments and empty lines have no name.
    for (name, value) in text.split('\n').filter_map(|line| js::trim(line).split_once('=')) {
        let is_name = name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && !name.starts_with(|first: char| first.is_ascii_digit());
        if name.is_empty() || !is_name || value.contains(['\r', '\u{2028}', '\u{2029}']) {
            continue;
        }
        let value = unquote(value);
        if name == "ID_LIKE" {
            release.id_like =
                value.split(js::is_white_space).filter(|word| !word.is_empty()).map(str::to_owned).collect();
        } else {
            release.values.insert(name.to_owned(), value);
        }
    }
    release
}

pub fn detect_family(release: &OsRelease, ostree_booted: bool) -> (Option<&'static Family>, Mode) {
    let family_of = |id: &str| FAMILIES.iter().find(|family| family.ids.contains(&id));
    let id = release.get("ID");
    let Some(family) = family_of(id).or_else(|| release.id_like.iter().find_map(|word| family_of(word))) else {
        return (None, Mode::Normal);
    };
    let mode = if ostree_booted || ["opensuse-microos", "opensuse-aeon", "opensuse-kalpa"].contains(&id) {
        Mode::Transactional
    } else if id == "steamos" {
        Mode::Readonly
    } else {
        Mode::Normal
    };
    (Some(family), mode)
}

/// The package names in the order of the needs, each one time.
fn package_names(family: &Family, needs: &[Need]) -> Vec<&'static str> {
    let mut names = Vec::new();
    for name in needs.iter().flat_map(|need| family.packages.map_or(&[][..], |packages| packages[*need as usize])) {
        if !names.contains(name) {
            names.push(*name);
        }
    }
    names
}

/// The words of the command that installs what is missing. ASB only prints it; it never runs it. `root` is `sudo` or `doas`.
pub fn install_command(family: Option<&Family>, needs: &[Need], mode: Mode, root: &str) -> Option<Vec<String>> {
    let family = family?;
    let words: Words = match (mode, family.name) {
        (Mode::Normal, _) => family.install?,
        (Mode::Transactional, "fedora") => &["rpm-ostree", "install"],
        (Mode::Transactional, "opensuse") => &["transactional-update", "pkg", "install"],
        _ => return None,
    };
    let names = package_names(family, needs);
    let all = [root].into_iter().chain(words.iter().copied()).chain(names.iter().copied());
    (!names.is_empty()).then(|| all.map(str::to_owned).collect())
}

const USAGE: &str = "Usage: linux-distros detect | <family> <need>...";

/// The command form for CI, which runs as root, so it prints the `ci` words without a root prefix.
pub fn main(args: &[&str], print: &dyn Fn(&str), print_error: &dyn Fn(&str)) -> io::Result<i32> {
    if let ["detect"] = args {
        let text = match read_text("/etc/os-release") {
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            text => text?,
        };
        let ostree_booted = std::fs::exists("/run/ostree-booted").unwrap_or(false);
        let (family, mode) = detect_family(&parse_os_release(&text), ostree_booted);
        print(&format!("{} {}", family.map_or("none", |family| family.name), mode.as_str()));
        return Ok(0);
    }
    let (name, needs) = args.split_first().map_or(("", args), |(name, needs)| (*name, needs));
    let need_of = |name: &&str| Need::ALL.into_iter().find(|need| need.name() == *name);
    let needs: Option<Vec<Need>> = needs.iter().map(need_of).collect();
    let family = FAMILIES.iter().find(|family| family.name == name);
    let (Some(family), Some(needs)) = (family, needs.filter(|needs| !needs.is_empty())) else {
        print_error(USAGE);
        return Ok(2);
    };
    let Some(words) = family.ci else {
        print_error(&format!("The {name} family has no CI install command."));
        return Ok(1);
    };
    print(&[words, &package_names(family, &needs)].concat().join(" "));
    Ok(0)
}
