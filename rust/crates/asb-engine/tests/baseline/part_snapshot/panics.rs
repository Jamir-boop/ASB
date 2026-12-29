//! No baseline test: 1.26.0 catches each exception of a scan, of the watches, of an open, and of the panel tag. A panic of the port is the same fault.

use asb_engine::snapshot::Opens;
use serde_json::Map;

use super::world::{Engine, LoadResult, World, ready, watched};
use super::*;

fn board(now_ms: i64) -> LoadResult {
    Ok(board_of(&json!({ "threads": [] }), now_ms))
}

fn options(options: &mut SnapshotOptions) {
    options.debounce_ms = 250.0;
}

#[test]
fn a_scan_that_panics_is_a_failed_scan_and_the_next_one_comes_after_5_seconds() {
    run(async {
        let scans = Rc::new(Cell::new(0));
        let count = scans.clone();
        let load = move |now_ms, _| -> LocalFuture<LoadResult> {
            count.set(count.get() + 1);
            let is_first = count.get() == 1;
            Box::pin(async move {
                yield_now().await;
                assert!(!is_first, "planted");
                board(now_ms)
            })
        };
        let world = World::default();
        world.make("/w/codex");
        let service = |changed: &mut SnapshotOptions| {
            options(changed);
            changed.is_service = true;
        };
        let engine = Engine::new(world, vec![watched("/w/codex", "codex")], load, service).start().await;
        settle_files().await;
        assert_eq!((scans.get(), engine.snapshot.cached().is_none()), (1, true));
        engine.time(4_900).await;
        assert_eq!(scans.get(), 1);
        engine.time(300).await;
        assert_eq!((scans.get(), engine.snapshot.cached().is_some()), (2, true));
        // A forced read also gets an answer.
        assert!(engine.snapshot.load(true).await.is_ok());
    });
}

#[test]
fn watches_that_panic_give_a_failed_scan_and_the_next_reconcile_starts() {
    run(async {
        let reads = Rc::new(Cell::new(0));
        let count = reads.clone();
        let world = World::default();
        world.make("/w/codex");
        let change = move |changed: &mut SnapshotOptions| {
            options(changed);
            changed.watch_paths = Some(Rc::new(move || {
                count.set(count.get() + 1);
                let is_first = count.get() == 1;
                Box::pin(async move {
                    yield_now().await;
                    assert!(!is_first, "planted");
                    Ok(vec![watched("/w/codex", "codex")])
                })
            }));
        };
        let engine = Engine::new(world, Vec::new(), |now_ms, _| ready(board(now_ms)), change).start().await;
        assert!(engine.load().await.borrow().threads.is_empty());
        assert_eq!(engine.world.open(), Vec::<String>::new());
        engine.time_of_retry().await;
        assert!(reads.get() >= 2);
        assert_eq!(engine.world.open().len(), 1);
    });
}

#[test]
fn a_row_whose_open_panicked_can_open_again() {
    run(async {
        let (opens, row) = (Opens::<u8>::default(), row(&json!({ "id": "one", "provider": "codex" })));
        let fail = async {
            yield_now().await;
            panic!("planted");
        };
        assert_eq!(opens.open_once(&row, None, fail).await, None);
        assert_eq!(opens.open_once(&row, None, async { 7 }).await, Some(7));
    });
}

#[test]
fn an_event_whose_panel_tag_panics_goes_out_without_the_tag_and_the_next_one_has_it() {
    run(async {
        let reads = Rc::new(Cell::new(0));
        let change = move |changed: &mut SnapshotOptions| {
            options(changed);
            changed.event_fields = Some(Rc::new(move |_| {
                reads.set(reads.get() + 1);
                let read = reads.get();
                Box::pin(async move {
                    yield_now().await;
                    assert!(read != 1, "planted");
                    Some(Map::from_iter([("panel".to_owned(), json!(read))]))
                })
            }));
        };
        let engine = Engine::new(World::default(), Vec::new(), |now_ms, _| ready(board(now_ms)), change).start().await;
        let clients = Clients::new(&engine.snapshot, json!({})).await;
        let client = clients.connect().await;
        client.take(&engine.snapshot).await;
        engine.snapshot.invalidate("one", Invalidation::IN_PLACE);
        engine.snapshot.invalidate("two", Invalidation::IN_PLACE);
        settle().await;
        let events = client.take(&engine.snapshot).await;
        let texts = [r#"{"reason":"one"}"#, r#"{"reason":"two","panel":2}"#];
        assert_eq!(events, texts.map(|data| format!("dashboard\ndata: {data}")));
    });
}
