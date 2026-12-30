use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use adw::prelude::*;
use asb_board::logic::row::Row;
use asb_board::prefs::{ConnectorReply, Done, EditorOwner, FileReply, Preferences, Step};
use asb_board::ui::host::Owner;
use gtk::{gdk, gio, glib};
use serde_json::{Value, json};

use super::{run_idle_work, wait_until};
use crate::host::Host;

/// A request that waits for its reply
struct Waiting {
    step: usize,
    path: String,
    line: String,
    reply: Sender<(u16, String)>,
}

#[derive(Default)]
struct Requests {
    lines: Vec<String>,
    waiting: Vec<Waiting>,
    step: usize,
}

/// The threads of this program that have the name of the main thread: one for each request that runs, and some of the libraries.
#[allow(clippy::disallowed_methods)] // The order does not count.
fn threads() -> HashSet<OsString> {
    let name = |thread: &Path| std::fs::read(thread.join("comm")).ok();
    let main = name(Path::new("/proc/self/task").join(std::process::id().to_string()).as_path());
    let threads = std::fs::read_dir("/proc/self/task").unwrap().map(|thread| thread.unwrap());
    threads.filter(|thread| name(&thread.path()) == main).map(|thread| thread.file_name()).collect()
}

/// A made-up engine. Each request waits for its reply, in the order of the steps, and those of one step in the order of their routes.
pub struct HeldEngine {
    pub base: String,
    requests: Arc<Mutex<Requests>>,
    old_threads: HashSet<OsString>,
}

impl HeldEngine {
    pub fn new() -> Self {
        let old_threads = threads();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Requests::default()));
        let shared = requests.clone();
        let thread = || std::thread::Builder::new().name("asb-engine".into());
        let accept = move || {
            for connection in listener.incoming().flatten() {
                let requests = shared.clone();
                thread().spawn(move || answer(connection, port, &requests)).unwrap();
            }
        };
        thread().spawn(accept).unwrap();
        Self { base: format!("http://127.0.0.1:{port}"), requests, old_threads }
    }

    pub fn waiting(&self) -> usize {
        self.requests.lock().unwrap().waiting.len()
    }

    pub fn has_request(&self, path: &str) -> bool {
        self.sync();
        self.requests.lock().unwrap().waiting.iter().any(|waiting| waiting.path == path)
    }

    /// Answers the newest request for the path, and gives its line.
    #[track_caller]
    pub fn reply(&self, path: &str, status: u16, reply: &Value) -> String {
        self.sync();
        let waiting = {
            let waiting = &mut self.requests.lock().unwrap().waiting;
            let paths: Vec<_> = waiting.iter().map(|waiting| waiting.path.clone()).collect();
            let number = paths.iter().rposition(|waiting| waiting == path);
            waiting.remove(number.unwrap_or_else(|| panic!("no request for {path}: {paths:?}")))
        };
        waiting.reply.send((status, reply.to_string())).unwrap();
        self.sync();
        waiting.line
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().lines.len()
    }

    /// The requests since the last call, which ends a step
    pub fn take_lines(&self) -> Vec<String> {
        let mut requests = self.requests.lock().unwrap();
        requests.step += 1;
        let mut lines = std::mem::take(&mut requests.lines);
        lines.sort();
        lines
    }

    fn is_quiet(&self) -> bool {
        threads().difference(&self.old_threads).count() == self.waiting()
    }

    /// Each request has its reply in the main loop, or waits here.
    #[track_caller]
    pub fn sync(&self) {
        loop {
            wait_until(|| self.is_quiet());
            let count = self.count();
            run_idle_work();
            if self.is_quiet() && count == self.count() {
                break;
            }
        }
        self.requests.lock().unwrap().waiting.sort_by(|a, b| (a.step, &a.path).cmp(&(b.step, &b.path)));
    }
}

fn answer(mut connection: TcpStream, port: u16, requests: &Mutex<Requests>) -> Option<()> {
    let mut reader = BufReader::new(connection.try_clone().ok()?);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        match line.trim_end() {
            "" => break,
            line => head.push(line.to_owned()),
        }
    }
    let start = head.first()?.strip_suffix(" HTTP/1.1")?.to_owned();
    let headers: Vec<_> = head[1..].iter().filter_map(|line| line.split_once(": ")).collect();
    let length = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
    let mut body = vec![0; length.map_or(0, |(_, length)| length.parse().unwrap())];
    reader.read_exact(&mut body).ok()?;
    let mut headers: Vec<_> = headers.iter().map(|(name, value)| format!("{}={value}", name.to_lowercase())).collect();
    headers.sort();
    let line = format!("{start} [{}] {}", headers.join(" "), String::from_utf8_lossy(&body));
    let path = start.split_once(' ')?.1.to_owned();
    let (reply, replies) = channel();
    {
        let mut requests = requests.lock().unwrap();
        let line = line.replace(&format!(":{port}"), ":<port>");
        requests.lines.push(line.clone());
        let step = requests.step;
        requests.waiting.push(Waiting { step, path, line, reply });
    }
    let (status, reply) = replies.recv().ok()?;
    let length = reply.len();
    let head =
        format!("HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{reply}");
    connection.write_all(head.as_bytes()).ok()
}

/// The arguments of a command that runs, and what gets its reply
type Command = (Vec<String>, Done<ConnectorReply>);
/// A pending folder launch
type FolderLaunch = (Option<PathBuf>, Done<Result<(), glib::Error>>);
/// A pending usage file job: `(is_export, base, path, done)`
type FileJob = (bool, String, PathBuf, Done<Result<String, String>>);

/// The board of an editor, which writes its calls
pub struct FakeOwner {
    pub host: Rc<Host>,
    base: String,
    pub is_closed: Cell<bool>,
    pub calls: RefCell<Vec<String>>,
    pub inbox: RefCell<Vec<Row>>,
    pub commands: RefCell<Vec<Command>>,
    choosers: RefCell<Vec<Done<FileReply>>>,
    pub cancellables: RefCell<Vec<gio::Cancellable>>,
    pub chooser_filters: RefCell<Vec<(Vec<String>, Option<String>)>>,
    pub initial_names: RefCell<Vec<Option<String>>>,
    pub launches: RefCell<Vec<FolderLaunch>>,
    pub file_jobs: RefCell<Vec<FileJob>>,
}

impl FakeOwner {
    pub fn new(base: &str) -> Rc<Self> {
        Rc::new(Self {
            host: Host::new(&[], (100, 100)),
            base: base.into(),
            is_closed: Cell::default(),
            calls: RefCell::default(),
            inbox: RefCell::default(),
            commands: RefCell::default(),
            choosers: RefCell::default(),
            cancellables: RefCell::default(),
            chooser_filters: RefCell::default(),
            initial_names: RefCell::default(),
            launches: RefCell::default(),
            file_jobs: RefCell::default(),
        })
    }

    /// Gives the reply of the oldest file chooser.
    pub fn choose(&self, reply: FileReply) {
        let done = self.choosers.borrow_mut().remove(0);
        done(reply);
    }

    /// Gives the reply of the oldest folder launch.
    pub fn finish_launch(&self, reply: Result<(), glib::Error>) {
        let (_, done) = self.launches.borrow_mut().remove(0);
        done(reply);
    }

    /// Gives the reply of the oldest file job.
    pub fn finish_file_job(&self, reply: Result<String, String>) {
        let (_, _, _, done) = self.file_jobs.borrow_mut().remove(0);
        done(reply);
    }

    fn write(&self, line: String) {
        self.calls.borrow_mut().push(line);
    }
}

fn home() -> String {
    std::env::var("HOME").unwrap()
}

impl EditorOwner for FakeOwner {
    fn is_closed(&self) -> bool {
        self.is_closed.get()
    }

    fn base(&self) -> String {
        self.base.clone()
    }

    fn host(&self) -> Owner {
        self.host.owner()
    }

    fn refresh(&self) -> Step {
        self.write("refresh True".into());
        Ok(())
    }

    fn report_ui(&self) -> Step {
        self.write("report".into());
        Ok(())
    }

    fn inbox_accounts(&self) -> Vec<Row> {
        self.inbox.borrow().clone()
    }

    fn program(&self) -> Vec<String> {
        Vec::new()
    }

    fn run_connector(&self, arguments: Vec<String>, done: Done<ConnectorReply>) {
        self.write(format!("asb connector {}", json!(arguments)));
        self.commands.borrow_mut().push((arguments, done));
    }

    fn run_features(&self, arguments: Vec<String>, done: Done<ConnectorReply>) {
        self.write(format!("asb features {}", json!(arguments)));
        self.commands.borrow_mut().push((arguments, done));
    }

    fn open_uri(&self, _parent: &gtk::Window, url: &str) {
        self.write(format!("open {url}"));
    }

    fn choose_path(
        &self,
        chooser: &gtk::FileDialog,
        is_folder: bool,
        _parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<FileReply>,
    ) {
        let folder = chooser.initial_folder().and_then(|folder| folder.path());
        let folder = folder.map_or("None".into(), |folder| {
            let (home, folder) = (home(), folder.to_str().unwrap().to_owned());
            let run = Path::new(&home).parent().unwrap().to_str().unwrap();
            folder.replace(&home, "<home>").replace(run, "<run>")
        });
        let kind = if is_folder { "folder" } else { "file" };
        self.write(format!("choose {kind} {} {folder}", chooser.title()));
        self.cancellables.borrow_mut().push(cancellable.clone());
        let filters = chooser.filters().map_or_else(Vec::new, |list| {
            (0..list.n_items())
                .filter_map(|index| list.item(index)?.downcast::<gtk::FileFilter>().ok())
                .filter_map(|filter| filter.name().map(Into::into))
                .collect()
        });
        let default_filter = chooser.default_filter().and_then(|filter| filter.name().map(Into::into));
        self.chooser_filters.borrow_mut().push((filters, default_filter));
        self.choosers.borrow_mut().push(done);
    }

    fn save_path(
        &self,
        chooser: &gtk::FileDialog,
        _parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<FileReply>,
    ) {
        let initial_name = chooser.initial_name().map(Into::into);
        self.write(format!("save {} {}", chooser.title(), initial_name.as_deref().unwrap_or("None")));
        self.initial_names.borrow_mut().push(initial_name);
        self.cancellables.borrow_mut().push(cancellable.clone());
        self.choosers.borrow_mut().push(done);
    }

    fn launch_folder(
        &self,
        launcher: &gtk::FileLauncher,
        _parent: &gtk::Window,
        cancellable: &gio::Cancellable,
        done: Done<Result<(), glib::Error>>,
    ) {
        let path = launcher.file().and_then(|file| file.path());
        self.write(format!("launch {}", path.as_deref().and_then(Path::to_str).unwrap_or("None")));
        self.cancellables.borrow_mut().push(cancellable.clone());
        self.launches.borrow_mut().push((path, done));
    }

    fn run_file_job(&self, is_export: bool, base: String, path: PathBuf, done: Done<Result<String, String>>) -> Step {
        let kind = if is_export { "export" } else { "import" };
        self.write(format!("file_job {kind} {}", path.display()));
        self.file_jobs.borrow_mut().push((is_export, base, path, done));
        Ok(())
    }
}

/// A window for one page
pub struct FakePreferences {
    pub window: adw::Window,
    page: gtk::Box,
    pub is_closed: Cell<bool>,
    pub shown_sections: RefCell<Vec<String>>,
}

impl FakePreferences {
    pub fn new(width: i32) -> Rc<Self> {
        let window = adw::Window::builder().title("Preferences").default_width(width).default_height(700).build();
        window.set_size_request(420, 360);
        window.add_css_class("asb-column-flow");
        window.add_css_class("asb-preferences");
        let page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(16)
            .margin_top(20)
            .margin_bottom(20)
            .margin_start(20)
            .margin_end(20)
            .build();
        let scroll =
            gtk::ScrolledWindow::builder().child(&page).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
        window.set_content(Some(&scroll));
        window.add_breakpoint(adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 600px").unwrap()));
        Rc::new(Self { window, page, is_closed: Cell::default(), shown_sections: RefCell::default() })
    }

    pub fn weak(self: &Rc<Self>) -> Weak<dyn Preferences> {
        let preferences: Rc<dyn Preferences> = self.clone();
        Rc::downgrade(&preferences)
    }

    pub fn show(&self, editor: &gtk::Box) {
        self.page.append(editor);
        self.window.present();
        gtk::prelude::GtkWindowExt::set_focus(&self.window, gtk::Widget::NONE);
    }
}

impl Preferences for FakePreferences {
    fn window(&self) -> gtk::Window {
        self.window.clone().upcast()
    }

    fn is_closed(&self) -> bool {
        self.is_closed.get()
    }

    fn is_narrow(&self) -> bool {
        self.window.current_breakpoint().is_some()
    }

    fn show_section(&self, name: &str) {
        self.shown_sections.borrow_mut().push(name.into());
    }
}

/// An empty text when the clipboard has none, as at the start of a display.
pub fn clipboard_text() -> String {
    let text = Rc::new(RefCell::new(None));
    let read = text.clone();
    gdk::Display::default().unwrap().clipboard().read_text_async(gio::Cancellable::NONE, move |result| {
        read.replace(Some(result.ok().flatten().unwrap_or_default().to_string()));
    });
    wait_until(|| text.borrow().is_some());
    text.take().unwrap()
}

/// All widgets below one, in the order of the tree
pub fn widgets(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut found = vec![root.clone().upcast()];
    let mut next = root.first_child();
    while let Some(child) = next {
        found.append(&mut widgets(&child));
        next = child.next_sibling();
    }
    found
}
