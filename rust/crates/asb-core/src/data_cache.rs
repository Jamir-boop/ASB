//! Bounded caches in insertion order, and the file signature that tells if a file changed (port of `src/data-cache.mjs`).

use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::hash::Hash;
use std::io;
use std::path::Path;

use indexmap::{IndexMap, IndexSet};
use serde_json::Value;

use crate::runtime_text::SystemCall as _;
#[cfg(not(windows))]
use crate::runtime_text::uninterrupted;

/// `typeof value === 'number' && Number.isFinite(value)`
pub fn finite_number(value: &Value) -> bool {
    value.is_number()
}

pub fn remember_bounded<K: Hash + Eq, V>(cache: &mut IndexMap<K, V>, key: K, value: V, limit: usize) {
    if limit == 0 {
        return;
    }
    cache.shift_remove(&key);
    cache.insert(key, value);
    while cache.len() > limit {
        cache.shift_remove_index(0);
    }
}

/// Eight registered sources and one bounded scope for standalone readers.
const MAX_BUDGETS: usize = 9;

/// A cache that several sources (scopes) share. Each scope keeps its last `limit` keys, and a value goes when no scope has its key.
/// Put an `Arc` in it when a value is large: a reader clones the value out of the lock.
pub struct SourceCache<V> {
    values: IndexMap<String, V>,
    default_limit: usize,
    budgets: IndexMap<String, IndexSet<String>>,
    active_scopes: Option<HashSet<String>>,
}

impl<V> SourceCache<V> {
    pub fn new(limit: usize) -> Self {
        Self { values: IndexMap::new(), default_limit: limit, budgets: IndexMap::new(), active_scopes: None }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.values.keys()
    }

    /// The entries in insertion order, as `for (const [key, value] of cache)`. No scope owns a key by this.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.values.iter()
    }

    /// `iter` with values that the caller can change.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut V)> {
        self.values.iter_mut()
    }

    /// One value to read or change, with no change of its owners.
    pub fn peek_mut(&mut self, key: &str) -> Option<&mut V> {
        self.values.get_mut(key)
    }

    /// The value, which `scope` now also owns. Without a `limit`, the limit of the cache applies.
    pub fn get(&mut self, key: &str, scope: &str, limit: Option<usize>) -> Option<V>
    where
        V: Clone,
    {
        let value = self.values.get(key)?.clone();
        self.own(key, scope, limit.unwrap_or(self.default_limit), false);
        Some(value)
    }

    pub fn remember(&mut self, key: &str, value: V, scope: &str, limit: Option<usize>) {
        let limit = limit.unwrap_or(self.default_limit);
        if self.refuses(scope, limit) {
            return;
        }
        self.values.insert(key.to_owned(), value);
        self.own(key, scope, limit, true);
    }

    pub fn delete(&mut self, key: &str) -> bool {
        for budget in self.budgets.values_mut() {
            budget.shift_remove(key);
        }
        self.values.shift_remove(key).is_some()
    }

    pub fn clear(&mut self) {
        self.budgets.clear();
        self.values.clear();
    }

    pub fn drop_scope(&mut self, scope: &str) {
        for key in self.budgets.shift_remove(scope).unwrap_or_default() {
            self.drop_unowned(&key);
        }
    }

    pub fn retain_scopes(&mut self, scopes: impl IntoIterator<Item = String>) {
        let active: HashSet<String> = scopes.into_iter().collect();
        let ended: Vec<String> = self.budgets.keys().filter(|scope| !active.contains(*scope)).cloned().collect();
        self.active_scopes = Some(active);
        for scope in ended {
            self.drop_scope(&scope);
        }
    }

    fn refuses(&self, scope: &str, limit: usize) -> bool {
        limit == 0 || (!scope.is_empty() && self.active_scopes.as_ref().is_some_and(|active| !active.contains(scope)))
    }

    fn own(&mut self, key: &str, scope: &str, limit: usize, refresh: bool) {
        if self.refuses(scope, limit) {
            return;
        }
        if !self.budgets.contains_key(scope) {
            if self.budgets.len() == MAX_BUDGETS {
                let oldest = self.budgets.keys()[0].clone();
                self.drop_scope(&oldest);
            }
            self.budgets.insert(scope.to_owned(), IndexSet::new());
        }
        let mut dropped = Vec::new();
        if let Some(budget) = self.budgets.get_mut(scope) {
            if refresh {
                budget.shift_remove(key);
            }
            budget.insert(key.to_owned());
            while budget.len() > limit {
                dropped.extend(budget.shift_remove_index(0));
            }
        }
        for key in dropped {
            self.drop_unowned(&key);
        }
    }

    fn drop_unowned(&mut self, key: &str) {
        if !self.budgets.values().any(|budget| budget.contains(key)) {
            self.values.shift_remove(key);
        }
    }
}

/// The size and times of a file, as the numbers of a Node.js `Stats`. ASB saves them in its caches, so they are `f64`, as in JavaScript.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StatSignature {
    pub size: f64,
    pub mtime_ms: f64,
    pub dev: f64,
    pub ino: f64,
    pub ctime_ms: f64,
}

/// `statSignature(await stat(file))`, on each system. It follows a link.
pub fn path_signature(file: impl AsRef<Path>) -> io::Result<StatSignature> {
    let file = file.as_ref();
    #[cfg(windows)]
    let signature = windows::open_attributes(file).and_then(|file| windows::signature(&file));
    #[cfg(not(windows))]
    let signature = uninterrupted(|| std::fs::metadata(file)).map(|info| stat_signature(&info));
    signature.with_path("stat", file)
}

/// `statSignature(await handle.stat())`, on each system.
pub fn file_signature(file: &File) -> io::Result<StatSignature> {
    #[cfg(windows)]
    let signature = windows::signature(file);
    #[cfg(not(windows))]
    let signature = uninterrupted(|| file.metadata()).map(|info| stat_signature(&info));
    signature.with_call("fstat")
}

/// `sameFileSignature(a, b)` is `a == b`.
#[cfg(unix)]
pub fn stat_signature(info: &Metadata) -> StatSignature {
    use std::os::unix::fs::MetadataExt;
    StatSignature {
        size: info.size() as f64,
        mtime_ms: mtime_ms(info),
        dev: info.dev() as f64,
        ino: info.ino() as f64,
        ctime_ms: node_ms(info.ctime(), info.ctime_nsec()),
    }
}

/// Only the size and the time: std gives no file ID, no volume, and no change time of a `Metadata` on Windows. Use `path_signature` or
/// `file_signature` in code that also runs there.
#[cfg(not(unix))]
pub fn stat_signature(info: &Metadata) -> StatSignature {
    StatSignature { size: info.len() as f64, mtime_ms: mtime_ms(info), ..StatSignature::default() }
}

/// `stats.mtimeMs`
#[cfg(unix)]
pub fn mtime_ms(info: &Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    node_ms(info.mtime(), info.mtime_nsec())
}

#[cfg(windows)]
pub fn mtime_ms(info: &Metadata) -> f64 {
    use std::os::windows::fs::MetadataExt;
    file_time_ms(info.last_write_time().cast_signed())
}

/// A Windows FILETIME (100 ns from 1601) as Node.js gives it.
#[cfg(any(windows, test))]
fn file_time_ms(ticks: i64) -> f64 {
    const TICKS: i64 = 10_000_000;
    let since_1970 = ticks - 11_644_473_600 * TICKS;
    node_ms(since_1970.div_euclid(TICKS), since_1970.rem_euclid(TICKS) * 100)
}

/// The same operations as in Node.js, so that the result has the same bits.
fn node_ms(seconds: i64, nanoseconds: i64) -> f64 {
    seconds as f64 * 1000.0 + nanoseconds as f64 / 1_000_000.0
}

#[cfg(windows)]
pub(crate) mod windows {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FileBasicInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    use super::{StatSignature, file_time_ms};

    /// Opens a file or folder as `stat` of Node.js does. `std::fs::metadata` also accepts an app execution alias, and this gives
    /// ERROR_CANT_ACCESS_FILE for it.
    pub(crate) fn open_attributes(file: &Path) -> io::Result<File> {
        OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(file)
    }

    #[allow(unsafe_code)]
    pub(super) fn signature(file: &File) -> io::Result<StatSignature> {
        let mut ids = BY_HANDLE_FILE_INFORMATION::default();
        let mut times = FILE_BASIC_INFO::default();
        let times_size = size_of::<FILE_BASIC_INFO>() as u32;
        let handle = file.as_raw_handle();
        // std gives these values only in nightly Rust. The file is open during both calls, and each call fills one struct of the size that
        // it gets. The first call has the 32-bit volume number and the 64-bit file ID of Node.js, on each file system.
        let done = unsafe {
            GetFileInformationByHandle(handle, &mut ids) != 0
                && GetFileInformationByHandleEx(handle, FileBasicInfo, (&raw mut times).cast(), times_size) != 0
        };
        if !done {
            return Err(io::Error::last_os_error());
        }
        let wide = |high: u32, low: u32| (u64::from(high) << 32 | u64::from(low)) as f64;
        Ok(StatSignature {
            size: wide(ids.nFileSizeHigh, ids.nFileSizeLow),
            mtime_ms: file_time_ms(times.LastWriteTime),
            dev: f64::from(ids.dwVolumeSerialNumber),
            ino: wide(ids.nFileIndexHigh, ids.nFileIndexLow),
            ctime_ms: file_time_ms(times.ChangeTime),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::file_time_ms;

    /// The same times as in `file_times_have_the_bits_of_node`, in the 100 ns of Windows.
    #[test]
    fn a_windows_file_time_has_the_bits_of_node() {
        const EPOCH: i64 = 116_444_736_000_000_000;
        assert_eq!(file_time_ms(EPOCH), 0.0);
        assert_eq!(file_time_ms(EPOCH + 17_848_144_969_279_895), 1_784_814_496_927.989_5);
        assert_eq!(file_time_ms(EPOCH - 15_000), -1.5);
        // A volume with no change time.
        assert_eq!(file_time_ms(0), -11_644_473_600_000.0);
    }
}
