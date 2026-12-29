//! The rules of `group.json`, the invites, and the join links: the first tests of `test/machine-group.test.mjs`, and the comparison with
//! `fixtures/machine-group.json`, which `fixtures/make-machine-group.mjs` made with the baseline.

use std::fs;
use std::sync::LazyLock;

use asb_core::js::{self, Lossless};
use asb_core::machine_group::*;
use asb_core::names::{suggest_name, valid_name};
use asb_core::platform::Platform;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{at, env};

static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/machine-group.json");
    let file = std::env::var("ASB_MACHINE_GROUP").unwrap_or_else(|_| default.into());
    js::parse(&fs::read_to_string(file).unwrap()).unwrap()
});

/// Compares each case of a table, and fails with the first different ones.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(String, String)>) {
    let cases = VALUES[table].as_array().unwrap();
    assert!(cases.len() >= 60, "{table}");
    let failures: Vec<String> = cases
        .iter()
        .flat_map(|case| {
            let case = case.as_array().unwrap();
            let differs = check(case).into_iter().filter(|(got, wanted)| got != wanted);
            differs.map(|(got, wanted)| format!("{}\n  got    {got}\n  wanted {wanted}", case[0]))
        })
        .collect();
    let count = failures.len();
    assert!(failures.is_empty(), "{table}: {count} of {}\n{}", cases.len(), failures[..count.min(5)].join("\n"));
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn parse(text: &Value) -> Lossless {
    js::parse_lossless(str(text)).unwrap()
}

fn any_address(_: &str, _: &str) -> bool {
    true
}

fn rule(is_any: &Value) -> AddressOk {
    if is_any == true { any_address } else { valid_peer_address }
}

fn id(letter: &str) -> String {
    letter.repeat(16)
}

/// `base` with the fields of `extra`.
fn with(mut base: Value, extra: Value) -> Value {
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

fn member(letter: &str, name: &str) -> Value {
    json!({ "machineId": id(letter), "name": name, "certFingerprint": letter.repeat(64), "addresses": [{ "kind": "lan", "address": "192.168.1.10" }],
        "port": 4630, "addedBy": id(letter), "addedAtMs": 10 })
}

fn phone(id_text: &str) -> Value {
    json!({ "deviceId": id_text, "name": "Phone", "tokenHash": "f".repeat(64), "addedBy": id("a"), "addedAtMs": 10 })
}

fn group(extra: Value) -> Value {
    let own = json!({ "machineId": id("a"), "name": "debian" });
    let base = json!({ "schema": 1, "groupId": "0123456789abcdef", "self": own, "members": [member("a", "debian")], "removed": [], "phones": [],
        "removedPhones": [] });
    with(base, extra)
}

fn without_self(mut group: Value) -> Value {
    group.as_object_mut().unwrap().shift_remove("self");
    group
}

fn read(value: &Value, with_self: bool) -> Option<Group> {
    Group::read(&value.clone().into(), with_self, valid_peer_address).unwrap()
}

fn is_valid(value: &Value) -> bool {
    read(value, true).is_some()
}

fn member_names(group: &Group) -> Vec<&str> {
    group.members.iter().map(|member| &*member.name).collect()
}

#[test]
fn machine_names_follow_the_plan_rule_and_suggestions_add_2_3_while_a_name_is_taken() {
    assert!(["debian", "homeLP", "a.b_c-d", &"x".repeat(32)].into_iter().all(valid_name));
    assert!(!["", "-debian", ".x", &"x".repeat(33), "my pc", "pc\n"].into_iter().any(valid_name));
    assert_eq!(suggest_name("my host.local!", []), "myhost.local");
    assert_eq!(suggest_name("..Debian", ["debian"]), "Debian-2");
    assert_eq!(suggest_name("debian", ["DEBIAN", "debian-2"]), "debian-3");
    assert_eq!(suggest_name("***", []), "machine");
    assert_eq!(suggest_name(&"x".repeat(40), [&*"x".repeat(32)]), format!("{}-2", "x".repeat(30)));
}

#[test]
fn group_validation_is_strict_about_keys_ids_names_addresses_and_self() {
    let of_members = |members: Value| group(json!({ "members": members }));
    let own = |extra: Value| of_members(json!([with(member("a", "debian"), extra)]));
    assert!(is_valid(&group(json!({}))));
    assert!(read(&without_self(group(json!({}))), false).is_some());
    assert!(!is_valid(&without_self(group(json!({})))));
    for bad in [
        group(json!({ "extra": 1 })),
        group(json!({ "schema": 2 })),
        group(json!({ "groupId": "ABCDEF0123456789" })),
        group(json!({ "self": { "machineId": id("b"), "name": "debian" } })),
        own(json!({ "machineId": id("b") })),
        of_members(json!([member("a", "debian"), member("b", "Debian")])),
        own(json!({ "extra": true })),
        own(json!({ "port": 80 })),
        group(json!({ "phones": [with(phone("0123456789ab"), json!({ "name": "Bad\u{7}" }))] })),
        group(json!({ "phones": [phone("0123456789ab"), phone("0123456789ab")] })),
    ] {
        assert!(!is_valid(&bad), "{bad}");
    }
    let many: Vec<Value> = (0..9).map(|index| json!({ "kind": "lan", "address": format!("10.0.0.{index}") })).collect();
    for addresses in [
        json!([]),
        json!([{ "kind": "lan", "address": "8.8.8.8" }]),
        json!([{ "kind": "lan", "address": "100.64.0.1" }]),
        json!([{ "kind": "wifi", "address": "10.0.0.1" }]),
        json!([{ "kind": "lan", "address": "10.0.0.1" }, { "kind": "zerotier", "address": "10.0.0.1" }]),
        json!(many),
    ] {
        assert!(!is_valid(&own(json!({ "addresses": addresses }))), "{addresses}");
    }
    assert!(is_valid(&own(json!({ "addresses": [{ "kind": "tailscale", "address": "100.64.0.1" }] }))));
    // Names must be unique only among active members.
    let removed =
        json!([{ "machineId": id("b"), "certFingerprint": "b".repeat(64), "removedBy": id("a"), "removedAtMs": 20 }]);
    let two = [member("a", "debian"), member("b", "debian")];
    assert!(is_valid(&group(json!({ "members": two, "removed": removed }))));
    assert!(Group::read(&group(json!({})).into(), true, |_, _| false).unwrap().is_none());
}

#[test]
fn the_merge_is_a_union_where_the_older_entry_wins_and_tombstones_win_and_stay() {
    let home_lp = |name: &str, by: &str| with(member("b", name), json!({ "addedAtMs": 30, "addedBy": id(by) }));
    let named = |name: &str, at_ms: i64| with(phone("0123456789ab"), json!({ "name": name, "addedAtMs": at_ms }));
    let local = json!({ "members": [member("a", "debian"), home_lp("homeLP", "c")], "phones": [named("Old", 20)] });
    let local = read(&group(local), true).unwrap();
    let remote = without_self(group(json!({
        "members": [member("a", "debian"), home_lp("homeLP-new", "a"), member("c", "workLP")],
        "phones": [named("Older", 5), phone("ba9876543210")],
        "removed": [{ "machineId": id("c"), "certFingerprint": "c".repeat(64), "removedBy": id("b"), "removedAtMs": 40 }],
        "removedPhones": [{ "deviceId": "ba9876543210", "removedBy": id("b"), "removedAtMs": 40 }],
    })));
    let names =
        |group: &Group| -> Vec<String> { group.phones.iter().filter_map(|phone| text_of(phone.get("name"))).collect() };
    let merged = local.merge(&read(&remote, false).unwrap());
    assert_eq!(merged.own, local.own);
    assert_eq!(member_names(&merged), ["debian", "homeLP-new"]);
    assert_eq!(names(&merged), ["Older"]);
    assert_eq!([merged.removed.len(), merged.removed_phones.len()], [1, 1]);
    assert!(merged.is_valid(valid_peer_address).unwrap());
    // The tombstone also wins when the entry comes back from a member that has not seen it.
    let back = json!({ "members": [member("c", "workLP")], "phones": [phone("ba9876543210")] });
    let again = merged.merge(&read(&without_self(group(back)), false).unwrap());
    assert_eq!(member_names(&again), ["debian", "homeLP-new"]);
    assert_eq!([again.phones.len(), again.removed.len()], [1, 1]);
    assert_eq!(again.active_members().count(), 2);
    assert!(again.active_phones().all(|phone| is_text(phone, "deviceId", "0123456789ab")));
    // Another group changes nothing.
    let other = with(remote, json!({ "groupId": "f".repeat(16) }));
    assert_eq!(local.merge(&read(&other, false).unwrap()).to_json(), local.to_json());
}

#[test]
fn the_merge_keeps_the_newest_256_tombstones_and_32_members() {
    // The lists here are longer than a valid group has, so two valid groups give them.
    let removed = |range: std::ops::Range<i64>| -> Vec<Value> {
        let tombstone = |index| json!({ "machineId": format!("{index:016x}"), "certFingerprint": format!("{index:064x}"), "removedBy": id("a"), "removedAtMs": index });
        range.map(tombstone).collect()
    };
    let members = |range: std::ops::Range<i64>| -> Vec<Value> {
        let more = range.map(|index| {
            let machine_id = format!("{:016x}", 1000 + index);
            let fingerprint = format!("{machine_id}{}", "e".repeat(48));
            let own = json!({ "machineId": machine_id, "certFingerprint": fingerprint, "addedAtMs": 100 + index });
            with(member("a", &format!("m{index}")), own)
        });
        std::iter::once(member("a", "debian")).chain(more).collect()
    };
    let part = |removed: Vec<Value>, members: Vec<Value>| {
        read(&without_self(group(json!({ "removed": removed, "members": members }))), false).unwrap()
    };
    let merged = read(&group(json!({})), true).unwrap().merge(&part(removed(0..150), members(0..20)));
    let merged = merged.merge(&part(removed(150..300), members(20..40)));
    assert_eq!(merged.removed.len(), 256);
    assert_eq!(merged.removed[0].get("removedAtMs"), Some(&Lossless::Number(44.0)));
    assert_eq!(merged.members.len(), 32);
    assert_eq!(merged.members[0].name, "debian");
}

#[test]
fn group_json_saves_atomically_with_mode_0600_and_an_invalid_file_moves_to_group_json_bad() {
    let folder = TempDir::new().unwrap();
    let home = folder.path().to_str().unwrap();
    let file = at(home, "config/asb/group.json");
    if cfg!(unix) {
        let config = at(home, "config");
        assert_eq!(group_path(&env(&[("HOME", home), ("XDG_CONFIG_HOME", &config)]), Platform::Linux, home), file);
        assert_eq!(group_path(&env(&[("HOME", home)]), Platform::Linux, home), at(home, ".config/asb/group.json"));
    }
    let load = || load_group(&file, valid_peer_address).unwrap();
    let loaded = load();
    assert!(loaded.group.is_none() && loaded.warning.is_empty());
    save_group(&file, &group(json!({})).into()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(crate::support::names(at(home, "config/asb")), ["group.json"]);
    }
    let loaded = load();
    assert_eq!(js::stringify_lossless(&loaded.group.unwrap().to_json()), js::stringify(&group(json!({}))));
    assert_eq!(loaded.warning, "");
    fs::write(&file, group(json!({ "schema": 7 })).to_string()).unwrap();
    let loaded = load();
    assert!(loaded.group.is_none());
    assert_eq!(loaded.warning, "ASB moved an invalid group.json to group.json.bad.");
    assert_eq!(js::parse(&fs::read_to_string(format!("{file}.bad")).unwrap()).unwrap()["schema"], 7);
    assert!(!fs::exists(&file).unwrap());
}

#[test]
fn an_invite_code_is_valid_10_minutes_one_at_a_time_and_void_after_8_wrong_codes() {
    let mut invite = Invite::new(1000);
    let code = invite.code.clone();
    let is_code_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
    assert!(code.len() == 27 && code.bytes().all(is_code_byte));
    assert_eq!(invite.expires_at_ms, 1000 + INVITE_MS);
    assert!(invite.check(&code, 1000));
    assert!(!invite.check(&code, 1000 + INVITE_MS));
    for _ in 0..7 {
        assert!(!invite.check(&"x".repeat(27), 1000));
    }
    assert!(invite.check(&code, 1000));
    assert!(!invite.check("short", 1000));
    assert!(!invite.check(&code, 1000));
    assert_ne!(Invite::new(1000).code, Invite::new(1000).code);
}

#[test]
fn the_join_link_round_trips_and_rejects_other_keys_and_values() {
    let addresses =
        json!([{ "kind": "lan", "address": "192.168.1.10" }, { "kind": "tailscale", "address": "100.100.1.2" }]);
    let values = JoinLink {
        group_id: "0123456789abcdef".into(),
        addresses: addresses.into(),
        port: 4630,
        fingerprint: "a".repeat(64),
        code: Invite::new(0).code,
        name: "debian".into(),
    };
    let link = values.build();
    let (fingerprint, code) = (&values.fingerprint, &values.code);
    assert_eq!(
        link,
        format!(
            "asb://join?v=1&g=0123456789abcdef&a=lan%3A192.168.1.10%2Ctailscale%3A100.100.1.2&p=4630&f={fingerprint}&c={code}&n=debian"
        )
    );
    assert_eq!(JoinLink::parse(&link, valid_peer_address), Some(values));
    let replace = |key: &str, value: &str| {
        let parts = link.strip_prefix("asb://join?").unwrap().split('&');
        let parts: Vec<String> = parts
            .map(|part| if part.starts_with(&format!("{key}=")) { format!("{key}={value}") } else { part.into() })
            .collect();
        format!("asb://join?{}", parts.join("&"))
    };
    for bad in [
        link.replace("asb://join", "asb://pair"),
        format!("{link}&x=1"),
        link.replace("&n=debian", ""),
        format!("{link}&n=again"),
        replace("v", "2"),
        replace("g", "xyz"),
        replace("a", "lan%3A8.8.8.8"),
        replace("a", "wifi%3A10.0.0.1"),
        replace("p", "80"),
        replace("p", "04630"),
        replace("f", &"A".repeat(64)),
        replace("c", "short"),
        replace("n", "-bad"),
        replace("n", "%E0%A4%A"),
    ] {
        assert_eq!(JoinLink::parse(&bad, valid_peer_address), None, "{bad}");
    }
    let parsed = JoinLink::parse(&replace("a", "lan%3A127.0.0.2"), any_address).unwrap();
    assert_eq!(parsed.addresses, json!([{ "kind": "lan", "address": "127.0.0.2" }]).into());
}

fn json_of(group: &Group) -> String {
    js::stringify_lossless(&group.to_json())
}

#[test]
fn groups_are_valid_as_in_the_baseline() {
    each("validate", |case| {
        let got = match Group::read(&parse(&case[0]), case[1] == true, rule(&case[2])) {
            Ok(group) => json!(group.is_some()),
            Err(_) => "error: Cannot convert object to primitive value".into(),
        };
        vec![(got.to_string(), case[3].to_string())]
    });
}

#[test]
fn groups_merge_as_in_the_baseline() {
    each("merge", |case| {
        let texts: Vec<Lossless> = case[0].as_array().unwrap().iter().map(parse).collect();
        let read =
            |index: usize| Group::read(&texts[index], index == 0, valid_peer_address).unwrap().expect("a valid group");
        let groups = [read(0), read(1), read(2)];
        let all = |order: [usize; 3]| {
            let without_own = |index: usize| groups[index].without_self();
            json_of(&without_own(order[0]).merge(&without_own(order[1])).merge(&without_own(order[2])))
        };
        let first = all([0, 1, 2]);
        let merged = groups[0].merge(&groups[1]);
        let mut results = vec![(json_of(&merged.merge(&groups[2])), str(&case[1][0]).to_owned())];
        for (order, wanted) in
            [[0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]].into_iter().zip(&case[1].as_array().unwrap()[1..])
        {
            results.push((all(order), wanted.as_str().unwrap_or(&first).to_owned()));
        }
        let members: Vec<&str> = merged.active_members().map(|member| &*member.machine_id).collect();
        results.push((json!(members).to_string(), str(&case[2][0]).to_owned()));
        let phones = merged.active_phones().map(|phone| phone.get("deviceId").unwrap().clone()).collect();
        results.push((js::stringify_lossless(&Lossless::Array(phones)), str(&case[2][1]).to_owned()));
        results
    });
}

#[test]
fn join_links_are_the_ones_of_the_baseline() {
    let field = |value: &Lossless, name: &str| text_of(value.get(name)).unwrap();
    each("build", |case| {
        let values = parse(&case[0]);
        let link = JoinLink {
            group_id: field(&values, "groupId"),
            addresses: values.get("addresses").unwrap().clone(),
            port: port_of(values.get("port")).unwrap(),
            fingerprint: field(&values, "fingerprint"),
            code: field(&values, "code"),
            name: field(&values, "name"),
        };
        vec![(link.build(), str(&case[1]).to_owned())]
    });
    each("parse", |case| {
        let link = text_of(Some(&parse(&case[0]))).unwrap();
        let link = JoinLink::parse(&link, rule(&case[1])).map_or(Lossless::Null, |link| {
            object([
                ("groupId", text(&link.group_id)),
                ("addresses", link.addresses),
                ("port", Lossless::Number(link.port.into())),
                ("fingerprint", text(&link.fingerprint)),
                ("code", text(&link.code)),
                ("name", text(&link.name)),
            ])
        });
        vec![(js::stringify_lossless(&link), str(&case[2]).to_owned())]
    });
}

#[test]
fn suggested_names_are_the_ones_of_the_baseline() {
    each("suggest", |case| {
        let taken = case[1].as_array().unwrap().iter().map(str);
        vec![(suggest_name(str(&case[0]), taken), str(&case[2]).to_owned())]
    });
}

#[test]
fn the_files_load_and_save_as_in_the_baseline() {
    let folder = TempDir::new().unwrap();
    let file = at(&folder, "group.json");
    each("files", |case| {
        fs::write(&file, str(&case[0])).unwrap();
        let loaded = load_group(&file, valid_peer_address);
        let found = asb_core::folder::read_dir_sorted(&folder).unwrap().join(" ");
        let (warning, saved) = match loaded {
            Err(error) => (error.to_string(), String::new()),
            Ok(LoadedGroup { group: None, warning }) => (warning.to_owned(), String::new()),
            Ok(LoadedGroup { group: Some(group), warning }) => {
                save_group(&file, &group.to_json()).unwrap();
                (warning.to_owned(), fs::read_to_string(&file).unwrap())
            }
        };
        for name in asb_core::folder::read_dir_sorted(&folder).unwrap() {
            fs::remove_file(at(&folder, &name)).unwrap();
        }
        let wanted = |index: usize| str(&case[index]).to_owned();
        vec![(warning, wanted(1)), (found, wanted(2)), (saved, wanted(3))]
    });
    each("settings", |case| {
        fs::write(group_settings_path(&file), str(&case[0])).unwrap();
        let settings = GroupSettings::load(&file);
        vec![(js::stringify_lossless(&object(settings.entries())), str(&case[1]).to_owned())]
    });
    each("versions", |case| {
        fs::write(member_versions_path(&file), str(&case[0])).unwrap();
        let versions = load_member_versions(&file);
        let version = versions.iter().find(|(machine_id, _)| *machine_id == id("b"));
        // The baseline gives a member no version fields when the file has none.
        let version = version.map_or_else(|| "{}".into(), |(_, own)| js::stringify_lossless(&object(own.fields())));
        vec![(version, str(&case[1]).to_owned())]
    });
}
