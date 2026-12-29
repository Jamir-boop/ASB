//! The comparison with the baseline widgets: the same steps as in `tests/fixtures/make-board-widgets.py`, line by line.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::LazyLock;

use adw::prelude::*;
use asb_board::logic::cards::ellipsis::card_title;
use asb_board::logic::cards::motion::CardMotion;
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::pets::{PET_FILE, PETS, load_pets};
use asb_board::ui::columns::{ColumnScroll, SessionColumn};
use asb_board::ui::helpers::{label, rgba};
use asb_board::ui::host::{Card, CardParts};
use asb_board::ui::icons::set_icon;
use asb_board::ui::labels::{SentenceLabel, ToastTitle, panel_caption};
use asb_board::ui::marker::SourceMarker;
use asb_board::ui::pets::{PetStage, PetTile, PetTiles};
use asb_board::ui::snapshot::save_snapshot;
use asb_board::ui::strip::{Flight, LightPart, Place, SessionStrip};
use asb_board::ui::titles::{CardTitle, CompactTitle, FolderCaption, WhereCaption};
use gtk::{gdk, glib, gsk, pango};
use serde_json::{Value, json};

use crate::harness::{node, png, program_folder, settle, wait_until};
use crate::host::Host;

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-widgets.json");
    let file = std::env::var_os("ASB_BOARD_WIDGETS").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

fn texts() -> Vec<&'static str> {
    DATA["texts"].as_array().unwrap().iter().map(|text| text.as_str().unwrap()).collect()
}

fn widths() -> Vec<i32> {
    DATA["widths"].as_array().unwrap().iter().map(|width| width.as_i64().unwrap() as i32).collect()
}

const ACROSS: gtk::Orientation = gtk::Orientation::Horizontal;
const DOWN: gtk::Orientation = gtk::Orientation::Vertical;

thread_local! {
    static PROVIDER: gtk::CssProvider = {
        let provider = gtk::CssProvider::new();
        let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(), &provider, priority);
        provider
    };
    static PICTURES: Cell<usize> = const { Cell::new(0) };
}

fn set_style(host: &Host, index: usize) {
    host.zoom.set(DATA["styles"][index][0].as_i64().unwrap() as i32);
    show_style(index);
}

/// The CSS of the board window, for all windows
pub fn show_style(index: usize) {
    PROVIDER.with(|provider| provider.load_from_string(DATA["css"][index].as_str().unwrap()));
}

/// The next tests have a window with its own CSS.
pub fn clear_style() {
    PROVIDER.with(|provider| provider.load_from_string(""));
}

pub fn short_hash(bytes: &[u8]) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Sha256, bytes).unwrap()[..16].into()
}

fn image_hash(node: Option<gsk::RenderNode>, place: [f32; 4]) -> String {
    if node.is_none() {
        return "-".into();
    }
    let png = png(node, place);
    keep_picture(&png);
    short_hash(&png)
}

/// Writes a picture of the comparison into the folder `ASB_WIDGET_PICTURES`.
pub fn keep_picture(png: &[u8]) {
    if let Some(folder) = std::env::var_os("ASB_WIDGET_PICTURES") {
        let number = PICTURES.replace(PICTURES.get() + 1);
        std::fs::write(PathBuf::from(folder).join(format!("{number:05}.png")), png).unwrap();
    }
}

fn picture(widget: &impl IsA<gtk::Widget>) -> String {
    let place = widget.compute_bounds(&widget.parent().unwrap()).unwrap();
    let size = [widget.width() as f32 + 20.0, widget.height() as f32 + 20.0];
    image_hash(node(widget), [place.x().floor() - 10.0, place.y().floor() - 10.0, size[0], size[1]])
}

fn accessible_name(widget: &gtk::Widget) -> String {
    accessible_text(widget, gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).unwrap_or_default()
}

/// The accessible label or description of a widget
pub fn accessible_text(widget: &gtk::Widget, property: gtk::ffi::GtkAccessibleProperty) -> Option<String> {
    use glib::translate::{ToGlibPtr, from_glib_full};
    // A text that no widget has gives the real name back.
    #[allow(unsafe_code)]
    let name: Option<glib::GString> = unsafe {
        from_glib_full(gtk::ffi::gtk_test_accessible_check_property(
            widget.upcast_ref::<gtk::Accessible>().to_glib_none().0,
            property,
            c"\x01".as_ptr(),
        ))
    };
    name.map(String::from).filter(|name| name != "undefined")
}

fn joined<T: ToString>(values: impl IntoIterator<Item = T>, between: &str) -> String {
    values.into_iter().map(|value| value.to_string()).collect::<Vec<_>>().join(between)
}

fn sizes(widget: &impl IsA<gtk::Widget>) -> String {
    let measure = |side, size| <[i32; 4]>::from(widget.measure(side, size));
    let (across, down) = (measure(ACROSS, -1), measure(DOWN, -1));
    let allocation = joined([widget.width(), widget.height(), widget.baseline()], ",");
    let wrapped = measure(DOWN, widget.width().max(across[0]));
    format!("{allocation} {}", joined([across, down, wrapped].map(|size| joined(size, ",")), " "))
}

/// `json.dumps`, with a space after each comma of a list
fn dump(texts: &[Option<&str>]) -> String {
    format!("[{}]", joined(texts.iter().map(|text| json!(text)), ", "))
}

fn describe(widget: &gtk::Widget, full: &str) -> String {
    let mut parts = vec![sizes(widget)];
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        let layout = label.layout();
        let lines = layout.lines_readonly();
        let cut = if layout.is_ellipsized() { " cut" } else { "" };
        let lines = joined(lines.iter().map(|line| format!("{}+{}", line.start_index(), line.length())), " ");
        parts.push(format!("{lines}{cut}"));
        parts.push(joined(<[i32; 2]>::from(label.layout_offsets()), ","));
        if label.label() != full {
            parts.push(json!(label.label().as_str()).to_string());
        }
        if let Some(attributes) = label.attributes() {
            parts.push(attributes.to_str().replace('\n', "; "));
        }
    }
    if let Some(label) = widget.downcast_ref::<SentenceLabel>() {
        let shown = label.shown();
        let glued: Vec<_> = shown.glued.iter().flat_map(|(start, end)| [start, end]).collect();
        parts.push(format!("{:?} {glued:?}", shown.breaks));
    }
    if let Some(title) = widget.downcast_ref::<CardTitle>() {
        let lines = title.title_layouts(title.width());
        let pocket = title.pocket_line(&lines.first).map(|layout| layout.text());
        parts.push(dump(&[Some(&lines.first.text()), Some(&lines.second.text()), pocket.as_deref()]));
        parts.push(format!("{:.4} {}", lines.offset, i32::from(lines.has_two_lines)));
    }
    if let Some(folder) = widget.downcast_ref::<FolderCaption>() {
        parts.push(json!(folder.pocket_layout().map(|layout| layout.text().to_string())).to_string());
    }
    let name = accessible_name(widget);
    if !name.is_empty() {
        parts.push(format!("name {}", json!(name)));
    }
    parts.push(picture(widget));
    parts.join(" | ")
}

/// Compares the lines with the ones of the baseline, and names the first differences.
#[track_caller]
pub fn compare(scene: &str, lines: &[String], expected: &Value) {
    let expected: Vec<_> = expected.as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect();
    let differences: Vec<_> =
        lines.iter().zip(&expected).enumerate().filter(|(_, (line, expected))| line != *expected).collect();
    for (number, (line, expected)) in differences.iter().take(8) {
        println!("{scene} line {number}\n    baseline {expected}\n    Rust     {line}");
    }
    assert!(
        differences.is_empty() && lines.len() == expected.len(),
        "{scene}: {} of {} lines are different ({} lines here)",
        differences.len(),
        expected.len(),
        lines.len()
    );
}

/// `false` when the fixture has the pictures of other libraries or fonts.
pub fn is_same_environment() -> bool {
    let window = gtk::Window::builder().default_width(600).default_height(600).build();
    let content = gtk::Box::new(DOWN, 0);
    for text in texts() {
        content.append(&label(text, None));
    }
    window.set_child(Some(&content));
    window.present();
    settle(&window);
    let version = |parts: [u32; 3]| joined(parts, ".");
    let gtk = version([gtk::major_version(), gtk::minor_version(), gtk::micro_version()]);
    let adw = version([adw::major_version(), adw::minor_version(), adw::micro_version()]);
    let here = json!([gtk, adw, pango::version_string().as_str(), picture(&content)]);
    window.destroy();
    let is_same = here == DATA["environment"];
    if !is_same {
        println!("skipped: the pictures of the baseline are from {}, and here is {here}", DATA["environment"]);
    }
    is_same
}

fn scene(name: &str) -> &'static Value {
    &DATA["scenes"][name]
}

// The texts in all widths, zooms, and text scales

/// The widget for a clamp, and the widgets with a line of their own
type Sample = (gtk::Widget, Vec<(gtk::Widget, String)>);
type MakeSample = fn(&str) -> Sample;

fn one(widget: impl IsA<gtk::Widget>, text: &str) -> Sample {
    let widget: gtk::Widget = widget.upcast();
    (widget.clone(), vec![(widget, text.into())])
}

/// The functions of `gtk::Label` for a subclass
fn base(label: &impl IsA<gtk::Label>) -> &gtk::Label {
    label.upcast_ref()
}

fn sentence(text: &str, mode: pango::WrapMode) -> SentenceLabel {
    let widget = SentenceLabel::new(text);
    base(&widget).set_wrap(true);
    base(&widget).set_wrap_mode(mode);
    widget
}

fn limited(text: &str) -> Sample {
    let widget = sentence(text, pango::WrapMode::Word);
    base(&widget).set_lines(2);
    base(&widget).set_ellipsize(pango::EllipsizeMode::End);
    one(widget, text)
}

fn tooltip(text: &str) -> Sample {
    let widget = sentence(text, pango::WrapMode::WordChar);
    widget.set_no_hyphens(true);
    widget.set_fit_sentences(true);
    one(widget, text)
}

fn caption(text: &str) -> Sample {
    let widget = panel_caption();
    base(&widget).set_wrap(true);
    widget.set_label(text);
    one(widget, text)
}

fn toast(text: &str) -> Sample {
    let widget = ToastTitle::new(text);
    base(&widget).set_wrap(true);
    base(&widget).set_wrap_mode(pango::WrapMode::WordChar);
    base(&widget).set_lines(3);
    base(&widget).set_ellipsize(pango::EllipsizeMode::End);
    widget.add_css_class("heading");
    one(widget, text)
}

fn title(text: &str) -> Sample {
    let widget = CardTitle::new();
    widget.set_label(text);
    one(widget, text)
}

fn compact(text: &str) -> Sample {
    let widget = CompactTitle::new();
    widget.set_label(text);
    one(widget, text)
}

fn where_text(text: &str) -> String {
    if text.chars().count().is_multiple_of(4) { text.into() } else { format!("{text} ·") }
}

fn where_line(text: &str) -> Sample {
    let line = gtk::Box::new(ACROSS, 6);
    let right = gtk::Box::builder().hexpand(true).valign(gtk::Align::BaselineCenter).build();
    let (state, age) = (label("Idle", Some("asb-state")), label("12m ago", Some("caption")));
    state.set_valign(gtk::Align::BaselineCenter);
    age.set_margin_start(4);
    let caption = WhereCaption::new(Some(&age));
    caption.add_css_class("caption");
    base(&caption).set_max_width_chars(12);
    caption.set_valign(gtk::Align::BaselineCenter);
    let space = caption.free_space();
    right.append(&space);
    right.append(&caption);
    right.append(&age);
    line.append(&state);
    line.append(&right);
    caption.set_label(&where_text(text));
    let parts = [
        (caption.upcast::<gtk::Widget>(), where_text(text)),
        (space.upcast(), String::new()),
        (age.upcast(), "12m ago".into()),
        (line.clone().upcast(), String::new()),
    ];
    (line.upcast(), parts.into())
}

fn pocket(text: &str) -> Sample {
    let workspace = gtk::Box::new(ACROSS, 7);
    let content = gtk::Box::builder().orientation(DOWN).spacing(2).margin_start(8).margin_end(8).build();
    let folder = FolderCaption::new();
    folder.add_css_class("caption");
    base(&folder).set_ellipsize(pango::EllipsizeMode::End);
    base(&folder).set_label(asb_board::ui::helpers::c_text(text));
    folder.set_vexpand(true);
    let title = CardTitle::new();
    // The board gives each title through this function, so none is empty or starts with a space.
    title.set_label(&card_title(text));
    workspace.append(&folder);
    content.append(&workspace);
    content.append(&title);
    let pocket = gtk::Box::builder().spacing(2).halign(gtk::Align::End).valign(gtk::Align::Start).margin_end(5).build();
    pocket.set_css_classes(&["asb-corner", "asb-corner-wide"]);
    for _ in 0..3 {
        pocket.append(&gtk::Box::builder().width_request(26).height_request(20).build());
    }
    let overlay = gtk::Overlay::builder().child(&content).build();
    overlay.add_overlay(&pocket);
    overlay.set_measure_overlay(&pocket, false);
    let card = gtk::ListBoxRow::builder().child(&overlay).build();
    let cards = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    card.set_css_classes(&["asb-session", "asb-hovered"]);
    Card::attach(&card, "", CardParts { actions: Some(pocket), ..CardParts::default() });
    cards.append(&card);
    (cards.upcast(), vec![(title.clone().upcast(), title.label()), (folder.upcast(), text.into())])
}

fn set_text(widget: &gtk::Widget, text: &str) {
    if let Some(title) = widget.downcast_ref::<ToastTitle>() {
        title.upcast_ref::<SentenceLabel>().set_label(text);
    } else if let Some(label) = widget.downcast_ref::<SentenceLabel>() {
        label.set_label(text);
    } else if let Some(title) = widget.downcast_ref::<CardTitle>() {
        title.set_label(text);
    } else if let Some(title) = widget.downcast_ref::<CompactTitle>() {
        title.set_label(text);
    } else {
        widget.downcast_ref::<gtk::Label>().unwrap().set_label(asb_board::ui::helpers::c_text(text));
    }
}

const CARD_STATES: [(&str, bool); 4] =
    [("", false), ("asb-key-focus", false), ("asb-hovered", true), ("asb-hovered asb-dismissed", false)];

fn sheet(kind: &str, make: MakeSample) {
    let host = Host::new(&["asb-column-flow", "asb-comfortable"], (800, 600));
    set_style(&host, 0);
    let (texts, widths) = (texts(), widths());
    let content = gtk::Box::new(DOWN, 0);
    let mut cells = Vec::new();
    for text in &texts {
        for width in &widths {
            let (child, parts) = make(text);
            let clamp = adw::Clamp::builder().maximum_size(*width).tightening_threshold(*width).child(&child).build();
            content.append(&clamp);
            cells.push((clamp, parts));
        }
    }
    host.window.set_child(Some(&gtk::ScrolledWindow::builder().child(&content).build()));
    host.window.present();
    let name = format!("sheet {kind}");
    let expected = scene(&name).as_array().unwrap();
    let mut number = 0;
    let mut step = |cells: &[(adw::Clamp, Vec<(gtk::Widget, String)>)]| {
        settle(&host.window);
        let lines: Vec<_> =
            cells.iter().flat_map(|(_, parts)| parts).map(|(widget, text)| describe(widget, text)).collect();
        compare(&format!("{name} step {number}"), &lines, &expected[number]);
        number += 1;
    };
    step(&cells);
    for index in [1, 2, 3, 4, 5, 0] {
        set_style(&host, index);
        step(&cells);
    }
    for (index, (clamp, _)) in cells.iter().enumerate() {
        let width = widths[(index + 3) % widths.len()];
        clamp.set_maximum_size(width);
        clamp.set_tightening_threshold(width);
    }
    step(&cells);
    if kind == "where" {
        for (index, (_, parts)) in cells.iter().enumerate() {
            let caption: &WhereCaption = parts[0].0.downcast_ref().unwrap();
            caption.set_age(if index % 3 == 0 { "just now" } else { "3 days ago" });
        }
        step(&cells);
    }
    for (index, (_, parts)) in cells.iter_mut().enumerate() {
        let text = texts[(index / widths.len() + 1) % texts.len()];
        let text = if kind == "where" { where_text(text) } else { text.into() };
        let count = if kind == "pocket" { 2 } else { 1 };
        for (place, (widget, full)) in parts.iter_mut().take(count).enumerate() {
            *full = if kind == "pocket" && place == 0 { card_title(&text) } else { text.clone() };
            set_text(widget, full);
        }
    }
    step(&cells);
    if kind == "pocket" {
        for (classes, is_tagged) in CARD_STATES {
            for (_, parts) in &cells {
                let card = parts[0].0.ancestor(gtk::ListBoxRow::static_type()).unwrap();
                let classes: Vec<_> = ["asb-session"].into_iter().chain(classes.split_whitespace()).collect();
                card.set_css_classes(&classes);
                let pocket = Card::of(&card).unwrap().parts.borrow().actions.clone().unwrap();
                if is_tagged {
                    pocket.add_css_class("asb-corner-tagged");
                } else {
                    pocket.remove_css_class("asb-corner-tagged");
                }
            }
            step(&cells);
        }
    }
    assert_eq!(number, expected.len());
    host.window.destroy();
}

pub fn the_texts_are_equal_in_all_widths_zooms_and_scales() {
    if !is_same_environment() {
        return;
    }
    let kinds: [(&str, MakeSample); 9] = [
        ("sentence", |text| one(sentence(text, pango::WrapMode::WordChar), text)),
        ("limited", limited),
        ("tooltip", tooltip),
        ("caption", caption),
        ("toast", toast),
        ("title", title),
        ("compact", compact),
        ("where", where_line),
        ("pocket", pocket),
    ];
    let mut failed = Vec::new();
    for (kind, make) in kinds {
        let is_equal = std::panic::catch_unwind(|| sheet(kind, make)).is_ok();
        println!("{kind}: {}", if is_equal { "0 different lines" } else { "different" });
        if !is_equal {
            failed.push(kind);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

// The body of the board: columns, hover, lights, and pets

fn board_card(key: &str, title: &str) -> gtk::Widget {
    let content = gtk::Box::new(DOWN, 4);
    content.set_margin_start(8);
    content.set_margin_end(8);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    let mark = gtk::Image::builder().pixel_size(14).halign(gtk::Align::Start).build();
    set_icon(&mark, Some("asb-openai-symbolic"));
    content.append(&mark);
    content.append(&gtk::Label::builder().label(title).xalign(0.0).ellipsize(pango::EllipsizeMode::End).build());
    let card = gtk::ListBoxRow::builder().child(&content).build();
    card.add_css_class("asb-session");
    let button = |name| Some(gtk::Button::with_label(&format!("{name}-{key}")));
    let parts = CardParts {
        mark: Some(mark),
        copy_button: button("copy"),
        mute_button: button("mute"),
        ..CardParts::default()
    };
    Card::attach(&card, key, parts);
    card.upcast()
}

/// The number as Python writes it
fn number(value: f64) -> String {
    value.to_string()
}

struct Board {
    host: Rc<Host>,
    strip: SessionStrip,
    scroll: ColumnScroll,
    lines: RefCell<Vec<String>>,
}

impl Board {
    fn new() -> Self {
        let host = Host::new(&["asb-column-flow", "asb-comfortable"], (900, 420));
        set_style(&host, 0);
        let strip = SessionStrip::new(12, None);
        strip.set_margin_start(4);
        strip.set_margin_end(4);
        strip.set_margin_bottom(4);
        let scroll = ColumnScroll::new();
        scroll.set_vexpand(true);
        scroll.upcast_ref::<gtk::ScrolledWindow>().set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        scroll.upcast_ref::<gtk::ScrolledWindow>().set_child(Some(&strip));
        host.scroll.replace(Some(scroll.clone()));
        let texts = texts();
        for (number, count) in [3, 2, 0, 4, 1].into_iter().enumerate() {
            let column = SessionColumn::new();
            let list: &gtk::ListBox = column.upcast_ref();
            list.set_selection_mode(gtk::SelectionMode::None);
            column.set_valign(gtk::Align::Start);
            column.set_width_request(240);
            column.add_css_class("asb-column");
            for place in 0..count {
                let key = format!("{number}-{place}");
                let card = board_card(&key, texts[(3 * number + place) % 6]);
                list.append(&card);
                host.cards.borrow_mut().insert(key, card);
            }
            strip.append(&column);
            host.columns.borrow_mut().push(column);
        }
        host.window.set_child(Some(&scroll));
        Self { host, strip, scroll, lines: RefCell::default() }
    }

    fn write(&self, line: String) {
        self.lines.borrow_mut().push(line);
    }

    fn card(&self, key: &str) -> gtk::Widget {
        self.host.cards.borrow()[key].clone()
    }

    fn draw(&self, name: &str) {
        self.strip.queue_draw();
        self.host.columns.borrow().iter().for_each(|column| column.queue_draw());
        // The picture runs callbacks in the order of the baseline, before the line.
        let picture = picture(&self.scroll);
        self.write(format!("{name} | {picture}"));
    }

    fn places(&self) -> String {
        let columns = self.host.columns.borrow();
        let skipped = joined(columns.iter().map(|column| i32::from(column.is_snapshot_skipped())), "");
        let places = joined(columns.iter().map(sizes), " ");
        format!("{} | {} | {places} | skipped {skipped}", sizes(&self.strip), sizes(&self.scroll))
    }

    fn place(&self, key: &str) -> Option<Place> {
        let bounds = self.card(key).compute_bounds(&self.strip).unwrap();
        Some([bounds.x(), bounds.y(), bounds.width(), bounds.height()].map(f64::from))
    }

    fn hover(&self, name: &str) {
        let (place, alpha) = self.strip.hover();
        let place = place.map_or("-".into(), |place| joined(place.map(|value| format!("{value:.4}")), ","));
        let is_painted = |key: &&str| self.card(key).has_css_class("asb-hover-paint");
        let painted = joined(["0-0", "1-1", "3-1"].iter().filter(|key| is_painted(key)), " ");
        let (duration, log) = (self.strip.hover_animation().duration(), self.host.take_log());
        self.draw(&format!("{name} {place} {alpha:.4} {duration} [{painted}] {log}"));
    }

    fn glide(&self, name: &str, key: Option<&str>, values: &[f64]) {
        let card = key.map(|key| self.card(key));
        self.strip.show_hover(key.and_then(|key| self.place(key)), card.as_ref());
        for value in values {
            self.strip.advance_hover(*value);
            self.hover(&format!("{name} {}", number(*value)));
        }
    }

    fn start_flight(&self, source: &str, target: &str, color: &str) -> Rc<Flight> {
        let [source, target] = [source, target].map(|key| self.card(key));
        let ends = self.strip.message_ends(&[source.clone(), target.clone()]).unwrap();
        self.strip.start_flight(&source, &target, rgba(color), ends);
        self.strip.flights().pop().unwrap()
    }

    fn lights(&self, source: &str, target: &str) {
        let ends = self.strip.message_ends(&[self.card(source), self.card(target)]).unwrap();
        self.write(joined(ends.map(|(x, y, is_outside)| format!("{x:.4},{y:.4},{}", i32::from(is_outside))), " "));
        let flight = self.start_flight(source, target, "#f3c66bcc");
        let animations = flight.animations();
        let [ring, edge, head] = &animations[..] else { panic!("not a light") };
        self.write(joined([ring, edge, head].map(|animation| animation.duration()), " "));
        let advance = |part, value| self.strip.advance_flight(&flight, part, value);
        for value in [0.0, 0.08, 0.35, 0.5, 0.8, 1.0] {
            advance(LightPart::Flight, value);
            advance(LightPart::Edge, 720.0 * value);
            self.draw(&format!("flight {source} {target} {}", number(value)));
        }
        edge.skip();
        head.skip();
        self.draw(&format!("arrived {}", self.strip.flights().len()));
        for value in [0.0, 0.3, 0.9] {
            advance(LightPart::Ring, value);
            advance(LightPart::Edge, 720.0 * value);
            self.draw(&format!("ring {}", number(value)));
        }
        ring.skip();
        self.draw(&format!("no ring {}", self.strip.flights().len()));
        edge.skip();
        self.draw(&format!("end {}", self.strip.flights().len()));
        self.strip.clear_flights();
        let left = (flight.cards().len(), flight.animations().len());
        self.write(format!("{} {} {}", self.strip.flights().len(), left.0, left.1));
    }

    fn pets(&self) {
        let sprites = load_pets(&program_folder().join(PET_FILE)).unwrap();
        for scale in [1, 2] {
            for name in &PETS[1..] {
                for (source, target) in [("0-0", "1-1"), ("1-1", "0-0"), ("0-0", "0-2"), ("0-1", "3-0")] {
                    self.strip.set_motion_progress(if target == "3-0" { 0.5 } else { 0.0 });
                    let [from, to] = [source, target].map(|key| self.card(key));
                    self.strip.start_pet(&from, &to, sprites.clone(), name, rgba("#f3c66b"), scale).unwrap();
                    let flight = self.strip.flights().pop().unwrap();
                    let animation = flight.animations().pop().unwrap();
                    for step in 0..14 {
                        let time = animation.duration() * step / 13;
                        self.strip.advance_pet(&flight, f64::from(time));
                        self.draw(&format!("{name} {scale} {source} {target} {time} {}", self.host.take_log()));
                    }
                    animation.skip();
                    self.draw(&format!("end {} {}", self.strip.flights().len(), flight.cards().len()));
                }
            }
        }
        self.strip.set_motion_progress(0.0);
        // A card that is gone ends its light in the paint.
        self.start_flight("0-0", "1-1", "#ffffff");
        self.strip.start_pet(&self.card("1-1"), &self.card("0-0"), sprites, "cat", rgba("#ffffff"), 2).unwrap();
        self.start_flight("0-1", "1-0", "#ffffff");
        let gone = self.host.cards.borrow_mut().remove("1-1").unwrap();
        self.draw(&format!("before {}", self.strip.flights().len()));
        self.write(format!("after {}", self.strip.flights().len()));
        self.host.cards.borrow_mut().insert("1-1".into(), gone);
        self.strip.clear_flights();
    }
}

pub fn the_body_of_the_board_is_equal_with_hover_motion_lights_and_pets() {
    if !is_same_environment() {
        return;
    }
    let board = Board::new();
    let (host, strip) = (&board.host, &board.strip);
    let layouts = Rc::new(Cell::new(0));
    let count = layouts.clone();
    board.scroll.set_after_layout(move || count.set(1));
    host.window.present();
    settle(&host.window);
    board.write(format!("{} | {}", board.places(), layouts.get()));
    board.draw("columns");
    let custom = ["#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"].map(String::from);
    let [background, text, accent, muted, divider] = custom;
    host.hover_colors.replace(Some(Rc::new(ThemeColors { background, text, accent, muted, divider })));
    board.draw("custom divider");

    board.glide("in", Some("0-0"), &[0.0, 0.25, 0.5, 1.0]);
    board.glide("same", Some("0-0"), &[1.0]);
    board.glide("glide", Some("3-1"), &[0.1, 0.4]);
    board.glide("back", Some("1-1"), &[0.0, 0.3, 0.75, 1.0]);
    host.hover_colors.replace(None);
    board.glide("out", None, &[0.0, 0.5, 1.0]);
    board.glide("nothing", None, &[1.0]);
    board.glide("new", Some("0-0"), &[0.6]);
    strip.clear_hover(true);
    board.hover("clear");
    board.glide("again", Some("0-0"), &[0.6]);
    strip.clear_hover(false);
    board.hover("clear without tags");
    strip.settings().set_gtk_enable_animations(false);
    board.glide("no animations", Some("3-1"), &[]);
    board.hover("at once");
    strip.show_hover(None, None);
    board.hover("at once out");
    strip.settings().set_gtk_enable_animations(true);

    let motion: [(&str, CardMotion); 5] = [
        ("0-0", (120.5, 40.25, 0.0)),
        ("0-1", (-20.0, 0.0, 0.5)),
        ("1-0", (0.0, 80.0, 1.0)),
        ("3-2", (-300.25, -20.0, 0.0)),
        ("4-0", (-600.0, 0.0, 0.25)),
    ];
    strip.set_motion(motion.map(|(key, motion)| (key.into(), motion)).into());
    for progress in [1.0, 0.6, 0.05, 0.0] {
        strip.set_motion_progress(progress);
        board.draw(&format!("motion {}", number(progress)));
        board.write(board.places());
    }
    strip.set_motion_progress(0.5);
    let last = host.columns.borrow()[4].clone();
    host.motion_bounds.replace(Some((last, (300.0, 540.0))));
    board.draw("motion in view");
    board.write(board.places());

    for progress in [0.0, 0.5] {
        strip.set_motion_progress(progress);
        for (source, target) in [("0-0", "1-1"), ("1-1", "0-0"), ("0-0", "0-2"), ("1-0", "4-0"), ("4-0", "1-0")] {
            board.lights(source, target);
        }
    }
    board.pets();

    board.scroll.hadjustment().set_value(310.0);
    settle(&host.window);
    board.draw("scrolled");
    board.write(board.places());
    board.lights("0-1", "3-0");
    let columns = host.columns.borrow().clone();
    columns[2].child_focus(gtk::DirectionType::TabForward);
    columns[1].child_focus(gtk::DirectionType::TabForward);
    board.write(host.take_log());
    board.glide("before unmap", Some("3-1"), &[1.0]);
    board.start_flight("0-0", "1-1", "#ffffff");
    board.scroll.set_visible(false);
    let place = strip.hover().0.map_or("None", |_| "a place");
    board.write(format!("{place} {} {}", strip.flights().len(), host.take_log()));
    compare("board", &board.lines.borrow(), scene("board"));
    host.window.destroy();
}

// The choice of the pet

fn tile_image(tile: &PetTile, name: &str, now: f64) -> String {
    let snapshot = gtk::Snapshot::new();
    tile.snapshot_picture(&snapshot, tile.width() + 2, now).unwrap();
    format!("{} {name} | {}", tile.name(), image_hash(snapshot.to_node(), [0.0, 0.0, 120.0, 100.0]))
}

pub fn the_pet_tiles_are_equal() {
    if !is_same_environment() {
        return;
    }
    let host = Host::new(&["asb-column-flow", "asb-preferences"], (700, 420));
    set_style(&host, 0);
    host.pet.set("pigeon");
    let content = gtk::Box::new(DOWN, 8);
    let strips = [210, 300, 340, 600].map(|width| {
        let strip = PetTiles::new(host.owner()).unwrap();
        content.append(&adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&strip).build());
        strip
    });
    host.window.set_child(Some(&content));
    host.window.present();
    settle(&host.window);
    let mut lines = Vec::new();
    for index in 0..DATA["styles"].as_array().unwrap().len() {
        set_style(&host, index);
        settle(&host.window);
        for strip in strips.iter().filter(|strip| strip.get_visible()) {
            let name = accessible_name(strip.upcast_ref());
            lines.push(format!("{} | {name} | {}", sizes(strip), picture(strip)));
            for tile in strip.tiles() {
                let name = accessible_name(tile.upcast_ref());
                lines.push(format!("{} | {name} {}", sizes(&tile), joined(tile.css_classes(), " ")));
            }
        }
        strips[0].set_visible(false);
    }
    set_style(&host, 0);
    let strip = &strips[2];
    let state = |name: &str| {
        let part = |tile: &PetTile| {
            let states = [tile.is_active(), tile.is_focusable(), tile.is_badge_visible(), tile.chosen_at().is_some()];
            format!("{} ", joined(states.map(i32::from), ""))
        };
        let parts = joined(strip.tiles().iter().map(part), "");
        let focus: Vec<_> = strip.tiles().iter().filter(|tile| tile.is_focus()).map(PetTile::name).collect();
        let focus = format!("{focus:?}").replace('"', "'");
        let (ticks, log) = (i32::from(strip.is_ticking()), host.take_log());
        format!("{name}: {} {parts}{focus} {ticks} {log}", host.pet.get())
    };
    lines.push(state("start"));
    for tile in strip.tiles() {
        for elapsed in [0, 40, 111, 160, 250, 319, 320, 390, 555, 699, 700, 900] {
            tile.set_chosen_at(Some(1000.0));
            lines.push(tile_image(&tile, &format!("chosen {elapsed}"), f64::from(1000 + elapsed)));
        }
        tile.set_chosen_at(None);
        tile.hover(true);
        lines.push(state(&format!("hover {}", tile.name())));
        for elapsed in [0, 130, 260, 390, 520, 660, 699, 700, 1199, 1200, 1310] {
            lines.push(tile_image(&tile, &format!("hover {elapsed}"), tile.hover_at() + f64::from(elapsed)));
        }
        tile.hover(false);
        lines.push(state("leave"));
        lines.push(tile_image(&tile, "still", 9000.0));
    }
    host.refused.set("cat");
    for key in DATA["keys"].as_array().unwrap() {
        let (name, bits) = (key[0].as_str().unwrap(), key[1].as_u64().unwrap() as u32);
        let modifiers = gdk::ModifierType::from_bits_truncate(bits);
        let tile = strip.tiles().into_iter().find(|tile| tile.name() == host.pet.get()).unwrap();
        let is_taken = tile.key_pressed(gdk::Key::from_name(name).unwrap(), modifiers);
        lines.push(state(&format!("{name} {bits} {}", i32::from(is_taken))));
    }
    let tiles = strip.tiles();
    tiles[3].emit_clicked();
    lines.push(state("click cat"));
    tiles[1].emit_clicked();
    lines.push(state("click crab"));
    let settings = strip.settings();
    settings.set_gtk_enable_animations(false);
    lines.push(state("no animations"));
    tiles[2].emit_clicked();
    tiles[2].hover(true);
    lines.push(state("click and hover pigeon"));
    lines.push(tile_image(&tiles[2], "still", 9000.0));
    settings.set_gtk_enable_animations(true);
    lines.push(state("animations"));
    strip.set_visible(false);
    lines.push(state("hidden"));
    compare("tiles", &lines, scene("tiles"));
    host.window.destroy();
}

pub fn the_pet_sample_is_equal() {
    if !is_same_environment() {
        return;
    }
    let host = Host::new(&["asb-column-flow", "asb-preferences"], (500, 300));
    set_style(&host, 0);
    let sprites = load_pets(&program_folder().join(PET_FILE)).unwrap();
    let sample = PetStage::new(host.owner());
    host.stage.replace(Some(sample.clone()));
    let strip = sample.widget();
    let clamp = adw::Clamp::builder().maximum_size(420).tightening_threshold(420).child(strip).build();
    host.window.set_child(Some(&clamp));
    host.window.present();
    let name = || accessible_name(strip.upcast_ref());
    let cards = [strip.first_child(), strip.last_child()];
    let mut lines: Vec<_> = cards.iter().flatten().map(|card| joined(card.css_classes(), " ")).collect();
    for index in 0..DATA["styles"].as_array().unwrap().len() {
        set_style(&host, index);
        settle(&host.window);
        lines.push(format!("{} | {} | {} {}", sizes(strip), name(), picture(strip), host.take_log()));
    }
    set_style(&host, 0);
    settle(&host.window);
    for (pet, has_sprites) in [("off", true), ("crab", true), ("pigeon", true), ("cat", true), ("cat", false)] {
        host.pet.set(pet);
        host.sprites.replace(has_sprites.then(|| sprites.clone()));
        sample.set_active(true);
        sample.set_active(true);
        lines.push(format!("{pet} {} {} {}", name(), host.take_log(), strip.flights().len()));
        wait_until(|| !strip.flights().is_empty());
        let flight = strip.flights().remove(0);
        let durations: Vec<_> = flight.animations().iter().map(|animation| animation.duration()).collect();
        lines.push(format!("{} {durations:?}", host.take_log()));
        for step in 0..8 {
            if pet == "off" || !has_sprites {
                strip.advance_flight(&flight, LightPart::Flight, f64::from(step) / 8.0);
            } else {
                strip.advance_pet(&flight, f64::from(durations[0] * step / 8));
            }
            let picture = picture(strip);
            lines.push(format!("{step} {picture} {}", host.take_log()));
        }
        sample.restart();
        lines.push(format!("restart {} {}", strip.flights().len(), host.take_log()));
        sample.set_active(false);
        lines.push(format!("off {} {}", strip.flights().len(), host.take_log()));
    }
    strip.settings().set_gtk_enable_animations(false);
    sample.set_active(true);
    lines.push(format!("no animations {} {}", strip.flights().len(), host.take_log()));
    strip.settings().set_gtk_enable_animations(true);
    strip.set_visible(false);
    lines.push(format!("hidden {} {}", i32::from(sample.is_active()), host.take_log()));
    compare("stage", &lines, scene("stage"));
    host.window.destroy();
}

pub fn the_profile_markers_are_equal() {
    let host = Host::new(&[], (100, 100));
    let marker = SourceMarker::new(host.owner(), &json!("#aa3333"));
    let colors = DATA["colors"].as_array().unwrap();
    let lines: Vec<_> = [&json!("#aa3333")]
        .into_iter()
        .chain(colors)
        .map(|color| {
            marker.set_color(color);
            let mut classes: Vec<_> = marker.css_classes();
            classes.sort();
            format!("{} {} {}", joined(classes, " "), i32::from(marker.get_visible()), marker.configured_color())
        })
        .collect();
    compare("markers", &lines, scene("markers"));
    host.window.destroy();
}

pub fn the_first_request_the_last_words_and_the_age_are_equal() {
    if !is_same_environment() {
        return;
    }
    let host = Host::new(&["asb-column-flow"], (260, 100));
    let (title, line) = (CardTitle::new(), gtk::Box::new(ACROSS, 0));
    host.window.set_child(Some(&title));
    let mut lines = Vec::new();
    for index in 0..DATA["styles"].as_array().unwrap().len() {
        set_style(&host, index);
        for count in 0..24 {
            // The line with the Tibetan word is higher.
            title.set_label(&format!("{}\u{f56}\u{f7c}\u{f51} {}", "word ".repeat(count), "word ".repeat(12)));
            lines.push(format!("{count} ({})", joined(<[i32; 4]>::from(title.measure(DOWN, -1)), ", ")));
        }
    }
    set_style(&host, 0);
    for text in ["Refactor everything", "Check configuration limits", "Fix the configuration limits"] {
        title.set_label(text);
        for width in (60..260).step_by(4) {
            let layouts = title.title_layouts(width);
            lines.push(format!("{width} {}", dump(&[Some(&layouts.first.text()), Some(&layouts.second.text())])));
        }
    }
    let age = label("12m ago", Some("caption"));
    let caption = WhereCaption::new(Some(&age));
    let space = caption.free_space();
    space.set_size_request(100, -1);
    let lines = Rc::new(RefCell::new(lines));
    let changes = lines.clone();
    age.connect_label_notify(move |age| changes.borrow_mut().push(format!("age {}", age.label())));
    line.append(&space);
    line.append(&caption);
    line.append(&age);
    host.window.set_child(Some(&line));
    for text in ["A long name of a workspace that has no room ·", "ASB ·"] {
        caption.set_label(text);
        host.window.present();
        settle(&host.window);
        let is_narrow = caption.width() < caption.measure(ACROSS, -1).1;
        let state = [space.width(), i32::from(is_narrow), i32::from(caption.is_age_short())];
        lines.borrow_mut().push(joined(state, " "));
    }
    host.window.destroy();
    compare("titles", &lines.borrow(), scene("titles"));
}

pub fn the_window_image_is_equal() {
    if !is_same_environment() {
        return;
    }
    let host = Host::new(&["asb-column-flow"], (300, 120));
    set_style(&host, 0);
    let content = gtk::Box::new(ACROSS, 6);
    for name in [Some("asb-pin-symbolic"), Some("object-select-symbolic"), Some("asb-claude-symbolic"), None] {
        let image = gtk::Image::builder().pixel_size(32).build();
        set_icon(&image, name);
        content.append(&image);
    }
    content.append(&gtk::Label::new(Some("The window image")));
    host.window.set_child(Some(&content));
    host.window.present();
    settle(&host.window);
    let file = glib::user_cache_dir().join("window.png");
    save_snapshot(&host.window, &file).unwrap();
    let image = std::fs::read(&file).unwrap();
    if let Some(folder) = std::env::var_os("ASB_WIDGET_PICTURES") {
        std::fs::write(PathBuf::from(folder).join("window.png"), &image).unwrap();
    }
    compare("window image", &[short_hash(&image)], scene("window image"));
    host.window.destroy();
}
