//! Scene comparison of P11 `ActivityWindow` and `RoundTable` against `tests/fixtures/make-board-activity-window-scenes.py`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::LazyLock;

use adw::prelude::*;
use asb_board::activity::table::{RoundTable, TableHost};
use asb_board::activity::window::{
    ActivityApp, ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl, SyncFetch,
};
use asb_board::logic::activity_css::{guarded_machine_hue, window_palette};
use asb_board::logic::activity_text::{ActivityPalette, MESSAGE_PERIODS};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::messages::round_table::ProxyKey;
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::messages::{MESSAGE_SEATS, Message, MessagesReply, Status, messages_view};
use asb_board::logic::py;
use asb_board::logic::row::{BadReply, Row};
use asb_board::net::request::ACTIVITY_NO_ENGINE;
use asb_board::ui::helpers::native_colors;
use gtk::glib::translate::IntoGlib;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::comparison::{accessible_text, clear_style, is_same_environment, short_hash};
use crate::harness::{node, png, run_idle_work, settle};

const NOW_MS: f64 = 1_784_028_600_000.0;

const TEST_SPEC: ActivitySpec = ActivitySpec {
    kind: "messages",
    title: "Test activity",
    route: "/api/activity/messages",
    periods: &MESSAGE_PERIODS,
    default_period: "7d",
    default_size: (968, 760),
    poll_seconds: 15,
};

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-activity-window-scenes.json");
    let file = std::env::var_os("ASB_BOARD_ACTIVITY_WINDOW_SCENES").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

fn custom_colors() -> ThemeColors {
    ThemeColors {
        background: "#171c22".into(),
        text: "#f0f2f5".into(),
        accent: "#f3c66b".into(),
        muted: "#b8c0cc".into(),
        divider: "#586372".into(),
    }
}

fn themes() -> [(&'static str, adw::ColorScheme, Option<ThemeColors>); 3] {
    [
        ("dark", adw::ColorScheme::ForceDark, None),
        ("light", adw::ColorScheme::ForceLight, None),
        ("custom", adw::ColorScheme::ForceDark, Some(custom_colors())),
    ]
}

const SCALES: [f64; 4] = [1.0, 1.25, 1.5, 2.0];

fn set_text_scale(scale: f64) {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_xft_dpi((scale * 96.0 * 1024.0).round() as i32);
    }
}

fn reset_display_state() {
    clear_style();
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_xft_dpi(-1);
        settings.set_gtk_enable_animations(true);
    }
}

fn snapshot_info(widget: &impl IsA<gtk::Widget>) -> (String, String) {
    let parent = widget.parent().unwrap();
    let bounds = widget.compute_bounds(&parent).unwrap();
    let Some(render_node) = node(widget) else {
        return ("-".into(), "-".into());
    };
    let node_hash = short_hash(&render_node.serialize());
    let rect = [
        bounds.x().floor() - 10.0,
        bounds.y().floor() - 10.0,
        widget.width() as f32 + 20.0,
        widget.height() as f32 + 20.0,
    ];
    let png_hash = short_hash(&png(Some(render_node), rect));
    (node_hash, png_hash)
}

fn sizes_str(widget: &impl IsA<gtk::Widget>) -> String {
    let h = gtk::Orientation::Horizontal;
    let v = gtk::Orientation::Vertical;
    let mh = <[i32; 4]>::from(widget.measure(h, -1));
    let mv = <[i32; 4]>::from(widget.measure(v, -1));
    let mw = <[i32; 4]>::from(widget.measure(v, widget.width().max(mh[0])));
    let alloc = [widget.width(), widget.height(), widget.baseline()];
    let join = |slice: &[i32]| slice.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    format!("{} {} {} {}", join(&alloc), join(&mh), join(&mv), join(&mw))
}

fn norm_classes(widget: &impl IsA<gtk::Widget>) -> Vec<String> {
    let mut classes: Vec<String> = widget
        .css_classes()
        .into_iter()
        .map(|s| {
            let s = s.to_string();
            if let Some(rest) = s.strip_prefix("asb-activity-")
                && !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_digit())
            {
                "asb-activity-N".into()
            } else {
                s
            }
        })
        .collect();
    classes.sort();
    classes
}

fn a11y_label(widget: &impl IsA<gtk::Widget>) -> Option<String> {
    accessible_text(widget.upcast_ref(), gtk::AccessibleProperty::Label.into_glib())
}

fn a11y_desc(widget: &impl IsA<gtk::Widget>) -> Option<String> {
    accessible_text(widget.upcast_ref(), gtk::AccessibleProperty::Description.into_glib())
}

// ---------------------------------------------------------------------------
// Synthetic reply builders matching make-board-activity-window-scenes.py
// ---------------------------------------------------------------------------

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

pub fn make_one_seat_reply() -> Row {
    json!({
        "nowMs": NOW_MS as i64,
        "machines": [
            {"machineId": "desk", "name": "Desk", "state": "local"},
            {"machineId": "laptop", "name": "Laptop", "state": "online"},
        ],
        "seats": [
            {"id": "worker-alpha", "title": "worker-alpha", "app": "claude", "machineId": "desk", "order": 0},
        ],
        "messages": [
            {"id": "m1", "from": "worker-alpha", "to": "worker-alpha", "atMs": NOW_MS as i64 - 60_000, "status": "accepted", "reason": "", "fromLabel": "", "toLabel": ""},
        ],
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

// ---------------------------------------------------------------------------
// ActivityWindow scene harness
// ---------------------------------------------------------------------------

struct DummyApp;
impl ActivityApp for DummyApp {
    fn has_open_board(&self) -> bool {
        false
    }
    fn trim_heap_later(&self) {}
    fn forget(&self, _kind: &str, _window: &adw::Window) {}
}

struct DemoDelegate;
impl ActivityWindowImpl for DemoDelegate {
    fn render(&self, _data: &Rc<Row>, _previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        Ok(())
    }
}

fn make_demo_window(
    dir: &TempDir,
    colors: Option<ThemeColors>,
    fetch: SyncFetch,
) -> (Rc<ActivityWindow>, Rc<DemoDelegate>, gtk::ScrolledWindow) {
    let mut start = ActivityStart::new(None, Rc::new(DummyApp), "http://127.0.0.1:1".into(), dir.path().join("t.json"));
    start.fetch = Some(fetch);
    start.windows_icon = None;
    let win = ActivityWindow::new(TEST_SPEC, start);
    let scroller = gtk::ScrolledWindow::builder().hexpand(true).vexpand(true).build();
    let inner = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_start(12)
        .margin_end(12)
        .margin_top(12)
        .margin_bottom(12)
        .build();
    for i in 0..30 {
        inner.append(&gtk::Label::builder().label(format!("Activity item {}", i + 1)).xalign(0.0).build());
    }
    scroller.set_child(Some(&inner));
    let del = Rc::new(DemoDelegate);
    win.set_delegate(Rc::downgrade(&del) as _);
    win.set_palette(colors);
    win.data_page().append(&scroller);
    win.watch_scroll_edges();
    (win, del, scroller)
}

fn capture_activity_window_scenes(dir: &TempDir) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (theme_name, scheme, custom_colors) in themes() {
        adw::StyleManager::default().set_color_scheme(scheme);
        for scale in SCALES {
            set_text_scale(scale);
            let tag = format!("{theme_name}@{}", py::format_general(scale));

            if matches!(scale, 1.0 | 1.5) || theme_name == "dark" {
                for (mode_name, w, h) in [("normal", 968, 760), ("compact", 560, 640)] {
                    if mode_name == "compact" && (theme_name != "dark" || !matches!(scale, 1.0 | 1.5)) {
                        continue;
                    }
                    let fetch: SyncFetch = Rc::new(|_| Err("hold".into()));
                    let (win, _del, _scroller) = make_demo_window(dir, custom_colors.clone(), fetch);
                    win.window().set_default_size(w, h);
                    win.window().present();
                    settle(win.window());
                    win.stack().set_visible_child_name("loading");
                    win.apply_current_palette();
                    settle(win.window());
                    let (nh, ph) = snapshot_info(win.toolbar_view());
                    out.insert(
                        format!("win/loading/{mode_name}/{tag}"),
                        json!({
                            "node": nh,
                            "png": ph,
                            "toolbarView": sizes_str(win.toolbar_view()),
                            "toolbar": sizes_str(win.toolbar()),
                            "classes": norm_classes(win.window()),
                            "periodLabel": a11y_label(win.period_menu()),
                        }),
                    );
                    win.finish();
                    win.window().destroy();
                    run_idle_work();
                }
            }

            let no_engine = format!("{ACTIVITY_NO_ENGINE}\nConnection refused");
            for (err_name, err_text) in [("plain", "HTTP 500".to_string()), ("no-engine", no_engine)] {
                if err_name == "plain" && theme_name != "dark" && scale != 1.0 {
                    continue;
                }
                let err_clone = err_text.clone();
                let fetch: SyncFetch = Rc::new(move |_| Err(err_clone.clone()));
                let (win, _del, _scroller) = make_demo_window(dir, custom_colors.clone(), fetch);
                win.window().set_default_size(968, 760);
                win.window().present();
                settle(win.window());
                win.refresh();
                settle(win.window());
                let (nh, ph) = snapshot_info(win.toolbar_view());
                let mut retry_classes: Vec<String> =
                    win.retry_button().css_classes().into_iter().map(|s| s.to_string()).collect();
                retry_classes.sort();
                out.insert(
                    format!("win/error/{err_name}/{tag}"),
                    json!({
                        "node": nh,
                        "png": ph,
                        "toolbarView": sizes_str(win.toolbar_view()),
                        "classes": norm_classes(win.window()),
                        "retryClasses": retry_classes,
                        "copyLabel": a11y_label(win.copy_command()),
                    }),
                );
                win.finish();
                win.window().destroy();
                run_idle_work();
            }

            if theme_name == "custom" || matches!(scale, 1.0 | 2.0) {
                let fetch: SyncFetch = Rc::new(|_| Ok(json!({"ok": true}).as_object().unwrap().clone()));
                let (win, _del, scroller) = make_demo_window(dir, custom_colors.clone(), fetch);
                win.window().set_default_size(968, 760);
                win.window().present();
                settle(win.window());
                win.refresh();
                settle(win.window());
                let (nh0, ph0) = snapshot_info(win.toolbar_view());
                let c0 = norm_classes(win.window());
                scroller.vadjustment().set_value(80.0);
                settle(win.window());
                let (nh1, ph1) = snapshot_info(win.toolbar_view());
                let c1 = norm_classes(win.window());
                out.insert(
                    format!("win/data-scroll/{tag}"),
                    json!({
                        "top": {"node": nh0, "png": ph0, "classes": c0},
                        "scrolled": {"node": nh1, "png": ph1, "classes": c1},
                        "toolbarView": sizes_str(win.toolbar_view()),
                    }),
                );
                win.finish();
                win.window().destroy();
                run_idle_work();
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// RoundTable scene harness
// ---------------------------------------------------------------------------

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

fn capture_table(table: &RoundTable) -> Value {
    let (nh, ph) = snapshot_info(table);
    let proxies: Vec<Value> = table
        .proxy_order()
        .iter()
        .map(|p| {
            let key = match p.key().unwrap() {
                ProxyKey::Pin(id) => json!(["pin", id]),
                ProxyKey::Chord((a, b)) => json!(["chord", [a, b]]),
            };
            json!({
                "key": key,
                "label": a11y_label(p),
                "tip": p.tooltip_text().map(|s| s.to_string()),
            })
        })
        .collect();
    json!({
        "node": nh,
        "png": ph,
        "tableSize": sizes_str(table),
        "canvasSize": sizes_str(&table.canvas()),
        "label": a11y_label(table),
        "desc": a11y_desc(table),
        "small": table.small(),
        "readerTop": table.reader_top(),
        "readerExtra": table.reader_extra(),
        "keyShown": table.key_shown(),
        "proxies": proxies,
    })
}

fn make_table_host(
    reply_row: &Row,
    scheme: adw::ColorScheme,
    custom_colors: Option<ThemeColors>,
    scale: f64,
    (w, h): (i32, i32),
    narrow: bool,
    show_reader: bool,
) -> (Rc<SceneTableHost>, RoundTable) {
    adw::StyleManager::default().set_color_scheme(scheme);
    set_text_scale(scale);
    let host = SceneTableHost::new(custom_colors, scale);
    let reply = MessagesReply::read(reply_row).unwrap();
    host.set_messages(reply.messages.clone());
    let table = RoundTable::new(Rc::downgrade(&host) as _);
    table.add_overlay(&host.reader);
    table.set_narrow(narrow);
    host.reader.set_visible(show_reader);
    host.window.set_child(Some(&table));
    host.window.set_default_size(w, h);
    host.window.present();
    settle(&host.window);
    let view = Rc::new(messages_view(&reply, &[], MESSAGE_SEATS));
    table.update(view, false, Vec::new(), false);
    settle(&host.window);
    run_idle_work();
    settle(&host.window);
    (host, table)
}

fn capture_round_table_scenes() -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let empty_reply = make_empty_reply();
    let one_reply = make_one_seat_reply();
    let rich_reply = make_rich_reply(false);
    let alt_reply = make_rich_reply(true);

    for (theme_name, scheme, custom_colors) in themes() {
        let (host, table) = make_table_host(&empty_reply, scheme, custom_colors, 1.0, (640, 600), false, false);
        out.insert(format!("table/empty/{theme_name}"), capture_table(&table));
        host.window.destroy();
        run_idle_work();
    }

    {
        let (host, table) =
            make_table_host(&one_reply, adw::ColorScheme::ForceDark, None, 1.0, (640, 600), false, false);
        out.insert("table/one-seat/dark".into(), capture_table(&table));
        host.window.destroy();
        run_idle_work();
    }

    for (theme_name, scheme, custom_colors) in themes() {
        for scale in SCALES {
            let (host, table) =
                make_table_host(&rich_reply, scheme, custom_colors.clone(), scale, (680, 620), false, false);
            out.insert(format!("table/rich12/{theme_name}@{}", py::format_general(scale)), capture_table(&table));
            host.window.destroy();
            run_idle_work();
        }
    }

    for scale in [1.0, 1.5] {
        let (host, table) =
            make_table_host(&rich_reply, adw::ColorScheme::ForceDark, None, scale, (420, 460), true, true);
        out.insert(format!("table/small-reader/dark@{}", py::format_general(scale)), capture_table(&table));
        host.window.destroy();
        run_idle_work();
    }

    // Interaction states on rich-12 (dark, scale 1.0).
    {
        let (host, table) =
            make_table_host(&rich_reply, adw::ColorScheme::ForceDark, None, 1.0, (680, 620), false, false);
        let pair_key = ("s0".to_string(), "s6".to_string());
        let other_pair = ("s1".to_string(), "s4".to_string());

        table.set_hover_for_test(Some("s0".into()), None, None);
        settle(&host.window);
        out.insert("table/state/hover-seat".into(), capture_table(&table));

        table.set_hover_for_test(None, Some(pair_key.clone()), None);
        settle(&host.window);
        out.insert("table/state/hover-chord".into(), capture_table(&table));

        table.set_hover_for_test(None, None, Some(other_pair.clone()));
        settle(&host.window);
        out.insert("table/state/hover-row".into(), capture_table(&table));

        table.set_hover_for_test(None, None, None);
        settle(&host.window);

        table.proxy(&ProxyKey::Pin("s0".into())).unwrap().grab_focus();
        settle(&host.window);
        out.insert("table/state/focus-pin".into(), capture_table(&table));

        table.proxy(&ProxyKey::Chord(pair_key.clone())).unwrap().grab_focus();
        settle(&host.window);
        out.insert("table/state/focus-chord".into(), capture_table(&table));

        GtkWindowExt::set_focus(&host.window, gtk::Widget::NONE);
        settle(&host.window);

        host.thread.replace(Some(Thread::Pair(pair_key.clone())));
        table.sync_proxies();
        table.place_labels(true);
        table.changed();
        settle(&host.window);
        out.insert("table/state/thread-pair".into(), capture_table(&table));

        table.set_hover_for_test(None, Some(other_pair), None);
        settle(&host.window);
        out.insert("table/state/thread-pair-hover-other".into(), capture_table(&table));

        table.set_hover_for_test(None, Some(pair_key.clone()), None);
        settle(&host.window);
        out.insert("table/state/thread-pair-hover-lit".into(), capture_table(&table));
        table.set_hover_for_test(None, None, None);

        table.proxy(&ProxyKey::Pin("s0".into())).unwrap().grab_focus();
        settle(&host.window);
        out.insert("table/state/thread-pair-focus-open-pin".into(), capture_table(&table));
        GtkWindowExt::set_focus(&host.window, gtk::Widget::NONE);
        settle(&host.window);

        host.thread.replace(Some(Thread::Session("s1".into())));
        table.sync_proxies();
        table.place_labels(true);
        table.changed();
        settle(&host.window);
        out.insert("table/state/thread-session".into(), capture_table(&table));

        host.thread.replace(Some(Thread::Status(Status::NotSent)));
        table.sync_proxies();
        table.place_labels(true);
        table.changed();
        settle(&host.window);
        out.insert("table/state/thread-status-notsent".into(), capture_table(&table));

        let b_start = NOW_MS - 2.0 * 3_600_000.0;
        host.thread.replace(Some(Thread::Time(b_start, b_start + 3_600_000.0)));
        table.sync_proxies();
        table.place_labels(true);
        table.changed();
        settle(&host.window);
        out.insert("table/state/thread-time".into(), capture_table(&table));

        host.window.destroy();
        run_idle_work();
    }

    // Fixed-clock motion scenes.
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    {
        let (host, table) =
            make_table_host(&rich_reply, adw::ColorScheme::ForceDark, None, 1.0, (680, 620), false, false);
        table.set_test_clock(Some(10_000_000_000));
        let alt_parsed = MessagesReply::read(&alt_reply).unwrap();
        let alt_view = Rc::new(messages_view(&alt_parsed, &[], MESSAGE_SEATS));
        table.update(alt_view, true, Vec::new(), false);
        table.detach_tick_for_test();

        table.set_test_clock(Some(10_000_000_000 + 150_000));
        table.canvas().queue_draw();
        settle(&host.window);
        out.insert("table/motion/move-150ms".into(), capture_table(&table));

        table.set_test_clock(Some(10_000_000_000 + 400_000));
        table.step_motion();
        settle(&host.window);
        out.insert("table/motion/move-400ms".into(), capture_table(&table));

        table.stop_motion();
        table.set_test_clock(Some(20_000_000_000));
        table.fly(&[
            Message {
                id: "f1".into(),
                from: "s0".into(),
                to: "s6".into(),
                at_ms: NOW_MS,
                status: Status::Accepted,
                ..Default::default()
            },
            Message {
                id: "f2".into(),
                from: "s1".into(),
                to: "s4".into(),
                at_ms: NOW_MS,
                status: Status::NotSent,
                ..Default::default()
            },
        ]);
        table.detach_tick_for_test();

        table.set_test_clock(Some(20_000_000_000 + 80_000));
        table.canvas().queue_draw();
        settle(&host.window);
        out.insert("table/motion/flight-80ms".into(), capture_table(&table));

        table.set_test_clock(Some(20_000_000_000 + 450_000));
        table.canvas().queue_draw();
        settle(&host.window);
        out.insert("table/motion/flight-450ms".into(), capture_table(&table));

        table.set_test_clock(Some(20_000_000_000 + 1_050_000));
        table.step_motion();
        settle(&host.window);
        out.insert("table/motion/flight-1050ms".into(), capture_table(&table));

        host.window.destroy();
        run_idle_work();
    }
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }

    out
}

pub fn the_activity_window_and_round_table_scenes_are_equal() {
    if !is_same_environment() {
        return;
    }
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = TempDir::new().unwrap();
    let mut actual = capture_activity_window_scenes(&dir);
    actual.extend(capture_round_table_scenes());
    reset_display_state();
    let expected = DATA["scenes"].as_object().unwrap();
    assert_eq!(actual.len(), expected.len(), "scene count mismatch");
    let mut diffs = Vec::new();
    for (name, got) in &actual {
        match expected.get(name) {
            Some(want) if got == want => {}
            Some(want) => diffs.push(format!("scene {name} differs:\n  got:  {got}\n  want: {want}")),
            None => diffs.push(format!("unexpected scene {name}")),
        }
    }
    assert!(diffs.is_empty(), "{} scene diffs:\n{}", diffs.len(), diffs.join("\n"));
}
