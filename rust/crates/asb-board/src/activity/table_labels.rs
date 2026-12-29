//! Pango layout builders for the Messages round table: seat pins, machine labels, and the key line.

use std::collections::HashMap;

use gtk::pango;
use gtk::prelude::*;

use super::shapes::activity_layout;
use crate::logic::activity_text::machine_state_text;
use crate::logic::messages::labels::{LabelText, PinTexts};
use crate::logic::messages::round_table::{
    KeyGroup, KeyItem, KeyPlan, MachineLabelItem, UNLISTED_TITLE, layout_geometry_with_overflow, layout_key,
    machine_labels, seat_base_accessible_label, seat_label_texts, seat_tip,
};
use crate::logic::messages::table::{Chord, MachineArc, Rect, TableGeometry};
use crate::logic::messages::threads::Thread;
use crate::logic::messages::{Machine, MessagesView, PairKey, message_app};
use crate::ui::callback::print_error;

/// One candidate Pango layout of a seat label and its pixel extents.
#[derive(Clone)]
pub(crate) struct PinTextEntry {
    pub layout: pango::Layout,
    pub metrics: LabelText,
}

/// Visual metadata and candidate label layouts for one seated pin.
#[derive(Clone)]
pub(crate) struct PinVisual {
    pub title: String,
    pub tip: String,
    pub app: String,
    pub hue: String,
    pub offline: bool,
    pub whole: usize,
    pub late: usize,
    pub texts: Vec<PinTextEntry>,
    pub base_label: String,
}

impl PinVisual {
    pub fn pin_texts(&self) -> PinTexts {
        PinTexts { texts: self.texts.iter().map(|entry| entry.metrics).collect(), whole: self.whole, late: self.late }
    }

    pub fn entry(&self, index: usize) -> Option<&PinTextEntry> {
        self.texts.get(index)
    }
}

/// One placed machine label (machine name or state line) with its Pango layout.
#[derive(Clone)]
pub(crate) struct MachineLabelVisual {
    pub layout: pango::Layout,
    pub item: MachineLabelItem,
}

/// One count group in the key line with its Pango layout.
pub(crate) struct KeyGroupVisual {
    pub group: KeyGroup,
    pub layout: pango::Layout,
}

/// One item in the key line with its Pango layout and optional count groups.
pub(crate) struct KeyItemVisual {
    pub item: KeyItem,
    pub layout: pango::Layout,
    pub groups: Vec<KeyGroupVisual>,
}

/// The complete laid-out key line at the bottom left of the table.
pub(crate) struct KeyVisual {
    pub plan: KeyPlan,
    pub items: Vec<KeyItemVisual>,
}

/// Builds the Pango layouts and metadata for one seat pin.
pub(crate) fn build_pin_visual(
    widget: &impl IsA<gtk::Widget>,
    view: &MessagesView,
    seat_id: &str,
    scale: f64,
    machine_hue: impl Fn(usize) -> String,
) -> PinVisual {
    let seat = view.seats.get(seat_id);
    let machine_id = seat.and_then(|s| s.machine_id.as_deref());
    let machine_index = machine_id.and_then(|mid| view.machines.iter().position(|m| m.id == mid));
    let machine = machine_index.and_then(|idx| view.machines.get(idx));
    let counts = view.counts.get(seat_id).copied().unwrap_or_default();
    let title = seat.map(|s| s.title.as_str()).filter(|t| !t.is_empty()).unwrap_or(UNLISTED_TITLE);
    let size = 12.0 * scale;
    let seat_texts = seat_label_texts(title);
    let mut texts = Vec::with_capacity(seat_texts.names.len());
    for text in &seat_texts.names {
        let layout = activity_layout(widget, text, size, pango::Weight::Normal, false);
        layout.set_alignment(pango::Alignment::Center);
        let (ink, logical) = layout.pixel_extents();
        let metrics = LabelText {
            width: f64::from(logical.width()),
            height: f64::from(logical.height()),
            ink: Rect {
                left: f64::from(ink.x()),
                top: f64::from(ink.y()),
                right: f64::from(ink.x() + ink.width()),
                bottom: f64::from(ink.y() + ink.height()),
            },
        };
        texts.push(PinTextEntry { layout, metrics });
    }
    let labels = seat.map_or(&[][..], |s| s.labels.as_slice());
    let app = message_app(seat);
    let machine_name = machine.map_or("", |m| m.name.as_str());
    PinVisual {
        title: title.into(),
        tip: seat_tip(title, labels),
        app: app.into(),
        hue: machine_hue(machine_index.unwrap_or(0)),
        offline: machine.is_some_and(Machine::is_offline),
        whole: seat_texts.whole,
        late: seat_texts.late,
        texts,
        base_label: seat_base_accessible_label(title, app, machine_name, counts),
    }
}

/// Computes table geometry with overflow shrink and builds the clamped machine labels in one pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_geometry_and_machine_labels(
    widget: &impl IsA<gtk::Widget>,
    width: f64,
    height: f64,
    narrow: bool,
    reader_extra: f64,
    seated: &[String],
    view: &MessagesView,
    scale: f64,
) -> (TableGeometry, Vec<(String, [MachineLabelVisual; 2])>) {
    // Cache the two layouts per machine so up to 4 shrink attempts + final clamped placement measure each string once.
    let mut cached: HashMap<(String, bool), (pango::Layout, (f64, f64))> = HashMap::new();
    let mut measure = |text: &str, size: f64, semibold: bool| -> (f64, f64) {
        let key = (text.to_owned(), semibold);
        if let Some((_, dims)) = cached.get(&key) {
            return *dims;
        }
        let weight = if semibold { pango::Weight::Semibold } else { pango::Weight::Normal };
        let layout = activity_layout(widget, text, size, weight, false);
        let (_, logical) = layout.pixel_extents();
        let dims = (f64::from(logical.width()), f64::from(logical.height()));
        cached.insert(key, (layout, dims));
        dims
    };
    let geometry = layout_geometry_with_overflow(
        width,
        height,
        narrow,
        reader_extra,
        seated,
        &view.seats,
        &view.machines,
        scale,
        &mut measure,
    );
    let items = machine_labels(&geometry, &view.machines, &geometry.machines, scale, true, &mut measure);
    let visuals = attach_machine_layouts(widget, &view.machines, items, scale, &cached);
    (geometry, visuals)
}

/// Builds clamped machine labels for interpolated arcs during a seat move.
pub(crate) fn build_machine_labels(
    widget: &impl IsA<gtk::Widget>,
    geometry: &TableGeometry,
    machines: &[Machine],
    arcs: &[(String, MachineArc)],
    scale: f64,
) -> Vec<(String, [MachineLabelVisual; 2])> {
    let mut cached: HashMap<(String, bool), (pango::Layout, (f64, f64))> = HashMap::new();
    let mut measure = |text: &str, size: f64, semibold: bool| -> (f64, f64) {
        let key = (text.to_owned(), semibold);
        if let Some((_, dims)) = cached.get(&key) {
            return *dims;
        }
        let weight = if semibold { pango::Weight::Semibold } else { pango::Weight::Normal };
        let layout = activity_layout(widget, text, size, weight, false);
        let (_, logical) = layout.pixel_extents();
        let dims = (f64::from(logical.width()), f64::from(logical.height()));
        cached.insert(key, (layout, dims));
        dims
    };
    let items = machine_labels(geometry, machines, arcs, scale, true, &mut measure);
    attach_machine_layouts(widget, machines, items, scale, &cached)
}

type MachineLayoutCache = HashMap<(String, bool), (pango::Layout, (f64, f64))>;

fn attach_machine_layouts(
    widget: &impl IsA<gtk::Widget>,
    machines: &[Machine],
    items: Vec<(String, [MachineLabelItem; 2])>,
    scale: f64,
    cached: &MachineLayoutCache,
) -> Vec<(String, [MachineLabelVisual; 2])> {
    let mut by_id: HashMap<&str, &Machine> = HashMap::with_capacity(machines.len());
    for machine in machines {
        by_id.insert(machine.id.as_str(), machine);
    }
    let get_layout = |text: &str, size: f64, semibold: bool| -> pango::Layout {
        if let Some((layout, _)) = cached.get(&(text.to_owned(), semibold)) {
            return layout.clone();
        }
        let weight = if semibold { pango::Weight::Semibold } else { pango::Weight::Normal };
        activity_layout(widget, text, size, weight, false)
    };
    items
        .into_iter()
        .map(|(mid, [name_item, state_item])| {
            let (name_text, state_text) = match by_id.get(mid.as_str()) {
                Some(m) => (m.name.as_str(), machine_state_text(&m.state)),
                None => ("", ""),
            };
            let name_layout = get_layout(name_text, 13.0 * scale, true);
            let state_layout = get_layout(state_text, 11.0 * scale, false);
            (
                mid,
                [
                    MachineLabelVisual { layout: name_layout, item: name_item },
                    MachineLabelVisual { layout: state_layout, item: state_item },
                ],
            )
        })
        .collect()
}

/// Builds the key line plan and attaches its Pango layouts.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_key_visual(
    widget: &impl IsA<gtk::Widget>,
    geometry: &TableGeometry,
    view: &MessagesView,
    chords: &[Chord],
    chord_keys: &[PairKey],
    thread: Option<&Thread>,
    lit_counts: Option<&HashMap<PairKey, usize>>,
    machine_offline: &HashMap<String, bool>,
    machine_items: &[(String, [MachineLabelVisual; 2])],
    scale: f64,
) -> Option<KeyVisual> {
    let mut cached: HashMap<String, (pango::Layout, (f64, f64))> = HashMap::new();
    let mut measure = |text: &str, size: f64| -> (f64, f64) {
        if let Some((_, dims)) = cached.get(text) {
            return *dims;
        }
        let layout = activity_layout(widget, text, size, pango::Weight::Normal, false);
        let (_, logical) = layout.pixel_extents();
        let dims = (f64::from(logical.width()), f64::from(logical.height()));
        cached.insert(text.to_owned(), (layout, dims));
        dims
    };
    let pure_machine_items: Vec<(String, [MachineLabelItem; 2])> =
        machine_items.iter().map(|(id, [a, b])| (id.clone(), [a.item.clone(), b.item.clone()])).collect();
    let plan = layout_key(
        geometry,
        view,
        chords,
        chord_keys,
        thread,
        lit_counts,
        machine_offline,
        &pure_machine_items,
        scale,
        &mut measure,
    )
    .map_err(print_error)
    .ok()
    .flatten()?;

    let get_layout = |text: &str| -> pango::Layout {
        if let Some((layout, _)) = cached.get(text) {
            return layout.clone();
        }
        activity_layout(widget, text, 11.0 * scale, pango::Weight::Normal, false)
    };
    let items = plan
        .items
        .iter()
        .map(|item| {
            let layout = get_layout(&item.text);
            let groups = item
                .groups
                .iter()
                .map(|group| KeyGroupVisual { group: group.clone(), layout: get_layout(&group.text) })
                .collect();
            KeyItemVisual { item: item.clone(), layout, groups }
        })
        .collect();
    Some(KeyVisual { plan, items })
}

/// The plate of a seat label: 3 px outside the ink box of all its lines.
pub(crate) fn label_plate(layout: &pango::Layout, x: f64, y: f64) -> Rect {
    let (ink, _) = layout.pixel_extents();
    Rect {
        left: x + f64::from(ink.x()) - 3.0,
        top: y + f64::from(ink.y()) - 3.0,
        right: x + f64::from(ink.x() + ink.width()) + 3.0,
        bottom: y + f64::from(ink.y() + ink.height()) + 3.0,
    }
}
