//! The body of the board: the hover highlight, the column dividers, and the lights and pets between the cards.

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

use super::callback::{guard, print_error};
use super::helpers::{faded, hex_color, rgba, theme_color};
use super::host::{self, Card, Owner};
use crate::logic::cards::motion::CardMotion;
use crate::logic::colors::{ThemeColors, highlight_color};
use crate::logic::curve::{Point, distance};
use crate::logic::light::{
    bezier_point, ease_in_out_cubic, edge_alpha, message_control, message_duration, message_edge, message_tail,
};
use crate::logic::pets::{
    PetEnd, PetFrame, PetPlan, PetRun, Pets, pet_box, pet_envelope, pet_particles, pet_plan, pet_pose, pet_tints,
};
use crate::logic::py;

glib::wrapper! {
    pub struct SessionStrip(ObjectSubclass<imp::SessionStrip>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

/// x, y, width, height
pub type Place = [f64; 4];

/// An end of a light: x, y, and if the card is outside the view.
pub type LightEnd = (f64, f64, bool);

/// The two sample cards of Preferences, and the board whose colors and lights they take. The board strip has none.
pub struct Stage {
    pub owner: Owner,
    pub cards: [gtk::Widget; 2],
}

/// The part of a light that an animation moves
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightPart {
    Flight,
    Ring,
    Edge,
}

struct Light {
    /// The linear time of the head, from 0 to 1. A part that is `None` does not show.
    flight: Cell<Option<f64>>,
    ring: Cell<Option<f64>>,
    /// The time of the edge mark in ms
    edge: Cell<Option<f64>>,
    /// The end of the path that has the edge mark
    edge_end: Cell<usize>,
}

struct PetRunner {
    pets: Arc<Pets>,
    name: String,
    scale: i32,
    plan: PetPlan,
    time: Cell<f64>,
    has_arrived: Cell<bool>,
}

enum FlightKind {
    Light(Light),
    Pet(PetRunner),
}

/// A light or a pet on its way. The strip owns it: the callbacks of its animations have only weak references to it.
pub struct Flight {
    /// The card of the sender and the one of the receiver
    cards: RefCell<Vec<gtk::Widget>>,
    color: gdk::RGBA,
    kind: FlightKind,
    /// For a light: the ring, the edge mark, and the flight
    animations: RefCell<Vec<adw::TimedAnimation>>,
}

/// The drawings of the sprites in one accent color
#[derive(Default)]
pub struct SpriteNodes {
    accent: String,
    nodes: HashMap<SpriteKey, Option<gsk::RenderNode>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpriteKey {
    Envelope { scale: i32 },
    Frame { pet: String, frame: usize, is_flipped: bool, scale: i32 },
}

impl SpriteKey {
    pub fn frame(pet: &str, frame: PetFrame, is_flipped: bool, scale: i32) -> Self {
        Self::Frame { pet: pet.into(), frame: frame as usize, is_flipped, scale }
    }

    fn scale(&self) -> i32 {
        let (Self::Envelope { scale } | Self::Frame { scale, .. }) = self;
        *scale
    }
}

impl SpriteNodes {
    /// A render node of sprite runs at a scale, made once; the accent runs take the color.
    pub fn node(&mut self, color: &gdk::RGBA, key: SpriteKey, runs: &[PetRun]) -> Option<gsk::RenderNode> {
        let accent = hex_color(color);
        if accent != self.accent {
            *self = Self { accent, nodes: HashMap::new() };
        }
        let scale = f64::from(key.scale());
        let paint = || {
            let paint = gtk::Snapshot::new();
            for run in runs {
                let color = run.color.as_deref().map_or(*color, rgba);
                paint.append_color(&color, &rect(run.x * scale, run.y * scale, run.width * scale, scale));
            }
            paint.to_node()
        };
        self.nodes.entry(key).or_insert_with(paint).clone()
    }
}

/// Draws a sprite. The error is the one of a frame with no pixels.
pub fn draw_node(
    snapshot: &gtk::Snapshot,
    node: Option<gsk::RenderNode>,
    left: i64,
    top: i64,
) -> Result<(), &'static str> {
    snapshot.save();
    snapshot.translate(&graphene::Point::new(left as f32, top as f32));
    snapshot.append_node(node.ok_or("TypeError: Argument 1 does not allow None as a value")?);
    snapshot.restore();
    Ok(())
}

pub fn rect(x: f64, y: f64, width: f64, height: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, width as f32, height as f32)
}

/// Fills a rectangle with round corners.
pub fn fill_rounded(snapshot: &gtk::Snapshot, bounds: &graphene::Rect, radius: f32, color: &gdk::RGBA) {
    snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(*bounds, radius));
    snapshot.append_color(color, bounds);
    snapshot.pop();
}

fn stroke(snapshot: &gtk::Snapshot, path: &gsk::Path, width: f64, color: &gdk::RGBA) {
    let line = gsk::Stroke::new(width as f32);
    line.set_line_cap(gsk::LineCap::Round);
    snapshot.append_stroke(path, &line, color);
}

fn circle((x, y): Point, radius: f64) -> gsk::Path {
    let builder = gsk::PathBuilder::new();
    builder.add_circle(&graphene::Point::new(x as f32, y as f32), radius as f32);
    builder.to_path()
}

/// The tail of a light at a linear time from 0 to 1
pub fn draw_tail(snapshot: &gtk::Snapshot, start: Point, control: Point, end: Point, time: f64, color: &gdk::RGBA) {
    for segment in message_tail(time) {
        let (from, to) =
            (bezier_point(start, control, end, segment.from), bezier_point(start, control, end, segment.to));
        let builder = gsk::PathBuilder::new();
        builder.move_to(from.0 as f32, from.1 as f32);
        builder.line_to(to.0 as f32, to.1 as f32);
        stroke(snapshot, &builder.to_path(), segment.width, &faded(color, segment.alpha));
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SessionStrip {
        pub stage: OnceCell<Stage>,

        pub hover_rect: Cell<Option<Place>>,
        pub hover_target: Cell<Option<Place>>,
        /// The place and the alpha at the start and at the end of a glide
        pub hover_glide: Cell<Option<[(Place, f64); 2]>>,
        pub hover_card: RefCell<Option<gtk::Widget>>,
        pub hover_alpha: Cell<f64>,
        pub hover_animation: OnceCell<adw::TimedAnimation>,

        pub motion: RefCell<HashMap<String, CardMotion>>,
        pub motion_progress: Cell<f64>,

        pub flights: RefCell<Vec<Rc<Flight>>>,
        pub sprite_nodes: RefCell<SpriteNodes>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SessionStrip {
        const NAME: &'static str = "AsbSessionStrip";
        type Type = super::SessionStrip;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for SessionStrip {
        fn constructed(&self) {
            self.parent_constructed();
            let strip = self.obj().downgrade();
            let target = adw::CallbackAnimationTarget::new(move |value| {
                if let Some(strip) = strip.upgrade() {
                    guard((), || strip.advance_hover(value));
                }
            });
            let animation = adw::TimedAnimation::new(&*self.obj(), 0.0, 1.0, 200, target);
            animation.set_easing(adw::Easing::EaseOutExpo);
            let _ = self.hover_animation.set(animation);
        }
    }

    impl WidgetImpl for SessionStrip {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let strip = self.obj();
            guard((), || strip.snapshot_below(snapshot));
            self.parent_snapshot(snapshot);
            guard((), || strip.snapshot_flights(snapshot));
        }
    }

    impl BoxImpl for SessionStrip {}
}

impl SessionStrip {
    /// The strip of the board, with `None`, or the one of the sample in Preferences.
    pub fn new(spacing: i32, stage: Option<Stage>) -> Self {
        let strip = glib::Object::builder::<Self>().property("spacing", spacing);
        let strip = match stage {
            Some(_) => strip.property("accessible-role", gtk::AccessibleRole::Img).build(),
            None => strip.build(),
        };
        if let Some(stage) = stage {
            let _ = strip.imp().stage.set(stage);
        }
        strip.connect_unmap(|strip| {
            guard((), || strip.clear_hover(true));
            guard((), || strip.clear_flights());
        });
        strip
    }

    // What the strip takes from the board, or the sample from its two cards.

    fn hover_colors(&self) -> Option<Rc<ThemeColors>> {
        match self.imp().stage.get() {
            Some(stage) => stage.owner.upgrade()?.hover_colors(),
            None => host::of(self)?.hover_colors(),
        }
    }

    fn is_shown(&self, card: &gtk::Widget) -> bool {
        let Some(key) = Card::of(card).map(|card| card.focus_key.clone()) else { return false };
        match self.imp().stage.get() {
            Some(stage) => stage.cards.contains(card),
            None => host::of(self).and_then(|host| host.shown_card(&key)).as_ref() == Some(card),
        }
    }

    pub(super) fn light_card(&self, card: &gtk::Widget, milliseconds: u32) {
        let owner = match self.imp().stage.get() {
            Some(stage) => stage.owner.upgrade(),
            None => host::of(self),
        };
        if let Some(owner) = owner {
            owner.light_row(card, milliseconds);
        }
    }

    /// The left and the right end of the view in strip coordinates
    fn view(&self) -> Option<(f64, f64)> {
        if self.imp().stage.get().is_some() {
            return Some((0.0, f64::from(self.width())));
        }
        // The strip starts after its 4 px margin inside the scrolled viewport.
        let adjustment = host::of(self)?.scroll().hadjustment();
        let left = adjustment.value() - f64::from(self.margin_start());
        Some((left, left + adjustment.page_size()))
    }

    // The hover highlight

    pub fn hover_animation(&self) -> &adw::TimedAnimation {
        self.imp().hover_animation.get().expect("the strip is constructed")
    }

    /// The place of the highlight that shows now, and its alpha
    pub fn hover(&self) -> (Option<Place>, f64) {
        (self.imp().hover_rect.get(), self.imp().hover_alpha.get())
    }

    /// Moves the highlight to a place with its card, or fades it out.
    pub fn show_hover(&self, place: Option<Place>, card: Option<&gtk::Widget>) {
        let imp = self.imp();
        let is_same_card = imp.hover_card.borrow().as_ref() == card;
        if place == imp.hover_target.get() && is_same_card {
            return;
        }
        if !is_same_card {
            // Only the card under the glide gets the class, so a class change restyles one card, not all cards.
            if let Some(old) = imp.hover_card.replace(card.cloned()) {
                old.remove_css_class("asb-hover-paint");
            }
            if let Some(card) = card {
                card.add_css_class("asb-hover-paint");
            }
        }
        let animation = self.hover_animation();
        animation.pause();
        imp.hover_target.set(place);
        let alpha = imp.hover_alpha.get();
        let start = if alpha > 0.0 { imp.hover_rect.get() } else { place };
        let Some((start, end)) = start.zip(place.or(start)) else {
            self.clear_hover(true);
            return;
        };
        imp.hover_glide.set(Some([(start, alpha), (end, if place.is_some() { 1.0 } else { 0.0 })]));
        animation.set_duration(if start == end { 100 } else { 200 });
        animation.reset();
        if self.settings().is_gtk_enable_animations() {
            animation.play();
        } else {
            self.advance_hover(1.0);
        }
    }

    /// The highlight at a part of its glide, from 0 to 1
    pub fn advance_hover(&self, value: f64) {
        let imp = self.imp();
        let Some([(start, start_alpha), (end, end_alpha)]) = imp.hover_glide.get() else { return };
        let between = |start: f64, end: f64| start + (end - start) * value;
        let alpha = between(start_alpha, end_alpha);
        imp.hover_alpha.set(alpha);
        let place = std::array::from_fn(|side| between(start[side], end[side]));
        imp.hover_rect.set((alpha > 0.0).then_some(place));
        if imp.hover_target.get().is_none() && alpha <= 0.0 {
            imp.hover_glide.set(None);
        }
        self.queue_draw();
    }

    /// Removes the highlight at once. `with_tags` also hides the tags of the corner buttons of its card.
    pub fn clear_hover(&self, with_tags: bool) {
        let imp = self.imp();
        if let Some(card) = imp.hover_card.take() {
            card.remove_css_class("asb-hover-paint");
            if let Some(host) = host::of(self).filter(|_| with_tags)
                && let Some(card) = Card::of(&card)
            {
                let parts = card.parts.borrow().clone();
                for button in [parts.copy_button, parts.mute_button, parts.drawer_button].iter().flatten() {
                    host.hide_copy_tag(button, true);
                }
            }
        }
        if imp.hover_rect.get().is_none() && imp.hover_target.get().is_none() && imp.hover_glide.get().is_none() {
            return;
        }
        imp.hover_rect.set(None);
        imp.hover_target.set(None);
        imp.hover_glide.set(None);
        imp.hover_alpha.set(0.0);
        self.hover_animation().reset();
        self.queue_draw();
    }

    // The motion of the cards, which is paint only

    /// The way of each card from its old place, by the ID of its session
    pub fn motion(&self) -> Ref<'_, HashMap<String, CardMotion>> {
        self.imp().motion.borrow()
    }

    pub fn set_motion(&self, motion: HashMap<String, CardMotion>) {
        self.imp().motion.replace(motion);
    }

    /// The part of the way that is left, from 1 to 0
    pub fn motion_progress(&self) -> f64 {
        self.imp().motion_progress.get()
    }

    pub fn set_motion_progress(&self, progress: f64) {
        self.imp().motion_progress.set(progress);
    }

    /// The bounds of a part of a card in strip coordinates, during a card glide too
    fn painted_place(&self, card: &gtk::Widget, part: &gtk::Widget) -> Option<Place> {
        let bounds = part.compute_bounds(self)?;
        let motion = Card::of(card).and_then(|card| self.motion().get(&card.focus_key).copied());
        let ((x, y, _), progress) = (motion.unwrap_or_default(), self.motion_progress());
        let [left, top, width, height] = [bounds.x(), bounds.y(), bounds.width(), bounds.height()].map(f64::from);
        Some([left + x * progress, top + y * progress, width, height])
    }

    /// The painted center of the app icon of a card
    fn message_point(&self, card: &gtk::Widget) -> Option<Point> {
        let mark = Card::of(card)?.parts.borrow().mark.clone()?;
        let [x, y, width, height] = self.painted_place(card, mark.upcast_ref())?;
        Some((x + width / 2.0, y + height / 2.0))
    }

    fn pet_ends(&self, cards: &[gtk::Widget]) -> Option<(PetEnd, PetEnd)> {
        let end = |card| {
            let (x, y) = self.message_point(card)?;
            let [_, top, _, height] = self.painted_place(card, card)?;
            Some(PetEnd { x, y, floor: top + height })
        };
        let [source, target] = cards else { return None };
        Some((end(source)?, end(target)?))
    }

    /// The ends of a light between two cards. `None` when a card has no place now.
    pub fn message_ends(&self, cards: &[gtk::Widget]) -> Option<[LightEnd; 2]> {
        let [source, target] = cards else { return None };
        let (left, right) = self.view()?;
        let end = |card| {
            let (x, y) = self.message_point(card)?;
            let edge = message_edge(x, left, right);
            Some((edge, y, edge != x))
        };
        Some([end(source)?, end(target)?])
    }

    // Lights and pets

    /// The lights and pets that run now
    pub fn flights(&self) -> Vec<Rc<Flight>> {
        self.imp().flights.borrow().clone()
    }

    fn has_flight(&self, flight: &Rc<Flight>) -> bool {
        self.imp().flights.borrow().iter().any(|other| Rc::ptr_eq(other, flight))
    }

    /// An animation from 0 to `end`. Its callbacks do not keep the strip or the flight.
    fn animation(
        &self,
        flight: &Rc<Flight>,
        end: f64,
        duration: u32,
        advance: impl Fn(&Self, &Rc<Flight>, f64) + 'static,
        done: impl Fn(&Self, &Rc<Flight>) + 'static,
    ) -> adw::TimedAnimation {
        let (strip, target) = (self.downgrade(), Rc::downgrade(flight));
        let running = move || {
            let (strip, flight) = (strip.upgrade()?, target.upgrade()?);
            strip.has_flight(&flight).then_some((strip, flight))
        };
        let is_running = running.clone();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            guard((), || {
                if let Some((strip, flight)) = running() {
                    advance(&strip, &flight, value);
                }
            });
        });
        let animation = adw::TimedAnimation::new(self, 0.0, end, duration, target);
        animation.set_easing(adw::Easing::Linear);
        animation.connect_done(move |_| {
            guard((), || {
                if let Some((strip, flight)) = is_running() {
                    done(&strip, &flight);
                }
            });
        });
        animation
    }

    /// Starts a light between two cards from the `message_ends` that they have now.
    pub fn start_flight(&self, source: &gtk::Widget, target: &gtk::Widget, color: gdk::RGBA, ends: [LightEnd; 2]) {
        let light =
            Light { flight: Some(0.0).into(), ring: Cell::default(), edge: Cell::default(), edge_end: Cell::default() };
        let flight = Flight::new([source, target], color, FlightKind::Light(light));
        let part = |part, end, duration| {
            self.animation(
                &flight,
                end,
                duration,
                move |strip, flight, value| strip.advance_flight(flight, part, value),
                move |strip, flight| strip.light_part_done(flight, part),
            )
        };
        let ring = part(LightPart::Ring, 1.0, 420);
        ring.set_easing(adw::Easing::EaseOutExpo);
        let edge = part(LightPart::Edge, 720.0, 720);
        // Linear time: the paint eases the path position, so the tail stretches with speed.
        let [start, end] = ends.map(|(x, y, _)| (x, y));
        let duration = py::round_half_even(message_duration(distance(start, end)));
        let head = part(LightPart::Flight, 1.0, duration as u32);
        flight.animations.replace(vec![ring, edge.clone(), head.clone()]);
        self.imp().flights.borrow_mut().push(flight);
        head.play();
        if ends[0].2 {
            edge.play();
        }
    }

    /// Starts a pet between two cards. The error is the line of an error that the baseline does not catch: the caller prints it and ends its
    /// work.
    pub fn start_pet(
        &self,
        source: &gtk::Widget,
        target: &gtk::Widget,
        pets: Arc<Pets>,
        name: &str,
        color: gdk::RGBA,
        scale: i32,
    ) -> Result<(), String> {
        let pet = pets.pet(name).ok_or_else(|| format!("KeyError: {}", py::repr_text(name)))?;
        let Some((sender, receiver)) = self.pet_ends(&[source.clone(), target.clone()]) else { return Ok(()) };
        let plan = pet_plan(pet, f64::from(scale), sender, receiver)?;
        let end = plan.end;
        let (time, has_arrived) = (Cell::default(), Cell::default());
        let runner = PetRunner { pets, name: name.into(), scale, plan, time, has_arrived };
        let flight = Flight::new([source, target], color, FlightKind::Pet(runner));
        let animation = self.animation(
            &flight,
            end,
            end as u32,
            |strip, flight, value| strip.advance_pet(flight, value),
            Self::end_flight,
        );
        flight.animations.replace(vec![animation.clone()]);
        self.imp().flights.borrow_mut().push(flight);
        animation.play();
        Ok(())
    }

    /// Moves a part of a light that runs.
    pub fn advance_flight(&self, flight: &Flight, part: LightPart, value: f64) {
        flight.set_part(part, Some(value));
        self.queue_draw();
    }

    /// Moves a pet that runs to its time in ms.
    pub fn advance_pet(&self, flight: &Flight, value: f64) {
        let FlightKind::Pet(pet) = &flight.kind else { return };
        pet.time.set(value);
        if value >= pet.plan.arrival && !pet.has_arrived.replace(true) {
            let receiver = flight.cards.borrow().get(1).cloned();
            if let Some(receiver) = receiver {
                self.light_card(&receiver, 360);
            }
        }
        self.queue_draw();
    }

    fn light_part_done(&self, flight: &Rc<Flight>, part: LightPart) {
        flight.set_part(part, None);
        let FlightKind::Light(light) = &flight.kind else { return };
        if part == LightPart::Flight {
            let ends = self.message_ends(&flight.cards.borrow());
            let animations = flight.animations();
            let [ring, edge, _] = &animations[..] else { return };
            if ends.is_some_and(|ends| ends[1].2) {
                // The light reaches the viewport edge: the edge mark flashes there, and no ring shows.
                light.edge_end.set(1);
                edge.reset();
                edge.play();
            } else {
                ring.play();
            }
        } else if [&light.flight, &light.ring, &light.edge].iter().all(|part| part.get().is_none()) {
            self.end_flight(flight);
        }
    }

    fn end_flight(&self, flight: &Rc<Flight>) {
        self.drop_flights(std::slice::from_ref(flight));
        self.queue_draw();
    }

    fn drop_flights(&self, flights: &[Rc<Flight>]) {
        for flight in flights {
            self.imp().flights.borrow_mut().retain(|other| !Rc::ptr_eq(other, flight));
            // An animation that runs keeps itself. So the flight lets go of its animations and cards; a late callback finds it outside `flights`.
            for animation in flight.animations.take() {
                animation.pause();
            }
            flight.cards.take();
        }
    }

    pub fn clear_flights(&self) {
        let flights = self.flights();
        if !flights.is_empty() {
            self.drop_flights(&flights);
            self.queue_draw();
        }
    }

    // The paint

    /// The highlight, the tints of the pets, and the dividers, which are below the cards
    fn snapshot_below(&self, snapshot: &gtk::Snapshot) {
        if let (Some([x, y, width, height]), alpha) = self.hover() {
            let color = match self.hover_colors() {
                Some(colors) => rgba(&highlight_color(&colors)),
                None => faded(&theme_color(self, "window_fg_color").unwrap_or_else(|| self.color()), 0.07),
            };
            fill_rounded(snapshot, &rect(x, y, width, height), 3.0, &faded(&color, alpha));
        }
        self.snapshot_tints(snapshot);
        self.snapshot_dividers(snapshot);
    }

    /// Keep the border allocation, but draw its ink in the gap for the full card-area height.
    fn snapshot_dividers(&self, snapshot: &gtk::Snapshot) {
        let Some(host) = host::of(self) else { return };
        let is_own = |column: &super::columns::SessionColumn| column.parent().as_ref() == Some(self.upcast_ref());
        let columns: Vec<_> = host.list_columns().into_iter().filter(is_own).collect();
        let height = columns.iter().map(|column| column.height()).max().unwrap_or(0);
        let color = match host.hover_colors() {
            Some(colors) => rgba(&colors.divider),
            None => theme_color(self, "borders").unwrap_or_else(|| self.color()),
        };
        for column in columns.iter().skip(1) {
            if let Some(bounds) = column.compute_bounds(self) {
                snapshot.append_color(&color, &rect(f64::from(bounds.x()) - 6.0, 0.0, 1.0, f64::from(height)));
            }
        }
    }

    fn snapshot_tints(&self, snapshot: &gtk::Snapshot) {
        for flight in self.flights() {
            let FlightKind::Pet(pet) = &flight.kind else { continue };
            let cards = flight.cards.borrow();
            if !cards.iter().all(|card| self.is_shown(card)) {
                continue;
            }
            for (index, alpha) in pet_tints(&pet.plan, pet.time.get()) {
                let Some([x, y, width, height]) = cards.get(index).and_then(|card| self.painted_place(card, card))
                else {
                    continue;
                };
                // On a dark board, the accent at 15% is the hover highlight color.
                fill_rounded(snapshot, &rect(x, y, width, height), 3.0, &faded(&flight.color, alpha * 0.15));
            }
        }
    }

    fn snapshot_flights(&self, snapshot: &gtk::Snapshot) {
        let is_gone = |flight: &Rc<Flight>| !flight.cards.borrow().iter().all(|card| self.is_shown(card));
        // The callbacks of dropped flights do nothing, so no draw is queued during this paint.
        self.drop_flights(&self.flights().into_iter().filter(is_gone).collect::<Vec<_>>());
        for flight in self.flights() {
            match &flight.kind {
                FlightKind::Light(light) => self.snapshot_light(snapshot, &flight, light),
                FlightKind::Pet(pet) => {
                    if let Err(error) = self.snapshot_pet(snapshot, &flight, pet) {
                        // The error ends the paint of the strip, also for the other flights.
                        print_error(error);
                        return;
                    }
                }
            }
        }
    }

    fn snapshot_light(&self, snapshot: &gtk::Snapshot, flight: &Flight, light: &Light) {
        let Some(ends) = self.message_ends(&flight.cards.borrow()) else { return };
        let [start, end] = ends.map(|(x, y, _)| (x, y));
        let color = |alpha| faded(&flight.color, alpha);
        if let Some(alpha) = light.edge.get().map(edge_alpha).filter(|alpha| *alpha > 0.0) {
            let (x, y, is_outside) = ends[light.edge_end.get()];
            if is_outside {
                fill_rounded(snapshot, &rect(x - 1.5, y - 9.0, 3.0, 18.0), 1.5, &color(alpha));
            }
        }
        if let Some(time) = light.flight.get() {
            let control = message_control(start, end);
            draw_tail(snapshot, start, control, end, time, &flight.color);
            let head = bezier_point(start, control, end, ease_in_out_cubic(time));
            for (radius, alpha) in [(6.0, 0.25), (3.0, 1.0)] {
                snapshot.append_fill(&circle(head, radius), gsk::FillRule::Winding, &color(alpha));
            }
        } else if let Some(ring) = light.ring.get() {
            stroke(snapshot, &circle(end, 5.0 + 8.0 * ring), 1.5, &color(0.85 * (1.0 - ring)));
        }
    }

    /// The error is the line of an error that the baseline does not catch: the paint ends there, with no `pop`.
    fn snapshot_pet(&self, snapshot: &gtk::Snapshot, flight: &Flight, runner: &PetRunner) -> Result<(), String> {
        let Some((sender, receiver)) = self.pet_ends(&flight.cards.borrow()) else { return Ok(()) };
        let Some(pet) = runner.pets.pet(&runner.name) else { return Ok(()) };
        let (plan, t, scale) = (&runner.plan, runner.time.get(), f64::from(runner.scale));
        let [width, height] = [self.width(), self.height()].map(f64::from);
        let node = |key, runs: &[PetRun]| self.imp().sprite_nodes.borrow_mut().node(&flight.color, key, runs);
        snapshot.push_clip(&rect(0.0, 0.0, width, height));
        if let Some(pose) = pet_pose(pet, scale, plan, t, sender, receiver)? {
            let place = pet_box(pet, scale, pose.frame, pose.x, pose.y, pose.face)?;
            if let Some(clip) = pose.clip {
                // Only the pixels above the floor line show while the pet climbs out or dives in.
                snapshot.push_clip(&rect(0.0, 0.0, width, clip.max(0.0)));
            }
            let key = SpriteKey::frame(&runner.name, pose.frame, place.is_flipped, runner.scale);
            draw_node(snapshot, node(key, place.runs), place.left, place.top)?;
            if pose.clip.is_some() {
                snapshot.pop();
            }
        }
        if let Some((left, top)) = pet_envelope(pet, scale, plan, t, receiver)? {
            let key = SpriteKey::Envelope { scale: runner.scale };
            draw_node(snapshot, node(key, &runner.pets.envelope), left, top)?;
        }
        for dot in pet_particles(pet, scale, plan, t, sender, receiver)? {
            let place = rect(dot.x as f64, dot.y as f64, 2.0, 2.0);
            snapshot.append_color(&faded(&flight.color, dot.alpha), &place);
        }
        snapshot.pop();
        Ok(())
    }
}

impl Flight {
    /// For a light: the ring, the edge mark, and the flight. A flight that ended has none.
    pub fn animations(&self) -> Vec<adw::TimedAnimation> {
        self.animations.borrow().clone()
    }

    /// The card of the sender and the one of the receiver. A flight that ended has none.
    pub fn cards(&self) -> Vec<gtk::Widget> {
        self.cards.borrow().clone()
    }

    fn new(cards: [&gtk::Widget; 2], color: gdk::RGBA, kind: FlightKind) -> Rc<Self> {
        let cards = RefCell::new(cards.map(Clone::clone).into());
        Rc::new(Self { cards, color, kind, animations: RefCell::default() })
    }

    fn set_part(&self, part: LightPart, value: Option<f64>) {
        let FlightKind::Light(light) = &self.kind else { return };
        let part = match part {
            LightPart::Flight => &light.flight,
            LightPart::Ring => &light.ring,
            LightPart::Edge => &light.edge,
        };
        part.set(value);
    }
}
