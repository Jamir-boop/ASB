//! The board window against the baseline, with a made-up engine: the same steps as in `tests/fixtures/make-board-window-scenes.py`, line by line.
//! That file says what a line has.

use std::cell::RefCell;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use adw::prelude::*;
use asb_board::activity::ActivityWindows;
use asb_board::board::window::{BoardHooks, BoardStart, SwitchboardWindow};
use asb_board::logic::cards::times::now_ms;
use asb_board::logic::colors::ThemeColors;
use asb_board::net::events::BoardEvent;
use asb_board::net::request::set_source_token;
use asb_board::ui::helpers::rgba;
use gtk::{gdk, gio, glib};
use serde_json::{Value, json};

use crate::comparison::{accessible_text, clear_style, compare, is_same_environment};
use crate::engine::Engine;
use crate::harness::{FixedClock, png, settle, wait_until, without_new_threads};

pub static SCENES: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-window-scenes.json");
    let file = std::env::var_os("ASB_BOARD_WINDOW_SCENES").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});
pub const MINUTE: f64 = 60_000.0;
/// The clock of the scenes stands still, because the cards show times.
pub const NOW: i64 = 1_790_000_000_000 + 125 * 60_000;
pub const CUSTOM: [&str; 5] = ["#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"];
pub const TOKEN: &str = "abababababababababababababababababababababababababababababababab";

/// The Messages and Usage windows, which only write their calls
#[derive(Default)]
pub struct Activity(pub RefCell<Vec<String>>);

impl ActivityWindows for Activity {
    fn show_activity(&self, kind: &str, session: Option<&str>, title: Option<&str>) {
        let of_session = session.zip(title).map(|(session, title)| format!(" {session} {title}"));
        self.0.borrow_mut().push(format!("show {kind}{}", of_session.unwrap_or_default()));
    }

    fn set_palette(&self, colors: Option<&ThemeColors>) -> bool {
        self.0.borrow_mut().push(colors.map_or("GNOME".into(), |colors| colors.accent.clone()));
        true
    }

    fn destroy_hidden(&self) {
        self.0.borrow_mut().push("destroy hidden".into());
    }
}

thread_local! {
    static APPLICATION: adw::Application = {
        let flags = gio::ApplicationFlags::NON_UNIQUE;
        let application = adw::Application::builder().application_id("local.asb.WindowScenes").flags(flags).build();
        application.register(gio::Cancellable::NONE).unwrap();
        application
    };
}

pub fn application() -> adw::Application {
    APPLICATION.with(Clone::clone)
}

pub fn board_start(base: &str, folder: &Path) -> BoardStart {
    BoardStart {
        base: base.into(),
        theme_path: folder.join("theme.json"),
        layout_path: folder.join("layout.json"),
        dashboard: None,
        first_load: None,
        launcher: None,
        activity: Rc::new(Activity::default()),
        hooks: BoardHooks::default(),
    }
}

/// No request runs or waits.
pub fn is_idle(window: &SwitchboardWindow) -> bool {
    let state = window.state();
    let queue = &state.refresh.queue;
    let flags = [&queue.is_loading, &queue.is_queued, &state.palette.share.is_sending, &state.report.is_sending];
    let cards = &state.cards;
    let is_filling = cards.side_fill_tick.borrow().is_some()
        || cards.side_fill_frame.borrow().is_some()
        || cards.side_fill_idle.is_set();
    !is_filling && !flags.iter().any(|flag| flag.get())
}

/// As in the program of the baseline
const SKIPPED: [&str; 10] = [
    "name",
    "css-name",
    "scale-factor",
    "is-active",
    "cursor-position",
    "handle",
    "seat",
    "has-focus",
    "state-flags",
    "invisible-char",
];

pub fn quoted(text: &str) -> String {
    json!(text).to_string()
}

/// The lines of each step of a scene. The file has the text of a line only once.
fn expected_steps(scene: &str) -> Vec<(&'static str, Value)> {
    let line = |number: &Value| SCENES["lines"][number.as_u64().unwrap() as usize].clone();
    let steps = SCENES["scenes"][scene].as_array().unwrap_or_else(|| panic!("no scene {scene}"));
    let steps =
        steps.iter().map(|step| (step[0].as_str().unwrap(), step[1].as_array().unwrap().iter().map(line).collect()));
    steps.collect()
}

/// The value of a property of a simple type
fn shown(value: &glib::Value) -> Option<String> {
    let kind = value.type_();
    Some(if let Ok(value) = value.get::<bool>() {
        i32::from(value).to_string()
    } else if let Ok(value) = value.get::<f64>() {
        format!("{value:.4}")
    } else if let Ok(value) = value.get::<f32>() {
        format!("{value:.4}")
    } else if let Ok(value) = value.get::<Option<String>>() {
        quoted(&value.unwrap_or_default())
    } else if let Ok(value) = value.get::<i32>() {
        value.to_string()
    } else if let Ok(value) = value.get::<u32>() {
        value.to_string()
    } else if kind.is_a(glib::Type::ENUM) {
        glib::EnumValue::from_value(value)?.1.value().to_string()
    } else if kind.is_a(glib::Type::FLAGS) {
        value.transform::<u32>().unwrap().get::<u32>().unwrap().to_string()
    } else {
        return None;
    })
}

fn properties(item: &impl IsA<glib::Object>) -> String {
    let mut specs: Vec<_> = item.list_properties().iter().cloned().collect();
    specs.sort_by_key(|spec| spec.name());
    let mut text = String::new();
    for spec in specs {
        if SKIPPED.contains(&spec.name()) || !spec.flags().contains(glib::ParamFlags::READABLE) {
            continue;
        }
        // The time since the last scroll decides if an overlay scrollbar shows.
        if spec.name() == "opacity" && item.is::<gtk::Scrollbar>() {
            continue;
        }
        if let Some(value) = shown(&item.property_value(spec.name()))
            && Some(&value) != shown(spec.default_value()).as_ref()
        {
            write!(text, " {}={value}", spec.name()).unwrap();
        }
    }
    text
}

/// The class of GTK or Adwaita that the item is or extends
fn short_name(item: &impl IsA<glib::Object>) -> &'static str {
    let mut kind = item.type_();
    while !["Gtk", "Adw"].iter().any(|start| kind.name().starts_with(start)) {
        kind = kind.parent().unwrap();
    }
    kind.name()
}

pub fn tree(root: &gtk::Widget) -> Vec<String> {
    fn add(root: &gtk::Widget, widget: &gtk::Widget, depth: usize, lines: &mut Vec<String>) {
        let place = widget.compute_bounds(root).map_or("-".into(), |bounds| {
            let place = [bounds.x(), bounds.y(), bounds.width(), bounds.height()].map(|value| format!("{value:.2}"));
            place.join(",")
        });
        let mut classes: Vec<_> = widget.css_classes().iter().map(ToString::to_string).collect();
        // GTK keeps the classes in the order in which the program first used their names.
        classes.sort();
        let mut line = format!("{depth} {} {}.{} {place}", short_name(widget), widget.css_name(), classes.join("."));
        line += &properties(widget);
        let texts = [gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL, gtk::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION];
        for (name, property) in ["label", "description"].into_iter().zip(texts) {
            if let Some(text) = accessible_text(widget, property) {
                write!(line, " {name}={}", quoted(&text)).unwrap();
            }
        }
        let icon = widget.downcast_ref::<gtk::Image>().and_then(gtk::Image::gicon).and_downcast::<gio::FileIcon>();
        if let Some(name) = icon.and_then(|icon| icon.file().basename()) {
            write!(line, " file={}", name.display()).unwrap();
        }
        lines.push(line);
        for controller in widget.observe_controllers().iter::<glib::Object>().flatten() {
            lines.push(format!("{depth} + {}{}", short_name(&controller), properties(&controller)));
        }
        // A hidden tooltip keeps the look of the last one in the program, also of another window.
        let is_old_tooltip = short_name(widget) == "GtkTooltipWindow" && !widget.is_mapped();
        let mut next = widget.first_child().filter(|_| !is_old_tooltip);
        while let Some(child) = next {
            add(root, &child, depth + 1, lines);
            next = child.next_sibling();
        }
    }
    let mut lines = Vec::new();
    add(root, root, 0, &mut lines);
    lines
}

pub fn picture(window: &gtk::Widget) -> String {
    let snapshot = gtk::Snapshot::new();
    let (width, height) = (window.width(), window.height());
    gtk::WidgetPaintable::new(Some(window)).snapshot(&snapshot, width.into(), height.into());
    let png = png(snapshot.to_node(), [0.0, 0.0, width as f32, height as f32]);
    crate::comparison::keep_picture(&png);
    crate::comparison::short_hash(&png)
}

pub struct Scene {
    pub name: String,
    pub steps: Vec<(String, Vec<String>)>,
    engines: Vec<Engine>,
    pub folder: tempfile::TempDir,
    window: Option<SwitchboardWindow>,
    pub activity: Rc<Activity>,
    _clock: FixedClock,
}

impl Scene {
    pub fn new(name: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        // The name of a file is in the error texts, so it must not change with the folder.
        std::env::set_current_dir(folder.path()).unwrap();
        Self {
            name: name.into(),
            steps: Vec::new(),
            engines: vec![Engine::new()],
            folder,
            window: None,
            activity: Rc::default(),
            _clock: FixedClock::new(NOW),
        }
    }

    pub fn window(&self) -> &SwitchboardWindow {
        self.window.as_ref().unwrap()
    }

    pub fn engine(&self) -> &Engine {
        self.engines.last().unwrap()
    }

    pub fn open(&mut self) {
        let base = self.engines.last().map_or("http://127.0.0.1:1", |engine| &engine.base);
        let start = BoardStart { activity: self.activity.clone(), ..board_start(base, Path::new("")) };
        let window = SwitchboardWindow::new(&application(), start).unwrap();
        window.present();
        gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
        self.window = Some(window);
    }

    pub fn is_idle(&self) -> bool {
        is_idle(self.window()) && self.engines.iter().all(|engine| engine.open_streams() > 0)
    }

    /// Waits for the end of all requests, and takes the state.
    #[track_caller]
    pub fn step(&mut self, name: &str) {
        wait_until(|| self.is_idle());
        settle(self.window());
        wait_until(|| self.is_idle());
        // The tick would send more requests in a slow run.
        self.window().state().refresh.timer.stop();
        self.take(name, self.window().clone().upcast_ref());
    }

    pub fn requests(&self) -> Vec<String> {
        let client = &self.window().fixed().ui_client_id;
        let mut lines = Vec::new();
        for engine in &self.engines {
            let mut requests: Vec<_> =
                engine.take_requests().iter().map(|line| line.replace(client.as_str(), "<client>")).collect();
            requests.sort();
            lines.append(&mut requests);
        }
        lines
    }

    pub fn take(&mut self, name: &str, window: &gtk::Widget) {
        let mut lines = self.requests();
        lines.append(&mut tree(window));
        let mut actions: Vec<_> = self.window().list_actions().iter().map(ToString::to_string).collect();
        actions.sort();
        lines.extend(actions.iter().map(|name| format!("action {name}")));
        lines.push(format!("picture {}", picture(window)));
        self.steps.push((name.into(), lines));
    }

    #[track_caller]
    pub fn close(mut self) {
        self.window().close();
        wait_until(|| {
            self.engines.last().is_none_or(|engine| engine.requests().iter().any(|line| line.contains("\"closed\"")))
        });
        let requests = self.requests();
        self.steps.push(("close".into(), requests));
        self.window().destroy();
        std::env::set_current_dir("/").unwrap();
        let expected = expected_steps(&self.name);
        let names: Vec<_> = expected.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, self.steps.iter().map(|(name, _)| name).collect::<Vec<_>>());
        for ((name, lines), (_, expected)) in self.steps.iter().zip(&expected) {
            compare(&format!("{}, {name}", self.name), lines, expected);
        }
        drop(self.folder);
    }

    pub fn say_dashboard(&self, fields: Value, tag: Option<&'static str>) {
        self.engine().say_with("/api/dashboard", 200, &dashboard(fields), tag);
    }

    fn say_error(&self) {
        let error = json!({ "error": "The session files do not open." });
        self.engine().say_with("/api/dashboard", 500, &error, None);
    }

    pub fn read(&self) {
        self.window().refresh(false, false);
    }

    fn show_pages(&self) -> gtk::Widget {
        let window = adw::Window::builder().title("Preferences").default_width(460).default_height(1400).build();
        window.add_css_class("asb-column-flow");
        window.add_css_class("asb-preferences");
        let pages = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        pages.append(&self.window().pages().sessions);
        pages.append(&self.window().pages().appearance);
        window.set_content(Some(&pages));
        window.present();
        gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
        settle(&window);
        window.upcast()
    }

    fn take_theme_file(&mut self) {
        let theme = std::fs::read_to_string("theme.json");
        let lines = theme.map_or_else(|_| vec!["False".into()], |text| text.lines().map(str::to_owned).collect());
        self.steps.push(("theme.json".into(), lines));
    }
}

pub fn dashboard(fields: Value) -> Value {
    let mut dashboard = json!({
        "generatedAtMs": 1_790_000_000_000_u64,
        "persistentUnread": true,
        "providers": [{ "id": "codex", "provider": "codex", "label": "Codex", "message": "" }],
        "threads": [],
        "messages": [],
        "sourcesRevision": TOKEN,
        "refreshIntervalMs": 5000,
    });
    dashboard.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    dashboard
}

pub fn account([label, app, app_name, title]: [&str; 4], waiting: i32, age_ms: f64, senders: &[&str]) -> Value {
    let oldest = (now_ms() - age_ms) as i64;
    json!({ "label": label, "app": app, "appName": app_name, "title": title, "waiting": waiting, "oldestAtMs": oldest, "from": senders })
}

pub fn custom_theme(changes: Value) -> String {
    let mut colors = json!({ "background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372" });
    colors.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    json!({ "mode": "custom", "colors": colors }).to_string()
}

/// The settings of the scenes, until its end
pub struct Settings(bool);

impl Settings {
    pub fn new() -> Self {
        let settings = gtk::Settings::default().unwrap();
        let had_animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(false);
        settings.set_gtk_cursor_blink(false);
        set_source_token(TOKEN);
        clear_style();
        Self(had_animations)
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        gtk::Settings::default().unwrap().set_gtk_enable_animations(self.0);
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        set_source_token("");
        let _ = std::env::set_current_dir("/");
    }
}

pub fn the_reads_of_the_list_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = Scene::new("no engine");
    scene.engines.clear();
    scene.open();
    scene.step("start");
    scene.close();

    let mut scene = Scene::new("empty list, no change, and a forced read");
    scene.say_dashboard(json!({}), Some("\"one\""));
    scene.open();
    scene.step("start");
    scene.read();
    scene.step("304");
    scene.say_dashboard(json!({ "refreshIntervalMs": 2000, "sourcesRevision": "no revision" }), Some("\"two\""));
    scene.window().refresh(true, false);
    scene.window().refresh(true, false);
    scene.step("force");
    scene.close();

    let mut scene = Scene::new("a saved list and then a fresh one");
    scene.say_dashboard(json!({ "stale": true, "savedAtMs": now_ms() - 5.5 * MINUTE }), None);
    scene.open();
    scene.step("saved");
    scene.say_error();
    scene.read();
    scene.step("error");
    scene.say_dashboard(json!({ "stale": true, "savedAtMs": now_ms() as i64 - 30_000 }), None);
    scene.read();
    scene.step("young");
    scene.say_dashboard(json!({}), Some("\"fresh\""));
    scene.read();
    scene.step("fresh");
    scene.close();

    let mut scene = Scene::new("an error and then a good reply");
    scene.say_error();
    scene.open();
    scene.step("error");
    scene.say_dashboard(json!({}), None);
    scene.read();
    scene.step("good");
    scene.close();
}

pub fn the_engine_events_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = Scene::new("a reconnect");
    scene.say_dashboard(json!({}), Some("\"one\""));
    scene.open();
    scene.step("first engine");
    scene.engines.push(Engine::new());
    scene.say_dashboard(json!({}), Some("\"one\""));
    scene.window().reconnect(&scene.engine().base);
    scene.step("second engine");
    scene.close();

    let mut scene = Scene::new("a stream that holds the board");
    let connected = json!({ "version": 0, "reason": "connected", "sources": {}, "uiClient": true, "listEvents": true });
    scene.engine().set_stream(&format!("event: connected\ndata: {connected}\n\n"));
    scene.say_dashboard(json!({}), None);
    let work = account(["work", "chatgpt", "ChatGPT", "Work"], 2, 12.5 * MINUTE, &["one"]);
    scene.engine().say("/api/connector/inbox", &json!({ "accounts": [work] }));
    scene.open();
    // The stream sends each list change and holds the board, so the tick stops.
    wait_until(|| scene.window().widgets().inbox.button.is_visible() && !scene.window().state().refresh.timer.is_set());
    scene.step("no tick");
    scene.close();
}

pub fn a_system_that_gives_no_thread_leaves_the_same_window() {
    if !is_same_environment() || without_new_threads(|| ()).is_none() {
        return;
    }
    let _settings = Settings::new();
    let new_list = |revision: &str| {
        let providers = json!([{ "id": "codex", "message": "The Codex sessions do not open." }]);
        dashboard(json!({ "providers": providers, "sourcesRevision": revision.repeat(32) }))
            .as_object()
            .unwrap()
            .clone()
    };
    let mut scene = Scene::new("no free thread for the engine");
    scene.say_dashboard(json!({}), Some("\"one\""));
    scene.open();
    scene.step("start");
    let window = scene.window().clone();
    // The report of a new list
    without_new_threads(|| window.apply_dashboard(Some(new_list("cd")), None, Some("\"one\"".into()), false));
    settle(&window);
    scene.take("a list", window.upcast_ref());
    window.reconnect(&scene.engine().base);
    scene.step("the same engine");
    window.state().report.last.take();
    without_new_threads(|| window.tick());
    window.take_event(BoardEvent::Dashboard);
    wait_until(|| !scene.engine().requests().is_empty() && !window.state().refresh.queue.is_loading.get());
    settle(&window);
    scene.take("a tick and then an event", window.upcast_ref());
    scene.engines.push(Engine::new());
    scene.say_dashboard(json!({}), Some("\"one\""));
    without_new_threads(|| window.reconnect(&scene.engine().base));
    settle(&window);
    scene.take("another engine", window.upcast_ref());
    let _ = window.tick();
    wait_until(|| !scene.engine().requests().is_empty() && !window.state().refresh.queue.is_loading.get());
    settle(&window);
    scene.take("the next tick", window.upcast_ref());
    drop(window);
    scene.close();

    for name in ["apply", "reset"] {
        let mut scene = Scene::new(&format!("no free thread for the colors: {name}"));
        if name == "reset" {
            std::fs::write("theme.json", custom_theme(json!({}))).unwrap();
        }
        scene.say_dashboard(json!({}), None);
        scene.open();
        scene.step("start");
        let window = scene.window().clone();
        let pages = scene.show_pages();
        if name == "apply" {
            window.pages().theme_mode.set_selected(1);
            for (picker, color) in window.pages().color_buttons.iter().zip(CUSTOM) {
                picker.set_rgba(&rgba(color));
            }
            without_new_threads(|| window.apply_theme());
        } else {
            without_new_threads(|| window.reset_theme());
        }
        settle(&window);
        settle(&pages);
        scene.take("window", window.upcast_ref());
        scene.take("pages", &pages);
        scene.take_theme_file();
        pages.downcast_ref::<gtk::Window>().unwrap().destroy();
        drop(window);
        scene.close();
    }
}

pub fn the_inbox_and_the_notice_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = Scene::new("an inbox");
    scene.say_dashboard(json!({}), None);
    scene.open();
    scene.step("start");
    let accounts = [
        account(["duet", "claude-duet", "Claude Duet", "Team"], 1, 180.5 * MINUTE, &["one", "two"]),
        account(["work", "chatgpt", "ChatGPT", "Work"], 2, 12.5 * MINUTE, &["one"]),
        account(
            ["old", "other", "Other", "A title that does not fit in the width of its line"],
            3,
            0.0,
            &["a session with a long name", "two"],
        ),
        account(["empty", "chatgpt", "ChatGPT", "Empty"], 0, 0.0, &[]),
    ];
    scene.engine().say("/api/connector/inbox", &json!({ "accounts": accounts }));
    scene.window().refresh_inbox();
    let button = scene.window().widgets().inbox.button.clone();
    wait_until(|| button.is_visible());
    scene.step("three accounts");
    button.popup();
    wait_until(|| button.popover().unwrap().is_mapped());
    scene.step("open");
    let _ = scene.window().inbox_key(gdk::Key::Escape);
    gtk::prelude::GtkWindowExt::set_focus(scene.window(), gtk::Widget::NONE);
    scene.engine().say("/api/connector/inbox", &json!({ "accounts": [] }));
    scene.window().refresh_inbox();
    wait_until(|| !button.is_visible());
    scene.step("empty");
    scene.close();

    let mut scene = Scene::new("a notice");
    let providers = json!([
        { "id": "codex", "provider": "codex", "label": "Codex", "message": "The Codex sessions do not open." },
        { "id": "opencode", "provider": "opencode", "label": "OpenCode", "message": "" },
        { "id": "claude", "provider": "claude-desktop-code", "label": "Claude", "message": "Claude has no session folder, so its sessions are not here." },
    ]);
    scene.say_dashboard(json!({ "providers": providers }), None);
    scene.open();
    scene.step("two providers");
    scene.read();
    scene.step("the same again");
    scene.window().set_notice("A line that stays", false);
    scene.step("a fixed line");
    scene.say_dashboard(json!({}), None);
    scene.read();
    scene.step("no message");
    scene.say_dashboard(json!({ "providers": [{ "id": "codex", "message": "\0" }] }), None);
    scene.read();
    scene.step("a NUL");
    scene.close();
}

pub fn the_preferences_pages_and_the_colors_are_equal() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let mut scene = Scene::new("the pages of Preferences");
    scene.say_dashboard(json!({}), None);
    scene.open();
    scene.step("start");
    let pages = scene.show_pages();
    scene.take("GNOME colors", &pages);
    let window = scene.window().clone();
    window.pages().theme_mode.set_selected(1);
    window.apply_theme();
    scene.step("refused colors");
    scene.take("refused", &pages);
    for (picker, color) in window.pages().color_buttons.iter().zip(CUSTOM) {
        picker.set_rgba(&rgba(color));
    }
    settle(&pages);
    scene.take("changed", &pages);
    window.apply_theme();
    scene.step("custom colors");
    pages.add_css_class("asb-custom");
    settle(&pages);
    scene.take("custom", &pages);
    scene.take_theme_file();
    window.reset_theme();
    scene.step("reset");
    scene.take("reset pages", &pages);
    scene.take_theme_file();
    pages.downcast_ref::<gtk::Window>().unwrap().destroy();
    scene.close();

    let mut scene = Scene::new("another system style");
    scene.say_dashboard(json!({}), None);
    scene.open();
    scene.step("dark");
    let manager = adw::StyleManager::default();
    for (name, scheme) in [("light", adw::ColorScheme::ForceLight), ("dark again", adw::ColorScheme::ForceDark)] {
        manager.set_color_scheme(scheme);
        wait_until(|| !scene.engine().requests().is_empty());
        scene.step(name);
    }
    scene.close();
}

pub fn the_files_of_the_board_give_the_same_window() {
    if !is_same_environment() {
        return;
    }
    let _settings = Settings::new();
    let options = json!({
        "version": 1, "columnWidth": 300, "view": "comfortable", "cardLimit": 0, "copyKind": "name", "pet": "cat", "muteFor": "2h",
        "drawerFor": "1h", "zoom": 125, "backgroundCounts": true, "sounds": false, "foldedMachines": ["one"],
    });
    let few_colors = json!({ "mode": "custom", "colors": { "text": "#ffffff" } }).to_string();
    let files = [
        ("custom colors and options from the files", custom_theme(json!({ "accent": "#F3C66B" })), options.to_string()),
        ("damaged files: no JSON", "{".into(), "[1,".into()),
        ("damaged files: other values", r#"{"mode": "light"}"#.into(), r#"{"version": 1, "columnWidth": 100}"#.into()),
        (
            "damaged files: other colors",
            custom_theme(json!({ "text": "#333333" })),
            r#"{"version": 2, "columnWidth": 240}"#.into(),
        ),
        ("damaged files: other keys", few_colors, r#"{"version": 1, "columnWidth": 240, "view": "wide"}"#.into()),
    ];
    for (name, theme, layout) in files {
        let mut scene = Scene::new(name);
        std::fs::write("theme.json", theme).unwrap();
        std::fs::write("layout.json", layout).unwrap();
        scene.say_dashboard(json!({}), None);
        scene.open();
        scene.step("start");
        let pages = scene.show_pages();
        if name.starts_with("custom") {
            pages.add_css_class("asb-custom");
            settle(&pages);
        }
        scene.take("pages", &pages);
        pages.downcast_ref::<gtk::Window>().unwrap().destroy();
        scene.close();
    }

    let mut scene = Scene::new("folders in the place of the files");
    for name in ["theme.json", "layout.json"] {
        std::fs::create_dir(PathBuf::from(name)).unwrap();
    }
    scene.say_dashboard(json!({}), None);
    scene.open();
    scene.step("start");
    let pages = scene.show_pages();
    scene.take("pages", &pages);
    scene.window().apply_theme();
    settle(&pages);
    scene.take("apply", &pages);
    scene.window().reset_theme();
    settle(&pages);
    scene.take("reset", &pages);
    pages.downcast_ref::<gtk::Window>().unwrap().destroy();
    scene.close();
}
