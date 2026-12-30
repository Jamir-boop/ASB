//! Single tests of the leaves from ten baseline test files; each test names its file. The tests of these files that need a row builder,
//! a server, or an installer are in later parts.

use asb_core::limits::MESSAGE_TEXT_LIMIT;

use asb_core::connector_accounts::check_connector_title;
use asb_core::message_text::message_text;
use asb_core::names::{suggest_name, valid_name, valid_phone_name};
use asb_core::opener::{OpenError, open_command_for_url};
use asb_core::package_files::{RUNTIME_FILES, executable, safe_relative_file};
use asb_core::platform::Platform::{Linux, Windows};
use asb_core::row::{
    BridgeCoverage, cap_title, local_machine_name, phone_message_source, row_effort_value, row_model_value,
};
use asb_core::text::Utf8Decoder;

/// `test/model-effort.test.mjs`. The rows of the test are for 2A.
#[test]
fn a_row_model_is_1_to_64_code_points_without_control_characters_and_an_effort_matches_its_pattern() {
    let (emoji, letters) = ("\u{1f600}".repeat(64), "a".repeat(64));
    for (value, wanted) in [
        ("claude-opus-5-5", "claude-opus-5-5"),
        ("", ""),
        ("claude\u{1}opus\u{7f}-5", "claudeopus-5"),
        ("\u{1}\u{2}", ""),
        (&emoji, &emoji),
        (&"\u{1f600}".repeat(65), ""),
        (&letters, &letters),
        (&"a".repeat(65), ""),
    ] {
        assert_eq!(row_model_value(value), wanted, "{value}");
    }
    for value in ["max", "high-2", &"a".repeat(16)] {
        assert_eq!(row_effort_value(value), value);
    }
    for value in ["", "MAX", "xhigh_x", "2high", &"a".repeat(17)] {
        assert_eq!(row_effort_value(value), "", "{value}");
    }
}

/// `test/machine-group.test.mjs`
#[test]
fn machine_names_follow_the_plan_rule_and_suggestions_add_2_and_3_while_a_name_is_taken() {
    for name in ["debian", "homeLP", "a.b_c-d", &"x".repeat(32)] {
        assert!(valid_name(name), "{name}");
    }
    for name in ["", "-debian", ".x", &"x".repeat(33), "my pc", "pc\n"] {
        assert!(!valid_name(name), "{name:?}");
    }
    // The names of phones, which the test does not have.
    for (name, valid) in [
        ("My phone\u{2028}", true),
        (&"\u{1f600}".repeat(64), true),
        (&"x".repeat(65), false),
        ("", false),
        ("a\u{9f}", false),
    ] {
        assert_eq!(valid_phone_name(name), valid, "{name:?}");
    }
    assert_eq!(suggest_name("my host.local!", []), "myhost.local");
    assert_eq!(suggest_name("..Debian", ["debian"]), "Debian-2");
    assert_eq!(suggest_name("debian", ["DEBIAN", "debian-2"]), "debian-3");
    assert_eq!(suggest_name("***", []), "machine");
    assert_eq!(suggest_name(&"x".repeat(40), [&*"x".repeat(32)]), format!("{}-2", "x".repeat(30)));
}

/// `test/switchboard.test.mjs`
#[test]
fn local_machine_name_keeps_a_short_safe_host_name() {
    for (host, wanted) in [
        ("homeLP.lan", "homeLP"),
        ("work lp_2-x.example.com", "worklp_2-x"),
        (&"a".repeat(40), &"a".repeat(32)),
        ("..", "This PC"),
        ("\u{f6}\u{20ac}", "This PC"),
        ("", "This PC"),
    ] {
        assert_eq!(local_machine_name(host), wanted, "{host}");
    }
}

/// `test/switchboard.test.mjs`. "Untitled session" is for 2A.
#[test]
fn a_row_title_is_limited_to_300_characters_and_keeps_whole_code_points() {
    let long = format!("{}\u{1f600}{}", "a".repeat(298), "b".repeat(20_000));
    let title = cap_title(&long);
    assert_eq!((title.chars().count(), title.ends_with("\u{1f600}\u{2026}")), (300, true));
    let full = "\u{1f600}".repeat(300);
    assert_eq!(cap_title(&full), full);
}

/// `test/codex-chat-wiring.test.mjs` and `test/opencode-chat.test.mjs`, each "the relay start rule keeps the Desktop term ...". A disabled
/// source is not in the list.
#[test]
fn the_relay_start_rule_keeps_the_desktop_term_and_another_source_needs_its_bridge() {
    let none = BridgeCoverage::default();
    let (codex, opencode) = (BridgeCoverage { codex: true, ..none }, BridgeCoverage { opencode: true, ..none });
    let desktop = "claude-desktop-code";
    for (enabled, installed, wanted) in [
        (&[desktop][..], none, true),
        (&["codex"], codex, true),
        (&["codex"], none, false),
        (&[], codex, false),
        (&["codex", "opencode"], none, false),
        (&[desktop, "codex"], none, true),
        (&["opencode"], opencode, true),
        (&["opencode"], none, false),
        (&[], none, false),
        (&[desktop, "opencode"], none, true),
        (&[], opencode, false),
    ] {
        assert_eq!(phone_message_source(enabled.iter().copied(), installed), wanted, "{enabled:?} {installed:?}");
    }
}

/// `test/asb-connector.test.mjs`
#[test]
fn connector_titles_count_code_points_and_reject_controls_and_format_characters() {
    let title = "\u{10400}".repeat(40);
    assert_eq!(check_connector_title(&title).as_deref(), Some(&*title));
    assert_eq!(check_connector_title(" One   two ").as_deref(), Some("One two"));
    for bad in ["", &format!("{title}x"), "a\tb", "a\u{2028}b", "a\u{2029}b", "a\u{200b}b"] {
        assert_eq!(check_connector_title(bad), None, "{bad:?}");
    }
}

/// `test/platform-paths.test.mjs`
#[test]
fn a_windows_session_link_must_use_plain_url_characters_because_cmd_parses_the_others() {
    for url in [
        "codex://threads/019a2b3c-4d5e-7f60-8123-456789abcdef",
        "claude://code/continue?session=local_0123abcd-0000-4000-8000-000000000000",
        "claude://claude.ai/code/session_01AbC",
    ] {
        let call = open_command_for_url(url, Windows).unwrap();
        assert_eq!((&*call.command, call.args), ("cmd", ["/c", "start", "", url].map(str::to_owned).to_vec()));
    }
    for url in [
        "codex://threads/a&calc",
        "codex://threads/a|b",
        "codex://threads/a^b",
        "claude://x?a=%41",
        "codex://a<b",
        "codex://a>b",
        "codex://a\"b",
        "codex://a b",
        "://missing",
        "1codex://a",
    ] {
        let refused = OpenError("This session link cannot open on Windows.".to_owned());
        assert_eq!(open_command_for_url(url, Windows), Err(refused), "{url}");
    }
    let call = open_command_for_url("codex://threads/a&b", Linux).unwrap();
    assert_eq!((&*call.command, call.args), ("xdg-open", vec!["codex://threads/a&b".to_owned()]));
}

/// `test/activity-messages.test.mjs`. The thread read of the test is for 1G.
#[test]
fn thread_text_has_no_cross_session_envelope_and_a_long_body_is_cut_to_1999_characters_and_an_ellipsis() {
    let open = "<cross-session-message from=\"x\">\n";
    let close = "\n</cross-session-message>";
    assert_eq!(message_text(&format!("{open}Hello{close}\n")), "Hello");
    assert_eq!(message_text(&format!("{open}One\nTwo{close}")), "One\nTwo");
    assert_eq!(message_text(&format!("Plain{close}")), "Plain");
    assert_eq!(message_text(&"z".repeat(2500)), format!("{}\u{2026}", "z".repeat(MESSAGE_TEXT_LIMIT - 1)));
}

#[test]
fn a_program_is_executable_and_its_archive_is_not() {
    assert!(executable("bin/asb") && executable("bridge/bin/asb.exe"));
    assert!(!executable("programs/linux-x64.tar.gz") && !executable("bridge/dist/agy.js"));
}

/// `test/asb-package.test.mjs`: the file names of "install records reject traversal ...". The record itself is for the installer part.
#[test]
fn an_install_record_name_is_a_relative_path_with_no_traversal_and_no_ambiguous_separator() {
    for name in [
        "",
        ".",
        "..",
        "../outside.txt",
        "src/../outside.txt",
        "/outside.txt",
        "./file",
        "src/./file",
        "src//file",
        "src/",
        "src\\file",
        "C:/file",
        "C:file",
        "src/\0file",
        "src/\nfile",
        "src/%2e%2e/file",
    ] {
        assert!(!safe_relative_file(name), "{name:?}");
    }
    assert!(RUNTIME_FILES.iter().all(|name| safe_relative_file(name)));
}

/// The texts of `write` for each chunk and of `end`, from `new StringDecoder('utf8')` of Node.js 24.20.0.
#[test]
fn the_text_decoder_keeps_the_bytes_that_node_keeps() {
    let rows: [(&[&[u8]], &[&str]); 14] = [
        (&[b"\xc3"], &["", "\u{fffd}"]),
        (&[b"\xf0\x9f", b"\x98"], &["", "", "\u{fffd}"]),
        (&[b"\xe0", b"\x80"], &["", "", "\u{fffd}\u{fffd}"]),
        (&[b"\xed\xa0"], &["", "\u{fffd}\u{fffd}"]),
        (&[b"\xf4"], &["", "\u{fffd}"]),
        (&[b"\xf4\x90", b"\x80"], &["", "", "\u{fffd}\u{fffd}\u{fffd}"]),
        (&[b"\xf5", b"\x80"], &["", "", "\u{fffd}\u{fffd}"]),
        (&[b"\xf8"], &["\u{fffd}", ""]),
        (&[b"\xff\x80"], &["\u{fffd}\u{fffd}", ""]),
        (&[b"\xe2", b"A"], &["", "\u{fffd}A", ""]),
        (&[b"\xe2\x82", b"\xac\x80"], &["", "\u{20ac}\u{fffd}", ""]),
        (&[b"\xc0", b"\x80"], &["", "\u{fffd}\u{fffd}", ""]),
        (&[b"a\x80"], &["a\u{fffd}", ""]),
        (&[b"\xf0\x9f\x98", b"\x80\xf0"], &["", "\u{1f600}", "\u{fffd}"]),
    ];
    for (chunks, wanted) in rows {
        let mut decoder = Utf8Decoder::default();
        let mut texts: Vec<String> = chunks.iter().map(|chunk| decoder.push(chunk)).collect();
        texts.push(decoder.finish());
        assert_eq!(texts, wanted, "{chunks:02x?}");
    }
}
