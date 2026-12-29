//! No baseline test: `src/usage-opencode.mjs` keeps `opencode.db` open over many pages, and a scan of the board in a pause reads the same file.

use asb_core::opencode::rows::OpenCodeReader;
use asb_core::usage::sql_opencode::{OPENCODE_PAGE_ROWS, open_usage_database, read_open_code_usage};
use rusqlite::Connection;
use tempfile::TempDir;

use crate::support::at;

const NOW: i64 = 1_797_508_800_000;
const PAGES: i64 = 50;

#[test]
fn a_board_scan_in_each_pause_of_a_usage_scan_reads_the_same_database_and_no_row_is_lost() {
    let folder = TempDir::new().unwrap();
    let data_dir = folder.path().to_str().unwrap();
    let sql = format!(
        "pragma journal_mode = wal;
         create table session_v2 (id text, project_id text, parent_id text, slug text, directory text, title text, time_created integer,
           time_updated integer, time_archived integer, time_suspended integer, time_idle integer, time_viewed integer,
           idle_outcome text, model text);
         create table session_message (id text, session_id text, type text, time_created integer, data text);
         insert into session_v2 values ('ses_one', null, null, null, '/work/app', 'Made-up task', {NOW}, {NOW}, null, null, null, null, null, null);
         with recursive numbers (n) as (select 1 union all select n + 1 from numbers where n < {rows})
           insert into session_message select 'm' || n, 'ses_one', 'assistant', {NOW}, '{{\"model\":\"m\",\"tokens\":{{\"input\":1,\"output\":1}}}}' from numbers;",
        rows = PAGES * OPENCODE_PAGE_ROWS,
    );
    Connection::open(at(&folder, "opencode.db")).unwrap().execute_batch(&sql).unwrap();
    let mut board_rows = Vec::new();
    let mut pages = 0;
    let mut pause = || {
        // The board scan runs on another thread, and it ends while the usage scan has the database open.
        let load = || OpenCodeReader::new("").load_sessions(data_dir, "", NOW, 0).unwrap().threads.len();
        board_rows.push(std::thread::scope(|threads| threads.spawn(load).join().unwrap()));
    };
    let records = read_open_code_usage(data_dir, 0.0, &open_usage_database, &mut pages, &mut pause);
    assert_eq!((records.len() as i64, pages as i64), (PAGES * OPENCODE_PAGE_ROWS, PAGES));
    assert_eq!(board_rows, vec![1; PAGES as usize]);
    // Both at the same time, each with its own open and close.
    let start = std::sync::Barrier::new(2);
    let lost = (0..50).filter(|_| {
        let board = || {
            start.wait();
            OpenCodeReader::new("").load_sessions(data_dir, "", NOW, 0).map(|loaded| loaded.threads.len()).unwrap_or(0)
        };
        std::thread::scope(|threads| {
            let board = threads.spawn(board);
            start.wait();
            let records = read_open_code_usage(data_dir, 0.0, &open_usage_database, &mut 0, &mut || {});
            (records.len() as i64, board.join().unwrap()) != (PAGES * OPENCODE_PAGE_ROWS, 1)
        })
    });
    assert_eq!(lost.count(), 0);
}
