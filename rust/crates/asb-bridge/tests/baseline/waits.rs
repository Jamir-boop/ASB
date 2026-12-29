//! Port of `bridge/test/waits.test.ts` (Bridge runtime approval/question wait columns and resets).

use std::io;
use std::rc::Rc;

use asb_bridge::bridge::{Bridge, Waits};
use asb_bridge::host::{Delivered, Delivery, DeliveryError, Host, Inputs, LatestInput, LocalFuture, Runtime};
use asb_core::js;
use asb_core::process::random_uuid;
use rusqlite::{Connection, OpenFlags};

use crate::support::{make_dir, pause, run, temporary, text};

struct DummyHost;

impl Host for DummyHost {
    fn entrypoint(&self) -> &'static str {
        "codex-asb-bridge"
    }

    fn transport(&self) -> io::Result<String> {
        Ok("app-server".into())
    }

    fn remote_agent(&self) -> &'static str {
        "codex"
    }

    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn receiver_error(&self) -> &'static str {
        "no receiver"
    }

    fn runtime(&self) -> LocalFuture<'_, io::Result<Runtime>> {
        Box::pin(async { Ok(Runtime::new("idle", "prompting")) })
    }

    fn inputs(&self, _: Vec<String>) -> LocalFuture<'_, io::Result<Inputs>> {
        Box::pin(async {
            Ok(Inputs { latest: LatestInput::None, consumed: Vec::new(), lost: Vec::new(), withdrawn: Vec::new() })
        })
    }

    fn deliver(&self, _: Delivery) -> LocalFuture<'_, Result<Delivered, DeliveryError>> {
        Box::pin(async { Ok(Delivered { status: "started".into(), turn_id: None }) })
    }
}

type WaitRow = (i64, i64, Option<i64>, Option<i64>);

fn read_waits(path: &str) -> WaitRow {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    db.query_row("SELECT approvals,questions,approval_at,question_at FROM runtime WHERE singleton=1", [], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .unwrap()
}

#[test]
fn codex_approval_wait_follows_waiting_on_approval_and_resets_at_idle_and_close() {
    run(async {
        let root = temporary("asb-waits-");
        let state_dir = text(root.path());
        make_dir(&state_dir);
        let thread_id = random_uuid();
        let file = format!("{state_dir}/{thread_id}.sqlite");
        let bridge = Bridge::new(
            &thread_id,
            &state_dir,
            &state_dir,
            &format!("{state_dir}/unavailable.sock"),
            Rc::new(DummyHost),
        )
        .unwrap();

        assert_eq!(read_waits(&file), (0, 0, None, None));
        let before = js::now_ms();
        let _ = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", true), false).unwrap();
        let (approvals, questions, first_at, question_at) = read_waits(&file);
        assert_eq!((approvals, questions, question_at), (1, 0, None));
        let first = first_at.expect("approval_at set");
        assert!(first >= before);

        // The same wait keeps the time when Bridge first saw it.
        pause(10).await;
        let _ = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", true), false).unwrap();
        assert_eq!(read_waits(&file), (1, 0, Some(first), None));

        // Approval cleared while still busy.
        let _ = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", false), false).unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));

        // Approval set again, then idle clears it even if approval is true.
        let _ = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", true), false).unwrap();
        assert_eq!(read_waits(&file).0, 1);
        let _ = bridge.update_runtime(&Runtime::with_approval("idle", "prompting", false), false).unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));

        // Close clears open waits.
        let _ = bridge.update_runtime(&Runtime::with_approval("busy", "prompting", true), false).unwrap();
        assert_eq!(read_waits(&file).0, 1);
        bridge.close().await.unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));
    });
}

#[test]
fn an_unknown_runtime_and_a_new_session_clear_the_waits() {
    run(async {
        let root = temporary("asb-waits-");
        let state_dir = text(root.path());
        make_dir(&state_dir);
        let thread_id = random_uuid();
        let file = format!("{state_dir}/{thread_id}.sqlite");
        let bridge = Bridge::new(
            &thread_id,
            &state_dir,
            &state_dir,
            &format!("{state_dir}/unavailable.sock"),
            Rc::new(DummyHost),
        )
        .unwrap();

        bridge
            .set_waits(Waits { approvals: 2, questions: 1, approval_at: Some(1000), question_at: Some(2000) })
            .unwrap();
        assert_eq!(read_waits(&file), (2, 1, Some(1000), Some(2000)));
        // OpenCode has no approval field: its runtime updates keep the waits.
        let _ = bridge.update_runtime(&Runtime::new("busy", "prompting"), false).unwrap();
        assert_eq!(read_waits(&file).0, 2);
        let _ = bridge.update_runtime(&Runtime::new("unknown", "unknown"), false).unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));
        bridge
            .set_waits(Waits { approvals: 1, questions: 0, approval_at: Some(1000), question_at: Some(3000) })
            .unwrap();
        assert_eq!(read_waits(&file), (1, 0, Some(1000), None));
        let _ = bridge.begin_session(None).unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));
        bridge.close().await.unwrap();
    });
}

#[test]
fn a_state_database_from_an_older_bridge_gets_the_wait_columns() {
    run(async {
        let root = temporary("asb-waits-");
        let state_dir = text(root.path());
        make_dir(&state_dir);
        let thread_id = random_uuid();
        let file = format!("{state_dir}/{thread_id}.sqlite");
        let old = Connection::open(&file).unwrap();
        old.execute_batch(
            "CREATE TABLE runtime (singleton INTEGER PRIMARY KEY CHECK(singleton=1), \
             status TEXT NOT NULL, mode TEXT NOT NULL, updated_at INTEGER, hop_token TEXT);
             INSERT INTO runtime (singleton,status,mode,updated_at,hop_token) \
             VALUES (1,'idle','prompting',5,'abc');",
        )
        .unwrap();
        drop(old);
        let bridge = Bridge::new(
            &thread_id,
            &state_dir,
            &state_dir,
            &format!("{state_dir}/unavailable.sock"),
            Rc::new(DummyHost),
        )
        .unwrap();
        assert_eq!(read_waits(&file), (0, 0, None, None));
        let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let row: (String, Option<String>) =
            db.query_row("SELECT status,hop_token FROM runtime", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(row, ("idle".into(), Some("abc".into())));
        drop(db);
        bridge.close().await.unwrap();
    });
}
