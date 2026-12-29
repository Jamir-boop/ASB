//! The editors of Preferences > Profiles, AI accounts, and Phone against the baseline, with a made-up engine, a made-up `asb connector`, and a made-up
//! file chooser. The steps are in the file that `tests/fixtures/make-board-preferences-scenes.py` makes, and that program says what a step is.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use adw::prelude::*;
use asb_board::logic::row::Row;
use asb_board::prefs::backup::UsageBackupEditor;
use asb_board::prefs::connector::AIAccountsEditor;
use asb_board::prefs::features::FeaturesEditor;
use asb_board::prefs::machines::MachinesEditor;
use asb_board::prefs::phone::PhoneEditor;
use asb_board::prefs::sources::AppSourcesEditor;
use asb_board::prefs::{ConnectorReply, Done, EditorOwner, FileReply, Preferences, Step};
use asb_board::ui::helpers::rgba;
use asb_board::ui::host::Owner;
use gtk::{gdk, gio, glib};
use serde_json::{Value, json};

use crate::comparison::{clear_style, compare, is_same_environment, short_hash, show_style};
use crate::harness::{FixedClock, run_for, run_idle_work, settle, wait_until};
use crate::host::Host;
use crate::window_scenes::{NOW, Settings, picture, tree};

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

    pub fn answer(&self, number: usize, status: u16, reply: &str) {
        let waiting = self.requests.lock().unwrap().waiting.remove(number);
        waiting.reply.send((status, reply.into())).unwrap();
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
    /// The Profiles editor, for the report
    profiles: RefCell<Weak<AppSourcesEditor>>,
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
            profiles: RefCell::default(),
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
        let report = self.profiles.borrow().upgrade().map(|editor| editor.report());
        let line = report.map_or("report".into(), |report| {
            let revision = report.revision.unwrap_or("None".into());
            format!("report {revision} {}", if report.is_dirty { "True" } else { "False" })
        });
        self.write(line);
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

enum Editor {
    Profiles(Rc<AppSourcesEditor>),
    Accounts(Rc<AIAccountsEditor>),
    Phone(Rc<PhoneEditor>),
    Machines(Rc<MachinesEditor>),
    Backup(Rc<UsageBackupEditor>),
    Features(Rc<FeaturesEditor>),
}

impl Editor {
    fn set_active(&self, is_active: bool) {
        match self {
            Self::Profiles(editor) => editor.set_active(is_active).unwrap(),
            Self::Accounts(editor) => editor.set_active(is_active).unwrap(),
            Self::Phone(editor) => editor.set_active(is_active).unwrap(),
            Self::Machines(editor) => editor.set_active(is_active).unwrap(),
            Self::Backup(editor) => editor.set_active(is_active).unwrap(),
            Self::Features(editor) => editor.set_active(is_active),
        }
    }

    fn close(&self) {
        match self {
            Self::Profiles(editor) => editor.close(),
            Self::Accounts(editor) => editor.close(),
            Self::Phone(editor) => editor.close(),
            Self::Machines(editor) => editor.close(),
            Self::Backup(editor) => editor.close(),
            Self::Features(editor) => editor.close(),
        }
    }

    fn profiles(&self) -> &AppSourcesEditor {
        let Self::Profiles(editor) = self else { panic!("another editor") };
        editor
    }

    fn accounts(&self) -> &AIAccountsEditor {
        let Self::Accounts(editor) = self else { panic!("another editor") };
        editor
    }

    fn backup(&self) -> &UsageBackupEditor {
        let Self::Backup(editor) = self else { panic!("another editor") };
        editor
    }
}

struct Scene {
    engine: HeldEngine,
    owner: Rc<FakeOwner>,
    preferences: Rc<FakePreferences>,
    editor: Editor,
    clock: Option<FixedClock>,
}

impl Scene {
    fn new(kind: &str, width: i32, is_light: bool) -> Self {
        let scheme = if is_light { adw::ColorScheme::ForceLight } else { adw::ColorScheme::ForceDark };
        adw::StyleManager::default().set_color_scheme(scheme);
        let clock = Some(FixedClock::new(NOW));
        let engine = HeldEngine::new();
        gdk::Display::default().unwrap().clipboard().set_text("start");
        let owner = FakeOwner::new(&engine.base);
        let preferences = FakePreferences::new(width);
        let editor = match kind {
            "profiles" => {
                let editor = AppSourcesEditor::new(owner.clone(), preferences.weak());
                owner.profiles.replace(Rc::downgrade(&editor));
                Editor::Profiles(editor)
            }
            "accounts" => Editor::Accounts(AIAccountsEditor::new(owner.clone(), preferences.weak())),
            "machines" => Editor::Machines(MachinesEditor::new(owner.clone(), preferences.weak())),
            "backup" => Editor::Backup(UsageBackupEditor::new(owner.clone(), preferences.weak())),
            "features" => Editor::Features(FeaturesEditor::new(owner.clone(), preferences.weak())),
            _ => Editor::Phone(PhoneEditor::new(owner.clone(), preferences.weak())),
        };
        preferences.show(match &editor {
            Editor::Profiles(editor) => editor.widget(),
            Editor::Accounts(editor) => editor.widget(),
            Editor::Phone(editor) => editor.widget(),
            Editor::Machines(editor) => editor.widget(),
            Editor::Backup(editor) => editor.widget(),
            Editor::Features(editor) => editor.widget(),
        });
        Self { engine, owner, preferences, editor, clock }
    }

    fn run(&mut self, step: &[Value]) {
        let name = step[0].as_str().unwrap();
        let number = |place: usize| step[place].as_i64().unwrap() as usize;
        let text = |place: usize| step[place].as_str().unwrap();
        let is_on = |place: usize| step[place].as_bool().unwrap();
        let widget = || widgets(&self.preferences.window).swap_remove(number(1));
        match name {
            "show" => {}
            "active" => self.editor.set_active(is_on(1)),
            "answer" => self.engine.answer(number(1), number(2) as u16, &text(3).replace("<home>", &home())),
            "finish" => {
                let (_, done) = self.owner.commands.borrow_mut().remove(number(1));
                done(match &step[2] {
                    Value::Object(reply) => Ok(reply.clone()),
                    error => Err(error.as_str().unwrap().into()),
                });
            }
            "chosen" => {
                let done = self.owner.choosers.borrow_mut().remove(number(1));
                done(match text(2) {
                    "dismissed" => Err(glib::Error::new(gtk::DialogError::Dismissed, "The chooser failed.")),
                    "failed" => Err(glib::Error::new(gtk::DialogError::Failed, "The chooser failed.")),
                    "cancelled" => Err(glib::Error::new(gio::IOErrorEnum::Cancelled, "The chooser failed.")),
                    "missing" => Err(glib::Error::new(gio::IOErrorEnum::NotFound, "The chooser failed.")),
                    address if address.contains("://") => Ok(gio::File::for_uri(address)),
                    path => Ok(gio::File::for_path(path.replace("<home>", &home()))),
                });
            }
            "launched" => {
                let (_, done) = self.owner.launches.borrow_mut().remove(number(1));
                done(match text(2) {
                    "ok" => Ok(()),
                    "cancelled" => Err(glib::Error::new(gio::IOErrorEnum::Cancelled, "Launch failed.")),
                    _ => Err(glib::Error::new(gio::IOErrorEnum::NotSupported, "Launch failed.")),
                });
            }
            "file_job" => {
                let (_, _, _, done) = self.owner.file_jobs.borrow_mut().remove(number(1));
                done(if is_on(2) { Ok(text(3).into()) } else { Err(text(3).into()) });
            }
            "response" => {
                let dialog = widget().downcast::<adw::AlertDialog>().unwrap();
                dialog.emit_by_name::<()>("response", &[&text(2)]);
                dialog.force_close();
            }
            "refresh_now" => {
                let _ = self.editor.backup().refresh_now();
            }
            "click" => widget().downcast::<gtk::Button>().unwrap().emit_clicked(),
            "row" => {
                let row = widget().downcast::<gtk::ListBoxRow>().unwrap();
                row.parent().unwrap().emit_by_name::<()>("row-activated", &[&row]);
            }
            "text" => widget().downcast::<adw::EntryRow>().unwrap().set_text(text(2)),
            "enter" => widget().emit_by_name::<()>("entry-activated", &[]),
            "set" => match (text(2), &step[3]) {
                (name, Value::Bool(is_on)) => widget().set_property(name, *is_on),
                ("value", value) => widget().set_property("value", value.as_f64().unwrap()),
                (name, value) => widget().set_property(name, value.as_u64().unwrap() as u32),
            },
            "color" => widget().downcast::<gtk::ColorDialogButton>().unwrap().set_rgba(&rgba(text(2))),
            "focus" => {
                widget().grab_focus();
            }
            "close dialog" => {
                let widget = widget();
                if let Ok(alert) = widget.clone().downcast::<adw::AlertDialog>() {
                    alert.force_close();
                } else {
                    widget.downcast::<adw::Dialog>().unwrap().close();
                }
            }
            "escape" => {
                let control = if is_on(1) { gdk::ModifierType::CONTROL_MASK } else { gdk::ModifierType::empty() };
                self.editor.profiles().dialog_key(gdk::Key::Escape, control);
            }
            "observe" => self.editor.profiles().observe_revision(step[1].as_str()).unwrap(),
            "cancel dialogs" => self.editor.profiles().cancel_dialogs().unwrap(),
            "surfaces" => {
                self.owner.host.has_light_surfaces.set(number(1) == 1);
                self.editor.profiles().update_marker_colors();
            }
            "inbox" => {
                let accounts = step[1].as_array().unwrap().iter().map(|item| item.as_object().unwrap().clone());
                self.owner.inbox.replace(accounts.collect());
                self.editor.accounts().update_inbox();
            }
            "refresh" => self.editor.accounts().connectors.refresh(),
            "poll" => match &self.editor {
                Editor::Phone(editor) => {
                    let _ = editor.poll_pairing();
                }
                Editor::Machines(editor) => {
                    let _ = editor.poll();
                }
                _ => panic!("no poll for this editor"),
            },
            "clock" => {
                // The end of the old one sets the real clock.
                self.clock.take();
                self.clock = Some(FixedClock::new(NOW + step[1].as_i64().unwrap()));
            }
            "wait" => run_for(number(1) as u64),
            "owner closed" => self.owner.is_closed.set(true),
            "close" => self.editor.close(),
            _ => panic!("no step {name}"),
        }
    }

    fn lines(&self) -> Vec<String> {
        let window = &self.preferences.window;
        self.engine.sync();
        // The scenes read the list and the phone themselves, so the time of a step does not count.
        match &self.editor {
            Editor::Profiles(_) | Editor::Features(_) => {}
            Editor::Accounts(editor) => editor.connectors.refresh_timer.stop(),
            Editor::Phone(editor) => editor.poll_timer.stop(),
            Editor::Machines(editor) => editor.poll_timer.stop(),
            Editor::Backup(editor) => editor.refresh_timer.stop(),
        }
        settle(window);
        let count = self.engine.count();
        self.engine.sync();
        if count != self.engine.count() {
            settle(window);
        }
        let mut lines = self.engine.take_lines();
        lines.append(&mut self.owner.calls.take());
        for section in self.preferences.shown_sections.take() {
            lines.push(format!("show_section {section}"));
        }
        lines.push(format!("clipboard {}", clipboard_text()));
        let focus = gtk::prelude::GtkWindowExt::focus(window);
        let place = focus.and_then(|focus| widgets(window).iter().position(|widget| *widget == focus));
        lines.push(format!("focus {}", place.map_or("None".into(), |place| place.to_string())));
        lines.extend(tree(window.upcast_ref()));
        lines.push(format!("picture {}", picture(window.upcast_ref())));
        // The home folder has another name in each run, and the length of a body counts it.
        for line in lines.iter_mut().filter(|line| line.contains(&home())) {
            if let Some((before, after)) = line.split_once("content-length=") {
                let rest = after.trim_start_matches(|digit: char| digit.is_ascii_digit());
                *line = format!("{before}content-length=<n>{rest}");
            }
            *line = line.replace(&home(), "<home>");
        }
        lines
    }
}

fn scenes_from(kind: &str, fixture: &str) {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let settings = gtk::Settings::default().unwrap();
    // The bar of an overlay goes away after some time.
    settings.set_gtk_overlay_scrolling(false);
    std::fs::create_dir_all(format!("{}/scene/folder", home())).unwrap();
    std::fs::write(format!("{}/scene/app", home()), "").unwrap();
    std::env::set_current_dir(format!("{}/scene", home())).unwrap();
    show_style(0);
    let file = std::env::var_os("ASB_BOARD_PREFERENCES_SCENES").unwrap_or(fixture.into());
    let data: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let line = |number: &Value| data["lines"][number.as_u64().unwrap() as usize].clone();
    let wanted = std::env::var("ASB_PREFERENCES_SCENE").unwrap_or_default();
    let mut failed = Vec::new();
    for made in data["scenes"].as_array().unwrap().iter().filter(|made| made["kind"] == kind) {
        let name = made["name"].as_str().unwrap();
        if !name.contains(&wanted) {
            continue;
        }
        // A focused entry that gets a new text gives up the PRIMARY selection and takes it again. In the same millisecond, the late X11 event of the
        // first one removes the new selection.
        settings.set_gtk_entry_select_on_focus(!name.contains("random"));
        let mut scene = Scene::new(kind, made["width"].as_i64().unwrap() as i32, made["light"].as_bool().unwrap());
        // The other scenes still say what is different.
        let is_equal = catch_unwind(AssertUnwindSafe(|| {
            for (number, step) in made["steps"].as_array().unwrap().iter().enumerate() {
                scene.run(step[0].as_array().unwrap());
                let lines = scene.lines();
                let place = format!("{name}, step {number}: {}", step[0]);
                match &step[1] {
                    // A random scene: `ASB_PREFERENCES_FULL=1` gives a file with its lines.
                    Value::String(hash) => assert_eq!(&short_hash(lines.join("\n").as_bytes()), hash, "{place}"),
                    expected => compare(&place, &lines, &expected.as_array().unwrap().iter().map(line).collect()),
                }
            }
        }));
        if is_equal.is_err() {
            failed.push(name);
        }
        scene.preferences.window.destroy();
        println!("{name}: {} steps", made["steps"].as_array().unwrap().len());
    }
    settings.set_gtk_entry_select_on_focus(true);
    settings.set_gtk_overlay_scrolling(true);
    clear_style();
    assert!(failed.is_empty(), "{failed:?} are different");
}

fn scenes(kind: &str) {
    scenes_from(kind, concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-preferences-scenes.json"));
}

fn p06_scenes(kind: &str) {
    scenes_from(kind, concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-preferences-p06-scenes.json"));
}

pub fn the_profiles_page_is_equal() {
    scenes("profiles");
}

pub fn the_accounts_page_is_equal() {
    scenes("accounts");
}

pub fn the_phone_page_is_equal() {
    scenes("phone");
}

pub fn the_machines_page_is_equal() {
    p06_scenes("machines");
}

pub fn the_backup_page_is_equal() {
    p06_scenes("backup");
}

pub fn the_features_page_is_equal() {
    p06_scenes("features");
}
