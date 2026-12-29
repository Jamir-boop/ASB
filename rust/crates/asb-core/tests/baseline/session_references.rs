//! `test/session-references.test.mjs`. In later parts: the scope tags of the gateway ("scope tags follow the configured folders ...",
//! "the gateway keys scope tags ..."), "the server adds the reference fields to local rows ...", and "a CLI session that two Claude
//! sources list ...". A value that is no text is not possible here.

use std::collections::HashSet;

use asb_core::js;
use asb_core::references::ReferenceType::{Agy, ClaudeCli, ClaudeLocal, ClaudeRemote, Codex, Mcode, OpenCode, Pi};
use asb_core::references::{
    MAX_REFERENCE_BYTES, Reference, ReferenceError, ReferenceType, parse_compact_reference, parse_reference,
    parse_short_reference, reference_type, row_reference, short_reference,
};
use asb_core::row::{Row, RowHidden};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MACHINE: &str = "0123456789abcdef";
const SCOPE: &str = "0123456789abcdef0123456789abcdef";
const UUID: &str = "11111111-1111-4111-8111-111111111111";
const MIXED: &str = "AbCdEf12-1111-4111-8111-11111111ABCD";
const SOURCE: &str = "claude-desktop-code";

fn full(kind: ReferenceType, app_id: &str) -> Reference {
    Reference::new(MACHINE, SOURCE, SCOPE, kind, app_id).unwrap()
}

fn valid() -> String {
    format!("asb:1/{MACHINE}/{SOURCE}/{SCOPE}/claude-local:local_{UUID}")
}

fn rejects(text: &str, code: &str) {
    assert_eq!(parse_reference(text).unwrap_err().code(), code, "{text:?}");
}

fn row(fields: Value) -> Row {
    let Value::Object(fields) = fields else { panic!("no object") };
    Row { fields, hidden: RowHidden::default() }
}

#[test]
fn every_type_formats_and_parses_back_with_the_app_id_kept_exactly() {
    let local = format!("local_{UUID}");
    let local_mixed = format!("local_{MIXED}");
    let cases = [
        (Codex, UUID),
        (Codex, MIXED),
        (ClaudeLocal, &local),
        (ClaudeLocal, &local_mixed),
        (ClaudeCli, UUID),
        (ClaudeRemote, "cse_AbC-1_x"),
        (ClaudeRemote, "session_Tok"),
        (OpenCode, "ses_Abc-09_z"),
        (Agy, UUID),
        (Agy, MIXED),
    ];
    for (kind, app_id) in cases {
        let text = full(kind, app_id).to_string();
        assert_eq!(text, format!("asb:1/{MACHINE}/{SOURCE}/{SCOPE}/{}:{app_id}", kind.name()));
        let parsed = parse_reference(&text).unwrap();
        let parts = (parsed.machine_id(), parsed.source_id(), parsed.scope_tag(), parsed.kind(), parsed.app_id());
        assert_eq!(parts, (MACHINE, SOURCE, SCOPE, kind, app_id));
    }
}

#[test]
fn hostile_and_malformed_full_text_is_refused_with_a_stable_code() {
    let valid = valid();
    let swap = |from: &str, to: &str| valid.replacen(from, to, 1);
    let codex = full(Codex, UUID).to_string();
    let remote = full(ClaudeRemote, "cse_A").to_string();
    let opencode = full(OpenCode, "a").to_string();
    let agy = full(Agy, UUID).to_string();
    let local = format!("local_{UUID}");
    let texts = [
        String::new(),
        " ".into(),
        format!("{valid} "),
        format!(" {valid}"),
        format!("{valid}\n"),
        format!("{valid}\r"),
        swap("/claude-local", "/ claude-local"),
        format!("{valid}\tx"),
        swap(&local, &format!("{local}\0")),
        swap(SOURCE, "claude%2Ddesktop"),
        format!("{valid}?x=1"),
        format!("{valid}#frag"),
        swap(SOURCE, ".."),
        swap(SOURCE, "a\\b"),
        swap(SOURCE, "a/../b"),
        format!("{valid}/extra"),
        swap("/claude-local", "//claude-local"),
        format!("{valid}:extra"),
        swap(MACHINE, &MACHINE.to_uppercase()),
        swap(MACHINE, &MACHINE[1..]),
        swap(SCOPE, &SCOPE.to_uppercase()),
        swap(SCOPE, &format!("{SCOPE}0")),
        swap(SOURCE, "Claude"),
        swap(SOURCE, "-x"),
        swap("claude-local:", "claude-other:"),
        swap("claude-local:", "claude-cli:"),
        swap("claude-local:", ":"),
        swap("claude-local:", "claude-local"),
        swap(&local, UUID),
        swap(&local, &format!("{local}x")),
        codex.replace(UUID, &UUID.replace('-', "")),
        remote.replace("cse_A", "cse_"),
        remote.replace("cse_A", "other_A"),
        remote.replace("cse_A", &format!("cse_{}", "a".repeat(129))),
        opencode.replace(":a", ":a.b"),
        opencode.replace("opencode:a", "opencode:"),
        agy.replace(UUID, "not-a-uuid"),
        agy.replace(UUID, &local),
        valid.replace("asb:", "ASB:"),
        valid.replace("asb:", "asb://"),
        valid[4..].to_owned(),
        format!("{SOURCE}/{local}"),
        format!("asb:1/{MACHINE}/x/{SCOPE}/claude-local:{local}\u{e9}"),
        swap("/claude-local", "/\u{a0}claude-local"),
        swap("/claude-local", "/constructor"),
        format!("asb:1/{MACHINE}/x/{SCOPE}/__proto__:a"),
    ];
    for text in texts {
        rejects(&text, "invalid-reference");
    }
    for version in ["2", "10", "01"] {
        rejects(&swap("asb:1/", &format!("asb:{version}/")), "unsupported-reference-version");
    }
    rejects(&swap("asb:1/", "asb:v1/"), "invalid-reference");
    rejects(&swap("asb:1/", "asb:/"), "invalid-reference");
    let refused = |source_id, kind, app_id: &str| {
        assert_eq!(Reference::new(MACHINE, source_id, SCOPE, kind, app_id), Err(ReferenceError::Invalid));
    };
    refused(SOURCE, ClaudeLocal, &format!("{local}/x"));
    refused("a/b", Codex, UUID);
    refused(SOURCE, Codex, "");
}

#[test]
fn compact_references_follow_rfc_4648_base32_over_sha_256_and_parse_strictly() {
    let expected_base32 = |text: &str| {
        let bits: String = Sha256::digest(text)[..5].iter().map(|byte| format!("{byte:08b}")).collect();
        let index = |start: usize| usize::from_str_radix(&bits[start..start + 5], 2).unwrap();
        let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
        (0..40).step_by(5).map(|start| char::from(alphabet[index(start)])).collect::<String>()
    };
    let local = format!("local_{UUID}");
    let cases = [
        (Codex, UUID),
        (ClaudeLocal, &local),
        (ClaudeCli, UUID),
        (ClaudeRemote, "cse_AbC-1_x"),
        (OpenCode, "ses_Abc-09_z"),
        (Agy, UUID),
    ];
    for (kind, app_id) in cases {
        let reference = full(kind, app_id);
        let compact = reference.compact();
        let hash = expected_base32(&reference.to_string());
        assert_eq!(compact.len(), 17);
        assert_eq!(compact, format!("asb:{}/{hash}", &MACHINE[..4]));
        assert_eq!(parse_compact_reference(&compact), Ok((&MACHINE[..4], &*hash)));
        // A compact reference is no full one, even when the machine prefix is all digits.
        rejects(&compact, "invalid-reference");
    }
    assert_eq!(parse_compact_reference("asb:0123/abcdefgh"), Ok(("0123", "abcdefgh")));
    assert_eq!(parse_compact_reference("asb:abcd/a234567z"), Ok(("abcd", "a234567z")));
    rejects("asb:0123/abcdefgh", "invalid-reference");
    rejects("asb:abcd/a234567z", "invalid-reference");
    let (valid, short) = (valid(), format!("codex/{UUID}"));
    for bad in [
        "",
        " ",
        "asb:012/abcdefgh",
        "asb:01234/abcdefgh",
        "asb:0123/abcdefg",
        "asb:0123/abcdefghi",
        "asb:012A/abcdefgh",
        "asb:ABCD/abcdefgh",
        "asb:0123/ABCDEFGH",
        "asb:0123/abcdefg0",
        "asb:0123/abcdefg1",
        "asb:0123/abcdefg8",
        "asb:0123/abcdefg9",
        "asb:012g/abcdefgh",
        "ASB:0123/abcdefgh",
        " asb:0123/abcdefgh",
        "asb:0123/abcdefgh ",
        "asb:0123/abcdefgh\n",
        "asb:0123/abcdefg\t",
        "asb:0123/abcdefgh/extra",
        &valid,
        &short,
    ] {
        assert_eq!(parse_compact_reference(bad), Err(ReferenceError::Invalid), "{bad:?}");
    }
    // The bad full references of the baseline have no `Reference`, so they have no compact form.
    for bad in ["", "asb:1/x", &valid.replace("asb:1/", "asb:2/"), "asb:0123/abcdefgh", &short] {
        assert!(parse_reference(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_full_form_has_a_384_byte_limit() {
    // The longest text that the grammar allows is shorter than the limit; the limit refuses longer input before the parse.
    let longest = format!("asb:1/{MACHINE}/{}/{SCOPE}/claude-remote:session_{}", "s".repeat(80), "a".repeat(128));
    assert!(longest.len() < MAX_REFERENCE_BYTES);
    assert_eq!(parse_reference(&longest).unwrap().app_id().len(), 136);
    let padded = |bytes: usize| format!("asb:1/{MACHINE}/s/{SCOPE}/opencode:{}", "a".repeat(bytes - 67));
    assert_eq!(padded(MAX_REFERENCE_BYTES).len(), MAX_REFERENCE_BYTES);
    rejects(&padded(MAX_REFERENCE_BYTES), "invalid-reference");
    rejects(&padded(MAX_REFERENCE_BYTES + 1), "invalid-reference");
    rejects(&format!("{}{}", valid(), "a".repeat(MAX_REFERENCE_BYTES)), "invalid-reference");
    assert_eq!(MAX_REFERENCE_BYTES, 384);
}

#[test]
fn the_row_type_comes_from_the_checked_provider_surface_cache_flag_and_id_form() {
    let kind = |provider: &str, external_id: &str, surface: &str, remote_cache: bool| {
        reference_type(&row(json!({
            "provider": provider, "externalId": external_id, "surface": surface, "remoteCache": remote_cache,
        })))
    };
    let local = &format!("local_{UUID}");
    assert_eq!(kind("codex", UUID, "app", false), Some(Codex));
    assert_eq!(kind("codex", UUID, "cli", false), Some(Codex));
    assert_eq!(kind(SOURCE, local, "app", false), Some(ClaudeLocal));
    assert_eq!(kind(SOURCE, UUID, "cli", false), Some(ClaudeCli));
    assert_eq!(kind(SOURCE, "session_Tok", "app", true), Some(ClaudeRemote));
    assert_eq!(kind("opencode", "ses_1", "app", false), Some(OpenCode));
    assert_eq!(kind("antigravity", UUID, "cli", false), Some(Agy));
    // Two more types than the baseline test has.
    assert_eq!(kind("pi", "a_b-1", "cli", false), Some(Pi));
    assert_eq!(kind("mcode", &format!("mvs_{SCOPE}"), "cli", false), Some(Mcode));
    for (provider, external_id, surface, remote_cache) in [
        ("codex", "x", "app", false),
        ("antigravity", "not-a-uuid", "cli", false),
        (SOURCE, UUID, "app", false),
        (SOURCE, local, "cli", false),
        (SOURCE, "session_Tok", "app", false),
        (SOURCE, local, "app", true),
        (SOURCE, local, "other", false),
        ("other", UUID, "app", false),
        ("opencode", "a b", "app", false),
    ] {
        assert_eq!(kind(provider, external_id, surface, remote_cache), None, "{provider} {external_id}");
    }
    assert_eq!(reference_type(&row(json!({ "provider": "codex", "surface": "app" }))), None);
    assert_eq!(reference_type(&Row::default()), None);
}

#[test]
fn a_row_reference_gives_the_full_text_or_one_reason() {
    let codex = json!({ "provider": "codex", "surface": "app", "externalId": UUID });
    let reference = |fields: &Value, machine_id: &str, source_id: &str, scope_tag: &str, no_scope| {
        row_reference(&row(fields.clone()), machine_id, source_id, scope_tag, no_scope)
            .map(|reference| reference.to_string())
    };
    let unknown = "unknown-source";
    assert_eq!(
        reference(&codex, MACHINE, "codex", SCOPE, unknown),
        Ok(format!("asb:1/{MACHINE}/codex/{SCOPE}/codex:{UUID}"))
    );
    assert_eq!(reference(&codex, "", SOURCE, SCOPE, unknown), Err("no-machine-identity"));
    assert_eq!(reference(&codex, MACHINE, "", SCOPE, unknown), Err("unknown-source"));
    assert_eq!(reference(&codex, MACHINE, SOURCE, "", "old-peer"), Err("old-peer"));
    let bad_id = json!({ "provider": "codex", "surface": "app", "externalId": "x" });
    assert_eq!(reference(&bad_id, MACHINE, SOURCE, SCOPE, unknown), Err("invalid-app-id"));
    let agy = json!({ "provider": "antigravity", "surface": "cli", "externalId": UUID });
    assert_eq!(
        reference(&agy, MACHINE, "antigravity", SCOPE, unknown),
        Ok(format!("asb:1/{MACHINE}/antigravity/{SCOPE}/agy:{UUID}"))
    );
    let bad_agy = json!({ "provider": "antigravity", "surface": "cli", "externalId": "bad-id" });
    assert_eq!(reference(&bad_agy, MACHINE, "antigravity", SCOPE, unknown), Err("invalid-app-id"));
    let other = json!({ "provider": "other", "surface": "app", "externalId": UUID });
    assert_eq!(reference(&other, MACHINE, SOURCE, SCOPE, unknown), Err("unsupported-type"));
}

#[test]
fn the_short_reference_is_the_text_that_the_board_copies_only_when_it_is_one_safe_line() {
    let local = format!("local_{UUID}");
    let codex = |source_name: &str| json!({ "provider": "codex", "externalId": UUID, "sourceName": source_name });
    for (mut fields, wanted) in [
        (
            json!({ "provider": SOURCE, "externalId": local, "sourceName": "claude-personal" }),
            format!("claude-personal/{local}"),
        ),
        (json!({ "provider": SOURCE, "externalId": local }), format!("{SOURCE}/{local}")),
        (json!({ "provider": "codex", "surface": "cli", "externalId": MIXED }), format!("codex/{MIXED}")),
        (json!({ "provider": "opencode", "externalId": "ses_1" }), "opencode/ses_1".into()),
        (json!({ "provider": "antigravity", "surface": "cli", "externalId": UUID }), format!("antigravity/{UUID}")),
        (
            json!({ "provider": "antigravity", "surface": "cli", "externalId": UUID, "sourceName": "antigravity-cli" }),
            format!("antigravity-cli/{UUID}"),
        ),
        (json!({ "provider": SOURCE, "remoteCache": true, "externalId": "cse_Tok" }), format!("{SOURCE}/cse_Tok")),
    ] {
        fields.as_object_mut().unwrap().entry("surface").or_insert("app".into());
        assert_eq!(short_reference(&row(fields)), Some(wanted));
    }
    for mut fields in [
        json!({ "provider": "codex", "externalId": format!("{UUID}\n") }),
        json!({ "provider": "codex", "externalId": "not-an-id" }),
        json!({ "provider": "other", "externalId": UUID }),
        codex("a\u{7}b"),
        codex("a\nb"),
        codex("a b"),
        codex(&"x".repeat(400)),
        codex("caf\u{e9}"),
    ] {
        fields["surface"] = "app".into();
        assert_eq!(short_reference(&row(fields.clone())), None, "{fields}");
    }
    // Full text is never read as the short form.
    rejects(&format!("claude-personal/{local}"), "invalid-reference");
    rejects(&format!("{}x", valid()), "invalid-reference");
}

#[test]
fn the_short_form_parser_accepts_only_host_app_id_and_never_reads_full_text_as_short() {
    let host = format!("a{}", "b".repeat(79));
    for (host, app_id) in [
        ("claude-personal", &*format!("local_{UUID}")),
        ("codex", MIXED),
        (SOURCE, "cse_abc-1"),
        ("opencode", "ses_x"),
        (&host, "x"),
    ] {
        assert_eq!(parse_short_reference(&format!("{host}/{app_id}")), Ok((host, app_id)));
    }
    for text in [
        valid(),
        format!("asb:/{UUID}"),
        "asb:x/y".into(),
        String::new(),
        format!("/{UUID}"),
        "codex/".into(),
        format!("codex/{UUID}/x"),
        format!("codex//{UUID}"),
        format!("Codex/{UUID}"),
        format!("-codex/{UUID}"),
        format!("{host}b/x"),
        format!("co dex/{UUID}"),
        format!("codex/{UUID} "),
        format!("codex/{UUID}\n"),
        format!("codex\\{UUID}"),
        format!("codex/{UUID}?x"),
        format!("codex/{UUID}#x"),
        "codex/%2e%2e".into(),
        "codex/..".into(),
        format!("codex/{}", "x".repeat(129)),
        "codex/caf\u{e9}".into(),
        format!("codex/{}", "x".repeat(MAX_REFERENCE_BYTES)),
    ] {
        assert_eq!(parse_short_reference(&text), Err(ReferenceError::Invalid), "{text:?}");
    }
}

#[test]
fn the_scope_input_is_unambiguous_and_uses_the_effective_claude_default() {
    let home = "/home/u";
    let scope_input = |provider: &str, data_dir: &str, projects_dir: &str, home: &str| {
        asb_core::references::scope_input(provider, &data_dir.into(), &projects_dir.into(), home)
    };
    let inputs = [
        (SOURCE, "/a", "/b/c"),
        (SOURCE, "/a/b", "/c"),
        (SOURCE, "/a,b", "/c"),
        (SOURCE, "/a", "b,/c"),
        (SOURCE, "/a\"", "/b"),
        (SOURCE, "/a", "\"/b"),
        ("codex", "/a", ""),
        ("opencode", "/a", ""),
        (SOURCE, "/a", "/b"),
    ];
    let texts = inputs.map(|(provider, data_dir, projects_dir)| scope_input(provider, data_dir, projects_dir, home));
    assert_eq!(texts.iter().collect::<HashSet<_>>().len(), inputs.len());
    for ((provider, data_dir, projects_dir), text) in inputs.iter().zip(&texts) {
        let wanted = json!(["asb-session-reference-scope", 1, provider, data_dir, projects_dir]);
        assert_eq!(js::parse(text).unwrap(), wanted);
    }
    let default = asb_core::path::join(&[home, ".claude", "projects"]);
    assert_eq!(scope_input(SOURCE, "/a", "", home), scope_input(SOURCE, "/a", &default, home));
    assert_eq!(scope_input("codex", "/a", "/x", home), scope_input("codex", "/a", "", home));
}
