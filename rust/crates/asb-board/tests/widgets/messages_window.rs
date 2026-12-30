//! The Messages window over time, ported from `MessagesWindowCheck` of test/asb_native_test.py, and with a made-up engine.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::activity::messages::MessagesWindow;
use asb_board::activity::window::{ActivityApp, ActivityStart, ActivityWindowImpl, SyncFetch};
use asb_board::logic::activity_text::{day_line, format_clock};
use asb_board::logic::messages::Status;
use asb_board::logic::messages::round_table::ProxyKey;
use asb_board::logic::messages::status_colors::status_text_on;
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::messages::window::OpenThread;
use asb_board::logic::row::Row;
use asb_board::net::events::EventTimes;
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, pango};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::engine::Engine;
use crate::harness::{
    NoBoard, accessible_text, buttons, clear_style, draw_frames, node, run_for, run_idle_work, settle, wait_until,
};

const REPORT: &str = "/api/activity/messages";
const THREAD: &str = "/api/activity/thread";

/// A message of the sample: ID, two ends, time, status, reason, text, and the names of two unlisted ends
fn field(record: &Value, index: usize) -> &str {
    record[index].as_str().unwrap_or_default()
}

fn at(record: &Value) -> f64 {
    record[3].as_f64().unwrap()
}

/// The engine replies of the sample data: buckets in UTC, the seats of the period, no text in the report, and in a thread text only for local
/// messages.
#[derive(Clone)]
pub struct Sample {
    data: Value,
    pub now_ms: i64,
    pub extra: Rc<RefCell<Vec<Value>>>,
    pub routes: Rc<RefCell<Vec<String>>>,
}

impl Sample {
    pub fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity/messages-sample.json");
        let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let now_ms = data["nowMs"].as_i64().unwrap();
        Self { data, now_ms, extra: Rc::default(), routes: Rc::default() }
    }

    fn starts(&self, period: &str) -> Vec<i64> {
        let (count, size) = match period {
            "24h" => (24, 3_600_000),
            "7d" => (7, 86_400_000),
            _ => (30, 86_400_000),
        };
        (0..count).map(|index| self.now_ms / size * size - (count - 1 - index) * size).collect()
    }

    fn records(&self, period: &str) -> Vec<Value> {
        let first = self.starts(period)[0] as f64;
        let extra = self.extra.borrow();
        let all = self.data["messages"].as_array().unwrap().iter().chain(extra.iter());
        let mut records: Vec<Value> = all.filter(|record| at(record) >= first).cloned().collect();
        records.sort_by(|one, other| at(one).total_cmp(&at(other)));
        records
    }

    fn message(&self, record: &Value, is_thread: bool) -> Value {
        let machine = |end: &str| {
            let seats = self.data["seats"].as_array().unwrap();
            let seat = seats.iter().find(|seat| seat["id"] == end);
            seat.map_or_else(
                || end.trim_start_matches("unknown:").into(),
                |seat| seat["machineId"].as_str().unwrap().to_owned(),
            )
        };
        let is_local = machine(field(record, 1)) == "desk" || machine(field(record, 2)) == "desk";
        let mut message = json!({
            "id": record[0], "from": record[1], "to": record[2], "atMs": record[3], "status": record[4], "reason": record[5],
            "fromLabel": field(record, 7), "toLabel": field(record, 8),
        });
        if is_thread {
            message["text"] = if is_local { record[6].clone() } else { Value::Null };
        } else {
            message["local"] = is_local.into();
        }
        message
    }

    pub fn reply(&self, route: &str) -> Value {
        let (path, query) = route.split_once('?').unwrap();
        let argument = |name: &str| {
            let mut parts = query.split('&').filter_map(|part| part.split_once('='));
            parts.find(|(known, _)| *known == name).map(|(_, value)| value)
        };
        let period = argument("period").unwrap();
        let records = self.records(period);
        let ends: BTreeSet<&str> = records.iter().flat_map(|record| [field(record, 1), field(record, 2)]).collect();
        if path == REPORT {
            let mut seats = self.data["seats"].as_array().unwrap().clone();
            for end in ends.iter().filter(|end| end.starts_with("unknown:")) {
                seats.push(
                    json!({ "id": end, "title": "Other sessions", "app": "", "machineId": &end["unknown:".len()..] }),
                );
            }
            for (index, seat) in seats.iter_mut().enumerate() {
                seat["order"] = index.into();
            }
            seats.retain(|seat| ends.contains(seat["id"].as_str().unwrap()));
            let unit = if period == "24h" { "hour" } else { "day" };
            return json!({
                "period": period, "nowMs": self.now_ms, "buckets": { "unit": unit, "startsMs": self.starts(period) },
                "machines": self.data["machines"], "truncated": false, "seats": seats,
                "messages": records.iter().map(|record| self.message(record, false)).collect::<Vec<_>>(),
            });
        }
        assert_eq!(path, THREAD);
        let number = |name: &str, default: f64| argument(name).map_or(default, |text| text.parse().unwrap());
        let mine = records.iter().filter(|record| {
            let ends = (field(record, 1), field(record, 2));
            if argument("all").is_some() {
                (number("from", 0.0)..number("to", f64::INFINITY)).contains(&at(record))
            } else if let Some(seat) = argument("seat") {
                ends.0 == seat || ends.1 == seat
            } else if let Some(status) = argument("status") {
                field(record, 4) == status
            } else {
                let pair = (argument("a").unwrap(), argument("b").unwrap());
                ends == pair || ends == (pair.1, pair.0)
            }
        });
        let mine: Vec<_> = mine.collect();
        let first = mine.len().saturating_sub(number("limit", 60.0) as usize);
        json!({
            "total": mine.len(),
            "messages": mine[first..].iter().map(|record| self.message(record, true)).collect::<Vec<_>>(),
        })
    }

    pub fn fetch(&self) -> SyncFetch {
        let sample = self.clone();
        Rc::new(move |route| {
            sample.routes.borrow_mut().push(route.into());
            Ok(map_of(sample.reply(route)))
        })
    }

    pub fn take_routes(&self) -> Vec<String> {
        self.routes.take()
    }
}

fn map_of(value: Value) -> Row {
    value.as_object().unwrap().clone()
}

/// The settings of the baseline tests, until the end
pub struct Settings {
    font: Option<gtk::glib::GString>,
}

impl Settings {
    pub fn new() -> Self {
        clear_style();
        let settings = gtk::Settings::default().unwrap();
        let font = settings.gtk_font_name();
        settings.set_gtk_font_name(Some("Cantarell 11"));
        settings.set_gtk_enable_animations(true);
        Self { font }
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let settings = gtk::Settings::default().unwrap();
        settings.set_gtk_font_name(self.font.as_deref());
        settings.set_gtk_enable_animations(true);
    }
}

pub struct Shown {
    pub window: Rc<MessagesWindow>,
    pub sample: Sample,
    _folder: TempDir,
    _settings: Settings,
}

impl std::ops::Deref for Shown {
    type Target = MessagesWindow;
    fn deref(&self) -> &MessagesWindow {
        &self.window
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.base().finish();
        self.base().window().destroy();
        run_idle_work();
    }
}

fn pair(first: &str, second: &str) -> Thread {
    Thread::Pair((first.into(), second.into()))
}

fn session(id: &str) -> Thread {
    Thread::Session(id.into())
}

impl Shown {
    /// The window on the screen with no reply yet
    pub fn waiting(sample: Sample, app: Rc<dyn ActivityApp>) -> Self {
        let (settings, folder) = (Settings::new(), TempDir::new().unwrap());
        let mut start = ActivityStart::new(None, app, "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
        start.fetch = Some(sample.fetch());
        let window = MessagesWindow::new(start);
        window.base().window().present();
        settle(window.base().window());
        Self { window, sample, _folder: folder, _settings: settings }
    }

    pub fn with(sample: Sample, period: &str) -> Self {
        let shown = Self::waiting(sample, Rc::new(NoBoard));
        shown.base().set_period(period).unwrap();
        shown.rest();
        shown
    }

    pub fn new() -> Self {
        Self::with(Sample::new(), "7d")
    }

    /// Waits until the list is whole and the table stands still.
    pub fn rest(&self) {
        settle(self.base().window());
        wait_until(|| !(self.thread().is_some() && self.page.has_steps_left()) && !self.table.has_active_move());
        settle(self.base().window());
    }

    pub fn open_thread(&self, thread: Thread) {
        self.open(OpenThread::new(thread, String::new(), None), false, false).unwrap();
    }

    fn escape(&self) -> bool {
        self.window_key(gdk::Key::Escape, gdk::ModifierType::empty())
    }

    pub fn page_name(&self) -> String {
        self.layout.ledger.upcast_ref::<gtk::Stack>().visible_child_name().unwrap().into()
    }

    pub fn kind(&self) -> Option<Thread> {
        self.thread().map(|open| open.thread)
    }

    fn total(&self) -> String {
        let label = self.stats.total.upcast_ref::<gtk::Stack>().visible_child().and_downcast::<gtk::Label>();
        label.unwrap().label().into()
    }

    fn block(&self, id: &str) -> gtk::Widget {
        self.page.blocks().into_iter().find(|block| block.id == id).unwrap().root.upcast()
    }
}

pub fn tree(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let (mut found, mut child) = (vec![widget.clone()], widget.first_child());
    while let Some(widget) = child {
        found.extend(tree(&widget));
        child = widget.next_sibling();
    }
    found
}

/// The shown labels in a widget
pub fn labels(widget: &impl IsA<gtk::Widget>) -> Vec<String> {
    let found = tree(widget.upcast_ref()).into_iter().skip(1).filter(|widget| widget.get_visible());
    found.filter_map(|widget| widget.downcast_ref::<gtk::Label>().map(|label| label.label().into())).collect()
}

fn last(widget: &gtk::Widget) -> gtk::Label {
    widget.last_child().and_downcast().unwrap()
}

pub fn spoken(widget: &impl IsA<gtk::Widget>) -> Option<String> {
    accessible_text(widget.upcast_ref(), gtk::AccessibleProperty::Label.into_glib())
}

/// A window with an open board: a close hides it.
pub struct OpenBoard;

impl ActivityApp for OpenBoard {
    fn has_open_board(&self) -> bool {
        true
    }
    fn trim_heap_later(&self) {}
    fn forget(&self, _kind: &str, _window: &adw::Window) {}
}

/// `test_R1_one_escape_closes_the_messages_window_after_a_reopen`: a hidden window gets no key release, so one Escape closes it again after the next
/// open.
pub fn one_escape_closes_the_messages_window_after_a_reopen() {
    let window = Shown::waiting(Sample::new(), Rc::new(OpenBoard));
    window.base().set_period("7d").unwrap();
    window.rest();
    for _ in 0..2 {
        assert!(window.base().window().get_visible());
        window.base().escape_pressed();
        run_idle_work();
        assert!(!window.base().window().get_visible());
        window.base().window().present();
        settle(window.base().window());
        // The pointer of the hidden display can rest on a chart: no cursor, so Escape has only the window to close.
        for cursor in window.escape_cursors() {
            cursor.clear_hover();
        }
    }
}

pub fn a_new_messages_window_reads_24_hours_first() {
    let window = Shown::waiting(Sample::new(), Rc::new(OpenBoard));
    window.show_session("docs", "docs").unwrap();
    window.base().refresh();
    window.rest();
    let routes = window.sample.take_routes();
    assert_eq!(routes[0], "/api/activity/messages?period=24h");
    assert!(routes.contains(&"/api/activity/thread?period=24h&seat=docs".into()), "{routes:?}");
    assert_eq!(window.base().period(), "24h");
    assert_eq!(window.base().period_menu().selected(), 0);
    window.base().set_period("7d").unwrap();
    window.base().close_to_hidden();
    window.base().window().present();
    window.base().refresh();
    window.rest();
    assert_eq!(window.base().period(), "7d");
    assert_eq!(window.base().period_menu().selected(), 1);
}

pub fn a_pair_thread_and_escape() {
    let window = Shown::new();
    let key = ("release-plan".to_owned(), "parser-review".to_owned());
    window.table.activate_item(&ProxyKey::Chord(key.clone()));
    window.rest();
    assert_eq!(window.page_name(), "thread");
    assert_eq!(window.page.route.label(), "release-plan ⇄ parser-review");
    let records = window.sample.records("7d");
    let is_mine = |record: &&Value| {
        let ends = (field(record, 1), field(record, 2));
        ends == (&key.0, &key.1) || ends == (&key.1, &key.0)
    };
    let mine: Vec<&Value> = records.iter().filter(is_mine).collect();
    let forward = mine.iter().filter(|record| record[1] == "release-plan").count();
    assert_eq!(window.page.counts.label(), format!("→ {forward}  ← {}", mine.len() - forward));
    assert_eq!(mine.len(), 139);
    assert_eq!(labels(&window.page.list)[0], "Newest 60 of 139");
    let blocks: Vec<String> = window.page.blocks().into_iter().map(|block| block.id).collect();
    assert_eq!(blocks, mine[mine.len() - 60..].iter().map(|record| field(record, 0)).collect::<Vec<_>>());
    let newest = mine[mine.len() - 1];
    let block = window.block(field(newest, 0));
    assert_eq!(labels(&block).last().unwrap(), field(newest, 6));
    let side = if newest[1] == "release-plan" { gtk::Align::Start } else { gtk::Align::End };
    assert_eq!(block.halign(), side);
    let route = "/api/activity/thread?period=7d&a=release-plan&b=parser-review";
    assert!(window.sample.take_routes().contains(&route.into()));
    let day = day_line(at(newest), window.sample.now_ms as f64).unwrap();
    assert!(labels(&window.page.list).contains(&day));
    // A pair with no local endpoint shows no text.
    window.open_thread(pair("parser-review", "render-farm"));
    let blocks = window.page.blocks();
    assert!(!blocks.is_empty());
    for block in &blocks {
        assert_eq!(labels(&block.root).last().unwrap(), "Text not available");
        assert_eq!(last(block.root.upcast_ref()).tooltip_text().as_deref(), Some("ASB has no copy of this text."));
    }
    assert!(window.escape());
    window.rest();
    assert_eq!(window.kind(), Some(Thread::Pair(key.clone())));
    window.escape();
    assert_eq!(window.page_name(), "stats");
    assert_eq!(window.kind(), None);
    // A click on an empty part of the table closes a thread too.
    window.open_thread(Thread::Pair(key));
    let geometry = window.table.geometry().unwrap();
    window.table.clicked(1, geometry.cx, geometry.cy);
    assert_eq!(window.kind(), None);
}

pub fn show_session_opens_and_seats_the_session() {
    let window = Shown::new();
    let view = window.view().unwrap();
    let outside = view.circle.iter().find(|id| !view.seated.contains(id)).unwrap().clone();
    window.show_session(&outside, "").unwrap();
    window.rest();
    assert_eq!(window.page_name(), "thread");
    let seated = window.view().unwrap().seated.clone();
    assert!(seated.contains(&outside));
    assert_eq!(seated.len(), 12);
    assert!(window.table.proxy(&ProxyKey::Pin(outside.clone())).is_some());
    let route = format!("/api/activity/thread?period=7d&seat={outside}");
    assert!(window.sample.take_routes().contains(&route));
    window.show_session("parser-review", "").unwrap();
    window.rest();
    assert_eq!(window.page.route.label(), "parser-review");
    // The count line adds the not-sent messages of the session in the error text color.
    assert_eq!(window.page.counts.text(), "Outgoing 81 · 1 not sent   Incoming 109");
    let palette = window.base().palette();
    let color = status_text_on(&palette, Status::NotSent, &palette.win);
    let marked = format!("<span foreground=\"{color}\">1 not sent</span>");
    assert!(window.page.counts.label().contains(&marked));
    assert!(window.table.proxy(&ProxyKey::Pin("parser-review".into())).unwrap().has_focus());
    let first = &window.page.blocks()[0];
    let records = window.sample.records("7d");
    let record = records.iter().find(|record| record[0] == *first.id).unwrap();
    let is_sent = record[1] == "parser-review";
    let name = if is_sent { format!("To {}", field(record, 2)) } else { format!("From {}", field(record, 1)) };
    assert_eq!(labels(&first.root)[0], name);
    // A card with no message in the period.
    window.show_session("not-in-reply", "Write the API examples").unwrap();
    assert_eq!(window.page.route.label(), "Write the API examples");
    assert_eq!(window.page.counts.text(), "Outgoing 0   Incoming 0");
    assert_eq!(labels(&window.page.list), ["No messages in 7 days."]);
    window.show_session("not-in-reply", "").unwrap();
    assert_eq!(window.page.route.label(), "This session");
    // Before the first reply, the window waits.
    let later = Shown::waiting(Sample::new(), Rc::new(NoBoard));
    later.show_session("docs", "").unwrap();
    assert_eq!(later.kind(), None);
    later.base().refresh();
    assert_eq!(later.kind(), Some(session("docs")));
    assert_eq!(later.page.route.label(), "docs");
}

pub fn the_window_opens_on_the_totals_and_reads_no_thread_before_a_click() {
    let window = Shown::new();
    assert_eq!(window.page_name(), "stats");
    assert_eq!(window.kind(), None);
    assert!(window.page.list.first_child().is_none());
    assert_eq!(window.sample.take_routes(), ["/api/activity/messages?period=7d"]);
    // No message text shows before a thread opens: the center has only the route of the newest message.
    let texts: BTreeSet<String> =
        window.sample.records("7d").iter().filter_map(|record| record[6].as_str().map(String::from)).collect();
    let shown = tree(window.base().window().upcast_ref());
    let mut shown =
        shown.iter().filter(|widget| widget.is_mapped()).filter_map(|widget| widget.downcast_ref::<gtk::Label>());
    assert!(!shown.any(|label| texts.contains(label.label().as_str())));
    assert_eq!(labels(&window.table.center())[1], "docs →\u{a0}release-plan");
    // Focus, hover, a period change, and a new message open nothing.
    window.table.proxy(&ProxyKey::Pin("docs".into())).unwrap().grab_focus();
    let (x, y) = window.table.chord_midpoint(&window.table.chord_keys()[0]).unwrap();
    window.table.pointer_moved(x, y);
    window.table.pointer_left();
    window.base().set_period("24h").unwrap();
    window.rest();
    let quiet = json!(["m-quiet", "docs", "release-plan", window.sample.now_ms - 1000, "accepted", "", "Quiet text."]);
    window.sample.extra.borrow_mut().push(quiet);
    window.base().refresh();
    window.rest();
    assert_eq!(window.kind(), None);
    assert_eq!(window.page_name(), "stats");
    assert!(!window.sample.take_routes().iter().any(|route| route.starts_with(THREAD)));
}

pub fn each_opener_shows_the_thread_and_escape_or_back_shows_the_totals() {
    let window = Shown::new();
    let table = &window.table;
    let key = ("release-plan".to_owned(), "parser-review".to_owned());
    let view = window.view().unwrap();
    let recent = &view.recent[0];
    let recent_pair = view.pair_key(recent);
    let (label, area) = table.labels_snapshot().into_iter().find_map(|(id, label)| Some((id, label?.area))).unwrap();
    let click = |x: f64, y: f64| table.clicked(1, x, y);
    type Opener<'a> = (&'a str, Box<dyn Fn() + 'a>, Thread);
    let openers: [Opener<'_>; 6] = [
        (
            "chord click",
            Box::new(|| {
                let (x, y) = table.chord_midpoint(&key).unwrap();
                click(x, y);
            }),
            Thread::Pair(key.clone()),
        ),
        (
            "pin click",
            Box::new(|| {
                let geometry = table.geometry().unwrap();
                let seat = geometry.ids.iter().position(|id| id == "docs").unwrap();
                let (x, y) = geometry.point(geometry.seat_radius, geometry.angles[seat]);
                click(x, y);
            }),
            session("docs"),
        ),
        (
            "seat label click",
            Box::new(|| click((area.left + area.right) / 2.0, (area.top + area.bottom) / 2.0)),
            session(&label),
        ),
        (
            "Recent row",
            Box::new(|| {
                let row = window.stats.recent_rows.borrow()[0].clone();
                row.emit_clicked();
            }),
            Thread::Pair(recent_pair),
        ),
        (
            "Enter on a pin",
            Box::new(|| table.activate_item(&ProxyKey::Pin("parser-review".into()))),
            session("parser-review"),
        ),
        (
            "Space on a chord",
            Box::new(|| table.activate_item(&ProxyKey::Chord(key.clone()))),
            Thread::Pair(key.clone()),
        ),
    ];
    for (index, (name, open, thread)) in openers.iter().enumerate() {
        window.sample.take_routes();
        open();
        window.rest();
        assert_eq!(window.kind().as_ref(), Some(thread), "{name}");
        assert_eq!(window.page_name(), "thread");
        let query = match thread {
            Thread::Pair((first, second)) => format!("a={first}&b={second}"),
            Thread::Session(id) => format!("seat={id}"),
            _ => panic!("no such opener"),
        };
        let route = format!("/api/activity/thread?period=7d&{query}");
        assert_eq!(window.sample.take_routes(), [route.as_str()], "{name}");
        let shown: Vec<_> = window.page.blocks().iter().map(|block| labels(&block.root).pop().unwrap()).collect();
        let reply = window.sample.reply(&route);
        let texts = reply["messages"].as_array().unwrap().iter();
        let texts: Vec<_> = texts.map(|message| message["text"].as_str().unwrap_or("Text not available")).collect();
        assert!(!texts.is_empty());
        assert_eq!(shown, texts, "{name}");
        if index % 2 == 1 {
            window.page.back.emit_clicked();
        } else {
            assert!(window.escape());
        }
        window.rest();
        assert_eq!(window.kind(), None);
        assert_eq!(window.page_name(), "stats");
    }
    assert_eq!(window.page.back.tooltip_text().as_deref(), Some("Back to the overview (Esc)"));
    assert_eq!(spoken(&window.page.back).as_deref(), Some("Back to the overview"));
}

pub fn reopening_from_recent_after_focusing_a_body_focuses_back() {
    for width in [968, 560] {
        let mut sample = Sample::new();
        sample.data["messages"] = Value::Array(
            (0..4)
                .map(|index| {
                    let (from, to) = if index % 2 == 0 { ("docs", "release-plan") } else { ("release-plan", "docs") };
                    json!([format!("m{index}"), from, to, sample.now_ms - 4000 + index * 1000, "accepted", "", "Body"])
                })
                .collect(),
        );
        let window = Shown::with(sample, "24h");
        gtk::Settings::default().unwrap().set_gtk_enable_animations(false);
        window.base().window().set_default_size(width, 760);
        window.rest();
        window.show_session("docs", "").unwrap();
        window.rest();
        assert!(last(&window.block("m3")).grab_focus());
        assert!(window.escape());
        window.rest();
        window.stats.recent_rows.borrow()[0].emit_clicked();
        window.rest();
        assert!(window.page.back.has_focus(), "width {width}");
    }
}

pub fn names_texts_and_reasons_come_from_the_reply() {
    let sample = Sample::new();
    let now = sample.now_ms;
    let long_text = format!("{}\n\n", "Check the guide and keep the release steps in order. ".repeat(11)).repeat(2);
    sample.extra.replace(vec![
        json!(["m-long", "docs", "release-plan", now - 4000, "accepted", "", long_text]),
        json!(["m-in", "unknown:laptop", "docs", now - 3000, "held", "", "From a helper.", "beta-helper", ""]),
        json!(["m-out", "docs", "unknown:laptop", now - 2000, "written", "", "To a helper.", "", "gamma-helper"]),
        json!(["m-off", "unknown:laptop", "docs", now - 1000, "not-sent", "Machine offline", null, "beta-helper", ""]),
    ]);
    let window = Shown::with(sample, "7d");
    let clock = |ago: i64| format_clock((now - ago) as f64).unwrap();
    // The center: the route with the name from the message, with no thread read.
    let center = tree(window.table.center().upcast_ref());
    let center: Vec<_> = center.iter().filter_map(|widget| widget.downcast_ref::<gtk::Label>()).collect();
    assert_eq!(center[1].text(), "beta-helper →\u{a0}docs");
    assert_eq!(center[2].text(), format!("{} · Not sent · Desk was not reachable", clock(1000)));
    assert_eq!(window.sample.take_routes(), ["/api/activity/messages?period=7d"]);
    let rows = window.stats.recent_rows.borrow().clone();
    let routes: Vec<_> = rows[..4].iter().map(|row| labels(row).swap_remove(1)).collect();
    assert_eq!(routes, ["beta-helper → docs", "docs → gamma-helper", "beta-helper → docs", "docs → release-plan"]);
    let mark = rows[0].child().and_then(|line| line.last_child()).and_then(|chevron| chevron.prev_sibling()).unwrap();
    assert_eq!(mark.tooltip_text().as_deref(), Some("Not sent · Desk was not reachable"));
    // The thread of the session: sender lines, status marks, and texts.
    window.show_session("docs", "").unwrap();
    window.rest();
    let offline = window.block("m-off");
    let not_sent = "Not sent · Desk was not reachable";
    assert_eq!(labels(&offline), ["From beta-helper", &clock(1000), not_sent, "Text not available"]);
    assert!(last(&offline).has_css_class("asb-dim"));
    assert_eq!(labels(&window.block("m-out")), ["To gamma-helper", &clock(2000), "No receipt", "To a helper."]);
    assert_eq!(labels(&window.block("m-in")), ["From beta-helper", &clock(3000), "On hold", "From a helper."]);
    // Accepted shows no mark; the text keeps its line breaks, wraps, and can be selected.
    let long = window.block("m-long");
    assert_eq!(labels(&long), [clock(4000), long_text]);
    let text = last(&long);
    assert!(!text.has_css_class("asb-dim"));
    assert!(text.wraps() && text.is_selectable());
    assert_eq!((text.wrap_mode(), text.width_chars()), (pango::WrapMode::WordChar, 20));
    assert!(long.width() <= window.page.list.width());
}

pub fn escape_on_the_dashboard_closes_the_window() {
    let window = Shown::new();
    window.open_thread(pair("release-plan", "parser-review"));
    assert!(window.escape());
    assert_eq!(window.kind(), None);
    assert!(!window.base().is_closed());
    // A new press (a key release came after the last one) 400 ms or more after the Escape that closed the thread.
    window.base().escape_key_released(gdk::Key::Escape);
    window.base().set_thread_closed_at_us(window.base().thread_closed_at_us() - 400_000);
    assert!(window.escape());
    run_idle_work();
    assert!(window.base().is_closed() || !window.base().window().get_visible());
    // Alt+Left on the dashboard does nothing.
    let other = Shown::new();
    assert!(!other.window_key(gdk::Key::Left, gdk::ModifierType::ALT_MASK));
    assert!(!other.window_key(gdk::Key::Left, gdk::ModifierType::empty()));
}

pub fn the_step_buttons_go_through_the_times_with_messages() {
    let window = Shown::new();
    let buckets = window.stats.count_strip.state().buckets;
    let full: Vec<usize> = (0..buckets.len()).filter(|index| buckets[*index].count > 0).collect();
    assert!(full.len() > 1);
    let start = |index: usize| buckets[index].start_ms;
    let shown = || match window.kind() {
        Some(Thread::Time(start, _)) => start,
        other => panic!("{other:?}"),
    };
    window.open_bucket(full[full.len() - 1], false).unwrap();
    window.rest();
    assert!(window.page.up.get_sensitive() && !window.page.down.get_sensitive());
    for index in full.iter().rev().skip(1) {
        window.page.up.grab_focus();
        window.page.up.emit_clicked();
        window.rest();
        assert_eq!(shown(), start(*index));
    }
    // At the first one the focus goes to the other button.
    assert!(!window.page.up.get_sensitive() && window.page.down.has_focus());
    window.page.down.emit_clicked();
    window.rest();
    assert_eq!(shown(), start(full[1]));
}

pub fn an_empty_period_shows_the_machines_and_a_way_to_a_longer_period() {
    let mut sample = Sample::new();
    sample.data["messages"] = json!([]);
    let window = Shown::with(sample, "24h");
    let (table, center) = (&window.table, window.table.center());
    assert!(window.view().unwrap().seated.is_empty());
    let geometry = table.geometry().unwrap();
    assert!(node(table).is_some());
    assert!(center.get_visible());
    let hint = "When an agent sends a message to another session with ASB\u{a0}Bridge, it shows here.";
    assert_eq!(labels(&center), ["No messages in the last 24 hours", hint, "Show the last 7 days"]);
    // The block of the Usage empty page: the dim icon (96 px, or 128 px in a disc of 520 px or more), the bold title on at most 2 lines, the hint,
    // and the pill.
    let widgets = tree(center.upcast_ref());
    let icon = widgets[1].downcast_ref::<gtk::Image>().unwrap();
    let size = if 2.0 * geometry.disc_radius >= 520.0 { 128 } else { 96 };
    assert_eq!(icon.icon_name().as_deref(), Some("asb-messages-symbolic"));
    assert_eq!((icon.pixel_size(), icon.has_css_class("asb-dim")), (size, true));
    let title = widgets[2].downcast_ref::<gtk::Label>().unwrap();
    assert!(title.has_css_class("asb-msg-empty-title") && title.wraps());
    let css = window.palette_css(&window.base().palette());
    assert!(css.contains(".asb-msg-empty-title { font-size: 20px; font-weight: 700; }"));
    assert_eq!((title.lines(), title.ellipsize()), (2, pango::EllipsizeMode::End));
    // The thin band (8 px) and the disc that takes the free radius inside it (less 24 px).
    assert_eq!(geometry.outer - geometry.inner, 8.0);
    assert_eq!(geometry.disc_radius, geometry.inner - 24.0);
    let gap = center.layout_manager().and_downcast::<asb_board::activity::layouts::CenterLayout>().unwrap().gap();
    assert_eq!(gap, 12);
    assert_eq!(widgets[3].downcast_ref::<gtk::Label>().unwrap().max_width_chars(), 52);
    let button = buttons(center.upcast_ref()).pop().unwrap();
    assert_eq!(button.label().as_deref(), Some("Show the last 7 days"));
    assert!(button.has_css_class("suggested-action") && button.has_css_class("pill"));
    // The pill keeps 12 px or more from the disc edge.
    let bounds = button.compute_bounds(table).unwrap();
    for x in [bounds.x(), bounds.x() + bounds.width()] {
        for y in [bounds.y(), bounds.y() + bounds.height()] {
            let away = (f64::from(x) - geometry.cx).hypot(f64::from(y) - geometry.cy);
            assert!(away <= geometry.disc_radius - 12.0 + 0.5, "{away}");
        }
    }
    assert!(!window.layout.ledger.get_visible());
    assert_eq!(table.width(), window.base().window().width());
    let stats = &window.stats;
    let hidden: [&gtk::Widget; 5] = [
        stats.share.upcast_ref(),
        stats.legend.upcast_ref(),
        stats.recent_section.upcast_ref(),
        stats.machines_section.upcast_ref(),
        stats.apps_section.upcast_ref(),
    ];
    assert!(hidden.iter().all(|widget| !widget.get_visible()));
    assert_eq!(window.total(), "0");
    assert!(!stats.not_sent.get_visible());
    button.emit_clicked();
    window.rest();
    assert_eq!(window.base().period(), "7d");
    assert_eq!(labels(&center)[0], "No messages in the last 7 days");
    assert_eq!(buttons(center.upcast_ref())[0].label().as_deref(), Some("Show the last 30 days"));
    window.base().set_period("30d").unwrap();
    window.rest();
    assert!(buttons(center.upcast_ref()).is_empty());
    assert_eq!(labels(&center)[0], "No messages in the last 30 days");
}

/// No baseline test: 1.26.0 ends with a crash here. The focus leaves the removed seat or line while GTK gives it to the button of the empty center.
pub fn a_focused_seat_that_goes_with_the_last_message_leaves_the_window_open() {
    for (is_line, has_thread) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut sample = Sample::new();
        sample.data["messages"] = json!([]);
        let message = json!(["m0", "docs", "release-plan", sample.now_ms - 1000, "accepted", "", "Body"]);
        sample.extra.borrow_mut().push(message);
        let window = Shown::with(sample, "24h");
        if has_thread {
            window.show_session("docs", "").unwrap();
            window.rest();
        }
        let seats_and_lines = window.table.proxy_order();
        let is_wanted = |key: ProxyKey| matches!(key, ProxyKey::Chord(_)) == is_line;
        let focused = seats_and_lines.iter().find(|proxy| proxy.key().is_some_and(is_wanted)).unwrap();
        assert!(focused.grab_focus());
        run_idle_work();
        let hover = window.table.hover();
        assert_eq!((hover.focus.is_some(), hover.chord_focus.is_some()), (!is_line, is_line));
        window.sample.extra.borrow_mut().clear();
        window.base().refresh();
        window.rest();
        assert_eq!(window.total(), "0");
        assert!(window.table.proxy_order().is_empty());
        assert_eq!(labels(&window.table.center())[0], "No messages in the last 24 hours");
        assert_eq!(window.table.hover().focus, None);
        assert_eq!(window.table.hover().chord_focus, None);
    }
}

/// The reader under the small table measures the route with the new width of the table.
pub fn a_route_that_fits_stays_on_one_line_in_a_window_that_becomes_narrow() {
    let window = Shown::new();
    for turn in 0..4 {
        window.base().window().set_default_size(480, 520);
        window.rest();
        assert!(window.reader.is_mapped());
        let shown = labels(&window.reader);
        assert!(shown.contains(&"docs →\u{a0}release-plan".into()), "turn {turn}: {shown:?}");
        window.base().window().set_default_size(968, 760);
        window.rest();
        assert!(!window.reader.get_visible());
    }
}

/// The Messages half of `test_every_dropdown_and_profile_combo_has_no_grab`
pub fn the_period_menu_has_no_grab() {
    let window = Shown::new();
    let menus: Vec<_> =
        tree(window.base().window().upcast_ref()).into_iter().filter(|widget| widget.is::<gtk::DropDown>()).collect();
    assert_eq!(menus.len(), 1);
    let popovers: Vec<_> =
        tree(&menus[0]).into_iter().filter_map(|widget| widget.downcast::<gtk::Popover>().ok()).collect();
    assert!(!popovers.is_empty() && popovers.iter().all(|popover| !popover.is_autohide()));
}

// The window with a made-up engine.

pub struct Live {
    pub window: Rc<MessagesWindow>,
    engine: Engine,
    sample: Sample,
    _folder: TempDir,
    _settings: Settings,
}

impl Live {
    pub fn new() -> Self {
        let (settings, folder, engine) = (Settings::new(), TempDir::new().unwrap(), Engine::new());
        let sample = Sample::new();
        engine.say_with(REPORT, 200, &sample.reply("/api/activity/messages?period=24h"), Some("\"first\""));
        engine.say(THREAD, &sample.reply("/api/activity/thread?period=24h&seat=docs"));
        let window = Self::window(&engine, &folder);
        Self { window, engine, sample, _folder: folder, _settings: settings }
    }

    fn window(engine: &Engine, folder: &TempDir) -> Rc<MessagesWindow> {
        let mut start =
            ActivityStart::new(None, Rc::new(OpenBoard), engine.base.clone(), folder.path().join("theme.json"));
        start.event_times = EventTimes { reply: Duration::from_secs(10), retry: Duration::from_secs(10) };
        MessagesWindow::new(start)
    }

    pub fn present(&self) {
        self.window.base().window().present();
        wait_until(|| self.window.view().is_some());
        settle(self.window.base().window());
    }

    fn count(&self, route: &str) -> usize {
        self.engine.count(route)
    }

    fn lines(&self) -> Vec<String> {
        labels(&self.window.page.list)
    }

    pub fn say_long_messages(&self, count: i64) {
        let messages: Vec<Value> = (0..count).map(long_message).collect();
        self.engine.say(THREAD, &json!({"total": count, "messages": messages}));
    }

    /// Waits until the list is whole and stands still.
    pub fn wait_for_list(&self) {
        let page = &self.window.page;
        wait_until(|| !page.blocks().is_empty() && !page.has_steps_left() && !self.window.is_watching_layout());
        settle(self.window.base().window());
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.engine.hold(false);
        self.window.base().finish();
        self.window.base().window().destroy();
        run_idle_work();
    }
}

pub fn the_window_reads_the_engine_and_keeps_its_page_for_a_304() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    let row = window.stats.recent_rows.borrow()[0].clone();
    window.show_session("docs", "").unwrap();
    wait_until(|| !window.page.blocks().is_empty() && !window.page.has_steps_left());
    let block = window.page.blocks()[0].root.clone();
    // The same tag: no widget changes, and the thread is not read again.
    let (reports, threads) = (live.count(REPORT), live.count(THREAD));
    window.base().refresh();
    wait_until(|| live.count(REPORT) > reports);
    run_for(100);
    assert!(live.engine.requests().iter().any(|line| line.contains("if-none-match=\"first\"")));
    assert_eq!(window.stats.recent_rows.borrow()[0], row);
    assert_eq!(window.page.blocks()[0].root, block);
    assert_eq!(live.count(THREAD), threads);
    // The same reply with another tag: the same view, and no draw.
    live.engine.say_with(REPORT, 200, &live.sample.reply("/api/activity/messages?period=24h"), Some("\"second\""));
    window.base().refresh();
    wait_until(|| live.count(REPORT) > reports + 1);
    run_for(100);
    assert_eq!(window.stats.recent_rows.borrow()[0], row);
    assert_eq!(live.count(THREAD), threads);
}

pub fn an_error_of_a_thread_shows_only_with_no_reply_yet() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    live.engine.say_with(THREAD, 500, &json!({"error": "Example fault."}), None);
    window.show_session("docs", "").unwrap();
    wait_until(|| !live.lines().is_empty());
    let shown = live.lines();
    assert_eq!(shown.len(), 1);
    assert!(!shown[0].is_empty() && window.page.blocks().is_empty());
    // With a reply in the list, an error keeps the blocks.
    live.engine.say(THREAD, &live.sample.reply("/api/activity/thread?period=24h&seat=docs"));
    window.back_thread();
    window.show_session("docs", "").unwrap();
    wait_until(|| !window.page.blocks().is_empty());
    live.engine.say_with(THREAD, 500, &json!({"error": "Example fault."}), None);
    let count = live.count(THREAD);
    window.show_older();
    wait_until(|| live.count(THREAD) > count);
    run_for(100);
    assert!(!window.page.blocks().is_empty());
}

pub fn a_late_reply_of_a_closed_thread_does_not_count() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    live.engine.hold(true);
    window.show_session("docs", "").unwrap();
    wait_until(|| live.count(THREAD) == 1);
    window.back_thread();
    live.engine.hold(false);
    run_for(150);
    assert!(window.thread().is_none() && window.page.blocks().is_empty() && window.page.list.first_child().is_none());
    // The reply of a thread that another one replaced
    live.engine.hold(true);
    window.show_session("docs", "").unwrap();
    wait_until(|| live.count(THREAD) == 2);
    window.show_session("not-in-reply", "").unwrap();
    live.engine.hold(false);
    run_for(150);
    assert_eq!(live.lines(), ["No messages in 24 hours."]);
}

pub fn a_hidden_window_closes_its_thread_and_reads_again_at_its_next_show() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    wait_until(|| live.engine.open_streams() == 1);
    window.show_session("docs", "").unwrap();
    wait_until(|| !window.page.blocks().is_empty());
    window.base().window().close();
    assert!(!window.base().window().get_visible() && !window.base().is_closed());
    assert!(window.thread().is_none() && !window.base().has_events() && !window.base().has_poll_timer());
    assert!(!window.table.has_tick_callback() && !window.is_watching_layout());
    let count = live.count(REPORT);
    window.base().window().present();
    wait_until(|| live.count(REPORT) == count + 1);
    assert!(window.base().has_events() && window.base().has_poll_timer());
    // Another engine: the window reads it, and its thread.
    let other = Engine::new();
    other.say(REPORT, &live.sample.reply("/api/activity/messages?period=24h"));
    other.say(THREAD, &live.sample.reply("/api/activity/thread?period=24h&seat=docs"));
    window.base().reconnect(&other.base);
    wait_until(|| other.count(REPORT) == 1);
    window.show_session("docs", "").unwrap();
    wait_until(|| other.count(THREAD) == 1 && !window.page.blocks().is_empty());
}

/// The older thread has no reply yet in the first frame after Back, so the stacked page is too short for the place of the reader.
pub fn back_in_a_narrow_window_returns_to_its_place_with_a_late_reply() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    live.say_long_messages(30);
    window.base().window().set_default_size(480, 640);
    settle(window.base().window());
    let outer = window.layout.narrow_scroll.vadjustment();
    let open = |thread: Thread, place: f64| {
        window.open(OpenThread::new(thread, String::new(), None), false, false).unwrap();
        live.wait_for_list();
        outer.set_value(place);
        settle(window.base().window());
        assert_eq!(outer.value(), place);
    };
    let open_two = || {
        open(Thread::All, 900.0);
        open(pair("docs", "release-plan"), 500.0);
        live.engine.hold(true);
    };
    let draw = |frames: i32| {
        if frames > 0 {
            draw_frames(window.base().window(), frames);
        }
    };
    // The places of the page in the painted frames that show messages
    let places = || {
        let places = Rc::new(RefCell::new(Vec::new()));
        let clock = window.base().window().frame_clock().unwrap();
        let (seen, page, adjustment) = (places.clone(), window.clone(), outer.clone());
        let handler = clock.connect_after_paint(move |_| {
            if !page.page.blocks().is_empty() {
                seen.borrow_mut().push(adjustment.value());
            }
        });
        live.engine.hold(false);
        live.wait_for_list();
        clock.disconnect(handler);
        places.take()
    };
    for frames in [0, 1, 5] {
        for is_escape in [false, true] {
            open_two();
            if is_escape {
                window.base().escape_key_released(gdk::Key::Escape);
                assert!(window.window_key(gdk::Key::Escape, gdk::ModifierType::empty()));
            } else {
                window.page.back.emit_clicked();
            }
            draw(frames);
            let places = places();
            assert_eq!(window.thread().unwrap().thread, Thread::All);
            assert!(!places.is_empty() && places.iter().all(|place| *place == 900.0), "{frames} frames: {places:?}");
        }
        // Back again before the reply: the place of the last thread counts.
        open_two();
        live.engine.hold(false);
        open(session("docs"), 700.0);
        live.engine.hold(true);
        window.back_thread();
        draw(5);
        window.back_thread();
        draw(frames);
        let places = places();
        assert!(!places.is_empty() && places.iter().all(|place| *place == 900.0), "{frames} frames: {places:?}");
    }
    // A scroll of the user before the reply wins, also one that ends at the same place.
    for has_returned in [false, true] {
        open_two();
        window.back_thread();
        draw(5);
        let cut = outer.value();
        assert!(cut < 900.0 && cut == outer.upper() - outer.page_size());
        outer.set_value(cut - 40.0);
        if has_returned {
            outer.set_value(cut);
        }
        let place = outer.value();
        let places = places();
        assert!(places.iter().all(|shown| *shown == place), "{place}: {places:?}");
    }
    // Another thread opens before the reply: its head is at the top.
    open_two();
    window.back_thread();
    draw(5);
    window.show_session("docs", "").unwrap();
    places();
    let head = window.page.head.compute_point(&window.layout.narrow_box, &gtk::graphene::Point::zero()).unwrap();
    assert_eq!(outer.value(), f64::from(head.y()));
}

/// GTK gives the focus of a removed widget to the first widget of the list after the next frame, and scrolls to it.
pub fn enter_on_a_route_link_opens_its_thread_at_the_end() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    let scroll = window.page.scroll.vadjustment();
    let is_at_end = || window.page.is_at_bottom() && scroll.value() == scroll.upper() - scroll.page_size();
    let clock = window.base().window().frame_clock().unwrap();
    // The rounds in which the new rows were there at the next frame. The reply has 16 ms, so on a busy PC it needs several tries.
    let early = Rc::new(Cell::new(0));
    for round in 0..60 {
        let count = 30 + round;
        live.say_long_messages(count);
        window.open(OpenThread::new(Thread::All, String::new(), None), false, false).unwrap();
        live.wait_for_list();
        let link = buttons(window.page.list.upcast_ref())
            .into_iter()
            .find(|button| button.has_css_class("asb-msg-route-link"))
            .unwrap();
        assert!(link.grab_focus());
        settle(window.base().window());
        let threads = live.count(THREAD);
        // The first two rounds have a late reply.
        let frames = [1, 5].get(round as usize).copied();
        live.engine.hold(frames.is_some());
        if let Some(frames) = frames {
            link.emit_activate();
            wait_until(|| live.count(THREAD) > threads);
            draw_frames(window.base().window(), frames);
        } else {
            // Directly after a frame
            let is_open = Rc::new(Cell::new(false));
            let open = is_open.clone();
            let painted = clock.connect_after_paint(move |_| {
                if !open.replace(true) {
                    link.emit_activate();
                }
            });
            let (page, seen, is_first) = (window.clone(), early.clone(), Cell::new(true));
            let open = is_open.clone();
            let next = clock.connect_before_paint(move |_| {
                if open.get() && is_first.replace(false) && !page.page.blocks().is_empty() {
                    seen.set(seen.get() + 1);
                }
            });
            window.base().window().queue_draw();
            wait_until(|| live.count(THREAD) > threads);
            live.wait_for_list();
            clock.disconnect(painted);
            clock.disconnect(next);
        }
        live.engine.hold(false);
        live.wait_for_list();
        assert!(matches!(window.thread().unwrap().thread, Thread::Pair(_)));
        let focus = gtk::prelude::GtkWindowExt::focus(window.base().window());
        assert!(focus.is_none(), "round {round}: {focus:?}");
        assert!(is_at_end(), "round {round}: {} of {}", scroll.value(), scroll.upper() - scroll.page_size());
        // The list follows a new message.
        live.say_long_messages(count + 1);
        let time = live.sample.now_ms - 1000 + round;
        let message = json!([format!("m-new-{round}"), "docs", "release-plan", time, "accepted", "", "New."]);
        live.sample.extra.borrow_mut().push(message);
        live.engine.say(REPORT, &live.sample.reply("/api/activity/messages?period=24h"));
        window.base().refresh();
        let newest = format!("long-{count}");
        wait_until(|| window.page.blocks().last().is_some_and(|block| block.id == newest));
        live.wait_for_list();
        assert!(is_at_end(), "round {round}");
        if early.get() == 3 {
            break;
        }
    }
    println!("{} early replies", early.get());
}

/// While the other blocks go in, each frame shows the blocks of the first frame at the same place.
pub fn the_blocks_in_view_stand_still_while_the_list_grows() {
    let live = Live::new();
    let window = &live.window;
    live.present();
    let long: Vec<Value> = (0..200).map(long_message).collect();
    live.engine.say(THREAD, &json!({"total": 200, "messages": long}));
    let thread = pair("docs", "release-plan");
    let place = |id: &str| {
        let block = window.page.blocks().into_iter().find(|block| block.id == id)?.root;
        block.compute_point(&window.page.scroll, &gtk::graphene::Point::zero()).map(|point| point.y())
    };
    // At the end, at a message in the middle, and at the place of the reader after Back
    for (target, is_back) in [("long-199", false), ("long-90", false), ("long-90", true)] {
        if is_back {
            window.show_session("not-in-reply", "").unwrap();
            window.back_thread();
        } else {
            let wanted = (target != "long-199").then(|| target.to_owned());
            window.open(OpenThread::new(thread.clone(), String::new(), wanted), false, false).unwrap();
        }
        let places = Rc::new(RefCell::new(Vec::new()));
        let clock = window.base().window().frame_clock().unwrap();
        let (seen, page) = (places.clone(), window.clone());
        let id = target.to_owned();
        let handler = clock.connect_after_paint(move |_| {
            let block = page.page.blocks().into_iter().find(|block| block.id == id);
            let point =
                block.and_then(|block| block.root.compute_point(&page.page.scroll, &gtk::graphene::Point::zero()));
            seen.borrow_mut().extend(point.map(|point| point.y()));
        });
        wait_until(|| !window.page.blocks().is_empty() && !window.page.has_steps_left());
        settle(window.base().window());
        clock.disconnect(handler);
        let places = places.take();
        assert!(places.len() > 5, "{target}");
        assert!(places.iter().all(|y| (y - places[0]).abs() < 1.0), "{target}: {places:?}");
        assert!((0.0..window.page.scroll.height() as f32).contains(&place(target).unwrap()));
        assert_eq!(window.page.is_at_bottom(), target == "long-199");
    }
}

// The end of a window during its work

fn assert_ends(prepare: impl FnOnce(&Live)) {
    let live = Live::new();
    live.present();
    prepare(&live);
    let (window, widget) = (Rc::downgrade(&live.window), live.window.base().window().downgrade());
    let table = live.window.table.downgrade();
    let block = live.window.page.list.downgrade();
    drop(live);
    wait_until(|| window.upgrade().is_none());
    wait_until(|| widget.upgrade().is_none() && table.upgrade().is_none() && block.upgrade().is_none());
}

pub fn a_closed_messages_window_goes_during_its_work() {
    assert_ends(|_| ());
    // A read of the report, and one of a thread
    assert_ends(|live| {
        live.engine.hold(true);
        live.window.base().refresh();
        live.window.show_session("docs", "").unwrap();
        wait_until(|| live.count(THREAD) == 1);
    });
    // The idle steps of a long list and its scroll handler
    assert_ends(|live| {
        let long: Vec<Value> = (0..400).map(long_message).collect();
        live.engine.say(THREAD, &json!({"total": 1200, "messages": long}));
        live.window.show_session("docs", "").unwrap();
        wait_until(|| !live.window.page.blocks().is_empty());
        assert!(live.window.page.has_steps_left() && live.window.is_watching_layout());
    });
    // The first list step, which waits for the next frame, and a session that gets a seat
    assert_ends(|live| {
        live.window.base().window().set_default_size(600, 700);
        settle(live.window.base().window());
        live.window.open(OpenThread::new(Thread::All, String::new(), None), false, false).unwrap();
        live.window.show_session("render-farm", "").unwrap();
        assert!(live.window.is_watching_layout());
    });
}

fn long_message(index: i64) -> Value {
    json!({
        "id": format!("long-{index}"), "from": if index % 3 == 0 { "docs" } else { "release-plan" }, "to": if index % 3 == 0 { "release-plan" } else { "docs" },
        "atMs": 1_793_000_000_000_i64 + index * 1000, "status": "accepted", "reason": "", "fromLabel": "", "toLabel": "",
        "text": "Check the guide and keep the release steps in order. ".repeat(4 + index as usize % 5),
    })
}

/// The pages of memory that this program uses, in KB
pub fn memory_kb() -> usize {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = text.lines().find_map(|line| line.strip_prefix("RssAnon:"));
    line.and_then(|line| line.trim().split(' ').next()?.parse().ok()).unwrap_or_default()
}

pub fn fifty_opens_and_closes_keep_no_memory() {
    let (_settings, folder) = (Settings::new(), TempDir::new().unwrap());
    let sample = Sample::new();
    let round = || {
        let mut start =
            ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
        start.fetch = Some(sample.fetch());
        let window = MessagesWindow::new(start);
        window.base().window().present();
        window.base().refresh();
        window.show_session("docs", "").unwrap();
        settle(window.base().window());
        window.back_thread();
        window.base().window().close();
        let (weak, widget) = (Rc::downgrade(&window), window.base().window().downgrade());
        drop(window);
        wait_until(|| weak.upgrade().is_none() && widget.upgrade().is_none());
        sample.take_routes();
    };
    (0..15).for_each(|_| round());
    let before = memory_kb();
    (0..50).for_each(|_| round());
    let growth = memory_kb().saturating_sub(before);
    println!("50 opens and closes: {growth} KB more");
    assert!(growth < 6000, "{growth} KB");
}

/// The first frame and the whole list of 600 messages.
pub fn a_thread_of_600_messages_opens_at_once() {
    let (_settings, folder) = (Settings::new(), TempDir::new().unwrap());
    let sample = Sample::new();
    let reads = sample.clone();
    let long = json!({"total": 600, "messages": (0..600).map(long_message).collect::<Vec<_>>()});
    let mut start =
        ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
    start.fetch = Some(Rc::new(move |route| {
        Ok(map_of(if route.starts_with(THREAD) { long.clone() } else { reads.reply(route) }))
    }));
    let window = MessagesWindow::new(start);
    window.base().window().present();
    window.base().refresh();
    settle(window.base().window());
    let begin = Instant::now();
    window.open(OpenThread::new(Thread::All, String::new(), None), false, false).unwrap();
    let opened = begin.elapsed();
    let first_blocks = window.page.blocks().len();
    let is_drawn = Rc::new(Cell::new(false));
    let drawn = is_drawn.clone();
    let clock = window.base().window().frame_clock().unwrap();
    let handler = clock.connect_after_paint(move |_| drawn.set(true));
    wait_until(|| is_drawn.get());
    let first_frame = begin.elapsed();
    clock.disconnect(handler);
    wait_until(|| !window.page.has_steps_left());
    let whole = begin.elapsed();
    println!(
        "600 messages: open {opened:?} ({first_blocks} blocks), first frame {first_frame:?}, whole list {whole:?}"
    );
    assert_eq!(window.page.blocks().len(), 600);
    assert!(first_blocks < 40, "{first_blocks}");
    window.base().finish();
    window.base().window().destroy();
    run_idle_work();
}
