//! `test/asb-docs.test.mjs`: the documents against the package table. What doctor prints for a bare system is in `doctor.rs`.

use asb::distros::{FAMILIES, Mode, Need, install_command};
use regex::Regex;

/// A Windows checkout has CRLF line ends.
fn document(file: &str) -> String {
    let path = format!("{}/../../../{file}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}")).replace("\r\n", "\n")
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
