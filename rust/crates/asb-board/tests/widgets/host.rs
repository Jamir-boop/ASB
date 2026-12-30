//! A small board window for the widgets.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use asb_board::logic::colors::ThemeColors;
use asb_board::logic::pets::{PETS, Pets};
use asb_board::ui::columns::{ColumnScroll, SessionColumn};
use asb_board::ui::helpers::rgba;
use asb_board::ui::host::{BoardHost, Card, Owner, set_host};
use asb_board::ui::pets::PetStage;
use gtk::gdk;
use gtk::prelude::*;

/// What the widgets read from the board window. Each call goes to `log`.
pub struct Host {
    this: Weak<Self>,
    pub window: gtk::Window,
    pub log: RefCell<Vec<String>>,
    pub zoom: Cell<i32>,
    pub hover_colors: RefCell<Option<Rc<ThemeColors>>>,
    pub scroll: RefCell<Option<ColumnScroll>>,
    pub columns: RefCell<Vec<SessionColumn>>,
    pub cards: RefCell<HashMap<String, gtk::Widget>>,
    pub motion_bounds: RefCell<Option<(SessionColumn, (f64, f64))>>,
    pub pet: Cell<&'static str>,
    pub refused: Cell<&'static str>,
    pub sprites: RefCell<Option<Arc<Pets>>>,
    pub stage: RefCell<Option<Rc<PetStage>>>,
    pub is_misrouted: Cell<bool>,
    pub has_forward: Cell<bool>,
    pub has_light_surfaces: Cell<bool>,
}

impl Host {
    pub fn new(classes: &[&str], (width, height): (i32, i32)) -> Rc<Self> {
        let window = gtk::Window::builder().default_width(width).default_height(height).build();
        classes.iter().for_each(|class| window.add_css_class(class));
        let host = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            window,
            log: RefCell::default(),
            zoom: Cell::new(100),
            hover_colors: RefCell::default(),
            scroll: RefCell::default(),
            columns: RefCell::default(),
            cards: RefCell::default(),
            motion_bounds: RefCell::default(),
            pet: Cell::new(PETS[0]),
            refused: Cell::new(""),
            sprites: RefCell::default(),
            stage: RefCell::default(),
            is_misrouted: Cell::default(),
            has_forward: Cell::default(),
            has_light_surfaces: Cell::default(),
        });
        set_host(&host.window, host.owner());
        host
    }

    pub fn owner(&self) -> Owner {
        self.this.clone()
    }

    fn write(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    pub fn take_log(&self) -> String {
        self.log.take().join(" ")
    }

    fn key(card: &gtk::Widget) -> String {
        Card::of(card).unwrap().focus_key.clone()
    }
}

impl BoardHost for Host {
    fn board_zoom(&self) -> i32 {
        self.zoom.get()
    }

    fn hover_colors(&self) -> Option<Rc<ThemeColors>> {
        self.hover_colors.borrow().clone()
    }

    fn is_board_shown(&self) -> bool {
        true
    }

    fn scroll(&self) -> ColumnScroll {
        self.scroll.borrow().clone().unwrap()
    }

    fn list_columns(&self) -> Vec<SessionColumn> {
        self.columns.borrow().clone()
    }

    fn fill_columns(&self, numbers: &[usize]) {
        self.write(format!("fill {numbers:?}"));
    }

    fn motion_bounds(&self, column: &SessionColumn) -> Option<(f64, f64)> {
        self.motion_bounds.borrow().as_ref().filter(|(moving, _)| moving == column).map(|(_, bounds)| *bounds)
    }

    fn shown_card(&self, focus_key: &str) -> Option<gtk::Widget> {
        self.cards.borrow().get(focus_key).cloned()
    }

    fn hide_copy_tag(&self, button: &gtk::Button, keep_focused: bool) {
        self.write(format!("hide {} {}", button.label().unwrap(), i32::from(keep_focused)));
    }

    fn light_row(&self, card: &gtk::Widget, milliseconds: u32) {
        self.write(format!("light {} {milliseconds}", Self::key(card)));
    }

    fn clear_message_light(&self, card: &gtk::Widget) {
        self.write(format!("clear {}", Self::key(card)));
    }

    fn message_color(&self) -> gdk::RGBA {
        rgba("#f3c66b")
    }

    fn pet(&self) -> &'static str {
        self.pet.get()
    }

    fn change_pet(&self, pet: &'static str) -> bool {
        self.write(format!("pet {pet}"));
        let is_saved = pet != self.refused.get();
        if is_saved {
            self.pet.set(pet);
        }
        is_saved
    }

    fn pet_sprites(&self) -> Option<Arc<Pets>> {
        self.sprites.borrow().clone().filter(|_| self.pet.get() != "off")
    }

    fn pet_stage(&self) -> Option<Rc<PetStage>> {
        if self.stage.borrow().is_none() {
            self.write("restart".into());
        }
        self.stage.borrow().clone()
    }

    fn profile_surfaces(&self) -> [String; 2] {
        if self.has_light_surfaces.get() {
            return ["#fafafb".into(), "#e0e0e0".into()];
        }
        ["#303030".into(), "#3a3a3a".into()]
    }

    fn badge_class(&self, color: &str) -> String {
        format!("badge-{}", &color[1..])
    }

    fn is_panel_misrouted(&self, _popover: &gtk::Popover) -> bool {
        self.is_misrouted.get()
    }

    fn has_panel_forward(&self, _popover: &gtk::Popover) -> bool {
        self.has_forward.get()
    }

    fn panel_press(&self, _popover: &gtk::Popover, _event: &gdk::Event) {
        self.write("press".into());
    }

    fn panel_release(&self, _popover: &gtk::Popover, _event: Option<&gdk::Event>) {
        self.write("release".into());
    }
}
