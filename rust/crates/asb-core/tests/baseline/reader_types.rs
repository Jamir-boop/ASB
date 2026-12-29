//! How the later parts use the frozen types: a thread, a row, a reader, and the reader positions. There is no baseline test for these.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use asb_core::data_cache::{StatSignature, stat_signature};
use asb_core::js;
use asb_core::platform::Platform;
use asb_core::positions_api::{PositionRecord, PositionSection, PositionSource};
use asb_core::reader::{FileChange, FileScan, LoadError, Loaded, ReaderSource, SourceReader, WatchState};
use asb_core::row::{Row, RowHidden, key};
use asb_core::thread::{Field, Thread, Threads};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::at;

#[test]
fn a_thread_names_only_the_fields_that_its_reader_knows_and_the_engine_copies_it_before_a_change() {
    let thread = Thread {
        id: "ses_1".into(),
        provider: "opencode".into(),
        lifecycle_running: Some(true),
        // The scan looked at the terminals and found none; without a scan the field stays `Absent`.
        terminal_pid: Field::Null,
        ..Thread::default()
    };
    assert_eq!(Thread::default().terminal_pid, Field::Absent);
    let kept: Threads = vec![Arc::new(thread)];
    let mut threads = kept.clone();
    Arc::make_mut(&mut threads[0]).source_id = "opencode".into();
    assert_eq!((&*kept[0].source_id, &*threads[0].source_id), ("", "opencode"));
    assert_ne!(kept, threads);
}

#[test]
fn a_row_keeps_the_field_order_and_its_hidden_fields_follow_the_kind_of_the_copy() {
    let mut row = Row::default();
    row.set(key::ID, "codex:1");
    row.set_ms(key::UPDATED_AT_MS, 5000.0);
    row.set(key::STATE, "idle");
    row.set(key::ID, "codex:2");
    row.hidden = RowHidden {
        terminal_pid: Field::Value(42),
        question_at_ms: 7.0,
        discard_task: Some(Default::default()),
        ..RowHidden::default()
    };
    let json = r#"{"id":"codex:2","updatedAtMs":5000,"state":"idle"}"#;
    assert_eq!(serde_json::to_string(&row).unwrap(), json);
    assert_eq!((row.text(key::ID), row.ms(key::UPDATED_AT_MS), row.flag(key::REMOTE)), ("codex:2", 5000.0, false));

    // The row cache copies every hidden field, and an object spread only the enumerable ones.
    assert_eq!(row.clone(), row);
    let spread = row.spread();
    assert_eq!((spread.hidden.terminal_pid, spread.hidden.question_at_ms), (Field::Value(42), 0.0));
    assert_eq!(spread.fields, row.fields);

    // `canMessage` is in the JSON only while a phone can send messages; the group export reads it in both cases.
    row.define_message_state(Some("not-live"), false);
    assert_eq!((row.can_message(), row.message_reason()), (Some(false), Some("not-live")));
    assert_eq!(serde_json::to_string(&row).unwrap(), json);
    row.clear_message_state();
    assert_eq!((row.can_message(), row.message_reason()), (None, None));
    row.define_message_state(None, true);
    assert_eq!(row.fields.keys().next_back().unwrap(), key::CAN_MESSAGE);
    row.remove(key::ID);
    assert_eq!(row.fields.keys().collect::<Vec<_>>(), [key::UPDATED_AT_MS, key::STATE, key::CAN_MESSAGE]);
}

/// A reader that has one session for each source: the text of `<data_dir>/title`.
#[derive(Default)]
struct TitleReader {
    kept: Mutex<HashMap<String, (String, String, StatSignature)>>,
    reads: Mutex<usize>,
}

impl SourceReader for TitleReader {
    fn load(&self, source: &ReaderSource, scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        let file = at(&source.data_dir, "title");
        let kept = self.kept.lock().unwrap().get(&file).cloned();
        let title = match kept {
            Some((title, _, signature)) if scan.can_reuse(&file) => {
                scan.note_kept_status_file(&file, signature);
                title
            }
            _ => {
                *self.reads.lock().unwrap() += 1;
                let signature = stat_signature(&std::fs::metadata(&file)?);
                let title = std::fs::read_to_string(&file)?;
                scan.note_status_file(&file, signature);
                self.kept.lock().unwrap().insert(file, (title.clone(), source.cache_scope.clone(), signature));
                title
            }
        };
        let thread = Thread { id: "one".into(), title, updated_at_ms: now_ms as f64, ..Thread::default() };
        Ok(Loaded { threads: vec![Arc::new(thread)], ..Loaded::default() })
    }

    fn invalidate(&self, change: Option<&FileChange>) {
        let mut kept = self.kept.lock().unwrap();
        match change {
            Some(change) => drop(kept.remove(&change.file_path)),
            None => kept.clear(),
        }
    }

    fn retain_sources(&self, sources: &[ReaderSource]) {
        let is_used = |scope: &String| sources.iter().any(|source| source.cache_scope == *scope);
        self.kept.lock().unwrap().retain(|_, (_, scope, _)| is_used(scope));
    }
}

#[test]
fn a_reader_reuses_a_read_only_in_a_trusted_scan_of_an_unchanged_watched_folder() {
    let folder = TempDir::new().unwrap();
    let data_dir = folder.path().to_str().unwrap().to_owned();
    let source = ReaderSource { data_dir: data_dir.clone(), cache_scope: data_dir.clone(), ..ReaderSource::default() };
    let file = at(&folder, "title");
    let reader: Arc<TitleReader> = Arc::default();
    let as_reader: Arc<dyn SourceReader> = reader.clone();
    let title = |scan: &FileScan| as_reader.load(&source, scan, 1000).unwrap().threads[0].title.clone();
    let trusted = |changes: &[&str]| {
        let change = |file: &&str| FileChange { file_path: (*file).to_owned(), index: false };
        let state = WatchState {
            changes: changes.iter().map(change).collect(),
            directories: vec![data_dir.clone()],
            ..WatchState::default()
        };
        FileScan::trusted(state, Platform::CURRENT)
    };

    // An app that is not there is no error of the board.
    assert!(as_reader.load(&source, &FileScan::untrusted(), 1000).unwrap_err().is_missing());

    std::fs::write(&file, "first").unwrap();
    assert_eq!(title(&FileScan::untrusted()), "first");
    std::fs::write(&file, "second").unwrap();
    // The watcher saw no change, so the reader does not look at the file; the engine still gets it as a status file.
    let quiet = trusted(&[]);
    assert_eq!(title(&quiet), "first");
    assert_eq!(quiet.status_files().keys().collect::<Vec<_>>(), [&file]);
    assert!(quiet.unchanged(&data_dir));
    let changed = trusted(&[&file]);
    assert!(!changed.unchanged(&data_dir));
    assert!(changed.unchanged_except(&data_dir, |change| change.file_path == file));
    assert_eq!(title(&changed), "second");
    let reads = *reader.reads.lock().unwrap();
    as_reader.invalidate(Some(&FileChange { file_path: file, index: false }));
    title(&trusted(&[]));
    as_reader.retain_sources(&[]);
    title(&trusted(&[]));
    assert_eq!(*reader.reads.lock().unwrap(), reads + 2);
}

#[test]
fn an_untrusted_scan_reuses_nothing_and_two_loaders_of_a_scan_share_one_value() {
    let scan = FileScan::untrusted();
    assert!(!scan.can_reuse("/made-up/file") && !scan.unchanged("/made-up"));
    *scan.shared::<Mutex<u32>>().lock().unwrap() += 1;
    *scan.shared::<Mutex<u32>>().lock().unwrap() += 1;
    assert_eq!(*scan.shared::<Mutex<u32>>().lock().unwrap(), 2);
    assert_eq!(*scan.shared::<Mutex<String>>().lock().unwrap(), "");
    // An optional root that is missing has no change, though it is no watched folder. A watched root is not in the set, so a changed parent counts.
    let missing: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(["/made-up/root".to_owned()].into()));
    let state = WatchState {
        changes: vec![FileChange { file_path: "/made-up/app".into(), index: false }],
        directories: vec!["/made-up/app/sessions".into()],
        missing_optional_roots: missing.clone(),
        ..WatchState::default()
    };
    let scan = FileScan::trusted(state, Platform::CURRENT);
    assert!(scan.unchanged("/made-up/root") && !scan.can_reuse("/made-up/root"));
    assert!(!scan.unchanged("/made-up/app/sessions"));
    // The engine attaches a watch to the folder that has appeared, during the same scan.
    missing.lock().unwrap().clear();
    assert!(!scan.unchanged("/made-up/root"));
}

/// The registry record gets `waitingFor: permission prompt` with the same time: the baseline keeps the row.
#[test]
fn a_change_of_a_wait_alone_makes_no_new_row() {
    let kept = Thread { id: "one".into(), live_waiting_for: "permission prompt".into(), ..Thread::default() };
    let mut thread = kept.clone();
    thread.waits.permission = true;
    assert!(kept.same_row(&thread) && thread.same_row(&kept) && kept.same_row(&kept) && kept != thread);
    thread.title = "New".into();
    assert!(!kept.same_row(&thread) && !thread.same_row(&kept));
    thread.waits = kept.waits;
    assert!(!kept.same_row(&thread));
}

/// The option label `x\ud83d` of a member, and the ask of a next-step card, go out as they came in (C-13).
#[test]
fn a_question_of_a_member_keeps_its_lone_surrogate() {
    let text = r#"{"kind":"question","questions":[{"question":"q\udc00","options":[{"label":"x\ud83d"}]}]}"#;
    let request = js::parse_lossless(text).unwrap();
    let hidden = RowHidden { member_requests: vec![request.clone()], next_step: Some(request), ..RowHidden::default() };
    let row = Row { hidden, ..Row::default() }.clone();
    assert_eq!(js::stringify_lossless(&row.hidden.member_requests[0]), text);
    assert_eq!(js::stringify_lossless(row.hidden.next_step.as_ref().unwrap()), text);
}

/// The positions of a reader that saves the size of each log.
#[derive(Default)]
struct SizeSection {
    sizes: Mutex<Vec<(String, u64)>>,
    saved: Mutex<Option<Arc<dyn PositionSource>>>,
}

impl SizeSection {
    /// The saved size of a log, when its first bytes are the same as at the save.
    fn resume(&self, file_path: &str, guard: &[u8]) -> Option<u64> {
        let source = self.saved.lock().unwrap().clone()?;
        let record = source.take(file_path).filter(|record| self.valid(record))?;
        (record["guard"] == source.digest(guard)).then(|| record["size"].as_u64())?
    }
}

impl PositionSection for SizeSection {
    fn name(&self) -> &'static str {
        "sizes"
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn records(&self) -> Vec<PositionRecord> {
        let record = |(file_path, size): &(String, u64)| PositionRecord {
            file_path: file_path.clone(),
            entry: json!({ "size": size, "guard": "", "atMs": 1000 }).as_object().unwrap().clone(),
            guard: b"start".to_vec(),
        };
        self.sizes.lock().unwrap().iter().map(record).collect()
    }

    fn valid(&self, record: &Value) -> bool {
        record["size"].is_u64()
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        *self.saved.lock().unwrap() = source;
    }
}

/// A store in memory, with a digest that is only the hexadecimal text.
struct MemorySource(Mutex<HashMap<String, Value>>);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl PositionSource for MemorySource {
    fn take(&self, file_path: &str) -> Option<Value> {
        self.0.lock().unwrap().remove(file_path)
    }

    fn digest(&self, bytes: &[u8]) -> String {
        hex(bytes)
    }
}

#[test]
fn a_new_reader_goes_on_at_the_saved_position_once_and_only_with_the_same_guard() {
    let old = SizeSection::default();
    *old.sizes.lock().unwrap() = vec![("/made-up/a".into(), 5), ("/made-up/b".into(), 6)];
    // The store writes the digest of `guard` at the place of `guard`.
    let saved = old.records().into_iter().map(|PositionRecord { file_path, mut entry, guard }| {
        entry.insert("guard".into(), hex(&guard).into());
        assert_eq!(entry.keys().collect::<Vec<_>>(), ["size", "guard", "atMs"]);
        (file_path, Value::Object(entry))
    });
    let source = Arc::new(MemorySource(Mutex::new(saved.collect())));
    let reader = SizeSection::default();
    assert_eq!((reader.name(), reader.version()), ("sizes", "1"));
    assert_eq!(reader.resume("/made-up/a", b"start"), None);
    reader.use_positions(Some(source));
    assert_eq!(reader.resume("/made-up/a", b"start"), Some(5));
    assert_eq!(reader.resume("/made-up/a", b"start"), None);
    assert_eq!(reader.resume("/made-up/b", b"other"), None);
}
