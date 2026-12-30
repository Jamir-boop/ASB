//! Ported pure tests from `bridge/test/relay.test.ts` and `bridge/test/claude-input.test.ts`.

use asb_bridge::claude_input::{
    PtyMasterInfo, claude_input_line, in_foreground, is_claude_target, is_stream_json, parse_ss_peer_inode,
    pty_master_info,
};
use asb_bridge::peer::Peer;
use asb_bridge::relay::plan::{
    Home, RemoteAgent, RemoteClaude, RemotePeer, ReverseNeed, phone_name, proxy_name, proxy_plan,
};
use asb_bridge::relay::receipts::{
    ExactEntry, ForwardError, ForwardOutcome, StatusFrameData, agy_phone_drop, forward_outcome, receipt_parts,
};
use asb_core::js::{Lossless, Units};
use asb_core::process::random_uuid;
use indexmap::IndexMap;
use serde_json::{Value, json};

fn agent_str(agent: RemoteAgent) -> &'static str {
    match agent {
        RemoteAgent::Claude => "claude",
        RemoteAgent::Codex => "codex",
        RemoteAgent::Phone => "phone",
    }
}

fn make_peer(
    pid: u32,
    proc_start: Option<String>,
    messaging_socket_path: String,
    entrypoint: Option<String>,
    session_id: String,
) -> Peer {
    Peer {
        pid,
        session_id,
        messaging_socket_path,
        name: Units::from("writer"),
        cwd: Units::from(""),
        status: Units::from("idle"),
        proc_start,
        entrypoint,
        started_at: None,
        peer_features: Vec::new(),
        bridge_session_id: None,
        opencode_session_id: None,
        agy_conversation_id: None,
        host_session_id: None,
    }
}

fn make_remote(agent: RemoteAgent, remote_control: bool, session_id: String) -> RemotePeer {
    RemotePeer {
        machine_id: "b".repeat(16),
        machine_name: Units::from("beta"),
        online: true,
        session_id,
        name: Units::from(format!("{}-task", agent_str(agent)).as_str()),
        agent,
        status: Units::from("idle"),
        remote_control,
    }
}

fn make_home(path: &str, remote_claude: RemoteClaude, has_remote_control: bool) -> Home {
    Home { path: path.to_owned(), remote_claude, has_remote_control }
}

// --- Ported pure tests from bridge/test/relay.test.ts ---

#[test]
fn the_proxy_plan_follows_the_plan_9_6_matrix() {
    let codex = make_remote(RemoteAgent::Codex, true, random_uuid());
    let claude = make_remote(RemoteAgent::Claude, false, random_uuid());
    let claude_rc = make_remote(RemoteAgent::Claude, true, random_uuid());
    let remote = vec![codex.clone(), claude.clone(), claude_rc.clone()];
    let homes = vec![
        make_home("/bridge", RemoteClaude::Bridge, true),
        make_home("/native", RemoteClaude::Native, true),
        make_home("/auto", RemoteClaude::Auto, false),
        make_home("/auto-rc", RemoteClaude::Auto, true),
    ];
    let plan = proxy_plan(&homes, &remote, &[], 1_000_000.0);
    assert_eq!(plan.get("/bridge"), Some(&vec![codex.clone(), claude.clone(), claude_rc.clone()]));
    assert_eq!(plan.get("/native"), Some(&vec![codex.clone()]));
    assert_eq!(plan.get("/auto"), Some(&vec![codex.clone(), claude.clone(), claude_rc]));
    assert_eq!(plan.get("/auto-rc"), Some(&vec![codex, claude]));
}

#[test]
fn reverse_needs_come_first_keep_a_row_30_minutes_while_listed_120s_while_not_and_max_256_rows() {
    let now = 10_000_000_000.0;
    let many: Vec<RemotePeer> = (0..260).map(|_| make_remote(RemoteAgent::Codex, false, random_uuid())).collect();
    let needed = make_remote(RemoteAgent::Claude, true, random_uuid());
    let unlisted = make_remote(RemoteAgent::Claude, false, random_uuid());
    let need = |peer: RemotePeer, age_ms: f64, path: &str| ReverseNeed {
        home: path.to_owned(),
        machine_id: peer.machine_id.clone(),
        session_id: peer.session_id.clone(),
        at_ms: now - age_ms,
        peer,
        agy_phone_until: None,
    };
    let mut old_needed = needed.clone();
    old_needed.status = Units::from("old");
    let mut all_remote = many.clone();
    all_remote.push(needed.clone());
    let plan = proxy_plan(
        &[make_home("/native", RemoteClaude::Native, true)],
        &all_remote,
        &[
            need(old_needed, 60_000.0, "/native"),
            need(unlisted.clone(), 0.0, "/native"),
            need(many[259].clone(), 0.0, "/other"),
        ],
        now,
    );
    let mut expected = vec![needed.clone(), unlisted.clone()];
    expected.extend_from_slice(&many[..254]);
    assert_eq!(plan.get("/native"), Some(&expected));

    let at = |peer: &RemotePeer, age_ms: f64, listed: bool| {
        let r = if listed { vec![peer.clone()] } else { Vec::new() };
        proxy_plan(
            &[make_home("/native", RemoteClaude::Native, true)],
            &r,
            &[need(peer.clone(), age_ms, "/native")],
            now,
        )
        .get("/native")
        .cloned()
        .unwrap()
    };
    assert_eq!(at(&needed, 29.0 * 60_000.0, true), vec![needed.clone()]);
    assert_eq!(at(&needed, 30.0 * 60_000.0, true), Vec::<RemotePeer>::new());
    assert_eq!(at(&unlisted, 119_000.0, false), vec![unlisted.clone()]);
    assert_eq!(at(&unlisted, 120_000.0, false), Vec::<RemotePeer>::new());
}

#[test]
fn proxy_names_carry_the_machine_use_safe_characters_stay_at_64_characters_and_stay_unique() {
    assert_eq!(proxy_name("Beta", "Fix the Bug!", []), "beta-fix-the-bug");
    assert_eq!(proxy_name("beta", "--a__b..c--", []), "beta-a__b-c");
    assert_eq!(proxy_name("beta", &"x".repeat(100), []).len(), 64);
    assert_eq!(proxy_name("beta", "task", ["beta-task"]), "beta-task-2");
    assert_eq!(proxy_name("beta", "task", ["beta-task", "beta-task-2"]), "beta-task-3");
    let taken = format!("beta-{}", "y".repeat(59));
    let long = proxy_name("beta", &"y".repeat(100), [taken.as_str()]);
    assert_eq!(long, format!("beta-{}-2", "y".repeat(57)));
    assert_eq!(long.len(), 64);
}

#[test]
fn a_phone_reverse_row_is_named_user_then_user_2_with_no_machine_prefix() {
    assert_eq!(proxy_name("user", "2", []), "peer-user-2");
    assert_eq!(phone_name([], "user"), "user");
    assert_eq!(phone_name(["user"], "user"), "user-2");
    assert_eq!(phone_name(["user", "user-2"], "user"), "user-3");
    assert_eq!(phone_name(["phone", "beta-codex-task"], "user"), "user");

    let mut phone = make_remote(RemoteAgent::Phone, false, random_uuid());
    phone.machine_id = "a".repeat(16);
    phone.name = Units::from("user");
    let mut listed_claude = phone.clone();
    listed_claude.agent = RemoteAgent::Claude;
    let plan = proxy_plan(
        &[make_home("/native", RemoteClaude::Native, true)],
        &[listed_claude],
        &[ReverseNeed {
            home: "/native".into(),
            machine_id: phone.machine_id.clone(),
            session_id: phone.session_id.clone(),
            at_ms: 1_000.0,
            peer: phone.clone(),
            agy_phone_until: None,
        }],
        1_000.0,
    );
    assert_eq!(plan.get("/native"), Some(&vec![phone]));
}

#[test]
fn forward_outcome_pure_cases() {
    for (reason, expected) in [
        ("machine-offline", ForwardOutcome::MachineOffline),
        ("too-large", ForwardOutcome::TooLarge),
        ("rate-limited", ForwardOutcome::RateLimited),
        ("refused", ForwardOutcome::Refused),
    ] {
        let reply = Lossless::from(json!({ "ok": false, "reason": reason }));
        assert_eq!(forward_outcome(Ok(&reply)), expected);
    }
    let ok = Lossless::from(json!({ "ok": true, "outcome": "socket-written" }));
    assert_eq!(forward_outcome(Ok(&ok)), ForwardOutcome::Sent);
    for reply in [
        json!({ "ok": false, "reason": "unknown" }),
        json!({ "ok": false, "reason": "target-unavailable" }),
        json!({ "ok": true }),
        Value::Null,
    ] {
        assert_eq!(forward_outcome(Ok(&Lossless::from(reply))), ForwardOutcome::Unknown);
    }
    assert_eq!(forward_outcome(Err(ForwardError::ConnectionRefused)), ForwardOutcome::MachineOffline);
    assert_eq!(forward_outcome(Err(ForwardError::HttpStatus(403))), ForwardOutcome::MachineOffline);
    assert_eq!(forward_outcome(Err(ForwardError::HttpStatus(500))), ForwardOutcome::Unknown);
    assert_eq!(forward_outcome(Err(ForwardError::Other)), ForwardOutcome::Unknown);
}

#[test]
fn receipt_parts_sends_valid_exact_ids_to_one_sending_machine_keeps_legacy_ids_and_never_leaks_exact() {
    let now = 10_000_000_000.0;
    let b = "b".repeat(16);
    let c = "c".repeat(16);
    let writer = make_peer(50, Some("500".into()), "/synthetic/50.sock".into(), None, String::new());
    let mk_entry = |mid: &str| ExactEntry {
        row_key: "row".into(),
        machine_id: mid.to_owned(),
        pid: 50,
        proc_start: "500".into(),
        messaging_socket_path: "/synthetic/50.sock".into(),
        at_ms: now - 1000.0,
        agy_phone_session: None,
    };
    let (x, y, z, l1, l2) = (random_uuid(), random_uuid(), random_uuid(), random_uuid(), random_uuid());
    let mut exact = IndexMap::new();
    exact.insert(x.clone(), mk_entry(&b));
    exact.insert(y.clone(), mk_entry(&b));
    exact.insert(z.clone(), mk_entry(&c));

    let mk_frame = |orig: &str, status: &str| StatusFrameData {
        action: "peer_message_status".into(),
        orig_msg_id: orig.to_owned(),
        status: status.to_owned(),
        status_detail: None,
        reason: None,
        drop_reason: None,
        dropped_msg_ids: None,
    };

    // Valid exact receipt with cuts.
    let mut f = mk_frame(&x, "expired");
    f.status_detail = Some(Units::from(format!("refused{}", "x".repeat(63)).as_str()));
    f.reason = Some(Units::from("r".repeat(1200).as_str()));
    let r = receipt_parts(&f, "row", &writer, &exact, now);
    assert_eq!(r.legacy, None);
    let ex = r.exact.unwrap();
    assert_eq!(ex.machine_id, b);
    assert_eq!(
        ex.control.to_value(),
        json!({
            "action": "peer_message_status",
            "orig_msg_id": x,
            "status": "expired",
            "status_detail": format!("refused{}", "x".repeat(57)),
            "reason": "r".repeat(1000)
        })
    );

    // Legacy receipt.
    let r = receipt_parts(&mk_frame(&l1, "delivered"), "row", &writer, &exact, now);
    assert_eq!(r.exact, None);
    assert_eq!(
        r.legacy.unwrap().to_value(),
        json!({ "action": "peer_message_status", "orig_msg_id": l1, "status": "delivered" })
    );

    // Invalid row / writer / expired exact ID -> empty (never legacy).
    assert_eq!(receipt_parts(&mk_frame(&x, "delivered"), "other-row", &writer, &exact, now), Default::default());
    assert_eq!(
        receipt_parts(&mk_frame(&x, "delivered"), "row", &Peer { pid: 51, ..writer.clone() }, &exact, now),
        Default::default()
    );
    assert_eq!(
        receipt_parts(&mk_frame(&x, "delivered"), "row", &writer, &exact, now - 1000.0 + 30.0 * 60_000.0),
        Default::default()
    );
    assert!(
        receipt_parts(&mk_frame(&x, "delivered"), "row", &writer, &exact, now - 1001.0 + 30.0 * 60_000.0)
            .exact
            .is_some()
    );

    // Mixed dropped frame.
    let mut f = mk_frame(&x, "dropped");
    f.drop_reason = Some(Units::from("queue-full"));
    f.dropped_msg_ids = Some(vec![x.clone(), l1.clone(), y.clone(), z.clone(), l2.clone()]);
    let r = receipt_parts(&f, "row", &writer, &exact, now);
    assert_eq!(
        r.exact.unwrap().control.to_value(),
        json!({ "action": "peer_message_status", "orig_msg_id": x, "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": [x, y] })
    );
    assert_eq!(
        r.legacy.unwrap().to_value(),
        json!({ "action": "peer_message_status", "orig_msg_id": l1, "status": "dropped", "drop_reason": "queue-full", "dropped_msg_ids": [l1, l2] })
    );
}

#[test]
fn only_the_matched_agy_phone_drop_and_its_reverse_row_survive_through_the_mailbox_deadline() {
    let orig = random_uuid();
    let machine_id = "a".repeat(16);
    let session_id = random_uuid();
    let row_key = "phone-row";
    let at_ms = 1000.0;
    let now = at_ms + 60.0 * 60_000.0;
    let entry = ExactEntry {
        row_key: row_key.into(),
        machine_id: machine_id.clone(),
        pid: 1,
        proc_start: "first".into(),
        messaging_socket_path: "/first.sock".into(),
        at_ms,
        agy_phone_session: Some(session_id.clone()),
    };
    let writer =
        make_peer(1, Some("first".into()), "/first.sock".into(), Some("agy-asb-bridge".into()), session_id.clone());
    let frame = StatusFrameData {
        action: "peer_message_status".into(),
        orig_msg_id: orig.clone(),
        status: "dropped".into(),
        status_detail: None,
        reason: None,
        drop_reason: Some(Units::from("receiver-closed")),
        dropped_msg_ids: Some(vec![orig.clone(), random_uuid()]),
    };
    let mut exact = IndexMap::new();
    exact.insert(orig.clone(), entry);

    let got = agy_phone_drop(&frame, row_key, &writer, &exact, now).unwrap();
    assert_eq!(got.machine_id, machine_id);
    assert_eq!(
        got.control.to_value(),
        json!({ "action": "peer_message_status", "orig_msg_id": orig, "status": "dropped", "drop_reason": "receiver-closed" })
    );
    assert!(agy_phone_drop(&frame, "different-phone-row", &writer, &exact, now).is_none());
    assert!(
        agy_phone_drop(&frame, row_key, &Peer { entrypoint: Some("cli".into()), ..writer.clone() }, &exact, now)
            .is_none()
    );
    assert!(agy_phone_drop(&frame, row_key, &writer, &exact, now + 120_000.0).is_none());

    let mut peer = make_remote(RemoteAgent::Phone, false, random_uuid());
    peer.machine_id = machine_id.clone();
    peer.name = Units::from("user");
    let need = ReverseNeed {
        home: "/test".into(),
        machine_id,
        session_id: peer.session_id.clone(),
        at_ms,
        peer: peer.clone(),
        agy_phone_until: None,
    };
    let homes = [make_home("/test", RemoteClaude::Auto, false)];
    assert_eq!(proxy_plan(&homes, &[], std::slice::from_ref(&need), now).get("/test"), Some(&Vec::new()));
    assert_eq!(
        proxy_plan(&homes, &[], &[ReverseNeed { agy_phone_until: Some(now + 120_000.0), ..need.clone() }], now)
            .get("/test"),
        Some(&vec![peer])
    );
    assert_eq!(
        proxy_plan(&homes, &[], &[ReverseNeed { agy_phone_until: Some(now), ..need }], now).get("/test"),
        Some(&Vec::new())
    );
}

// --- Ported pure tests from bridge/test/claude-input.test.ts ---

#[test]
fn is_claude_target_distinguishes_claude_targets_from_bridge_hosts_and_relay() {
    assert!(is_claude_target(None));
    assert!(is_claude_target(Some("cli")));
    assert!(is_claude_target(Some("claude-desktop")));
    assert!(!is_claude_target(Some("codex-asb-bridge")));
    assert!(!is_claude_target(Some("opencode-asb-bridge")));
    assert!(!is_claude_target(Some("agy-asb-bridge")));
    assert!(!is_claude_target(Some("asb-relay")));
}

#[test]
fn claude_input_line_builds_the_exact_stream_json_user_turn_line() {
    let line = claude_input_line(&Units::from("hello\nworld"));
    assert!(line.ends_with('\n'));
    let parsed: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        parsed,
        json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": "hello\nworld" }] },
            "parent_tool_use_id": null,
            "session_id": "",
            "origin": { "kind": "human" }
        })
    );
}

#[test]
fn is_stream_json_and_parse_ss_peer_inode_parse_linux_process_and_socket_lines() {
    let v = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert!(is_stream_json(&v(&["claude", "--input-format", "stream-json"])));
    assert!(!is_stream_json(&v(&["claude", "--output-format", "stream-json"])));
    assert!(!is_stream_json(&v(&["claude", "--input-format"])));
    let ss = concat!(
        "u_str ESTAB 0 0 * 12345 * 67890 users:((\"claude\",pid=10,fd=0))\n",
        "u_str ESTAB 0 0 * 67890 * 12345 users:((\"parent\",pid=9,fd=4))"
    );
    assert_eq!(parse_ss_peer_inode(ss, "12345"), Some("67890".into()));
    assert_eq!(parse_ss_peer_inode(ss, "99999"), None);
}

#[test]
fn pty_master_info_and_in_foreground_read_the_fdinfo_and_stat_lines() {
    let nb = 0o4000u64;
    assert_eq!(
        pty_master_info("pos:\t0\nflags:\t02004002\nmnt_id:\t24\nino:\t93\ntty-index:\t12\n", nb),
        Some(PtyMasterInfo { index: "12".into(), non_blocking: true })
    );
    assert_eq!(
        pty_master_info("pos:\t0\nflags:\t02100002\nmnt_id:\t24\nino:\t93\ntty-index:\t0\n", nb),
        Some(PtyMasterInfo { index: "0".into(), non_blocking: false })
    );
    assert_eq!(pty_master_info("pos:\t0\nflags:\t02004002\nmnt_id:\t24\n", nb), None);
    assert!(in_foreground("4242 (claude) S 4000 4242 4000 34821 4242 4194304 0"));
    assert!(in_foreground("4242 (a b) c) S 4000 4242 4000 34821 4242 4194304 0"));
    assert!(!in_foreground("4242 (claude) T 4000 4242 4000 34821 4000 4194304 0"));
    assert!(!in_foreground("4242 (claude) S 4000 4242 4242 0 -1 4194304 0"));
    assert!(!in_foreground("TERM=xterm-256color\0"));
}
