//! `test/asb-docs.test.mjs`: the documents against the package table. What doctor prints for a bare system is in `doctor.rs`.

use asb::distros::{FAMILIES, Mode, Need, install_command};
use regex::Regex;

/// A Windows checkout has CRLF line ends.
fn document(file: &str) -> String {
    let path = format!("{}/../../../{file}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}")).replace("\r\n", "\n")
}

fn has(text: &str, pattern: &str) {
    assert!(Regex::new(pattern).unwrap().is_match(text), "{pattern}");
}

#[test]
fn documents_privacy_limits() {
    let privacy = document("docs/PRIVACY.md");
    for pattern in [
        "banner and Remotion demo use synthetic chats and folders",
        "not a capture of local conversations",
        r"(?m)^\| `~/\.cache/asb/readers/positions\.json` \| Engine reader positions\. For each Codex session log and each Claude transcript larger than 8 MiB:.*No message text, question text, prompt, tool text, or path\. Mode `0600` in a `0700` folder\.",
        r"(?m)^\| `~/\.local/state/asb/last-list\.json` \| .*No message text, question text, or rows of other machines\. .*Mode `0600` in a `0700` folder\.",
        r"The file has at most 5000 Codex records, 5000 Claude records, and 8 MiB\.",
        r"`%LOCALAPPDATA%\\asb\\cache` holds the reader positions file\. ASB limits these four folders",
    ] {
        has(&privacy, pattern);
    }
    assert!(!privacy.contains("transcript checkpoint"));
}

#[test]
fn keeps_the_upstream_credit_and_the_loopback_only_address() {
    let readme = document("README.md");
    let credit = "Agent Mission Control 0.6.0](https://github.com/forxidian/agent-mission-control/releases/tag/v0.6.0) by **forxidian**";
    assert!(readme.contains(credit));
    assert!(readme.contains("[MIT license](LICENSE)"));
    assert!(document("ASB.md").contains("binds only to `127.0.0.1` (default port `4629`)"));
}

#[test]
fn the_install_guide_links_the_current_release_notes() {
    let install = document("docs/INSTALL.md");
    let version = Regex::new(r"\[Download v([0-9]+\.[0-9]+\.[0-9]+)\]").unwrap();
    let version = &version.captures(&install).expect("the install guide names the published version")[1];
    assert!(install.contains(&format!("[Release notes](../docs/releases/v{version}.md)")));
    assert!(document(&format!("docs/releases/v{version}.md")).starts_with(&format!("# ASB {version}\n")));
}

/// `scripts/asb` and `scripts/asb.mjs` of 1.x print a link to it.
#[test]
fn the_install_guide_keeps_the_anchor_that_1_x_prints() {
    assert!(document("docs/INSTALL.md").contains("<a id=\"nodejs\"></a>\n"));
}

#[test]
fn the_install_guide_matches_install_command() {
    let install = document("docs/INSTALL.md");
    let blocks = Regex::new(r"\(family `([a-z]+)`\)\n\n```bash\n([^`]*)```").unwrap();
    let blocks: Vec<_> = blocks.captures_iter(&install).map(|block| block.extract().1).collect();
    assert_eq!(blocks.iter().map(|[name, _]| *name).collect::<Vec<_>>(), FAMILIES.each_ref().map(|family| family.name));
    for (family, [name, lines]) in FAMILIES.iter().zip(blocks) {
        let command =
            |needs: &[Need]| install_command(Some(family), needs, Mode::Normal, "sudo").map(|words| words.join(" "));
        let expected = match command(&[Need::Openssl, Need::Xdg, Need::Gtk, Need::Adw]) {
            Some(required) => format!("# Required\n{required}\n# Optional\n{}\n", command(&[Need::Sound]).unwrap()),
            None => "nix profile install github:Jamir-boop/ASB\n".to_owned(),
        };
        assert_eq!(lines, expected, "{name}");
    }
}

#[test]
fn documents_the_optional_codex_hook_trust_and_the_phone_first_limits() {
    let privacy = document("docs/PRIVACY.md");
    for fact in [
        "asb agent codex-hook install",
        "asb agent codex-hook remove",
        "Hooks need review",
        "Review hooks",
        "Trust all and continue",
        "Continue without trusting",
        "`PermissionRequest`",
        "The hook runs for each Codex request for approval.",
        "If you allow the command on the phone, Codex skips the reviewer.",
        "Running hook",
        "The time with the screen off is not proven.",
        "The card shows up to 16,000 characters of a command",
        "alerts again for a new request",
        "up to 30 s late, or not at all",
    ] {
        assert!(privacy.contains(fact), "{fact}");
    }
}
