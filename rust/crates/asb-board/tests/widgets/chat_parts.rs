//! The count strip, the status bar, and the layouts of the Messages window against `tests/fixtures/make-board-chat-parts.py`, line by line.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

use adw::prelude::*;
use asb_board::activity::layouts::{
    CapLayout, CenterLayout, LedgerStack, Route, ThreadBlockLayout, ThreadHeadLayout, TotalStack, set_route,
};
use asb_board::activity::strip::{CountStrip, StatusShare, StripHost};
use asb_board::logic::activity_text::{ActivityPalette, activity_palette};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::messages::MessagesReply;
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::comparison::{accessible_text, clear_style, compare, is_same_environment, short_hash};
use crate::harness::{node, picture, settle};
use crate::window_scenes::CUSTOM;

const ACROSS: gtk::Orientation = gtk::Orientation::Horizontal;
const DOWN: gtk::Orientation = gtk::Orientation::Vertical;
const LONG: &str = "A long line with many words that does not fit in a narrow place";
const DARK: [&str; 5] = ["#242424", "#ffffff", "#3584e4", "#9a9996", "#383838"];
const LIGHT: [&str; 5] = ["#fafafa", "#1e1e1e", "#3584e4", "#5e5c64", "#d8d8d8"];

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-chat-parts.json");
    let file = std::env::var_os("ASB_BOARD_CHAT_PARTS").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

struct Host {
    text_scale: f64,
    palette: Rc<ActivityPalette>,
    opened: RefCell<Vec<(usize, bool)>>,
}

impl StripHost for Host {
    fn text_scale(&self) -> f64 {
        self.text_scale
    }

    fn palette(&self) -> Rc<ActivityPalette> {
        self.palette.clone()
    }

    fn chord_gray(&self) -> String {
        "#8a8a8a".into()
    }

    fn open_time(&self, index: usize, in_thread: bool) {
        self.opened.borrow_mut().push((index, in_thread));
    }
}

fn host(theme: &str, text_scale: f64) -> Rc<Host> {
    let colors = match theme {
        "dark" => DARK,
        "light" => LIGHT,
        _ => CUSTOM,
    };
    let scheme = if theme == "light" { adw::ColorScheme::ForceLight } else { adw::ColorScheme::ForceDark };
    adw::StyleManager::default().set_color_scheme(scheme);
    let [background, text, accent, muted, divider] = colors.map(String::from);
    let palette = Rc::new(activity_palette(&ThemeColors { background, text, accent, muted, divider }));
    Rc::new(Host { text_scale, palette, opened: RefCell::default() })
}

fn weak(host: &Rc<Host>) -> Weak<dyn StripHost> {
    let host: Rc<dyn StripHost> = host.clone();
    Rc::downgrade(&host)
}

/// The nodes and the picture of a widget
fn look(widget: &impl IsA<gtk::Widget>) -> String {
    node(widget)
        .map_or("- -".into(), |node| format!("{} {}", short_hash(&node.serialize()), short_hash(&picture(widget))))
}

fn accessible(widget: &impl IsA<gtk::Widget>) -> String {
    let properties = [
        ("label", gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL),
        ("description", gtk::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION),
    ];
    let text = |(name, property)| {
        accessible_text(widget.upcast_ref(), property).map_or(String::new(), |text| format!(" {name}={}", json!(text)))
    };
    properties.map(text).concat()
}

fn show(child: &impl IsA<gtk::Widget>, width: i32) -> gtk::Window {
    let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(child).build();
    let window = gtk::Window::builder().default_width(width + 40).default_height(300).child(&clamp).build();
    window.present();
    settle(&window);
    window
}

fn share_lines(theme: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for width in [60, 337] {
        let host = host(theme, 1.0);
        let share = StatusShare::new(weak(&host));
        share.set_valign(gtk::Align::Start);
        let window = show(&share, width);
        for counts in [[0, 0, 0, 0, 0], [465, 8, 0, 3, 0], [100_000, 1, 1, 1, 1], [0, 0, 0, 0, 5], [1, 1, 1, 0, 0]] {
            share.update(&counts);
            settle(&window);
            let size = format!("{}x{}", share.width(), share.height());
            lines.push(format!("{width} {counts:?} {size} {}{}", look(&share), accessible(&share)));
        }
        window.destroy();
    }
    lines
}

/// The reply of a name: the unit, the local start of the first bucket, the messages of each bucket with the ones that were not sent, and the time from
/// the last start to now
fn reply(name: &str) -> (Vec<f64>, MessagesReply) {
    const HOUR: i64 = 3_600_000;
    type Counts = Vec<(usize, usize)>;
    let week = (2026, 10, 19, 0);
    let (unit, first, counts, after): (_, _, Counts, _) = match name {
        "a day" => {
            let count = |index: usize| {
                (index * 7 % 11, usize::from(index.is_multiple_of(6) && !(index * 7).is_multiple_of(11)))
            };
            ("hour", (2026, 10, 24, 15), (0..24).map(count).collect(), 5)
        }
        "a week" => ("day", week, vec![(3, 0), (0, 0), (12, 2), (4, 0), (4, 4), (0, 0), (2, 1)], 5),
        "a full week" => ("day", week, (1..8).map(|count| (count, 0)).collect(), 24 * HOUR),
        "a quarter" => {
            let count = |index: usize| (index * 13 % 17, if index % 9 == 4 && index * 13 % 17 > 1 { 2 } else { 0 });
            ("day", (2026, 7, 27, 0), (0..90).map(count).collect(), 5)
        }
        "one" => ("day", week, vec![(3, 1)], 5),
        "two" => ("hour", (2026, 10, 19, 23), vec![(3, 1), (1, 0)], 5),
        "none" => ("day", week, vec![], 5),
        other => panic!("{other}"),
    };
    let (year, month, day, hour) = first;
    let first = glib::DateTime::from_local(year, month, day, hour, 0, 0.0).unwrap();
    let start = |index| if unit == "hour" { first.add_hours(index) } else { first.add_days(index) };
    let starts: Vec<i64> = (0..counts.len() as i32).map(|index| start(index).unwrap().to_unix() * 1000).collect();
    let mut messages = Vec::new();
    for (start, (count, not_sent)) in starts.iter().zip(&counts) {
        messages.extend((0..*count).map(|number| {
            let status = if number < *not_sent { "not-sent" } else { "accepted" };
            json!({ "id": "m", "from": "a", "to": "b", "atMs": start, "status": status })
        }));
    }
    let now = starts.last().map_or(5, |start| start + after);
    let reply = json!({ "nowMs": now, "messages": messages, "buckets": { "unit": unit, "startsMs": starts } });
    let reply = MessagesReply::read(reply.as_object().unwrap()).unwrap();
    (reply.starts.clone(), reply)
}

fn python(value: impl Into<Value>) -> String {
    match value.into() {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        value => value.to_string(),
    }
}

fn strip_lines(name: &str, theme: &str, width: i32, scale: f64) -> Vec<String> {
    let host = host(theme, scale);
    let (starts, reply) = reply(name);
    let strip = CountStrip::new(weak(&host), width == 712);
    strip.set_margin_top(20);
    strip.set_margin_start(20);
    let button = gtk::Button::with_label("x");
    let content = gtk::Box::new(DOWN, 0);
    content.append(&button);
    content.append(&strip);
    let window = show(&content, width);
    button.grab_focus();
    let mut lines = Vec::new();
    let mut take = |step: &str| {
        settle(&window);
        let (state, cursor) = (strip.state(), strip.cursor().and_then(|cursor| cursor.name()));
        let opened: Vec<_> =
            host.opened.take().iter().map(|(index, in_thread)| format!("[{index}, {in_thread}]")).collect();
        lines.push(format!(
            "{step}: {}x{} {} {} {} {} [{}]{}",
            strip.width(),
            strip.height(),
            look(&strip),
            python(state.hover),
            python(state.is_keyboard),
            cursor.as_deref().unwrap_or("-"),
            opened.join(", "),
            accessible(&strip),
        ));
    };
    take("empty");
    strip.update(&reply).unwrap();
    take("reply");
    let place = f64::from(strip.width());
    for x in [0.0, place * 0.37, place * 0.5, place * 0.71, place] {
        strip.pointer_moved(x);
        take(&format!("move {x:.3}"));
        strip.clicked(x);
    }
    for key in ["Left", "Left", "Return", "Home", "Right", "Tab"] {
        let is_taken = strip.key_pressed(gdk::Key::from_name(key).unwrap());
        take(&format!("{key} {}", python(is_taken)));
    }
    strip.set_hover(None);
    strip.grab_focus();
    gtk::prelude::GtkWindowExt::set_focus_visible(&window, true);
    take("focus");
    let mut places = vec![starts.len().wrapping_sub(1), starts.len() / 2];
    places.dedup();
    for index in places.into_iter().filter(|_| !starts.is_empty()) {
        button.grab_focus();
        strip.set_open(Some(index));
        strip.update(&reply).unwrap();
        take(&format!("open {index}"));
        strip.grab_focus();
        take("focus on the open bucket");
        button.grab_focus();
        strip.key_pressed(gdk::Key::Return);
        take("Enter on the open bucket");
    }
    window.destroy();
    lines
}

/// The sizes at many sizes of the other side, and the place of each widget in this one
fn sizes(widget: &gtk::Widget) -> String {
    let mut measures = Vec::new();
    for (orientation, other, wanted) in
        [(DOWN, ACROSS, &[0, 7, 60, 111, 180, 400, 5000][..]), (ACROSS, DOWN, &[0, 7, 60, 111, 400])]
    {
        let least = widget.measure(other, -1).0;
        for size in [-1].into_iter().chain(wanted.iter().copied().filter(|size| *size >= least)) {
            measures.push(format!("{:?}", <[i32; 4]>::from(widget.measure(orientation, size))));
        }
    }
    fn add(widget: &gtk::Widget, child: &gtk::Widget, places: &mut Vec<String>) {
        let place = child.compute_bounds(widget).unwrap();
        let size = format!("{:.0}x{:.0}", place.width(), place.height());
        places.push(format!("{:.3},{:.3},{size},{}", place.x(), place.y(), child.baseline()));
        children(child).iter().for_each(|item| add(widget, item, places));
    }
    let mut places = Vec::new();
    children(widget).iter().for_each(|child| add(widget, child, &mut places));
    let size = format!("{}x{}", widget.width(), widget.height());
    format!("{} {size} [{}] {}", widget.request_mode().into_glib(), measures.join(", "), places.join(" "))
}

fn children(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling).collect()
}

fn text(value: &str) -> gtk::Label {
    gtk::Label::builder().label(value).xalign(0.0).wrap(true).build()
}

fn hidden_text(value: &str) -> gtk::Label {
    gtk::Label::builder().label(value).xalign(0.0).wrap(true).visible(false).build()
}

fn boxed(layout: &impl IsA<gtk::LayoutManager>, children: &[gtk::Widget]) -> gtk::Box {
    let content = gtk::Box::default();
    content.set_layout_manager(Some(layout.clone()));
    children.iter().for_each(|child| content.append(child));
    content
}

fn layout_lines(width: i32) -> Vec<String> {
    let lines = RefCell::new(Vec::new());
    let take = |name: &str, widget: &gtk::Widget| {
        let grid = gtk::Grid::new();
        grid.attach(widget, 0, 0, 1, 1);
        // The content has the height that it needs, also when the window is lower.
        let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&grid).build();
        let window = show(&scroller, width);
        lines.borrow_mut().push(format!("{name}: {}", sizes(widget)));
        window.destroy();
    };
    for (name, align) in [("start", gtk::Align::Start), ("end", gtk::Align::End), ("fill", gtk::Align::Fill)] {
        let first = text(LONG);
        first.set_max_width_chars(30);
        let block =
            boxed(&ThreadBlockLayout::new(), &[first.upcast(), text("short").upcast(), hidden_text("hidden").upcast()]);
        block.set_halign(align);
        block.set_hexpand(true);
        take(&format!("block {name}"), block.upcast_ref());
    }
    let image = || gtk::Picture::new().upcast::<gtk::Widget>();
    let kinds = [
        ("empty", vec![]),
        ("tall", vec![image()]),
        ("plain", vec![gtk::Label::new(Some("x")).upcast()]),
        ("both", vec![image(), text(LONG).upcast()]),
    ];
    for (name, children) in kinds {
        take(&format!("block {name}"), boxed(&ThreadBlockLayout::new(), &children).upcast_ref());
    }
    let heads =
        [("Sender 12:34", "Accepted", 6), ("Sender with a long name 12:34", LONG, 9), ("a", "b", 0), (LONG, LONG, 6)];
    for (first, second, gap) in heads {
        let head = boxed(&ThreadHeadLayout::new(gap), &[text(first).upcast(), text(second).upcast()]);
        take(&format!("head {gap}"), head.upcast_ref());
    }
    for plans in [&[][..], &[(0, 60.7), (1, 33.3)], &[(0, 500.0), (1, 0.0), (2, 88.5)]] {
        let layout = CenterLayout::new();
        layout.set_gap(3 + plans.len() as i32);
        let children: [gtk::Widget; 4] =
            [text(LONG).upcast(), text("12").upcast(), text("two words here").upcast(), hidden_text("hidden").upcast()];
        let widths: HashMap<_, _> = plans.iter().map(|(index, plan)| (children[*index].clone(), *plan)).collect();
        layout.set_widths(widths);
        take(&format!("center {}", plans.len()), boxed(&layout, &children).upcast_ref());
    }
    take("center empty", boxed(&CenterLayout::new(), &[]).upcast_ref());
    for cap in [None, Some(60), Some(100), Some(425)] {
        let name = cap.map_or("inf".into(), |cap| cap.to_string());
        take(&format!("cap {name}"), boxed(&CapLayout::new(cap), &[text(LONG).upcast()]).upcast_ref());
    }
    take("cap hidden", boxed(&CapLayout::new(Some(100)), &[hidden_text(LONG).upcast()]).upcast_ref());
    take("cap empty", boxed(&CapLayout::new(Some(100)), &[]).upcast_ref());
    for request in [-1, 180] {
        let ledger = LedgerStack::new();
        let stack = ledger.upcast_ref::<gtk::Stack>();
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.set_width_request(request);
        stack.add_named(&text(LONG), Some("one"));
        stack.add_named(&text("two"), Some("two"));
        take(&format!("ledger {request}"), ledger.upcast_ref());
    }
    for shown in [Some("one"), Some("two"), None] {
        let line = gtk::Box::new(ACROSS, 4);
        let total = TotalStack::new();
        let stack = total.upcast_ref::<gtk::Stack>();
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        let large = gtk::Label::new(None);
        large.set_markup("<span size='24pt'>1,234</span>");
        if let Some(shown) = shown {
            for (name, child) in [("one", large), ("two", text("two"))] {
                child.set_valign(gtk::Align::BaselineFill);
                stack.add_named(&child, Some(name));
            }
            stack.set_visible_child_name(shown);
        }
        line.append(&total);
        let not_sent = text("8 not sent");
        not_sent.set_valign(gtk::Align::BaselineFill);
        line.append(&not_sent);
        take(&format!("total {}", shown.unwrap_or("None")), line.upcast_ref());
    }
    lines.into_inner()
}

fn route_lines() -> Vec<String> {
    let label = gtk::Label::new(None);
    let route = Route { whole: "One → Two".into(), broken: "One\n→ Two".into() };
    let line = |is_broken| {
        set_route(&label, &route, is_broken);
        format!("{}{}", json!(label.label().as_str()), accessible(&label))
    };
    [true, false].map(line).into()
}

pub fn the_strip_the_status_bar_and_the_layouts_are_equal() {
    if !is_same_environment() {
        return;
    }
    clear_style();
    let settings = gtk::Settings::default().unwrap();
    settings.set_gtk_enable_animations(false);
    settings.set_gtk_cursor_blink(false);
    let scenes = DATA["scenes"].as_object().unwrap();
    let mut count = 0;
    for (name, expected) in scenes {
        let parts: Vec<&str> = name.split(", ").collect();
        let lines = match parts[..] {
            ["status bar", theme] => share_lines(theme),
            ["layouts", width] => layout_lines(width.strip_suffix(" px").unwrap().parse().unwrap()),
            ["route"] => route_lines(),
            [reply, theme, width, scale] => strip_lines(
                reply.strip_prefix("strip of ").unwrap(),
                theme,
                width.strip_suffix(" px").unwrap().parse().unwrap(),
                scale.strip_prefix("scale ").unwrap().parse().unwrap(),
            ),
            _ => panic!("{name}"),
        };
        count += lines.len();
        compare(name, &lines, expected);
    }
    settings.set_gtk_enable_animations(true);
    settings.set_gtk_cursor_blink(true);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    println!("{count} states of {} scenes", scenes.len());
}
