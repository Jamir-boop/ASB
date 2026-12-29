//! `fs.watch` of Node.js 24 on Windows: `ReadDirectoryChangesW` with the flags and the event rules of libuv.

use super::WatchEvent;

/// `FILE_ACTION_*`
const REMOVED: u32 = 2;
const MODIFIED: u32 = 3;
const RENAMED_OLD_NAME: u32 = 4;

/// One `FILE_NOTIFY_INFORMATION`.
#[derive(Debug, PartialEq, Eq)]
struct Change {
    action: u32,
    /// The path below the watched folder.
    name: String,
}

impl Change {
    /// The name can be the short form of a file that is still there.
    fn can_have_long_name(&self) -> bool {
        !matches!(self.action, REMOVED | RENAMED_OLD_NAME)
    }

    fn into_event(self) -> WatchEvent {
        let name = Some(self.name);
        if self.action == MODIFIED { WatchEvent::Change(name) } else { WatchEvent::Rename(name) }
    }
}

/// The records of one read: the place of the next one (0 for the last), the action, the length of the name in bytes, and the name in UTF-16.
fn changes_of(bytes: &[u8]) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut rest = Some(bytes);
    while let Some(record) = rest {
        let number = |at: usize| Some(u32::from_ne_bytes(record.get(at..at + 4)?.try_into().ok()?));
        let (Some(next), Some(action), Some(length)) = (number(0), number(4), number(8)) else { break };
        let Some(name) = record.get(12..12 + length as usize) else { break };
        let units: Vec<u16> = name.as_chunks().0.iter().map(|unit| u16::from_ne_bytes(*unit)).collect();
        changes.push(Change { action, name: String::from_utf16_lossy(&units) });
        rest = record.get(next as usize..).filter(|_| next > 0);
    }
    changes
}

#[cfg(windows)]
pub use system::SystemWatch;

#[cfg(windows)]
mod system {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, mpsc as std_mpsc};
    use std::thread;

    use asb_core::path;
    use asb_core::runtime_text::SystemCall as _;
    use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
    use tokio::task::{AbortHandle, spawn_local};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
        FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_ACCESS, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY,
        FILE_NOTIFY_CHANGE_SIZE, GetLongPathNameW, ReadDirectoryChangesW,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};

    use super::super::{FileWatch, OnEvent, Watch, WatchEvent};
    use super::{Change, changes_of};

    const FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_LAST_ACCESS
        | FILE_NOTIFY_CHANGE_CREATION
        | FILE_NOTIFY_CHANGE_SECURITY;

    /// `uv_directory_watcher_buffer_size` in words, because the records need their alignment.
    const BUFFER_WORDS: usize = 4096 / size_of::<u32>();

    #[derive(Default)]
    pub struct SystemWatch;

    /// The end of a watch: its thread stops, and events on their way go nowhere.
    struct Watching {
        stop: Arc<OwnedHandle>,
        events: AbortHandle,
    }

    impl FileWatch for SystemWatch {
        fn watch(&self, path: &str, recursive: bool, on_event: OnEvent) -> io::Result<Watch> {
            let folder = OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
                .open(path)
                .with_path("watch", path)?;
            let stop = Arc::new(new_event()?);
            let (sender, mut receiver) = unbounded_channel();
            let (started, start) = std_mpsc::channel();
            let reader = Reader { folder, root: path.to_owned(), recursive, ready: new_event()?, stop: stop.clone() };
            thread::Builder::new().name("asb-watch".to_owned()).spawn(move || reader.run(&started, &sender))?;
            // The system keeps the changes from the first read on, so it must have started before the caller goes on.
            start.recv().map_err(io::Error::other)?.with_path("watch", path)?;
            let events = spawn_local(async move {
                while let Some(event) = receiver.recv().await {
                    on_event(event);
                }
            });
            Ok(Box::new(Watching { stop, events: events.abort_handle() }))
        }
    }

    impl Drop for Watching {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            self.events.abort();
            // std has no event object. The handle is open as long as this value.
            unsafe { SetEvent(self.stop.as_raw_handle()) };
        }
    }

    /// An event object that stays set until something resets it.
    #[allow(unsafe_code)]
    fn new_event() -> io::Result<OwnedHandle> {
        // std has no event object. A handle that is not null is new and belongs to nobody else.
        unsafe {
            let handle = CreateEventW(null(), 1, 0, null());
            if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(OwnedHandle::from_raw_handle(handle)) }
        }
    }

    /// The thread of one watch.
    struct Reader {
        folder: File,
        root: String,
        recursive: bool,
        ready: OwnedHandle,
        stop: Arc<OwnedHandle>,
    }

    impl Reader {
        fn run(&self, started: &std_mpsc::Sender<io::Result<()>>, sender: &UnboundedSender<WatchEvent>) {
            let mut is_first = true;
            let mut start = |result: io::Result<()>| {
                let is_ok = result.is_ok();
                if is_first {
                    let _ = started.send(result);
                } else if !is_ok {
                    let _ = sender.send(WatchEvent::Failed);
                }
                is_first = false;
                is_ok
            };
            while let Some(read) = self.read(&mut start) {
                let Ok(bytes) = read else {
                    let _ = sender.send(WatchEvent::Failed);
                    return;
                };
                if bytes.is_empty() {
                    // The buffer was too small: something changed, and nobody knows what.
                    let _ = sender.send(WatchEvent::Change(None));
                }
                for change in changes_of(&bytes) {
                    let _ = sender.send(self.with_long_name(change).into_event());
                }
            }
        }

        /// Waits for the next changes. `None`: the watch ended, or the read did not start.
        #[allow(unsafe_code)]
        fn read(&self, start: &mut impl FnMut(io::Result<()>) -> bool) -> Option<io::Result<Vec<u8>>> {
            let mut buffer = [0_u32; BUFFER_WORDS];
            let mut overlapped = OVERLAPPED { hEvent: self.ready.as_raw_handle(), ..OVERLAPPED::default() };
            let mut count = 0_u32;
            let folder = self.folder.as_raw_handle();
            // No used crate has these calls. The system writes `buffer` and `overlapped` until the read ends, and each way out of this block waits for
            // that end, or had no read. All handles are open as long as `self`.
            unsafe {
                let size = size_of_val(&buffer) as u32;
                let place = buffer.as_mut_ptr().cast();
                let recursive = i32::from(self.recursive);
                let is_started =
                    ReadDirectoryChangesW(folder, place, size, recursive, FILTER, null_mut(), &mut overlapped, None);
                if !start(if is_started == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }) {
                    return None;
                }
                let handles = [self.stop.as_raw_handle(), overlapped.hEvent];
                if WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 + 1 {
                    CancelIoEx(folder, &overlapped);
                    GetOverlappedResult(folder, &overlapped, &mut count, 1);
                    return None;
                }
                if GetOverlappedResult(folder, &overlapped, &mut count, 0) == 0 {
                    return Some(Err(io::Error::last_os_error()));
                }
            }
            Some(Ok(buffer.iter().flat_map(|word| word.to_ne_bytes()).take(count as usize).collect()))
        }

        fn with_long_name(&self, change: Change) -> Change {
            if !change.can_have_long_name() {
                return change;
            }
            let long_name = long_path(&path::join(&[&self.root, &change.name])).and_then(|long_path| {
                let prefix = long_path.get(..self.root.len())?;
                let rest = long_path.get(self.root.len()..)?.trim_start_matches('\\');
                (prefix.eq_ignore_ascii_case(&self.root) && !rest.is_empty()).then(|| rest.to_owned())
            });
            Change { name: long_name.unwrap_or(change.name), ..change }
        }
    }

    /// `GetLongPathNameW`; `None` for a file that is gone.
    #[allow(unsafe_code)]
    fn long_path(path: &str) -> Option<String> {
        let path: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain([0]).collect();
        let mut long_path = vec![0_u16; 32 * 1024];
        // std has no such call. `path` ends with a zero, and the system writes at most the length that it gets.
        let length =
            unsafe { GetLongPathNameW(path.as_ptr(), long_path.as_mut_ptr(), long_path.len() as u32) } as usize;
        let units = long_path.get(..length).filter(|units| !units.is_empty())?;
        Some(std::ffi::OsString::from_wide(units).to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(next: u32, action: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_ne_bytes).collect();
        let mut record = [next, action, name.len() as u32].map(u32::to_ne_bytes).concat();
        record.extend(name);
        record.resize(record.len().next_multiple_of(4).max(next as usize), 0);
        record
    }

    #[test]
    fn the_records_of_a_read_give_the_events_of_libuv() {
        let bytes = [record(20, 1, "a é"), record(24, 3, "sub\\b"), record(28, 4, "old"), record(0, 5, "new")].concat();
        let events: Vec<_> = changes_of(&bytes).into_iter().map(Change::into_event).collect();
        let name = |name: &str| Some(name.to_owned());
        assert_eq!(
            events,
            [
                WatchEvent::Rename(name("a é")),
                WatchEvent::Change(name("sub\\b")),
                WatchEvent::Rename(name("old")),
                WatchEvent::Rename(name("new"))
            ]
        );
    }

    #[test]
    fn a_read_with_no_or_a_cut_record_ends() {
        assert_eq!(changes_of(&[]), []);
        let bytes = record(0, 3, "name");
        for length in 0..bytes.len() {
            assert_eq!(changes_of(&bytes[..length]), [], "{length}");
        }
        assert_eq!(changes_of(&record(4096, 2, "gone")).len(), 1);
        let has_long_name = |action| Change { action, name: String::new() }.can_have_long_name();
        assert_eq!([1, 2, 3, 4, 5].map(has_long_name), [true, false, true, false, true]);
    }
}
