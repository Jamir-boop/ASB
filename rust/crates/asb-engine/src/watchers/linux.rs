//! `fs.watch` of Node.js 24 on Linux: one inotify instance for the engine, as in libuv.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::rc::Rc;

use asb_core::runtime_text::SystemCall as _;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;
use tokio::io::unix::AsyncFd;
use tokio::task::{AbortHandle, spawn_local};

use super::{FileWatch, OnEvent, Watch, WatchEvent};

/// The watches of this system. The first watch opens the inotify instance; it needs the runtime of the engine.
#[derive(Default)]
pub struct SystemWatch(RefCell<Option<Reading>>);

/// The task that reads the events. It ends with this value.
struct Reading {
    inotify: Rc<Inotify>,
    task: AbortHandle,
}

struct Inotify {
    file: AsyncFd<OwnedFd>,
    /// By watch descriptor. Two paths of one folder have the same one.
    folders: RefCell<HashMap<i32, Folder>>,
    last_id: Cell<u64>,
}

struct Folder {
    /// The last part of the first watched path. An event of the folder itself has no name, and gets this one.
    name: String,
    handlers: Vec<(u64, OnEvent)>,
}

/// One handler of a folder. The last one that goes away ends the watch of the folder.
struct Handler {
    inotify: Rc<Inotify>,
    descriptor: i32,
    id: u64,
}

impl SystemWatch {
    #[allow(unsafe_code)]
    fn inotify(&self) -> io::Result<Rc<Inotify>> {
        let mut reading = self.0.borrow_mut();
        if let Some(reading) = &*reading {
            return Ok(reading.inotify.clone());
        }
        let file = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
        // tokio has no safe call for a file of another kind than its own. `file` owns the open number, and always gives the same one.
        let file = unsafe { AsyncFd::register(file) }?;
        let inotify = Rc::new(Inotify { file, folders: RefCell::default(), last_id: Cell::new(0) });
        let task = spawn_local(inotify.clone().read()).abort_handle();
        *reading = Some(Reading { inotify: inotify.clone(), task });
        Ok(inotify)
    }
}

impl FileWatch for SystemWatch {
    fn watch(&self, path: &str, _recursive: bool, on_event: OnEvent) -> io::Result<Watch> {
        const EVENTS: WatchFlags = WatchFlags::ATTRIB
            .union(WatchFlags::CREATE)
            .union(WatchFlags::MODIFY)
            .union(WatchFlags::DELETE)
            .union(WatchFlags::DELETE_SELF)
            .union(WatchFlags::MOVE_SELF)
            .union(WatchFlags::MOVED_FROM)
            .union(WatchFlags::MOVED_TO);
        let inotify = self.inotify().with_path("watch", path)?;
        let descriptor =
            inotify::add_watch(&inotify.file, path, EVENTS).map_err(io::Error::from).with_path("watch", path)?;
        let id = inotify.last_id.get() + 1;
        inotify.last_id.set(id);
        let name = || path.rsplit('/').next().unwrap_or_default().to_owned();
        let mut folders = inotify.folders.borrow_mut();
        let folder = folders.entry(descriptor).or_insert_with(|| Folder { name: name(), handlers: Vec::new() });
        folder.handlers.push((id, on_event));
        drop(folders);
        Ok(Box::new(Handler { inotify, descriptor, id }))
    }
}

impl Inotify {
    async fn read(self: Rc<Self>) {
        // An error here is the end of the runtime.
        while let Ok(mut ready) = self.file.readable().await {
            self.read_ready();
            ready.clear_ready();
        }
    }

    /// Reads until there are no more events.
    fn read_ready(&self) {
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.file, &mut buffer);
        loop {
            let (descriptor, flags, name) = match events.next() {
                Ok(event) => {
                    (event.wd(), event.events(), event.file_name().map(|name| name.to_string_lossy().into_owned()))
                }
                Err(Errno::INTR) => continue,
                Err(_) => return,
            };
            self.dispatch(descriptor, flags, name);
        }
    }

    /// One event of the system is one event of a watch: `rename` wins, also for an attribute of a folder, which has the flag `ISDIR`.
    fn dispatch(&self, descriptor: i32, flags: ReadFlags, name: Option<String>) {
        // An event of a watch that ended, or of a full queue: 1.26.0 reports none.
        let Some((name, handlers)) = self
            .folders
            .borrow()
            .get(&descriptor)
            .map(|folder| (name.unwrap_or_else(|| folder.name.clone()), folder.handlers.clone()))
        else {
            return;
        };
        let is_change = (ReadFlags::ATTRIB | ReadFlags::MODIFY).contains(flags);
        let event = if is_change { WatchEvent::Change(Some(name)) } else { WatchEvent::Rename(Some(name)) };
        for (id, on_event) in handlers {
            if self.has_handler(descriptor, id) {
                on_event(event.clone());
            }
        }
    }

    /// An event can end the other watches of its folder.
    fn has_handler(&self, descriptor: i32, id: u64) -> bool {
        self.folders
            .borrow()
            .get(&descriptor)
            .is_some_and(|folder| folder.handlers.iter().any(|(other, _)| *other == id))
    }
}

impl Drop for Handler {
    fn drop(&mut self) {
        let mut folders = self.inotify.folders.borrow_mut();
        let Some(folder) = folders.get_mut(&self.descriptor) else { return };
        folder.handlers.retain(|(id, _)| *id != self.id);
        if folder.handlers.is_empty() {
            folders.remove(&self.descriptor);
            // The system ended the watch of a deleted folder itself.
            let _ = inotify::remove_watch(&self.inotify.file, self.descriptor);
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.task.abort();
    }
}
