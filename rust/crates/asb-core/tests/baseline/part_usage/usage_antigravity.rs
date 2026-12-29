//! `test/usage-antigravity.test.mjs`

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use asb_core::data_cache::path_signature;
use asb_core::usage::UsageRecord;
use asb_core::usage::format_antigravity::{AntigravityCache, antigravity_roots, read_antigravity_usage};
use asb_core::usage::sql_opencode::{OpenDatabase, open_usage_database};
use rusqlite::{Connection, Error, params};
use tempfile::TempDir;

use super::tokens;
use crate::support::{at, env};

const AT: u64 = 1_790_000_000_000;

fn varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value > 127 {
        bytes.push((value & 127) as u8 | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

fn num(field: u64, value: u64) -> Vec<u8> {
    [varint(field * 8), varint(value)].concat()
}

fn bytes(field: u64, value: &[u8]) -> Vec<u8> {
    [&varint(field * 8 + 2), &varint(value.len() as u64), value].concat()
}

fn text(field: u64, value: &str) -> Vec<u8> {
    bytes(field, value.as_bytes())
}

fn stamp(ms: u64) -> Vec<u8> {
    [num(1, ms / 1000), num(2, ms % 1000 * 1_000_000)].concat()
}

fn usage_with(id: &str, input: u64, extra: &[u8]) -> Vec<u8> {
    [&num(2, input), &num(3, 20), &num(4, 3), &num(5, 4), &text(11, id), extra].concat()
}

fn usage(id: &str) -> Vec<u8> {
    usage_with(id, 10, &[])
}

fn generation_at(counts: &[u8], name: &str, at: Option<u64>) -> Vec<u8> {
    let time = at.map(|at| bytes(9, &bytes(4, &stamp(at)))).unwrap_or_default();
    bytes(1, &[bytes(4, counts), text(19, name), time].concat())
}

fn generation(counts: &[u8], name: &str) -> Vec<u8> {
    generation_at(counts, name, Some(AT))
}

fn step_at(counts: &[u8], name: &str, time: Option<(u64, u64)>) -> Vec<u8> {
    let time = time.map(|(field, at)| bytes(field, &stamp(at))).unwrap_or_default();
    [bytes(9, counts), bytes(24, &text(12, name)), time].concat()
}

fn step(counts: &[u8]) -> Vec<u8> {
    step_at(counts, "", Some((8, AT)))
}

/// A database below the folder, with its path.
fn seed(dir: &TempDir, name: &str, generations: &[Vec<u8>], steps: &[Vec<u8>], trajectory: Option<u64>) -> String {
    let file = at(dir, name);
    fs::create_dir_all(Path::new(&file).parent().unwrap()).unwrap();
    let database = Connection::open(&file).unwrap();
    database
        .execute_batch(
            "create table gen_metadata (idx integer, data blob); create table steps (idx integer, metadata blob)",
        )
        .unwrap();
    for (table, blobs) in [("gen_metadata", generations), ("steps", steps)] {
        for (index, blob) in blobs.iter().enumerate() {
            database.execute(&format!("insert into {table} values (?, ?)"), params![index as i64, blob]).unwrap();
        }
    }
    if let Some(at) = trajectory {
        database.execute_batch("create table trajectory_metadata_blob (data blob)").unwrap();
        database.execute("insert into trajectory_metadata_blob values (?)", [bytes(2, &stamp(at))]).unwrap();
    }
    file
}

fn root(dir: &TempDir) -> Vec<String> {
    vec![dir.path().to_str().unwrap().to_owned()]
}

fn read_with(
    roots: &[String],
    since_ms: f64,
    cache: &mut AntigravityCache,
    open: OpenDatabase,
) -> Arc<Vec<UsageRecord>> {
    read_antigravity_usage(roots, since_ms, cache, open, &mut || {})
}

fn read(dir: &TempDir, since_ms: f64) -> Arc<Vec<UsageRecord>> {
    read_with(&root(dir), since_ms, &mut AntigravityCache::default(), &open_usage_database)
}

fn models(records: &[UsageRecord]) -> Vec<&str> {
    records.iter().map(|record| record.model.as_str()).collect()
}

fn sorted_models(records: &[UsageRecord]) -> Vec<&str> {
    let mut models = models(records);
    models.sort_unstable();
    models
}

#[test]
fn generation_step_retry_model_ids_names_and_each_timestamp_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let retry = bytes(28, &bytes(2, &usage_with("retry", 7, &num(1, 1026))));
    let first_step =
        step_at(&usage_with("step", 11, &[num(9, 15), num(10, 9)].concat()), "Gemini Test High", Some((8, AT + 500)));
    let steps = [
        [first_step, retry].concat(),
        step_at(&usage("step-time-1"), "Named Model Medium", Some((1, AT + 700))),
        step_at(&usage("trajectory"), "Grok Test Low", None),
    ];
    let generations = [generation_at(&usage("generation"), "Claude 4.5 Sonnet (Thinking)", Some(AT + 123))];
    seed(&dir, "a.db", &generations, &steps, Some(AT + 900));
    let file = seed(&dir, "b.db", &[generation_at(&usage("mtime"), "Gemini Fallback", None)], &[], None);
    let mtime_ms = path_signature(&file).unwrap().mtime_ms;
    let records = read(&dir, 0.0);
    let first = UsageRecord {
        app: "antigravity",
        timestamp_ms: (AT + 500) as f64,
        model: "gemini-test".into(),
        tokens: tokens(11, 4, 3, 24),
        dedupe_key: None,
        session: None,
    };
    assert_eq!(records[0], first);
    assert_eq!(records[1].tokens.uncached, 7.0);
    let wanted = ["gemini-test", "claude-opus-4-6", "named-model", "grok-test", "claude-sonnet-4-5", "gemini-fallback"];
    assert_eq!(models(&records), wanted);
    let times: Vec<_> = records[2..].iter().map(|record| record.timestamp_ms).collect();
    assert_eq!(times, [(AT + 700) as f64, (AT + 900) as f64, (AT + 123) as f64, mtime_ms]);
    assert!(read(&dir, mtime_ms + 1.0).is_empty());
}

#[test]
fn union_find_merges_shared_keys_across_roots_and_keeps_max_counts_and_the_best_time() {
    let dir = tempfile::tempdir().unwrap();
    let file = seed(&dir, "root-a/a.db", &[generation_at(&usage("response-a"), "First Model High", None)], &[], None);
    let second = [num(2, 40), num(3, 50), text(11, "response-b"), text(12, "request-b")].concat();
    seed(&dir, "root-b/b.db", &[generation_at(&second, "Second Model", Some(AT + 1000))], &[], None);
    let third = [num(2, 20), num(5, 30), num(4, 12), text(11, "response-a"), text(12, "request-b")].concat();
    seed(&dir, "root-b/c.db", &[], &[step_at(&third, "Third Model", Some((8, AT)))], None);
    let mut cache = AntigravityCache::default();
    let opens = Cell::new(0);
    let open = |file: &str| {
        opens.set(opens.get() + 1);
        open_usage_database(file)
    };
    let roots = [at(&dir, "root-a"), at(&dir, "root-b")];
    let mut read = || read_with(&roots, 0.0, &mut cache, &open);
    let records = read();
    let merged = UsageRecord {
        app: "antigravity",
        timestamp_ms: AT as f64,
        model: "first-model".into(),
        tokens: tokens(40, 30, 12, 50),
        dedupe_key: None,
        session: None,
    };
    assert_eq!(*records, [merged]);
    assert_eq!(opens.get(), 3);
    // No database changed: the same result, so the usage engine keeps its parts.
    assert!(Arc::ptr_eq(&read(), &records));
    assert_eq!(opens.get(), 3);
    let blob = generation(&usage("new-key"), "New Model");
    Connection::open(&file).unwrap().execute("insert into gen_metadata values (1, ?)", [blob]).unwrap();
    // The file time can stay in the same clock tick as the seed, and the size can stay: move the time on, as a later write does.
    let later = SystemTime::now() + Duration::from_secs(2);
    fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
    let changed = read();
    assert_eq!(changed.len(), 2);
    assert_eq!(opens.get(), 4);
    fs::remove_file(&file).unwrap();
    assert_eq!(read().len(), 1);
    assert_eq!(opens.get(), 4);
}

#[test]
fn a_failed_read_of_a_changed_database_is_read_again_when_the_old_fingerprint_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = seed(&dir, "a.db", &[generation(&usage("key-a"), "Model A")], &[], None);
    seed(&dir, "b.db", &[generation(&usage("key-b"), "Model B")], &[], None);
    let mut cache = AntigravityCache::default();
    let must_fail = Cell::new(false);
    let open = |file: &str| {
        if must_fail.get() && file.ends_with("a.db") {
            must_fail.set(false);
            return Err(Error::InvalidQuery);
        }
        open_usage_database(file)
    };
    let mut read = || read_with(&root(&dir), 0.0, &mut cache, &open);
    assert_eq!(sorted_models(&read()), ["model-a", "model-b"]);
    // Antigravity opens a.db: an empty WAL file changes the fingerprint, and this read fails.
    let wal = format!("{file}-wal");
    fs::write(&wal, "").unwrap();
    must_fail.set(true);
    assert_eq!(sorted_models(&read()), ["model-b"]);
    // The WAL file goes with no write, so the fingerprint is the first one again.
    fs::remove_file(&wal).unwrap();
    assert_eq!(sorted_models(&read()), ["model-a", "model-b"]);
}

#[test]
fn broken_files_missing_tables_decode_failures_and_links_do_not_hide_other_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.db"), "not SQLite").unwrap();
    Connection::open(dir.path().join("b.db")).unwrap().execute_batch("create table unrelated (value integer)").unwrap();
    seed(&dir, "c.db", &[generation(&usage("valid-in-broken"), "Gemini Test High"), vec![10, 100]], &[], None);
    let good = seed(&dir, "nested/d.db", &[generation(&usage("good"), "Grok Test")], &[], None);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&good, dir.path().join("link.db")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("nested"), dir.path().join("link-folder")).unwrap();
    }
    assert!(Path::new(&good).exists());
    assert_eq!(models(&read(&dir, 0.0)), ["grok-test"]);
}

/// The baseline test sees the statements `BEGIN`, `COMMIT`, and `ROLLBACK`. Here a writer changes the database between two pages: the read
/// transaction does not see it, and the connection is closed at the end, so that the writer can then lock the file.
#[test]
fn generation_and_step_pages_use_one_transaction_and_close_after_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let steps: Vec<_> = (0..130).map(|index| step(&usage(&format!("s{index}")))).collect();
    let names = "Gemini Test High";
    let file = seed(&dir, "a.db", &[generation(&usage("g1"), names), generation(&usage("g2"), names)], &steps, None);
    let writer = Connection::open(&file).unwrap();
    writer.query_row("pragma journal_mode = WAL", [], |_| Ok(())).unwrap();
    let (mut pauses, late) = (0, step(&usage("late")));
    let records = {
        let mut pause = || {
            pauses += 1;
            if pauses == 1 {
                writer.execute("insert into steps values (500, ?)", [&late]).unwrap();
            }
        };
        read_antigravity_usage(&root(&dir), 0.0, &mut AntigravityCache::default(), &open_usage_database, &mut pause)
    };
    assert_eq!(records.len(), 132);
    assert!(pauses >= 4);
    // Only possible when no other connection is open.
    let mode: String = writer.query_row("pragma journal_mode = DELETE", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "delete");
    assert_eq!(read(&dir, 0.0).len(), 133);
}

/// Gives the rows of a table other row IDs, as in a damaged file. All rows are in one page of the file.
fn damage(file: &str, table: &str, blobs: &[Vec<u8>], row_ids: &[usize]) {
    const PAGE: usize = 65_536;
    let database = Connection::open(file).unwrap();
    database.execute_batch(&format!("pragma page_size = {PAGE}; vacuum; delete from {table}")).unwrap();
    for (index, blob) in blobs.iter().enumerate() {
        // A row ID of two bytes
        let values = params![1000 + index as i64, index as i64, blob];
        database
            .execute(&format!("insert into {table} (rowid, idx, {}) values (?, ?, ?)", column(table)), values)
            .unwrap();
    }
    let root: i64 =
        database.query_row("select rootpage from sqlite_master where name = ?", [table], |row| row.get(0)).unwrap();
    drop(database);
    let mut bytes = fs::read(file).unwrap();
    let page = &mut bytes[(root as usize - 1) * PAGE..][..PAGE];
    let number = |page: &[u8], at: usize| usize::from(u16::from_be_bytes([page[at], page[at + 1]]));
    assert_eq!((page[0], number(page, 3)), (13, row_ids.len()));
    for (cell, row_id) in row_ids.iter().enumerate() {
        let mut at = number(page, 8 + 2 * cell);
        while page[at] & 128 != 0 {
            at += 1;
        }
        page[at + 1..at + 3].copy_from_slice(&[128 | (row_id >> 7) as u8, (row_id & 127) as u8]);
    }
    fs::write(file, bytes).unwrap();
}

fn column(table: &str) -> &'static str {
    if table == "steps" { "metadata" } else { "data" }
}

/// No baseline test: ASB 1.26 reads the rows of a damaged table in a circle without an end (D-74). `None` is such a table; the other numbers of
/// records are from ASB 1.26.
#[test]
fn a_damaged_table_gives_the_same_records_and_only_a_circle_gives_none() {
    let check = |table: &str, row_ids: &[usize], wanted: Option<usize>| {
        let dir = tempfile::tempdir().unwrap();
        seed(&dir, "good.db", &[generation(&usage("good"), "Grok Test")], &[], None);
        let file = seed(&dir, "damaged.db", &[], &[], None);
        let counts = |index: usize| usage(&format!("id-{index}"));
        let blob = |index| if table == "steps" { step(&counts(index)) } else { generation(&counts(index), "model-x") };
        damage(&file, table, &(0..row_ids.len()).map(blob).collect::<Vec<_>>(), row_ids);
        let mut cache = AntigravityCache::default();
        let count = |cache: &mut _| read_with(&root(&dir), 0.0, cache, &open_usage_database).len();
        assert_eq!(count(&mut cache), wanted.unwrap_or(0) + 1, "{table} {row_ids:?}");
        // A repaired file is read again.
        if wanted.is_none() {
            damage(&file, table, &[blob(0), blob(1)], &[1, 2]);
            assert_eq!(count(&mut cache), 3, "{table} {row_ids:?}");
        }
    };
    let generations: [(&[usize], _); 7] = [
        (&[1, 2, 3, 4], Some(4)),
        (&[2, 1, 3, 4], Some(3)),
        (&[4, 3, 2, 1], Some(1)),
        (&[1, 3, 2, 4], None),
        (&[1, 2, 4, 3], None),
        (&[5, 1, 6, 2, 7, 3], None),
        (&[1, 1, 1], None),
    ];
    for (row_ids, wanted) in generations {
        check("gen_metadata", row_ids, wanted);
    }
    // Pages of 64 rows: the row ID of one place in the table, and its new value.
    let steps: [(usize, &[(usize, usize)], _); 8] = [
        (200, &[], Some(200)),
        (200, &[(127, 5)], Some(200)),
        (200, &[(127, 63)], Some(200)),
        (200, &[(63, 200)], Some(64)),
        (200, &[(68, 1), (127, 3)], Some(200)),
        (200, &[(127, 20), (191, 64)], Some(200)),
        (200, &[(127, 64)], None),
        (128, &[(127, 64)], None),
    ];
    for (length, changes, wanted) in steps {
        let mut row_ids: Vec<usize> = (1..=length).collect();
        changes.iter().for_each(|(place, row_id)| row_ids[*place] = *row_id);
        check("steps", &row_ids, wanted);
    }
}

#[test]
fn configured_and_default_roots_use_home_expansion_conversations_and_dedupe() {
    let dir = tempfile::tempdir().unwrap();
    // The roots are real paths: on Windows the temp folder can have a short 8.3 name.
    let home =
        asb_core::platform_paths::strip_windows_verbatim_path(dir.path().canonicalize().unwrap().to_str().unwrap());
    let folder = |parts: &[&str]| {
        parts.iter().fold(Path::new(&home).to_owned(), |path, part| path.join(part)).to_str().unwrap().to_owned()
    };
    let defaults = [
        folder(&[".gemini", "antigravity"]),
        folder(&[".gemini", "antigravity-cli"]),
        folder(&[".gemini", "antigravity-ide"]),
        folder(&[".gemini", "antigravity-backup"]),
        folder(&[".config", "antigravity"]),
    ];
    assert!(antigravity_roots(&env(&[]), &home).is_empty());
    for name in &defaults {
        fs::create_dir_all(name).unwrap();
    }
    let conversations = folder(&[".gemini", "antigravity", "conversations"]);
    fs::create_dir(&conversations).unwrap();
    let mut wanted = defaults.to_vec();
    wanted[0] = conversations;
    assert_eq!(antigravity_roots(&env(&[]), &home), wanted);
    assert_eq!(antigravity_roots(&env(&[("ANTIGRAVITY_DATA_DIR", " , ")]), &home), wanted);
    let one = folder(&["one", "conversations"]);
    fs::create_dir_all(&one).unwrap();
    fs::create_dir(folder(&["two"])).unwrap();
    let configured = env(&[("ANTIGRAVITY_DATA_DIR", " ~/one, ~/two, ~/one, ~/missing ")]);
    assert_eq!(antigravity_roots(&configured, &home), [one, folder(&["two"])]);
}

#[test]
fn an_unknown_model_id_takes_the_generation_model_name_and_only_without_one_is_it_antigravity_model_id() {
    let dir = tempfile::tempdir().unwrap();
    let unknown_step =
        |id: &str, model: u64| [bytes(9, &usage(id)), bytes(24, &num(1, model)), bytes(8, &stamp(AT))].concat();
    let steps = [
        unknown_step("step-0", 9999),
        unknown_step("step-1", 9998),
        [bytes(9, &usage_with("step-2", 10, &num(1, 777))), bytes(8, &stamp(AT))].concat(),
    ];
    seed(&dir, "a.db", &[generation(&usage("gen-0"), "Gemini Gen Model")], &steps, None);
    // Steps first, then the generation: step 0 takes the name of generation 0; step 1 has no generation; step 2 has only a usage ID.
    let wanted = ["gemini-gen-model", "antigravity-model-9998", "antigravity-model-777", "gemini-gen-model"];
    assert_eq!(models(&read(&dir, 0.0)), wanted);
}

#[test]
fn a_step_with_only_a_model_id_takes_the_name_that_a_generation_in_any_file_gives_that_id() {
    let dir = tempfile::tempdir().unwrap();
    // Generation data: usage (4), model ID (3), name (19), time (9).
    let data =
        [bytes(4, &usage("gen-0")), num(3, 1532), text(19, "Gemini Known (High)"), bytes(9, &bytes(4, &stamp(AT)))];
    seed(&dir, "a.db", &[bytes(1, &data.concat())], &[], None);
    let id_step = |id: u64, key: &str| [bytes(9, &usage_with(key, 10, &num(1, id))), bytes(8, &stamp(AT))].concat();
    seed(&dir, "b.db", &[], &[id_step(1532, "step-known"), id_step(777, "step-other")], None);
    assert_eq!(sorted_models(&read(&dir, 0.0)), ["antigravity-model-777", "gemini-known", "gemini-known"]);
}

#[test]
fn each_usage_is_one_model_call_and_its_prompt_size_gives_the_tier_tag_after_the_merge() {
    let dir = tempfile::tempdir().unwrap();
    // Prompt: 199,993 uncached + 4 cache read + 3 cache write = 200,000 (no tag); one more token is above 200k.
    let sizes = [("small", 199_993), ("large", 199_994), ("huge", 300_000)];
    let generations = sizes.map(|(id, input)| generation(&usage_with(id, input, &[]), "Gemini Test"));
    seed(&dir, "a.db", &generations, &[], None);
    assert_eq!(models(&read(&dir, 0.0)), ["gemini-test", "gemini-test[200k+]", "gemini-test[272k+]"]);
}
