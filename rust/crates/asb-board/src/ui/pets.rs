//! The choice of the pet in Preferences: the tiles, and the sample with two cards.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, pango};

use super::callback::{guard, print_error};
use super::helpers::{SHORTCUT_MASK, faded, label, set_accessible_label};
use super::host::{BoardHost, Card, CardParts, Owner};
use super::icons::set_icon;
use super::program_file;
use super::strip::{SessionStrip, SpriteKey, SpriteNodes, Stage, draw_node, draw_tail, fill_rounded, rect};
use crate::logic::cards::provider_icon;
use crate::logic::layout_file::LayoutError;
use crate::logic::light::{MESSAGE_LIGHT_MS, bezier_point, ease_in_out_cubic, message_control};
use crate::logic::pets::{PET_FILE, PET_WORDS, PETS, PetFrame, Pets, load_pets, pet_box, pet_tile_pose};
use crate::logic::py;

/// The clock of the tiles in ms
fn monotonic_ms() -> f64 {
    glib::monotonic_time() as f64 / 1000.0
}

glib::wrapper! {
    pub struct PetTile(ObjectSubclass<tile::PetTile>)
        @extends gtk::ToggleButton, gtk::Button, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
}

mod tile {
    use super::*;

    #[derive(Default)]
    pub struct PetTile {
        /// The place in `PETS`
        pub index: Cell<usize>,
        pub tiles: glib::WeakRef<super::PetTiles>,
        pub badge: OnceCell<gtk::Box>,
        pub is_hovered: Cell<bool>,
        pub hover_at: Cell<f64>,
        pub chosen_at: Cell<Option<f64>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PetTile {
        const NAME: &'static str = "AsbPetTile";
        type Type = super::PetTile;
        type ParentType = gtk::ToggleButton;
    }

    impl ObjectImpl for PetTile {}

    impl WidgetImpl for PetTile {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // The content box: the 1 px border makes the tile at most 112 x 92 px.
            if orientation == gtk::Orientation::Horizontal { (38, 110, -1, -1) } else { (90, 90, -1, -1) }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(child) = self.obj().child() {
                child.allocate(width, height, baseline, None);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            // The picture uses the coordinates of the outer tile edge, outside the 1 px border.
            snapshot.save();
            snapshot.translate(&graphene::Point::new(-1.0, -1.0));
            let width = self.obj().width() + 2;
            let result = guard(Ok(()), || self.obj().snapshot_picture(snapshot, width, monotonic_ms()));
            if let Err(error) = result {
                print_error(error);
                return;
            }
            snapshot.restore();
            self.parent_snapshot(snapshot);
        }
    }

    impl ButtonImpl for PetTile {}
    impl ToggleButtonImpl for PetTile {}
}

impl PetTile {
    fn new(tiles: &PetTiles, index: usize) -> Self {
        let tile: Self = glib::Object::builder().property("accessible-role", gtk::AccessibleRole::Radio).build();
        let imp = tile.imp();
        imp.index.set(index);
        imp.tiles.set(Some(tiles));
        tile.add_css_class("asb-pet-tile");
        set_accessible_label(&tile, PET_WORDS[index]);
        let title = label(PET_WORDS[index], Some("asb-pet-name"));
        title.set_xalign(0.5);
        title.set_valign(gtk::Align::Start);
        title.set_margin_top(64);
        title.set_size_request(-1, 16);
        let overlay = gtk::Overlay::builder().child(&title).build();
        let badge = gtk::Box::builder()
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(5)
            .margin_end(5)
            .width_request(18)
            .height_request(18)
            .can_target(false)
            .build();
        badge.add_css_class("asb-pet-check");
        let check = gtk::Image::builder()
            .icon_name("object-select-symbolic")
            .pixel_size(12)
            .hexpand(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        badge.append(&check);
        overlay.add_overlay(&badge);
        let _ = imp.badge.set(badge);
        tile.set_child(Some(&overlay));
        // A layout manager would skip the measure function, and the tile width comes from the strip, not from its name.
        tile.set_layout_manager(None::<gtk::LayoutManager>);
        tile.add_controllers();
        tile
    }

    fn add_controllers(&self) {
        let motion = gtk::EventControllerMotion::new();
        let tile = self.downgrade();
        let hover = move |is_hovered| {
            if let Some(tile) = tile.upgrade() {
                guard((), || tile.hover(is_hovered));
            }
        };
        let leave = hover.clone();
        motion.connect_enter(move |_, _, _| hover(true));
        motion.connect_leave(move |_| leave(false));
        self.add_controller(motion);
        let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let tile = self.downgrade();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let is_taken = tile.upgrade().is_some_and(|tile| guard(false, || tile.key_pressed(key, modifiers)));
            is_taken.into()
        });
        self.add_controller(keys);
        self.connect_clicked(|tile| {
            guard((), || {
                if let Some(tiles) = tile.tiles() {
                    tiles.choose(tile);
                }
            });
        });
    }

    fn tiles(&self) -> Option<PetTiles> {
        self.imp().tiles.upgrade()
    }

    /// The name of the pet
    pub fn name(&self) -> &'static str {
        PETS[self.imp().index.get()]
    }

    /// The start of the hop or the flight of a choice, on the clock of `glib::monotonic_time` in ms
    pub fn chosen_at(&self) -> Option<f64> {
        self.imp().chosen_at.get()
    }

    pub fn set_chosen_at(&self, at_ms: Option<f64>) {
        self.imp().chosen_at.set(at_ms);
    }

    pub fn is_badge_visible(&self) -> bool {
        self.imp().badge.get().is_some_and(|badge| badge.get_visible())
    }

    pub fn hover(&self, is_hovered: bool) {
        self.imp().is_hovered.set(is_hovered);
        self.imp().hover_at.set(monotonic_ms());
        if let Some(tiles) = self.tiles() {
            tiles.sync_tick();
        }
        self.queue_draw();
    }

    /// The start of the hover on the clock of the tiles
    pub fn hover_at(&self) -> f64 {
        self.imp().hover_at.get()
    }

    pub fn key_pressed(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let Some(tiles) = self.tiles().filter(|_| !modifiers.intersects(SHORTCUT_MASK)) else { return false };
        let index = self.imp().index.get();
        let index = match key {
            gdk::Key::Left | gdk::Key::Up => (index + PETS.len() - 1) % PETS.len(),
            gdk::Key::Right | gdk::Key::Down => (index + 1) % PETS.len(),
            gdk::Key::Home => 0,
            gdk::Key::End => PETS.len() - 1,
            gdk::Key::Return | gdk::Key::KP_Enter => {
                tiles.choose(self);
                return true;
            }
            _ => return false,
        };
        let all = tiles.tiles();
        all[index].set_active(true);
        tiles.choose(&all[index]);
        if let Some(tile) = tiles.owner().and_then(|owner| all.iter().find(|tile| tile.name() == owner.pet())) {
            tile.grab_focus();
        }
        true
    }

    /// The picture at a time of the clock. The error is the line of an error that the baseline does not catch.
    pub fn snapshot_picture(&self, snapshot: &gtk::Snapshot, width: i32, now: f64) -> Result<(), String> {
        let Some((tiles, owner)) = self.tiles().and_then(|tiles| Some((tiles.clone(), tiles.owner()?))) else {
            return Ok(());
        };
        let width = f64::from(width);
        let color = owner.message_color();
        snapshot.append_color(&faded(&self.color(), 0.15), &rect(10.0, 53.0, width - 20.0, 1.0));
        let is_moving = tiles.animations();
        let elapsed = self.chosen_at().filter(|_| is_moving).map(|at| now - at);
        let hovered = (is_moving && self.imp().is_hovered.get()).then(|| now - self.hover_at());
        if self.name() == "off" {
            let time = elapsed.filter(|time| *time < 700.0).or(hovered.map(|time| py::floor_rem(time, 1200.0)));
            draw_light(snapshot, width, time.filter(|time| *time < 700.0), &color);
            return Ok(());
        }
        let Some(pet) = tiles.imp().sprites.get().and_then(Option::as_ref).and_then(|sprites| sprites.pet(self.name()))
        else {
            return Ok(());
        };
        let (frame, offset) = match (elapsed.and_then(pet_tile_pose), hovered) {
            (Some(pose), _) => pose,
            (None, Some(time)) => (PetFrame::walking(time, pet.walk_fps)?, 0.0),
            (None, None) => (PetFrame::Stand, 0.0),
        };
        let middle = py::round_half_even(width / 2.0) as f64;
        let place = pet_box(pet, 2.0, frame, middle, 53.0 + offset, 1.0)?;
        let key = SpriteKey::frame(self.name(), frame, place.is_flipped, 2);
        let node = tiles.imp().sprite_nodes.borrow_mut().node(&color, key, place.runs);
        Ok(draw_node(snapshot, node, place.left, place.top)?)
    }
}

/// The light of the `Off` tile at a time of its flight in ms, or the still one.
fn draw_light(snapshot: &gtk::Snapshot, width: f64, time: Option<f64>, color: &gdk::RGBA) {
    let (start, end, time) = match time {
        Some(time) => ((10.0, 47.0), (width - 10.0, 47.0), time / 700.0),
        None => ((width / 2.0 - 24.0, 50.0), (width / 2.0 + 12.0, 44.0), 390.0 / 700.0),
    };
    let control = message_control(start, end);
    draw_tail(snapshot, start, control, end, time, color);
    let (x, y) = bezier_point(start, control, end, ease_in_out_cubic(time));
    for (radius, alpha) in [(6.0, 0.25), (3.0, 1.0)] {
        let bounds = rect(x - radius, y - radius, 2.0 * radius, 2.0 * radius);
        fill_rounded(snapshot, &bounds, radius as f32, &faded(color, alpha));
    }
}

glib::wrapper! {
    pub struct PetTiles(ObjectSubclass<tiles::PetTiles>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

mod tiles {
    use super::*;

    #[derive(Default)]
    pub struct PetTiles {
        pub owner: OnceCell<Owner>,
        pub tiles: RefCell<Vec<super::PetTile>>,
        /// `None` when the file does not load
        pub sprites: OnceCell<Option<Arc<Pets>>>,
        pub sprite_nodes: RefCell<SpriteNodes>,
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
        pub motion_signal: RefCell<Option<(gtk::Settings, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PetTiles {
        const NAME: &'static str = "AsbPetTiles";
        type Type = super::PetTiles;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for PetTiles {}
    impl WidgetImpl for PetTiles {}
    impl BoxImpl for PetTiles {}
}

impl PetTiles {
    /// The error is the line of an error that the baseline does not catch, for a pets file with an integer that is too large.
    pub fn new(owner: Owner) -> Result<Self, LayoutError> {
        let sprites = match load_pets(&program_file(PET_FILE)) {
            Err(error @ LayoutError::Uncaught(_)) => return Err(error),
            sprites => sprites.ok(),
        };
        let strip: Self = glib::Object::builder()
            .property("spacing", 8)
            .property("homogeneous", true)
            .property("hexpand", true)
            .property("halign", gtk::Align::Start)
            .property("accessible-role", gtk::AccessibleRole::RadioGroup)
            .build();
        let _ = strip.imp().owner.set(owner);
        let _ = strip.imp().sprites.set(sprites);
        set_accessible_label(&strip, "Pets");
        let tiles: Vec<_> = (0..PETS.len()).map(|index| PetTile::new(&strip, index)).collect();
        for tile in &tiles {
            if *tile != tiles[0] {
                tile.set_group(Some(&tiles[0]));
            }
            strip.append(tile);
        }
        strip.imp().tiles.replace(tiles);
        strip.sync_choice();
        strip.connect_map(|strip| guard((), || strip.watch_motion()));
        strip.connect_unmap(|strip| guard((), || strip.stop()));
        Ok(strip)
    }

    /// One tile for each name of `PETS`
    pub fn tiles(&self) -> Vec<PetTile> {
        self.imp().tiles.borrow().clone()
    }

    fn owner(&self) -> Option<Rc<dyn BoardHost>> {
        self.imp().owner.get()?.upgrade()
    }

    fn watch_motion(&self) {
        let (settings, strip) = (self.settings(), self.downgrade());
        let signal = settings.connect_gtk_enable_animations_notify(move |_| {
            if let Some(strip) = strip.upgrade() {
                guard((), || strip.motion_changed());
            }
        });
        self.imp().motion_signal.replace(Some((settings, signal)));
    }

    fn motion_changed(&self) {
        for tile in self.tiles() {
            tile.set_chosen_at(None);
            tile.queue_draw();
        }
        self.sync_tick();
        self.restart_stage();
    }

    fn restart_stage(&self) {
        if let Some(stage) = self.owner().and_then(|owner| owner.pet_stage()) {
            stage.restart();
        }
    }

    fn animations(&self) -> bool {
        self.settings().is_gtk_enable_animations()
    }

    fn sync_choice(&self) {
        let Some(owner) = self.owner() else { return };
        for tile in self.tiles() {
            let is_chosen = tile.name() == owner.pet();
            tile.set_active(is_chosen);
            tile.set_focusable(is_chosen);
            let state = if is_chosen { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False };
            tile.update_state(&[gtk::accessible::State::Checked(state)]);
            if let Some(badge) = tile.imp().badge.get() {
                badge.set_visible(is_chosen);
            }
        }
    }

    pub fn choose(&self, tile: &PetTile) {
        let is_saved = self.owner().is_some_and(|owner| owner.change_pet(tile.name()));
        self.sync_choice();
        if !is_saved {
            return;
        }
        if self.animations() {
            tile.set_chosen_at(Some(monotonic_ms()));
        }
        self.sync_tick();
        self.restart_stage();
    }

    /// A tile has a picture that moves. Ends the pictures of a choice that are over.
    fn is_moving(&self) -> bool {
        let now = monotonic_ms();
        let tiles = self.tiles();
        for tile in &tiles {
            let limit = if tile.name() == "off" { 700.0 } else { 320.0 };
            if tile.chosen_at().is_some_and(|at| now - at >= limit) {
                tile.set_chosen_at(None);
            }
        }
        let has_sprites = self.imp().sprites.get().is_some_and(Option::is_some);
        let moves = |tile: &PetTile| {
            (tile.name() == "off" || has_sprites) && (tile.imp().is_hovered.get() || tile.chosen_at().is_some())
        };
        self.animations() && self.is_mapped() && tiles.iter().any(moves)
    }

    /// The tiles redraw in each frame now.
    pub fn is_ticking(&self) -> bool {
        self.imp().tick.borrow().is_some()
    }

    fn sync_tick(&self) {
        let is_moving = self.is_moving();
        if is_moving && !self.is_ticking() {
            let tick = self.add_tick_callback(|strip, _| guard(glib::ControlFlow::Break, || strip.advance()));
            self.imp().tick.replace(Some(tick));
        } else if !is_moving {
            self.remove_tick();
        }
    }

    fn remove_tick(&self) {
        if let Some(tick) = self.imp().tick.take() {
            tick.remove();
        }
    }

    fn advance(&self) -> glib::ControlFlow {
        for tile in self.tiles() {
            tile.queue_draw();
        }
        if self.is_moving() {
            return glib::ControlFlow::Continue;
        }
        self.imp().tick.take();
        glib::ControlFlow::Break
    }

    fn stop(&self) {
        self.remove_tick();
        if let Some((settings, signal)) = self.imp().motion_signal.take() {
            settings.disconnect(signal);
        }
        for tile in self.tiles() {
            tile.set_chosen_at(None);
            tile.imp().is_hovered.set(false);
        }
    }
}

/// The sample of a message between two cards. The board keeps it, and gives it with `BoardHost::pet_stage`.
pub struct PetStage {
    strip: SessionStrip,
    owner: Owner,
    is_active: Cell<bool>,
    timeout: RefCell<Option<glib::SourceId>>,
}

impl PetStage {
    pub fn new(owner: Owner) -> Rc<Self> {
        let cards = [
            sample_card("codex", "docs-site", "Write the release notes for 2.4"),
            sample_card("claude", "billing", "Check the retry limits"),
        ];
        let stage = Stage { owner: owner.clone(), cards: cards.clone().map(Cast::upcast) };
        let strip = SessionStrip::new(12, Some(stage));
        strip.set_homogeneous(true);
        strip.set_can_target(false);
        strip.add_css_class("asb-pet-stage");
        strip.set_overflow(gtk::Overflow::Hidden);
        for card in &cards {
            strip.append(card);
        }
        let stage = Rc::new(Self { strip, owner, is_active: Cell::new(false), timeout: RefCell::default() });
        let weak = Rc::downgrade(&stage);
        stage.strip.connect_unmap(move |_| {
            if let Some(stage) = weak.upgrade() {
                guard((), || stage.set_active(false));
            }
        });
        stage.update_label();
        stage
    }

    pub fn widget(&self) -> &SessionStrip {
        &self.strip
    }

    pub fn is_active(&self) -> bool {
        self.is_active.get()
    }

    fn cards(&self) -> [gtk::Widget; 2] {
        self.strip.imp().stage.get().expect("the strip of a stage has the cards").cards.clone()
    }

    /// The baseline keeps the name of the pet also when its sprites do not load and the light runs.
    fn update_label(&self) {
        let Some(owner) = self.owner.upgrade() else { return };
        let word = PETS.iter().position(|pet| *pet == owner.pet()).map_or("", |index| PET_WORDS[index]);
        let name = if owner.pet() == "off" { "The light" } else { word };
        set_accessible_label(&self.strip, &format!("{name} carries a message between two sample cards"));
    }

    /// The section with the sample shows, or it hides.
    pub fn set_active(self: &Rc<Self>, is_active: bool) {
        if self.is_active.replace(is_active) != is_active {
            self.restart();
        }
    }

    pub fn restart(self: &Rc<Self>) {
        if let Some(timeout) = self.timeout.take() {
            timeout.remove();
        }
        self.strip.clear_flights();
        let cards = self.cards();
        if let Some(owner) = self.owner.upgrade() {
            for card in &cards {
                owner.clear_message_light(card);
            }
        }
        self.update_label();
        if !self.is_active.get() {
            return;
        }
        if self.strip.settings().is_gtk_enable_animations() {
            self.run_after(400);
        } else {
            for card in &cards {
                self.strip.light_card(card, MESSAGE_LIGHT_MS);
            }
        }
    }

    fn run_after(self: &Rc<Self>, milliseconds: u64) {
        let stage = Rc::downgrade(self);
        let timeout = glib::timeout_add_local_once(Duration::from_millis(milliseconds), move || {
            if let Some(stage) = stage.upgrade() {
                guard((), || stage.run());
            }
        });
        self.timeout.replace(Some(timeout));
    }

    fn run(self: &Rc<Self>) {
        self.timeout.take();
        if !self.is_active.get() || !self.strip.settings().is_gtk_enable_animations() {
            return;
        }
        let Some(owner) = self.owner.upgrade() else { return };
        let [source, target] = &self.cards();
        if let Some(sprites) = owner.pet_sprites() {
            let color = owner.message_color();
            if let Err(error) = self.strip.start_pet(source, target, sprites, owner.pet(), color, 2) {
                print_error(error);
                return;
            }
            self.strip.light_card(source, 400);
        } else if let Some(ends) = self.strip.message_ends(&[source.clone(), target.clone()]) {
            self.strip.start_flight(source, target, owner.message_color(), ends);
            self.strip.light_card(source, 160);
        }
        self.run_after(4600);
    }
}

fn sample_card(provider: &str, folder: &str, title: &str) -> gtk::Box {
    let vertical = gtk::Orientation::Vertical;
    let card = gtk::Box::builder()
        .orientation(vertical)
        .height_request(68)
        .valign(gtk::Align::Center)
        .can_target(false)
        .build();
    card.add_css_class("asb-session");
    card.add_css_class("asb-unhovered");
    let content = gtk::Box::builder()
        .orientation(vertical)
        .spacing(2)
        .margin_start(8)
        .margin_end(8)
        .margin_top(2)
        .margin_bottom(2)
        .valign(gtk::Align::Center)
        .build();
    let workspace = gtk::Box::builder().spacing(7).build();
    let mark = gtk::Image::builder().pixel_size(14).build();
    mark.add_css_class("asb-provider");
    set_icon(&mark, Some(provider_icon(provider)));
    workspace.append(&mark);
    let name = label(folder, Some("caption"));
    name.add_css_class("asb-folder");
    name.add_css_class("dim-label");
    name.set_ellipsize(pango::EllipsizeMode::End);
    workspace.append(&name);
    content.append(&workspace);
    let heading = label(title, Some("asb-title"));
    heading.set_wrap(true);
    heading.set_wrap_mode(pango::WrapMode::WordChar);
    heading.set_lines(2);
    heading.set_ellipsize(pango::EllipsizeMode::End);
    heading.set_size_request(-1, 32);
    heading.set_margin_start(21);
    heading.set_margin_end(8);
    content.append(&heading);
    let footer = gtk::Box::builder().spacing(6).margin_start(21).build();
    footer.append(&label("Idle", Some("asb-state")));
    let age = label("2m", Some("caption"));
    age.add_css_class("asb-age");
    age.add_css_class("dim-label");
    age.set_hexpand(true);
    age.set_halign(gtk::Align::End);
    footer.append(&age);
    content.append(&footer);
    card.append(&content);
    Card::attach(&card, provider, CardParts { mark: Some(mark), ..CardParts::default() });
    card
}
