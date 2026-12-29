//! The two sides of the reader positions on disk (`src/reader-positions.mjs`): a new engine goes on with a log where the last engine
//! stopped. Each reader has a `PositionSection` for each kind of saved result; the store of the positions gives it a `PositionSource`.

use std::sync::Arc;

use serde_json::{Map, Value};

/// One result that a reader wants to have after a restart. It has no message text, question text, prompt, or tool text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PositionRecord {
    /// The log, or another key that is unique in the section. The file has only its keyed digest.
    pub file_path: String,
    /// The fields in the order of the file. `atMs` is the time of the read. `guard` must be there, with any value: the store writes the
    /// digest of `guard` at its place.
    pub entry: Map<String, Value>,
    /// The bytes before the saved position, which must be the same at the next start.
    pub guard: Vec<u8>,
}

/// A kind of saved result of one reader: `codex`, `claude`, `codexTail`, `claudeTail`, and `remote`, in this order in the file.
pub trait PositionSection: Send + Sync {
    /// The key of the section in the file.
    fn name(&self) -> &'static str;

    /// Change it when a saved field gets another meaning: then the records of an older version load nothing.
    fn version(&self) -> &'static str;

    /// The results in the memory of the reader.
    fn records(&self) -> Vec<PositionRecord>;

    /// The full check of a record, at a save and when the reader takes it. The store has checked `k`, `guard`, and `atMs`.
    fn valid(&self, record: &Value) -> bool;

    /// The saved records of the last engine, or `None` when the positions are off.
    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>);
}

/// The saved records of one section.
pub trait PositionSource: Send + Sync {
    /// The valid record of a log. A record can be taken once.
    fn take(&self, file_path: &str) -> Option<Value>;

    /// The keyed digest of a guard, for the comparison with `guard` of a record: 32 hexadecimal digits.
    fn digest(&self, bytes: &[u8]) -> String;
}
