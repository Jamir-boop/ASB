//! What the widgets do over time: animations, memory, and the order of layout and paint.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::logic::pets::{PET_FILE, load_pets};
use asb_board::ui::columns::{ColumnScroll, SessionColumn};
use asb_board::ui::helpers::rgba;
use asb_board::ui::host::{self, Card, CardParts};
use asb_board::ui::labels::SentenceLabel;
use asb_board::ui::pets::{PetStage, PetTiles};
use asb_board::ui::snapshot::{SnapshotError, save_snapshot};
use asb_board::ui::strip::{LightEnd, SessionStrip};
use gtk::glib;

use crate::harness::{program_folder, settle, wait_until};
use crate::host::Host;

/// A strip with two cards in a window, and the ends of a light between them
fn strip_with_cards() -> (Rc<Host>, SessionStrip, [gtk::Widget; 2]) {
    let host = Host::new(&[], (500, 200));
    let strip = SessionStrip::new(12, None);
    let cards = ["one", "two"].map(|key| {
        let card = gtk::Box::builder().width_request(200).height_request(60).build();
        let mark = gtk::Image::from_icon_name("object-select-symbolic");
        card.append(&mark);
        Card::attach(&card, key, CardParts { mark: Some(mark), ..CardParts::default() });
        strip.append(&card);
        host.cards.borrow_mut().insert(key.into(), card.clone().upcast());
        card.upcast()
    });
    let scroll = ColumnScroll::new();
    scroll.upcast_ref::<gtk::ScrolledWindow>().set_child(Some(&strip));
    host.scroll.replace(Some(scroll.clone()));
    host.window.set_child(Some(&scroll));
    host.window.present();
    settle(&host.window);
    (host, strip, cards)
}

pub fn a_glide_and_the_lights_end_and_free_their_cards() {
    let (host, strip, cards) = strip_with_cards();
    let place = |card: &gtk::Widget| {
        let bounds = card.compute_bounds(&strip).unwrap();
        Some([bounds.x(), bounds.y(), bounds.width(), bounds.height()].map(f64::from))
    };
    for card in &cards {
        strip.show_hover(place(card), Some(card));
        wait_until(|| strip.hover() == (place(card), 1.0));
    }
    strip.show_hover(None, None);
    wait_until(|| strip.hover() == (None, 0.0));

    let ends: [LightEnd; 2] = strip.message_ends(&cards).unwrap();
    let [source, target] = &cards;
    strip.start_flight(source, target, rgba("#ffffff"), ends);
    let light = Rc::downgrade(&strip.flights()[0]);
    wait_until(|| strip.flights().is_empty());
    assert!(light.upgrade().is_none(), "a light that is over stays in memory");

    let pets = load_pets(&program_folder().join(PET_FILE)).unwrap();
    strip.start_pet(source, target, pets.clone(), "crab", rgba("#ffffff"), 2).unwrap();
    let pet = Rc::downgrade(&strip.flights()[0]);
    wait_until(|| strip.flights().is_empty());
    assert!(pet.upgrade().is_none(), "a pet that is over stays in memory");
    assert_eq!(host.take_log(), "light two 360");

    // A light that runs when the board closes keeps neither the cards nor the strip.
    strip.start_flight(source, target, rgba("#ffffff"), ends);
    strip.start_pet(source, target, pets, "cat", rgba("#ffffff"), 1).unwrap();
    let flights: Vec<_> = strip.flights().iter().map(Rc::downgrade).collect();
    let widgets: Vec<_> =
        cards.iter().map(|card| card.downgrade()).chain([strip.upcast_ref::<gtk::Widget>().downgrade()]).collect();
    host.window.destroy();
    drop((host, strip, cards));
    wait_until(|| widgets.iter().all(|widget| widget.upgrade().is_none()));
    assert!(flights.iter().all(|flight| flight.upgrade().is_none()));
}

pub fn a_card_leaves_the_board_during_its_light() {
    let (host, strip, cards) = strip_with_cards();
    let ends = strip.message_ends(&cards).unwrap();
    strip.start_flight(&cards[0], &cards[1], rgba("#ffffff"), ends);
    let gone = cards[1].downgrade();
    host.cards.borrow_mut().remove("two");
    strip.remove(&cards[1]);
    drop(cards);
    wait_until(|| gone.upgrade().is_none());
    assert!(strip.flights().is_empty());
    host.window.destroy();
}

pub fn a_light_from_outside_the_view_starts_with_an_edge_mark() {
    let (host, strip, cards) = strip_with_cards();
    let ends = strip.message_ends(&cards).unwrap();
    for is_outside in [false, true] {
        let ends = [(ends[0].0, ends[0].1, is_outside), (ends[1].0, ends[1].1, !is_outside)];
        strip.start_flight(&cards[0], &cards[1], rgba("#ffffff"), ends);
        let states: Vec<_> = strip.flights()[0].animations().iter().map(AnimationExt::state).collect();
        let edge = if is_outside { adw::AnimationState::Playing } else { adw::AnimationState::Idle };
        // The ring, the edge mark, and the light
        assert_eq!(states, [adw::AnimationState::Idle, edge, adw::AnimationState::Playing]);
        strip.clear_flights();
    }
    host.window.destroy();
}

pub fn a_column_beside_the_view_is_not_drawn() {
    let host = Host::new(&[], (300, 100));
    let (scroll, strip) = (ColumnScroll::new(), SessionStrip::new(0, None));
    let columns = [SessionColumn::new(), SessionColumn::new()];
    columns.iter().for_each(|column| strip.append(column));
    scroll.upcast_ref::<gtk::ScrolledWindow>().set_child(Some(&strip));
    host.scroll.replace(Some(scroll.clone()));
    host.window.set_child(Some(&scroll));
    host.window.present();
    settle(&host.window);
    let width = scroll.child().unwrap().width();
    columns.iter().for_each(|column| column.set_width_request(width));
    settle(&host.window);
    let adjustment = scroll.hadjustment();
    // At 0 and at the end, one column only touches the edge of the view.
    for (position, skipped) in [(0, [false, true]), (1, [false, false]), (width, [true, false])] {
        adjustment.set_value(position.into());
        columns.iter().for_each(SessionColumn::queue_draw);
        settle(&host.window);
        assert_eq!(adjustment.value(), f64::from(position));
        assert_eq!(columns.each_ref().map(SessionColumn::is_snapshot_skipped), skipped, "{position}");
    }
    host.window.destroy();
}

/// The first message comes after 400 ms, and each next one 4,600 ms after the one before.
pub fn the_pet_sample_waits_before_each_message() {
    let host = Host::new(&[], (500, 300));
    host.pet.set("off");
    let sample = PetStage::new(host.owner());
    host.stage.replace(Some(sample.clone()));
    host.window.set_child(Some(sample.widget()));
    host.window.present();
    settle(&host.window);
    let is_light = || !sample.widget().flights().is_empty();
    // A timer that starts after the one of the sample, so it sees the light also when the loop is late.
    let look_after = |milliseconds| {
        let (seen, strip) = (Rc::new(Cell::new(None)), sample.widget().clone());
        let result = seen.clone();
        glib::timeout_add_local_once(Duration::from_millis(milliseconds), move || {
            result.set(Some(!strip.flights().is_empty()));
        });
        seen
    };
    sample.set_active(true);
    for (wait, tolerance) in [(400, 100), (4600, 300)] {
        let (begin, late) = (Instant::now(), look_after(wait + tolerance));
        wait_until(|| !is_light());
        wait_until(is_light);
        assert!(begin.elapsed() >= Duration::from_millis(wait - tolerance), "{:?}", begin.elapsed());
        wait_until(|| late.get().is_some());
        assert_eq!(late.get(), Some(true), "no message after {wait} ms");
    }
    host.window.destroy();
}

pub fn the_pictures_of_a_choice_stop_the_ticks() {
    let host = Host::new(&[], (600, 200));
    let strip = PetTiles::new(host.owner()).unwrap();
    host.window.set_child(Some(&strip));
    host.window.present();
    settle(&host.window);
    let tiles = strip.tiles();
    for (tile, limit) in [(&tiles[1], 320.0), (&tiles[0], 700.0)] {
        assert!(!strip.is_ticking());
        tile.emit_clicked();
        assert!(strip.is_ticking());
        let start = tile.chosen_at().unwrap();
        wait_until(|| !strip.is_ticking());
        assert_eq!(tile.chosen_at(), None);
        assert!(glib::monotonic_time() as f64 / 1000.0 - start >= limit);
    }
    // The strip hides with a picture that moves.
    tiles[2].hover(true);
    assert!(strip.is_ticking());
    strip.set_visible(false);
    assert!(!strip.is_ticking());
    let weak = strip.downgrade();
    host.window.destroy();
    drop((host, tiles, strip));
    wait_until(|| weak.upgrade().is_none());
}

pub fn the_layout_callback_runs_after_the_layout_and_before_the_paint() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (scroll, area) = (ColumnScroll::new(), gtk::DrawingArea::builder().width_request(300).build());
    scroll.upcast_ref::<gtk::ScrolledWindow>().set_child(Some(&area));
    let (weak, order) = (area.downgrade(), seen.clone());
    scroll.set_after_layout(move || order.borrow_mut().push(format!("layout {}", weak.upgrade().unwrap().width())));
    let order = seen.clone();
    area.set_draw_func(move |_, _, width, _| order.borrow_mut().push(format!("paint {width}")));
    let window = gtk::Window::builder().default_width(400).default_height(100).child(&scroll).build();
    window.present();
    settle(&window);
    seen.take();
    area.set_width_request(700);
    settle(&window);
    let first: Vec<_> = seen.borrow().iter().take(2).cloned().collect();
    assert_eq!(first, ["layout 700", "paint 700"]);
    window.destroy();
}

pub fn a_widget_finds_the_board_only_in_its_window() {
    let host = Host::new(&[], (200, 100));
    host.zoom.set(150);
    let label = gtk::Label::new(None);
    assert_eq!((host::board_zoom(&label), host::of(&label).is_none()), (100, true));
    host.window.set_child(Some(&label));
    assert_eq!(host::board_zoom(&label), 150);
    host.window.set_child(None::<&gtk::Widget>);
    let other = gtk::Window::builder().child(&label).build();
    assert_eq!(host::board_zoom(&label), 100);
    other.destroy();
    let (window, weak) = (host.window.clone(), Rc::downgrade(&host));
    drop(host);
    assert!(weak.upgrade().is_none() && host::of_window(&window).is_none());
    window.destroy();
}

pub fn an_equal_text_does_nothing() {
    let label = SentenceLabel::new("One. Two");
    let changes = Rc::new(Cell::new(0));
    let count = changes.clone();
    label.connect_notify_local(Some("label"), move |_, _| count.set(count.get() + 1));
    label.set_label("One. Two");
    assert_eq!(changes.get(), 0);
    label.set_label("One.\nTwo");
    assert_eq!((changes.get(), label.label().as_str()), (1, "One. Two"));
}

pub fn a_window_with_no_drawing_has_no_image() {
    let window = gtk::Window::new();
    let result = save_snapshot(&window, "no-folder/image.png".as_ref());
    assert_eq!(result, Err(SnapshotError::NoImage("The native window has no rendered content.")));
    window.set_child(Some(&gtk::Label::new(Some("Text"))));
    window.present();
    settle(&window);
    let result = save_snapshot(&window, "no-folder/image.png".as_ref());
    assert_eq!(result, Err(SnapshotError::NoImage("Cannot save the native window image.")));
    window.destroy();
}
