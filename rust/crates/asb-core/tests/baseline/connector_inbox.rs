//! Port of `test/connector-inbox.test.mjs`. The lock clock is injected, so the busy case does not sleep.

use asb_core::connector::MAX_INBOX_TEXT;
use std::cell::Cell;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use asb_core::connector::{
    Field, INBOX_DROP_MS, LockWait, ack_inbox, connector_inbox_summary, connector_path, https_origin,
    queue_inbox_message, read_config, read_inbox, remove_inbox,
};
use asb_core::js::{self, Lossless, Units};
use asb_core::platform::{Env, Platform};
use asb_core::safe_file::set_file_time;

struct Clock(Cell<f64>);

impl Clock {
    fn at(&self, ms: f64) {
        self.0.set(ms);
    }

    fn get(&self) -> f64 {
        self.0.get()
    }

    fn tick(&self) {
        self.0.set(self.0.get() + 25.0);
    }
}

fn dir() -> std::path::PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("asb-inbox-{nanos}"));
    fs::create_dir_all(&path).unwrap();
    path
}

fn send(
    root: &std::path::Path,
    clock: &Clock,
    text: &str,
    from: Option<&str>,
    at: f64,
) -> Result<f64, asb_core::connector::InboxError> {
    clock.at(at);
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    queue_inbox_message(
        root,
        "work",
        from.map(Field::Text),
        Field::Text(text),
        at,
        LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 },
    )
}

#[test]
fn inbox_keeps_order_normalizes_fields_and_never_reuses_an_acknowledged_id() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    let wait = LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 };
    assert!(read_inbox(&root, "work", 1.0).unwrap().0.is_empty());
    assert_eq!(send(&root, &clock, " a\r\nb\rc ", None, 1.0).unwrap(), 1.0);
    send(&root, &clock, "two", Some(" my   session "), 2.0).unwrap();
    send(&root, &clock, "three", None, 3.0).unwrap();
    let (messages, _) = read_inbox(&root, "work", 4.0).unwrap();
    assert_eq!(messages[0].text.to_string_lossy(), "a\nb\nc");
    assert_eq!(messages[1].from.to_string_lossy(), "my session");
    assert_eq!(ack_inbox(&root, "work", 2.0, 4.0, wait).unwrap(), (2, 1));
    assert_eq!(read_inbox(&root, "work", 4.0).unwrap().0[0].id, 3.0);
    assert_eq!(send(&root, &clock, "four", None, 5.0).unwrap(), 4.0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn invalid_input_leaves_the_inbox_intact() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    let wait = LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 };
    send(&root, &clock, &"𐐀".repeat(MAX_INBOX_TEXT), None, 1.0).unwrap();
    let file = root.join("work.json");
    let before = fs::read(&file).unwrap();
    for text in ["", &"𐐀".repeat(MAX_INBOX_TEXT + 1), "a\0b", "a\u{2028}b", "a\u{200b}b"] {
        assert!(send(&root, &clock, text, None, 1.0).is_err());
    }
    assert!(queue_inbox_message(&root, "work", None, Field::NotString, 1.0, wait).is_err());
    assert!(queue_inbox_message(&root, "../work", None, Field::Text("hello"), 1.0, wait).is_err());
    assert!(remove_inbox(&root, "../work", wait).is_err());
    assert_eq!(fs::read(&file).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_broken_inbox_is_not_replaced() {
    let root = dir();
    let file = root.join("work.json");
    for raw in ["{", "{\"schema\":2}", "{\"schema\":1,\"nextId\":0,\"messages\":[]}"] {
        fs::write(&file, raw).unwrap();
        let error = read_inbox(&root, "work", 1.0).unwrap_err();
        assert_eq!(error.message, "The inbox file of \"work\" is not valid.");
        assert_eq!(fs::read_to_string(&file).unwrap(), raw);
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn reads_hide_expired_messages_and_only_writes_remove_them() {
    let root = dir();
    let clock = Clock(Cell::new(0.0));
    send(&root, &clock, "first", None, 0.0).unwrap();
    send(&root, &clock, "second", None, INBOX_DROP_MS).unwrap();
    let file = root.join("work.json");
    let before = fs::read(&file).unwrap();
    assert_eq!(read_inbox(&root, "work", INBOX_DROP_MS + 1.0).unwrap().0[0].id, 2.0);
    assert_eq!(fs::read(&file).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn only_stale_locks_can_be_removed() {
    let root = dir();
    let lock = root.join("work.lock");
    fs::create_dir(&lock).unwrap();
    let moment = js::now_ms();
    set_file_time(&lock, moment - 11_000).unwrap();
    let clock = Clock(Cell::new(moment as f64));
    send(&root, &clock, "hello", None, moment as f64).unwrap();
    fs::create_dir(&lock).unwrap();
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    let error = queue_inbox_message(
        &root,
        "work",
        None,
        Field::Text("busy"),
        clock.get(),
        LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 75.0 },
    )
    .unwrap_err();
    assert_eq!(error.message, "The inbox is busy. Try again.");
    assert!(clock.get() - moment as f64 >= 75.0);
    let _ = fs::remove_dir_all(&root);
}

/// Another sender can remove the same old lock first: then this one waits for one step.
#[test]
fn a_stale_lock_that_another_sender_removes_first_is_no_error() {
    let root = dir();
    let lock = root.join("work.lock");
    fs::create_dir(&lock).unwrap();
    let moment = js::now_ms();
    set_file_time(&lock, moment - 11_000).unwrap();
    let (times, steps) = (Cell::new(0), Cell::new(0));
    let now_ms = || {
        times.set(times.get() + 1);
        // The third time is the one for the age of the lock, after its time was read.
        if times.get() == 3 {
            fs::remove_dir(&lock).unwrap();
        }
        moment as f64
    };
    let sleep = || steps.set(steps.get() + 1);
    let wait = LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 };
    queue_inbox_message(&root, "work", None, Field::Text("hello"), moment as f64, wait).unwrap();
    assert_eq!((times.get(), steps.get()), (3, 1));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_error_of_the_file_system_has_its_code_and_another_one_has_none() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    let file = root.join("file");
    fs::write(&file, "x").unwrap();
    assert_eq!(send(&file, &clock, "hello", None, 1.0).unwrap_err().code, "EEXIST");
    fs::write(root.join("work.json"), "{").unwrap();
    assert_eq!(read_inbox(&root, "work", 1.0).err().unwrap().code, "");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn summary_lists_only_account_identity() {
    let root = dir();
    let config = root.join("config");
    fs::create_dir_all(&config).unwrap();
    let mut env = Env::new();
    env.insert("XDG_CONFIG_HOME".into(), config.to_string_lossy().into_owned());
    env.insert("XDG_STATE_HOME".into(), root.join("state").to_string_lossy().into_owned());
    assert!(summary_accounts(&connector_inbox_summary(&env, Platform::Linux, "/home/test", 1.0)).is_empty());
    let file = connector_path(&env, Platform::Linux, "/home/test");
    fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
    fs::write(&file, "{\"secret\":\"hidden\"").unwrap();
    assert!(summary_accounts(&connector_inbox_summary(&env, Platform::Linux, "/home/test", 1.0)).is_empty());
    let _ = fs::remove_dir_all(&root);
}

fn summary_accounts(value: &Lossless) -> &[Lossless] {
    match value.get("accounts") {
        Some(Lossless::Array(items)) => items,
        _ => &[],
    }
}

#[test]
fn inbox_pages_and_refuses_overflow_until_acknowledgement() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    let wait = LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 };
    for index in 0..25 {
        send(&root, &clock, "hello", None, index as f64 + 1.0).unwrap();
    }
    let (messages, more) = read_inbox(&root, "work", 26.0).unwrap();
    assert_eq!(messages.len(), 20);
    assert_eq!(more, 5);
    for index in 25..100 {
        send(&root, &clock, "hello", None, index as f64 + 1.0).unwrap();
    }
    let error = send(&root, &clock, "extra", None, 101.0).unwrap_err();
    assert_eq!(error.message, "The inbox of \"work\" is full (100 messages). Wait until the account removes messages.");
    assert_eq!(ack_inbox(&root, "work", 20.0, 102.0, wait).unwrap(), (20, 80));
    assert_eq!(ack_inbox(&root, "work", 20.0, 102.0, wait).unwrap(), (0, 80));
    assert_eq!(read_inbox(&root, "work", 102.0).unwrap().0[0].id, 21.0);
    assert_eq!(send(&root, &clock, "extra", None, 103.0).unwrap(), 101.0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn thirty_concurrent_sends_keep_all_messages_and_ids() {
    let root = dir();
    let mut threads = Vec::new();
    for _ in 0..30 {
        let inbox = root.clone();
        threads.push(
            std::thread::Builder::new()
                .spawn(move || {
                    let wait = LockWait::blocking(10_000.0);
                    queue_inbox_message(&inbox, "work", None, Field::Text("hello"), js::now_ms() as f64, wait).unwrap()
                })
                .unwrap(),
        );
    }
    let mut ids: Vec<f64> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    ids.sort_by(|left, right| left.partial_cmp(right).unwrap());
    ids.dedup();
    assert_eq!(ids.len(), 30);
    let (messages, more) = read_inbox(&root, "work", js::now_ms() as f64 + 1.0).unwrap();
    assert_eq!(messages.len() + more, 30);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn inbox_files_are_owner_only() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    send(&root, &clock, "hello", None, 1.0).unwrap();
    let mode = |path: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&root.join("work.json")), 0o600);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_lone_surrogate_stays_in_the_inbox_file() {
    let root = dir();
    let clock = Clock(Cell::new(1.0));
    let surrogate = Units::from(vec![0xD800]);
    let other = Units::from(vec![0xD801]);
    let now_ms = || clock.get();
    let sleep = || clock.tick();
    let wait = LockWait { now_ms: &now_ms, sleep: &sleep, limit_ms: 2_000.0 };
    queue_inbox_message(
        &root,
        "work",
        Some(Field::Units(surrogate.as_slice())),
        Field::Units(surrogate.as_slice()),
        1.0,
        wait,
    )
    .unwrap();
    queue_inbox_message(&root, "work", Some(Field::Units(other.as_slice())), Field::Units(other.as_slice()), 2.0, wait)
        .unwrap();
    let saved = fs::read_to_string(root.join("work.json")).unwrap();
    assert!(saved.contains("\\ud800"), "{saved}");
    assert!(saved.contains("\\ud801"), "{saved}");
    let (messages, _) = read_inbox(&root, "work", 3.0).unwrap();
    assert_eq!(messages[0].text.as_slice(), &[0xD800]);
    assert_ne!(messages[0].from.as_slice(), messages[1].from.as_slice());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn https_origin_and_config_accept_ipv4_mapped_ipv6() {
    assert_eq!(https_origin("https://[::ffff:127.0.0.1]"), Some("https://[::ffff:7f00:1]".into()));
    assert_eq!(https_origin("https://[::ffff:7f00:1]:8443/"), Some("https://[::ffff:7f00:1]:8443".into()));
    let root = dir();
    let home = root.to_str().unwrap();
    let config_dir = root.join("config/asb");
    fs::create_dir_all(&config_dir).unwrap();
    let file = config_dir.join("connector.json");
    let body = r#"{"schema":2,"port":4631,"publicUrl":"https://[::ffff:7f00:1]","connectors":{}}"#;
    fs::write(&file, body).unwrap();
    let mut env = Env::default();
    env.insert("XDG_CONFIG_HOME".into(), root.join("config").to_str().unwrap().into());
    let loaded = read_config(&env, Platform::Linux, home).unwrap().unwrap();
    assert_eq!(loaded.get("publicUrl"), Some(&Lossless::String(Units::from("https://[::ffff:7f00:1]"))));
    let _ = fs::remove_dir_all(&root);
}
