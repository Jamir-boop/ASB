//! `bridge/test/guard.test.ts`, and the database that several processes use.

use asb_bridge::guard::{BurstBudget, admit, create_peer_guard, transaction};
use rusqlite::Connection;

#[test]
fn the_native_30_message_bucket_refills_one_token_in_two_seconds_and_keeps_peers_separate() {
    let database = Connection::open_in_memory().unwrap();
    create_peer_guard(&database).unwrap();
    let mut budget = BurstBudget::default();
    let start = 1_766_400_000_000;
    let ask = |sender: &str, text: &str, now| admit(&database, sender, text, &[], None, now).unwrap();
    for index in 0..30 {
        assert!(budget.reserve("a", start));
        assert_eq!(ask("a", &index.to_string(), start), None);
    }
    assert!(!budget.reserve("a", start));
    assert_eq!(ask("a", "blocked", start), Some("rate-limited"));
    assert_eq!(ask("b", "independent", start), None);
    assert!(budget.reserve("a", start + 2000));
    assert_eq!(ask("a", "refilled", start + 2000), None);
    assert_eq!(ask("a", "refilled", start + 2000), Some("duplicate"));
    assert_eq!(ask("a", "refilled", start + 32_000), None);
    budget.credit("a", start + 32_000);
    assert!(budget.reserve("a", start + 32_000));
    assert!((0..29).all(|_| budget.reserve("c", start)));
    budget.debit("c", start);
    assert!(!budget.reserve("c", start));
    let token = "a".repeat(24);
    let chain = |length| vec![token.clone(); length];
    let now = start + 32_000;
    assert_eq!(admit(&database, "a", "loop", &chain(10), Some(&token), now).unwrap(), Some("hop-loop"));
    assert_eq!(admit(&database, "a", "long chain", &chain(29), None, now).unwrap(), Some("hop-runaway"));
}

/// No baseline test: the table keeps the newest 256 senders, and a transaction of the caller can end with no change.
#[test]
fn the_table_keeps_256_senders_and_a_nested_transaction_goes_back() {
    let database = Connection::open_in_memory().unwrap();
    create_peer_guard(&database).unwrap();
    let count = || database.query_row("SELECT count(*) FROM peer_guard", [], |row| row.get::<_, i64>(0)).unwrap();
    for index in 0..300 {
        assert_eq!(admit(&database, &format!("s{index}"), "x", &[], None, 1000 + index).unwrap(), None);
    }
    assert_eq!(count(), 256);
    assert_eq!(admit(&database, "s43", "x", &[], None, 2000).unwrap(), None);
    assert_eq!(admit(&database, "s299", "x", &[], None, 2000).unwrap(), Some("duplicate"));
    database.execute("DELETE FROM peer_guard", []).unwrap();
    let result: rusqlite::Result<()> = transaction(&database, || {
        admit(&database, "one", "x", &[], None, 1000)?;
        assert_eq!(count(), 1);
        Err(rusqlite::Error::InvalidQuery)
    });
    assert!(result.is_err());
    assert!(database.is_autocommit());
    assert_eq!(count(), 0);
}

#[test]
fn owner_phone_senders_skip_duplicate_drop_within_30_seconds() {
    let database = Connection::open_in_memory().unwrap();
    create_peer_guard(&database).unwrap();
    let start = 1_766_400_000_000;
    for owner in ["user", "Phone", "user-2"] {
        assert_eq!(admit(&database, owner, "continue", &[], None, start).unwrap(), None);
        assert_eq!(admit(&database, owner, "continue", &[], None, start + 1_000).unwrap(), None);
    }
    assert_eq!(admit(&database, "peer-a", "continue", &[], None, start).unwrap(), None);
    assert_eq!(admit(&database, "peer-a", "continue", &[], None, start + 1_000).unwrap(), Some("duplicate"));
}
