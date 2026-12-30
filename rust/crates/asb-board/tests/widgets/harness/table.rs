use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asb_board::activity::table::TableHost;
use asb_board::logic::activity_css::{guarded_machine_hue, window_palette};
use asb_board::logic::activity_text::ActivityPalette;
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::messages::Message;
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::row::Row;
use asb_board::ui::helpers::native_colors;
use gtk::prelude::*;
use serde_json::{Value, json};

const NOW_MS: f64 = 1_784_028_600_000.0;

fn starts_ms() -> Vec<Value> {
    (0..24).map(|i| json!(NOW_MS as i64 - (24 - i) * 3_600_000)).collect()
}

pub fn make_empty_reply() -> Row {
    json!({
        "nowMs": NOW_MS as i64,
        "machines": [
            {"machineId": "desk", "name": "Desk", "state": "local"},
            {"machineId": "laptop", "name": "Laptop", "state": "online"},
            {"machineId": "studio", "name": "Studio", "state": "offline"},
        ],
        "seats": [],
        "messages": [],
        "buckets": {"unit": "hour", "startsMs": starts_ms()},
    })
    .as_object()
    .unwrap()
    .clone()
}

pub fn make_rich_reply(alt: bool) -> Row {
    let machines = json!([
        {"machineId": "desk", "name": "Desk", "state": "local"},
        {"machineId": "laptop", "name": "Laptop", "state": "online"},
        {"machineId": "studio", "name": "Studio", "state": "online"},
        {"machineId": "archive", "name": "Archive", "state": "offline"},
    ]);
    let seats = if !alt {
        json!([
            {"id": "s0", "title": "release-plan", "app": "codex", "machineId": "desk", "order": 0},
            {"id": "s1", "title": "parser-review", "app": "claude", "machineId": "desk", "order": 1},
            {"id": "s2", "title": "very-long-session-title-over-twenty-four-chars", "app": "opencode", "machineId": "desk", "order": 2},
            {"id": "s3", "title": "docs", "app": "codex", "machineId": "laptop", "order": 3},
            {"id": "s4", "title": "build.pipeline.check", "app": "claude", "machineId": "laptop", "order": 4},
            {"id": "s5", "title": "ui_polish_pass", "app": "opencode", "machineId": "laptop", "order": 5},
            {"id": "s6", "title": "render-farm", "app": "antigravity", "machineId": "studio", "order": 6},
            {"id": "s7", "title": "alpha beta gamma", "app": "pi", "machineId": "studio", "order": 7},
            {"id": "s8", "title": "nightly-audit", "app": "mcode", "machineId": "studio", "order": 8},
            {"id": "s9", "title": "short", "app": "", "machineId": "archive", "order": 9},
            {"id": "s10", "title": "cold-backup-node", "app": "codex", "machineId": "archive", "order": 10},
            {"id": "unknown:archive", "title": "", "app": "", "machineId": "archive", "order": 11},
        ])
    } else {
        json!([
            {"id": "s0", "title": "release-plan", "app": "codex", "machineId": "desk", "order": 0},
            {"id": "s1", "title": "parser-review", "app": "claude", "machineId": "desk", "order": 1},
            {"id": "s12", "title": "new-arrival-one", "app": "claude", "machineId": "desk", "order": 2},
            {"id": "s3", "title": "docs", "app": "codex", "machineId": "laptop", "order": 3},
            {"id": "s4", "title": "build.pipeline.check", "app": "claude", "machineId": "laptop", "order": 4},
            {"id": "s5", "title": "ui_polish_pass", "app": "opencode", "machineId": "laptop", "order": 5},
            {"id": "s6", "title": "render-farm", "app": "antigravity", "machineId": "studio", "order": 6},
            {"id": "s7", "title": "alpha beta gamma", "app": "pi", "machineId": "studio", "order": 7},
            {"id": "s13", "title": "new-arrival-two", "app": "opencode", "machineId": "studio", "order": 8},
            {"id": "s9", "title": "short", "app": "", "machineId": "archive", "order": 9},
            {"id": "s10", "title": "cold-backup-node", "app": "codex", "machineId": "archive", "order": 10},
            {"id": "unknown:archive", "title": "", "app": "", "machineId": "archive", "order": 11},
        ])
    };
    let mut msgs: Vec<Value> = Vec::new();
    let mut mid = 0usize;
    let mut add = |a: &str, b: &str, count: usize, status: &str, bucket_off: i64, fl: &str, tl: &str| {
        let base = NOW_MS as i64 - bucket_off * 3_600_000 + 60_000;
        for i in 0..count {
            msgs.push(json!({
                "id": format!("m{mid}"),
                "from": a,
                "to": b,
                "atMs": base + i as i64 * 1000,
                "status": status,
                "reason": if status == "not-sent" { "Machine offline" } else { "" },
                "fromLabel": fl,
                "toLabel": tl,
            }));
            mid += 1;
        }
    };
    add("s0", "s1", 40, "accepted", 1, "", "");
    add("s1", "s0", 35, "accepted", 1, "", "");
    add("s0", "s6", 65, "accepted", 2, "", "");
    add("s6", "s0", 55, "written", 2, "", "");
    add("s1", "s4", 18, "accepted", 3, "", "");
    add("s4", "s1", 12, "accepted", 3, "", "");
    add("s4", "s1", 2, "not-sent", 3, "", "");
    add("s1", "s4", 1, "not-sent", 3, "", "");
    add("s3", "s7", 24, "accepted", 4, "", "");
    add("s7", "s3", 10, "held", 4, "", "");
    add("s7", "s3", 3, "not-sent", 4, "", "");
    add("s5", "s10", 8, "not-sent", 5, "", "");
    add("s10", "s5", 4, "not-sent", 5, "", "");
    add("s0", "s9", 5, "accepted", 6, "", "");
    add("s9", "s0", 2, "unknown", 6, "", "");
    add("unknown:archive", "s3", 6, "accepted", 7, "beta-helper", "");
    add("s3", "unknown:archive", 4, "accepted", 7, "", "gamma-helper");
    add("s10", "s9", 3, "accepted", 8, "", "");
    if !alt {
        add("s2", "s8", 22, "accepted", 2, "", "");
        add("s8", "s2", 14, "accepted", 2, "", "");
        add("s2", "s5", 7, "accepted", 5, "", "");
        add("s8", "s6", 9, "accepted", 4, "", "");
    } else {
        add("s12", "s13", 15, "accepted", 1, "", "");
        add("s13", "s12", 11, "accepted", 1, "", "");
        add("s12", "s4", 6, "accepted", 2, "", "");
    }
    json!({
        "nowMs": NOW_MS as i64,
        "machines": machines,
        "seats": seats,
        "messages": msgs,
        "buckets": {"unit": "hour", "startsMs": starts_ms()},
    })
    .as_object()
    .unwrap()
    .clone()
}

pub struct SceneTableHost {
    pub window: gtk::Window,
    pub palette: RefCell<Rc<ActivityPalette>>,
    pub text_scale: Cell<f64>,
    pub thread: RefCell<Option<Thread>>,
    pub messages: RefCell<(u64, Rc<Vec<Message>>)>,
    pub reader: gtk::Box,
    pub center_renders: Cell<usize>,
    pub size_changes: Cell<usize>,
    pub opened: RefCell<Vec<Thread>>,
    pub backs: Cell<usize>,
    pub closes: Cell<usize>,
}

impl SceneTableHost {
    pub fn new(colors: Option<ThemeColors>, scale: f64) -> Rc<Self> {
        let window = gtk::Window::new();
        let is_custom = colors.is_some();
        let theme = colors.unwrap_or_else(|| native_colors(&window));
        let palette = Rc::new(window_palette(&theme, is_custom));
        let reader = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).visible(false).build();
        reader.append(&gtk::Label::new(Some("Small table reader")));
        Rc::new(Self {
            window,
            palette: RefCell::new(palette),
            text_scale: Cell::new(scale),
            thread: RefCell::new(None),
            messages: RefCell::new((0, Rc::new(Vec::new()))),
            reader,
            center_renders: Cell::new(0),
            size_changes: Cell::new(0),
            opened: RefCell::new(Vec::new()),
            backs: Cell::new(0),
            closes: Cell::new(0),
        })
    }

    pub fn set_messages(&self, msgs: Vec<Message>) {
        let mut slot = self.messages.borrow_mut();
        slot.0 += 1;
        slot.1 = Rc::new(msgs);
    }
}

impl TableHost for SceneTableHost {
    fn palette(&self) -> Rc<ActivityPalette> {
        self.palette.borrow().clone()
    }
    fn text_scale(&self) -> f64 {
        self.text_scale.get()
    }
    fn machine_hue(&self, index: usize) -> String {
        guarded_machine_hue(&self.palette.borrow(), index)
    }
    fn thread(&self) -> Option<Thread> {
        self.thread.borrow().clone()
    }
    fn messages(&self) -> (u64, Rc<Vec<Message>>) {
        let slot = self.messages.borrow();
        (slot.0, Rc::clone(&slot.1))
    }
    fn reader(&self) -> Option<gtk::Widget> {
        Some(self.reader.clone().upcast())
    }
    fn open_thread(&self, thread: Thread) {
        self.opened.borrow_mut().push(thread.clone());
        self.thread.replace(Some(thread));
    }
    fn back_thread(&self) {
        self.backs.set(self.backs.get() + 1);
        self.thread.replace(None);
    }
    fn close_thread(&self) {
        self.closes.set(self.closes.get() + 1);
        self.thread.replace(None);
    }
    fn render_center(&self) {
        self.center_renders.set(self.center_renders.get() + 1);
    }
    fn table_size_changed(&self) {
        self.size_changes.set(self.size_changes.get() + 1);
    }
}
