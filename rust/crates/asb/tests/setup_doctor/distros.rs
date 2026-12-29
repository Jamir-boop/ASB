//! `test/linux-distros.test.mjs`. Its two other parts have no test here: `nodeRoute` is gone with Node.js (decision R-10), the symlink test is about the
//! start of a Node.js script, and the tests of `distro-probe.sh` belong to CI.

use std::cell::RefCell;

use asb::distros::{
    FAMILIES, Family, Mode, Need, OsRelease, detect_family, install_command, main as distros_main, parse_os_release,
};

/// os-release texts in the format of each distribution, cut to the lines that matter, with the family of each.
const RELEASES: [(&str, &str, Option<&str>); 27] = [
    (
        "debian-12",
        "PRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nNAME=\"Debian GNU/Linux\"\nVERSION_ID=\"12\"\nID=debian\n",
        Some("debian"),
    ),
    (
        "debian-13",
        "NAME=\"Debian GNU/Linux\"\nVERSION=\"13 (trixie)\"\nID=debian\nHOME_URL=\"https://www.debian.org/\"\n",
        Some("debian"),
    ),
    ("ubuntu-24.04", "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\nUBUNTU_CODENAME=noble\n", Some("debian")),
    ("mint-22", "NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\nVERSION_ID=\"22.1\"\n", Some("debian")),
    ("pop-24.04", "NAME=\"Pop!_OS\"\nVERSION=\"24.04 LTS\"\nID=pop\nID_LIKE=\"ubuntu debian\"\n", Some("debian")),
    ("fedora-44", "NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=44\nVARIANT_ID=workstation\n", Some("fedora")),
    ("silverblue", "ID=fedora\nVARIANT_ID=silverblue\nOSTREE_VERSION='44.20261015.0'\n", Some("fedora")),
    ("rhel-9", "VERSION=\"9.8 (Plow)\"\nID=\"rhel\"\nID_LIKE=\"fedora\"\nVERSION_ID=\"9.8\"\n", Some("fedora")),
    ("alma-9", "ID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\nPLATFORM_ID=\"platform:el9\"\n", Some("fedora")),
    ("alma-10", "ID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=\"10.1\"\n", Some("fedora")),
    ("rocky-9", "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\nVERSION_ID=\"9.8\"\n", Some("fedora")),
    ("oracle-9", "ID=\"ol\"\nID_LIKE=\"fedora\"\nVARIANT=\"Server\"\n", Some("fedora")),
    ("centos-stream-9", "ID=\"centos\"\nID_LIKE=\"rhel fedora\"\nVERSION_ID=\"9\"\n", Some("fedora")),
    ("tumbleweed", "# VERSION=\"20261018\"\nID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n", Some("opensuse")),
    ("leap-16", "VERSION=\"16.0\"\nID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"\n", Some("opensuse")),
    ("aeon", "ID=\"opensuse-aeon\"\nID_LIKE=\"suse opensuse opensuse-tumbleweed microos\"\n", Some("opensuse")),
    ("arch", "NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\nANSI_COLOR=\"38;2;23;147;209\"\n", Some("arch")),
    ("manjaro", "NAME=\"Manjaro Linux\"\nID=manjaro\nID_LIKE=arch\n", Some("arch")),
    ("endeavouros", "NAME='EndeavourOS'\nID='endeavouros'\nID_LIKE='arch'\n", Some("arch")),
    ("artix", "NAME=\"Artix Linux\"\nID=artix\nBUILD_ID=rolling\n", Some("arch")),
    ("steamos", "NAME=\"SteamOS\"\nID=steamos\nID_LIKE=arch\nVARIANT_ID=steamdeck\n", Some("arch")),
    ("alpine", "NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.24.0\n", Some("alpine")),
    ("void", "NAME=\"Void\"\nID=\"void\"\nDISTRIB_ID=\"void\"\n", Some("void")),
    ("gentoo", "NAME=Gentoo\nID=gentoo\nVERSION_ID=\"2.18\"\n", Some("gentoo")),
    ("solus", "NAME=\"Solus\"\nID=\"solus\"\nVERSION_ID=\"4.8\"\n", Some("solus")),
    ("nixos", "ANSI_COLOR=\"0;38;2;126;186;228\"\nID=nixos\nNAME=NixOS\n", Some("nixos")),
    ("unknown", "NAME=\"Haiku-like\"\nID=somethingelse\nID_LIKE=\"nothing known\"\nVERSION_ID=1\n", None),
];

fn family(name: &str) -> Option<&'static Family> {
    FAMILIES.iter().find(|family| family.name == name)
}

/// The family name and the mode.
fn detected(text: &str, ostree_booted: bool) -> (Option<&'static str>, Mode) {
    let (family, mode) = detect_family(&parse_os_release(text), ostree_booted);
    (family.map(|family| family.name), mode)
}

fn command(name: &str, needs: &[Need], mode: Mode, root: &str) -> Option<String> {
    install_command(family(name), needs, mode, root).map(|words| words.join(" "))
}

/// The code, stdout, and stderr of the CI command.
fn cli(args: &[&str]) -> (i32, String, String) {
    let (out, err) = (RefCell::new(String::new()), RefCell::new(String::new()));
    let print = |to: &RefCell<String>, line: &str| to.borrow_mut().push_str(&format!("{line}\n"));
    let code = distros_main(args, &|line| print(&out, line), &|line| print(&err, line)).unwrap();
    (code, out.into_inner(), err.into_inner())
}

#[test]
fn the_table_has_the_nine_families_with_every_need() {
    let names = FAMILIES.each_ref().map(|family| family.name);
    assert_eq!(names, ["debian", "fedora", "opensuse", "arch", "alpine", "void", "gentoo", "solus", "nixos"]);
    for (index, need) in Need::ALL.into_iter().enumerate() {
        assert_eq!(need as usize, index, "the packages are in the order of the needs");
    }
    let nixos = family("nixos").unwrap();
    assert_eq!((nixos.ids, nixos.install, nixos.ci, nixos.packages), (&["nixos"][..], None, None, None));
    assert_eq!(family("fedora").unwrap().ids, ["fedora", "rhel", "centos"]);
    for name in ["gentoo", "solus"] {
        assert_eq!(family(name).unwrap().ci, None);
        assert!(family(name).unwrap().packages.unwrap()[Need::Xvfb as usize].is_empty());
    }
}

#[test]
fn the_package_names_match_the_package_table() {
    // One line for each need; columns debian fedora opensuse arch alpine void gentoo solus; `-` is none, `+` joins two names.
    let table = "\
openssl openssl openssl openssl openssl openssl openssl dev-libs/openssl openssl
xdg xdg-utils xdg-utils xdg-utils xdg-utils xdg-utils xdg-utils x11-misc/xdg-utils xdg-utils
gtk libgtk-4-1 gtk4+libglvnd-gles libgtk-4-1 gtk4 gtk4.0 gtk4 gui-libs/gtk libgtk-4
adw libadwaita-1-0 libadwaita libadwaita-1-0 libadwaita libadwaita libadwaita gui-libs/libadwaita libadwaita
sound pipewire-bin pipewire-utils pipewire-tools pipewire-audio pipewire-tools pipewire media-video/pipewire pipewire
xvfb xvfb+xauth xorg-x11-server-Xvfb xvfb-run xorg-server-xvfb xvfb-run xorg-server-xvfb+xvfb-run - -
dbus dbus dbus-daemon dbus-1-daemon dbus dbus dbus - -
font fonts-dejavu-core dejavu-sans-fonts dejavu-fonts ttf-dejavu font-dejavu dejavu-fonts-ttf - -";
    assert_eq!(table.lines().count(), Need::ALL.len());
    for (line, need) in table.lines().zip(Need::ALL) {
        let cells: Vec<&str> = line.split(' ').collect();
        assert_eq!(cells[0], need.name());
        for (cell, family) in cells[1..].iter().zip(&FAMILIES) {
            let names: Vec<&str> = cell.split('+').filter(|name| *name != "-").collect();
            assert_eq!(family.packages.unwrap()[need as usize], names, "{} {}", family.name, need.name());
        }
    }
    let words = |words: Option<&[&str]>| words.map(|words| words.join(" "));
    let commands: Vec<_> = FAMILIES.iter().map(|family| (words(family.install), words(family.ci))).collect();
    let expected = [
        (Some("apt install"), Some("apt-get install -y")),
        (Some("dnf install"), Some("dnf install -y")),
        (Some("zypper install"), Some("zypper --non-interactive install")),
        (Some("pacman -S --needed"), Some("pacman -S --needed --noconfirm")),
        (Some("apk add"), Some("apk add")),
        (Some("xbps-install -S"), Some("xbps-install -S -y")),
        (Some("emerge --ask --noreplace"), None),
        (Some("eopkg install"), None),
        (None, None),
    ];
    let text = |text: Option<&str>| text.map(str::to_owned);
    assert_eq!(commands, expected.map(|(install, ci)| (text(install), text(ci))));
}

#[test]
fn parse_os_release_removes_shell_quotes_and_skips_comments_and_empty_lines_without_running_the_text() {
    let text = "# comment\n\nID=debian\nNAME=\"Debian \\\"GNU\\\" \\$HOME \\\\ \\x\"\nA='single $(id) \"x\"'\nB=un\\ quoted\nC=\"a\"'b'c\n\
                ID_LIKE=\"  rhel   centos fedora \"\nnot a line\n  D = no\nE=\n=F\n";
    let release = parse_os_release(text);
    let values: Vec<(&str, &str)> =
        release.values.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let expected = [
        ("ID", "debian"),
        ("NAME", "Debian \"GNU\" $HOME \\ \\x"),
        ("A", "single $(id) \"x\""),
        ("B", "un quoted"),
        ("C", "abc"),
        ("E", ""),
    ];
    assert_eq!(values, expected);
    assert_eq!(release.id_like, ["rhel", "centos", "fedora"]);
    let release = parse_os_release("ID_LIKE=arch\r\nID=manjaro\r\n");
    assert_eq!((release.get("ID"), &release.id_like[..]), ("manjaro", &["arch".to_owned()][..]));
    assert_eq!(parse_os_release("__proto__=x\n").get("__proto__"), "x");
}

#[test]
fn detect_family_matches_id_first_then_id_like_and_gives_the_mode() {
    for (name, text, family) in RELEASES {
        let mode = match name {
            "aeon" => Mode::Transactional,
            "steamos" => Mode::Readonly,
            _ => Mode::Normal,
        };
        assert_eq!(detected(text, false), (family, mode), "{name}");
    }
    let text_of = |wanted: &str| RELEASES.iter().find(|(name, ..)| *name == wanted).unwrap().1;
    assert_eq!(detected(text_of("silverblue"), true), (Some("fedora"), Mode::Transactional));
    for id in ["opensuse-microos", "opensuse-kalpa"] {
        let text = format!("ID={id}\nID_LIKE=\"suse opensuse\"\n");
        assert_eq!(detected(&text, false), (Some("opensuse"), Mode::Transactional));
    }
    // ID wins over ID_LIKE.
    assert_eq!(detected("ID=ubuntu\nID_LIKE=arch\n", false), (Some("debian"), Mode::Normal));
    assert_eq!(detected("ID=x\nID_LIKE=\"nothing suse debian\"\n", false), (Some("opensuse"), Mode::Normal));
    assert_eq!(detected(text_of("unknown"), true), (None, Mode::Normal));
    assert_eq!(detect_family(&OsRelease::default(), false), (None, Mode::Normal));
}

#[test]
fn install_command_gives_the_names_in_the_given_order_without_duplicates_after_the_root_prefix() {
    use Need::{Adw, Font, Gtk, Openssl, Sound, Xvfb};
    let normal = |name, needs: &[Need], root| command(name, needs, Mode::Normal, root);
    for (name, needs, root, expected) in [
        (
            "debian",
            &Need::ALL[..],
            "sudo",
            "sudo apt install openssl xdg-utils libgtk-4-1 libadwaita-1-0 pipewire-bin xvfb xauth dbus fonts-dejavu-core",
        ),
        ("fedora", &[Gtk, Adw], "sudo", "sudo dnf install gtk4 libglvnd-gles libadwaita"),
        ("opensuse", &[Openssl, Gtk], "sudo", "sudo zypper install openssl libgtk-4-1"),
        ("arch", &[Sound, Openssl], "doas", "doas pacman -S --needed pipewire-audio openssl"),
        ("alpine", &[Gtk, Gtk, Xvfb], "sudo", "sudo apk add gtk4.0 xvfb-run"),
        ("void", &[Xvfb, Sound, Xvfb], "sudo", "sudo xbps-install -S xorg-server-xvfb xvfb-run pipewire"),
        ("gentoo", &[Gtk, Xvfb], "sudo", "sudo emerge --ask --noreplace gui-libs/gtk"),
        ("solus", &[Gtk, Font], "doas", "doas eopkg install libgtk-4"),
    ] {
        assert_eq!(normal(name, needs, root).as_deref(), Some(expected));
    }
    let atomic = |name, needs: &[Need], root| command(name, needs, Mode::Transactional, root);
    assert_eq!(atomic("fedora", &[Gtk], "sudo").as_deref(), Some("sudo rpm-ostree install gtk4 libglvnd-gles"));
    let expected = "doas transactional-update pkg install libadwaita-1-0";
    assert_eq!(atomic("opensuse", &[Adw], "doas").as_deref(), Some(expected));
    for (name, mode) in [
        ("arch", Mode::Readonly),
        ("debian", Mode::Transactional),
        ("nixos", Mode::Normal),
        ("nixos", Mode::Transactional),
        ("unknown", Mode::Normal),
    ] {
        assert_eq!(command(name, &[Openssl], mode, "sudo"), None, "{name}");
    }
    // A need without a package, and no need.
    assert_eq!(normal("solus", &[Font], "sudo"), None);
    assert_eq!(normal("debian", &[], "sudo"), None);
}

#[test]
fn the_cli_prints_the_ci_command_refuses_families_without_one_and_prints_usage() {
    let all: Vec<&str> = ["debian"].into_iter().chain(Need::ALL.map(Need::name)).collect();
    let expected = "apt-get install -y openssl xdg-utils libgtk-4-1 libadwaita-1-0 pipewire-bin xvfb xauth dbus fonts-dejavu-core\n";
    assert_eq!(cli(&all), (0, expected.to_owned(), String::new()));
    for (name, words) in [
        ("fedora", "dnf install -y"),
        ("opensuse", "zypper --non-interactive install"),
        ("arch", "pacman -S --needed --noconfirm"),
        ("alpine", "apk add"),
        ("void", "xbps-install -S -y"),
    ] {
        assert_eq!(cli(&[name, "openssl"]).1, format!("{words} openssl\n"));
    }
    assert_eq!(cli(&["fedora", "gtk", "adw"]).1, "dnf install -y gtk4 libglvnd-gles libadwaita\n");
    for name in ["gentoo", "solus", "nixos"] {
        let (code, out, err) = cli(&[name, "openssl"]);
        assert_eq!((code, out.as_str()), (1, ""), "{name}");
        assert_eq!(err, format!("The {name} family has no CI install command.\n"));
    }
    for args in [
        &[][..],
        &["nonsense"],
        &["debian"],
        &["debian", "nope"],
        &["debian", "node"],
        &["detect", "x"],
        &["constructor", "openssl"],
    ] {
        let (code, out, err) = cli(args);
        assert_eq!((code, out.as_str()), (2, ""), "{args:?}");
        assert!(err.starts_with("Usage: "));
    }
    let (code, out, _) = cli(&["detect"]);
    let words: Vec<&str> = out.trim_end().split(' ').collect();
    assert_eq!(code, 0);
    assert!(words[0] == "none" || family(words[0]).is_some(), "{out}");
    assert!(["normal", "transactional", "readonly"].contains(&words[1]) && words.len() == 2, "{out}");
}

/// CI asks the program itself. No package has this word in its usage text.
#[test]
fn the_word_linux_distros_of_the_program_prints_the_command_for_ci() {
    let run = |args: &[&str]| {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_asb"));
        let output = command.arg("linux-distros").args(args).env_clear().env("HOME", home.path()).output().unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr))
    };
    let debian = "apt-get install -y openssl xdg-utils libgtk-4-1\n";
    assert_eq!(run(&["debian", "openssl", "xdg", "gtk"]), (Some(0), debian.into(), String::new()));
    let (code, out, error) = run(&["debian", "node"]);
    assert_eq!((code, &*out), (Some(2), ""));
    assert!(error.starts_with("Usage: linux-distros "), "{error}");
    let (code, out, _) = run(&["detect"]);
    assert_eq!((code, out.split(' ').count()), (Some(0), 2), "{out}");
}
