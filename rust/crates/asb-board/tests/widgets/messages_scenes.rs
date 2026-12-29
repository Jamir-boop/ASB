//! The Messages window next to 1.26.0: the programs of `tests/fixtures/make-board-messages-window.py`, step by step.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use asb_board::activity::messages::MessagesWindow;
use asb_board::activity::window::{ActivityApp, ActivityStart, ActivityWindowImpl, SyncFetch};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::messages::Status;
use asb_board::logic::messages::round_table::seated_chord_keys;
use asb_board::logic::messages::threads::Thread;
use asb_board::logic::messages::window::OpenThread;
use asb_board::logic::row::Row;
use gtk::gdk;
use gtk::glib::translate::IntoGlib;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use crate::comparison::{accessible_text, clear_style, is_same_environment, short_hash};
use crate::harness::{node, run_idle_work, settle};

pub const NOW_MS: i64 = 1_784_028_600_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

fn programs(fixture: &str) -> Vec<Value> {
    let fixture = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")).join(fixture);
    let file = std::env::var_os("ASB_BOARD_MESSAGES_WINDOW").map_or(fixture, PathBuf::from);
    let mut data: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    serde_json::from_value(data["programs"].take()).unwrap()
}

pub struct NoBoard;

impl ActivityApp for NoBoard {
    fn has_open_board(&self) -> bool {
        false
    }
    fn trim_heap_later(&self) {}
    fn forget(&self, _kind: &str, _window: &adw::Window) {}
}

/// The made-up engine of the generator
struct State {
    program: Value,
    reply: usize,
    routes: Vec<String>,
    error: Option<String>,
    window_error: Option<String>,
}

fn decoded(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' {
            bytes.push(u8::from_str_radix(std::str::from_utf8(&tail[..2]).unwrap(), 16).unwrap());
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).unwrap()
}

pub fn map_of(value: Value) -> Row {
    let Value::Object(map) = value else { panic!("not an object") };
    map
}

fn without(record: &Value, names: &[&str]) -> Map<String, Value> {
    let map = record.as_object().unwrap();
    map.iter()
        .filter(|(name, _)| !names.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn fetch_reply(state: &mut State, route: &str) -> Result<Row, String> {
    state.routes.push(route.into());
    let (path, query) = route.split_once('?').unwrap();
    let arguments: Vec<(&str, String)> = query
        .split('&')
        .map(|part| part.split_once('=').unwrap())
        .map(|(name, value)| (name, decoded(value)))
        .collect();
    let argument = |name: &str| arguments.iter().find(|(known, _)| *known == name).map(|(_, value)| value.as_str());
    let data = &state.program["replies"][state.reply];
    let period = argument("period").unwrap();
    let (unit, count) = match period {
        "24h" => ("hour", 24),
        "7d" => ("day", 7),
        _ => ("day", 30),
    };
    let (first, size) = if unit == "hour" {
        (NOW_MS - NOW_MS % HOUR + HOUR - count * HOUR, HOUR)
    } else {
        (data["midnight"].as_i64().unwrap() - (count - 1) * DAY, DAY)
    };
    let starts: Vec<i64> = (0..count).map(|index| first + index * size).collect();
    let at = |record: &Value| record["atMs"].as_i64().unwrap();
    let records = data["messages"].as_array().unwrap().iter().filter(|record| at(record) >= starts[0]);
    if path == "/api/activity/messages" {
        if let Some(error) = &state.window_error {
            return Err(error.clone());
        }
        let messages: Vec<_> = records.map(|record| without(record, &["text", "times"])).collect();
        return Ok(map_of(json!({
            "period": period, "nowMs": data["nowMs"], "buckets": {"unit": unit, "startsMs": starts}, "machines": data["machines"],
            "seats": data["seats"], "truncated": false, "messages": messages,
        })));
    }
    if let Some(error) = &state.error {
        return Err(error.clone());
    }
    let number = |name: &str, default: i64| argument(name).map_or(default, |text| text.parse().unwrap());
    let is_mine = |record: &&Value| {
        let (from, to) = (record["from"].as_str(), record["to"].as_str());
        if argument("all").is_some() {
            (number("from", 0)..number("to", i64::MAX)).contains(&at(record))
        } else if let Some(seat) = argument("seat") {
            from == Some(seat) || to == Some(seat)
        } else if let Some(status) = argument("status") {
            record["status"] == status
        } else {
            let ends = (argument("a"), argument("b"));
            (from, to) == ends || (to, from) == ends
        }
    };
    let mine: Vec<&Value> = records.filter(is_mine).collect();
    let first = mine.len().saturating_sub(number("limit", 60) as usize);
    let shown: Vec<_> = mine[first..]
        .iter()
        .map(|record| {
            let mut message = without(record, &["times"]);
            let text = record["text"].as_str().map(|text| text.repeat(record["times"].as_u64().unwrap() as usize));
            message.insert("text".into(), json!(text));
            message
        })
        .collect();
    Ok(map_of(json!({"total": mine.len(), "messages": shown})))
}

pub fn number(value: impl Into<f64>) -> String {
    format!("{:.3}", value.into())
}

pub fn quoted(text: Option<&str>) -> String {
    text.map_or_else(|| "-".into(), |text| json!(text).to_string())
}

/// One line for each widget. The scrollbars fade by themselves, so they have none.
fn dump(widget: &gtk::Widget, is_mapped: bool, depth: usize, lines: &mut Vec<String>) {
    if widget.is::<gtk::Scrollbar>() {
        return;
    }
    let mut classes: Vec<String> = widget.css_classes().iter().map(ToString::to_string).collect();
    for class in &mut classes {
        if class.strip_prefix("asb-activity-").is_some_and(|end| end.bytes().all(|byte| byte.is_ascii_digit())) {
            *class = "asb-activity-N".into();
        }
    }
    classes.sort();
    let bounds = is_mapped.then(|| widget.compute_bounds(&widget.parent().unwrap())).flatten().map_or_else(
        || "-".into(),
        |place| [place.x(), place.y(), place.width(), place.height()].map(number).join(" "),
    );
    let flag = i32::from;
    let mut parts = vec![
        format!("{}{} [{}] {bounds}", "  ".repeat(depth), widget.css_name(), classes.join(" ")),
        format!(
            "v{}m{}s{}t{}f{}",
            flag(widget.get_visible()),
            flag(widget.is_mapped()),
            flag(widget.get_sensitive()),
            flag(widget.can_target()),
            flag(widget.is_focusable())
        ),
        format!(
            "{},{},{},{}",
            widget.halign().into_glib(),
            widget.valign().into_glib(),
            flag(widget.hexpands()),
            flag(widget.vexpands())
        ),
        format!("{},{},{},{}", widget.margin_start(), widget.margin_end(), widget.margin_top(), widget.margin_bottom()),
        format!("{},{}", widget.size_request().0, widget.size_request().1),
        quoted(widget.tooltip_text().as_deref()),
        quoted(accessible_text(widget, gtk::AccessibleProperty::Label.into_glib()).as_deref()),
        quoted(accessible_text(widget, gtk::AccessibleProperty::Description.into_glib()).as_deref()),
    ];
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        parts.push(format!(
            "{} {},{},{},{},{},{},{},{},{},{}",
            quoted(Some(&label.label())),
            label.ellipsize().into_glib(),
            flag(label.wraps()),
            label.wrap_mode().into_glib(),
            label.lines(),
            label.width_chars(),
            label.max_width_chars(),
            label.justify().into_glib(),
            number(label.xalign()),
            flag(label.is_selectable()),
            flag(label.uses_markup())
        ));
    }
    if let Some(image) = widget.downcast_ref::<gtk::Image>() {
        parts.push(format!("{} {}", image.icon_name().unwrap_or("None".into()), image.pixel_size()));
    }
    if let Some(row) = widget.downcast_ref::<gtk::Box>()
        && widget.layout_manager().is_some_and(|manager| manager.is::<gtk::BoxLayout>())
    {
        parts.push(format!("{},{}", row.spacing(), flag(row.is_homogeneous())));
    }
    if let Some(stack) = widget.downcast_ref::<gtk::Stack>() {
        parts.push(stack.visible_child_name().unwrap_or("None".into()).into());
    }
    if let Some(scroll) = widget.downcast_ref::<gtk::ScrolledWindow>() {
        parts.push(format!("{},{}", scroll.policy().1.into_glib(), flag(scroll.propagates_natural_height())));
    }
    lines.push(parts.join(" | "));
    let mut child = widget.first_child();
    while let Some(widget) = child {
        dump(&widget, is_mapped, depth + 1, lines);
        child = widget.next_sibling();
    }
}

fn node_hash(widget: &impl IsA<gtk::Widget>, is_drawn: bool) -> String {
    let drawing = (is_drawn && widget.is_mapped()).then(|| node(widget)).flatten();
    drawing.map_or_else(|| "-".into(), |drawing| short_hash(&drawing.serialize()))
}

/// The buttons that a user can click: also in a window that is not on the screen, a page behind another one has none.
pub fn buttons(widget: &gtk::Widget) -> Vec<gtk::Button> {
    let (mut found, mut child) = (Vec::new(), widget.first_child());
    while let Some(widget) = child {
        if widget.get_visible() && widget.is_child_visible() {
            found.extend(widget.downcast_ref::<gtk::Button>().filter(|button| button.get_sensitive()).cloned());
            found.extend(buttons(&widget));
        }
        child = widget.next_sibling();
    }
    found
}

fn thread_value(open: &OpenThread) -> Value {
    let (kind, key) = match &open.thread {
        Thread::Time(start, end) => ("time", json!([*start as i64, *end as i64])),
        Thread::All => ("all", json!("all")),
        Thread::Status(status) => ("status", json!(status.id())),
        Thread::Pair((first, second)) => ("pair", json!([first, second])),
        Thread::Session(id) => ("session", json!(id)),
    };
    json!([kind, key, open.title, open.target, open.limit])
}

pub fn set_text_scale(scale: f64) {
    gtk::Settings::default().unwrap().set_gtk_xft_dpi((scale * 96.0 * 1024.0).round() as i32);
}

pub fn colors(name: &str) -> Option<ThemeColors> {
    let [background, text, accent, muted, divider] = match name {
        "custom" => ["#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"],
        "black" => ["#000000", "#d0d0d0", "#e0474c", "#a0a0a0", "#303030"],
        _ => return None,
    }
    .map(String::from);
    Some(ThemeColors { background, text, accent, muted, divider })
}

fn run_step(window: &MessagesWindow, state: &RefCell<State>, action: &Value) {
    let base = window.base();
    let place = |values: &[&str], share: f64| (share * values.len() as f64) as usize;
    let scroll_to = |scroll: &gtk::ScrolledWindow| {
        let adjustment = scroll.vadjustment();
        adjustment.set_value(action[1].as_f64().unwrap() * (adjustment.upper() - adjustment.page_size()));
    };
    let text = |index: usize| action[index].as_str().map(String::from);
    let size = |index: usize| action[index].as_i64().unwrap();
    match action[0].as_str().unwrap() {
        "refresh" => {
            state.borrow_mut().reply = size(1) as usize;
            base.refresh();
        }
        "period" => base.set_period(&text(1).unwrap()).unwrap(),
        "error" => state.borrow_mut().error = text(1),
        "window-error" => state.borrow_mut().window_error = text(1),
        "open" => {
            let thread = match (action[1].as_str().unwrap(), &action[2]) {
                ("pair", ends) => {
                    let end = |index: usize| ends[index].as_str().unwrap().to_owned();
                    Thread::Pair((end(0), end(1)))
                }
                ("status", id) => {
                    let id = id.as_str().unwrap();
                    Thread::Status(Status::ALL.into_iter().find(|status| status.id() == id).unwrap())
                }
                _ => Thread::All,
            };
            let _ = window.open(OpenThread::new(thread, String::new(), text(3)), false, false);
        }
        "session" => drop(window.show_session(&text(1).unwrap(), &text(2).unwrap())),
        "bucket" => drop(window.open_bucket(size(1) as usize, action[2] == true)),
        "click" => {
            let found = buttons(base.data_page().upcast_ref());
            if !found.is_empty() {
                found[(action[1].as_f64().unwrap() * found.len() as f64) as usize].emit_clicked();
            }
        }
        "back" => window.back_thread(),
        "escape" => {
            base.set_thread_closed_now();
            window.window_key(gdk::Key::Escape, gdk::ModifierType::empty());
        }
        "alt-left" => {
            window.window_key(gdk::Key::Left, gdk::ModifierType::ALT_MASK);
        }
        "step" => window.step_time(size(1) < 0, None),
        "older" => {
            if window.thread().is_some() {
                window.show_older();
            }
        }
        "scroll" => scroll_to(&window.page.scroll),
        "outer" => scroll_to(&window.layout.narrow_scroll),
        "hover" => {
            let view = window.view();
            let seated = view.as_ref().map_or_else(Vec::new, |view| view.seated.clone());
            let chords = view.as_ref().map_or_else(Vec::new, |view| seated_chord_keys(view, &view.seated));
            let names: Vec<&str> = seated.iter().map(String::as_str).collect();
            let seat = action[1].as_f64().and_then(|share| seated.get(place(&names, share)).cloned());
            let chord =
                action[2].as_f64().and_then(|share| chords.get((share * chords.len() as f64) as usize).cloned());
            let row = window.table.hover().row;
            window.table.set_hover_for_test(seat, chord, row);
        }
        "size" => base.window().set_default_size(size(1) as i32, size(2) as i32),
        "scale" => set_text_scale(action[1].as_f64().unwrap()),
        "palette" => base.set_palette(colors(action[1].as_str().unwrap())),
        "hide" => {
            base.close_to_hidden();
            base.window().present();
            base.refresh();
        }
        name => panic!("unknown step {name}"),
    }
}

/// The widget with the focus: its name, its classes, and its accessible name
fn focus_text(window: &MessagesWindow) -> Option<String> {
    let widget = gtk::prelude::GtkWindowExt::focus(window.base().window())?;
    let mut classes: Vec<String> = widget.css_classes().iter().map(ToString::to_string).collect();
    classes.sort();
    let name = accessible_text(&widget, gtk::AccessibleProperty::Label.into_glib());
    Some(format!("{} [{}] {}", widget.css_name(), classes.join(" "), quoted(name.as_deref())))
}

fn scroll_values(window: &MessagesWindow) -> Vec<String> {
    let scrolls = [&window.page.scroll, &window.layout.narrow_scroll].map(|scroll| scroll.vadjustment());
    scrolls.iter().flat_map(|scroll| [scroll.value(), scroll.upper()]).map(number).collect()
}

fn play(program: &Value) -> Vec<String> {
    let name = program["name"].as_str().unwrap();
    let theme = program["theme"].as_str().unwrap();
    let scheme = if theme == "light" { adw::ColorScheme::ForceLight } else { adw::ColorScheme::ForceDark };
    adw::StyleManager::default().set_color_scheme(scheme);
    set_text_scale(program["scale"].as_f64().unwrap());
    let state = Rc::new(RefCell::new(State {
        program: program.clone(),
        reply: 0,
        routes: Vec::new(),
        error: None,
        window_error: None,
    }));
    let folder = TempDir::new().unwrap();
    let mut start =
        ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
    let shared = state.clone();
    let fetch: SyncFetch = Rc::new(move |route| fetch_reply(&mut shared.borrow_mut(), route));
    start.fetch = Some(fetch);
    start.clock = Some(Rc::new(|| NOW_MS));
    let window = MessagesWindow::new(start);
    let base = window.base().clone();
    // The pointer of the display is somewhere: a window that grows under it gets a hover. No event finds a widget below the pages.
    base.stack().set_can_target(false);
    let size = |index: usize| program["size"][index].as_i64().unwrap() as i32;
    base.window().set_default_size(size(0), size(1));
    if let Some(colors) = colors(theme) {
        base.set_palette(Some(colors));
    }
    let is_mapped = program["mapped"] != false;
    let rest = || if is_mapped { settle(base.window()) } else { run_idle_work() };
    if is_mapped {
        base.window().present();
    }
    rest();
    let mut faults = Vec::new();
    let css = window.palette_css(&base.palette()).replace(base.css_scope(), ".asb-activity-N");
    if program["result"]["css"] != short_hash(css.as_bytes()) {
        faults.push(format!("{name}: css"));
    }
    for (step, action) in program["steps"].as_array().unwrap().iter().enumerate() {
        let frame = Rc::new(RefCell::new(None));
        let clock = base.window().frame_clock();
        let handler = clock.as_ref().map(|clock| {
            let (first, window) = (frame.clone(), window.clone());
            clock.connect_after_paint(move |_| {
                first.borrow_mut().get_or_insert_with(|| scroll_values(&window));
            })
        });
        run_step(&window, &state, action);
        let mut lit = Vec::new();
        for block in window.page.blocks() {
            if block.root.has_css_class("asb-msg-hl") {
                block.root.remove_css_class("asb-msg-hl");
                lit.push(block.id.clone());
            }
        }
        rest();
        if let (Some(clock), Some(handler)) = (clock, handler) {
            clock.disconnect(handler);
        }
        let mut count = 0;
        while is_mapped && window.page.has_steps_left() {
            count += 1;
            assert!(count < 400, "{name}: the idle steps do not end");
            rest();
        }
        rest();
        let mut lines = Vec::new();
        dump(base.data_page().upcast_ref(), is_mapped, 0, &mut lines);
        if let Some(folder) = std::env::var_os("ASB_MESSAGES_DUMP") {
            let file = PathBuf::from(folder).join(format!("{name}-{step:02}-rs.txt"));
            std::fs::write(file, format!("{action}\n{}\n", lines.join("\n"))).unwrap();
        }
        let drawn: [&gtk::Widget; 4] = [
            window.table.upcast_ref(),
            window.page.list.upcast_ref(),
            window.stats.root.upcast_ref(),
            window.page.head.upcast_ref(),
        ];
        let shown = json!({
            "tree": short_hash(lines.join("\n").as_bytes()),
            "nodes": drawn.map(|widget| node_hash(widget, is_mapped)),
            "routes": std::mem::take(&mut state.borrow_mut().routes),
            "thread": window.thread().as_ref().map(thread_value),
            "stack": window.stack().iter().map(thread_value).collect::<Vec<_>>(),
            "lit": lit,
            "scroll": scroll_values(&window),
            "frame": frame.borrow().clone(),
            "focus": focus_text(&window),
            "stick": window.page.is_at_bottom(),
            "blocks": window.page.blocks().len(),
            "tip": window.table.disc_tip(),
        });
        let wanted = &program["result"]["steps"][step];
        for (key, value) in wanted.as_object().unwrap() {
            // A slow redraw of 1.26.0 paints one frame at the old place of the stacked page. The port is at the last place at once.
            let is_early = key == "frame" && shown[key] == wanted["scroll"];
            if shown[key] != *value && !is_early {
                faults
                    .push(format!("{name} step {step} {action}: {key}\n    1.26.0 {value}\n    port   {}", shown[key]));
            }
        }
        if !faults.is_empty() {
            // The next steps start from another state.
            break;
        }
    }
    base.finish();
    base.window().destroy();
    run_idle_work();
    faults
}

fn play_all(fixture: &str) {
    clear_style();
    let settings = gtk::Settings::default().unwrap();
    settings.set_gtk_enable_animations(false);
    let wanted = std::env::var("ASB_MESSAGES_PROGRAM").ok();
    let (mut faults, mut count) = (Vec::new(), 0);
    for program in
        programs(fixture).iter().filter(|program| wanted.as_ref().is_none_or(|name| program["name"] == *name))
    {
        count += program["steps"].as_array().unwrap().len();
        faults.extend(play(program));
    }
    settings.set_gtk_xft_dpi(-1);
    settings.set_gtk_enable_animations(true);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    println!("{count} steps");
    assert!(faults.is_empty(), "{} faults\n{}", faults.len(), faults.join("\n"));
}

pub fn the_messages_window_is_equal_after_each_step() {
    if !is_same_environment() {
        return;
    }
    play_all("board-messages-window-scenes.json");
}

/// More programs in a window that is not on the screen: all texts, states, and routes, with no places. Some margins follow the font.
pub fn the_messages_window_has_the_same_texts_after_each_step() {
    if !is_same_environment() {
        return;
    }
    play_all("board-messages-window.json");
}
