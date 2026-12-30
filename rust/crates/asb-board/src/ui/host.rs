//! What the widgets read from the board window, and the data of a card.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::Value;

use super::callback::Source;
use super::columns::{ColumnScroll, SessionColumn};
use super::marker::SourceMarker;
use super::pets::PetStage;
use super::thread::CardThread;
use super::titles::{FolderCaption, WhereCaption};
use crate::logic::cards::corner::CornerButtons;
use crate::logic::cards::row_text::RowTimes;
use crate::logic::colors::ThemeColors;
use crate::logic::layout_file::BoardView;
use crate::logic::pets::Pets;
use crate::logic::row::Row;
use crate::logic::tooltip::TooltipModel;

/// The board window for its widgets. A widget finds it through its root window (`of`), or gets it as its owner in Preferences.
pub trait BoardHost {
    fn board_zoom(&self) -> i32;
    /// The colors of an ASB theme, or `None` with the GNOME colors.
    fn hover_colors(&self) -> Option<Rc<ThemeColors>>;
    /// The board is on the screen: not minimized, and not covered as far as the system says it.
    fn is_board_shown(&self) -> bool;

    /// The horizontal scroll with the card strip
    fn scroll(&self) -> ColumnScroll;
    fn list_columns(&self) -> Vec<SessionColumn>;
    /// Gives the columns with these numbers their cards.
    fn fill_columns(&self, numbers: &[usize]);
    /// The left and the right end of the way of the moving cards of a column, in the coordinates of the scroll content.
    fn motion_bounds(&self, column: &SessionColumn) -> Option<(f64, f64)>;
    /// The card that shows this session now (`focus_widgets`).
    fn shown_card(&self, focus_key: &str) -> Option<gtk::Widget>;
    /// Hides the tag of a corner button. With `keep_focused`, a tag with visible key focus stays.
    fn hide_copy_tag(&self, button: &gtk::Button, keep_focused: bool);
    fn light_row(&self, card: &gtk::Widget, milliseconds: u32);
    fn clear_message_light(&self, card: &gtk::Widget);
    fn message_color(&self) -> gdk::RGBA;

    /// A name of `logic::pets::PETS`
    fn pet(&self) -> &'static str;
    /// Saves the choice. `false` when the old pet stays.
    fn change_pet(&self, pet: &'static str) -> bool;
    /// `None` for `off`, and when the file does not load.
    fn pet_sprites(&self) -> Option<Arc<Pets>>;
    fn pet_stage(&self) -> Option<Rc<PetStage>>;

    /// The background and the hover color of the cards
    fn profile_surfaces(&self) -> [String; 2];
    /// The CSS class of a profile badge with this color
    fn badge_class(&self, color: &str) -> String;

    /// The popover is the row panel, and GTK sends its presses to the board (`asb_misrouted`).
    fn is_panel_misrouted(&self, popover: &gtk::Popover) -> bool;
    /// The row panel has a forwarded press that waits for its release (`asb_forward`).
    fn has_panel_forward(&self, popover: &gtk::Popover) -> bool;
    /// `panel_forward_press` at the place of the event
    fn panel_press(&self, popover: &gtk::Popover, event: &gdk::Event);
    /// `panel_forward_release` at the place of the event
    fn panel_release(&self, popover: &gtk::Popover, event: Option<&gdk::Event>);
}

/// The board of a widget in Preferences, which can live longer than the board.
pub type Owner = Weak<dyn BoardHost>;

thread_local! {
    static HOSTS: RefCell<Vec<(glib::WeakRef<gtk::Window>, Owner)>> = const { RefCell::new(Vec::new()) };
}

/// The board calls this for its window before it adds its widgets.
pub fn set_host(window: &impl IsA<gtk::Window>, host: Owner) {
    HOSTS.with_borrow_mut(|hosts| {
        hosts.retain(|(window, host)| window.upgrade().is_some() && host.strong_count() > 0);
        hosts.push((window.upcast_ref().downgrade(), host));
    });
}

/// The board of the window that a widget is in. `None` without a window and in another window.
pub fn of(widget: &impl IsA<gtk::Widget>) -> Option<Rc<dyn BoardHost>> {
    of_window(&widget.root()?.downcast::<gtk::Window>().ok()?)
}

pub fn of_window(window: &gtk::Window) -> Option<Rc<dyn BoardHost>> {
    HOSTS.with_borrow(|hosts| {
        hosts.iter().rev().find(|(known, _)| known.upgrade().as_ref() == Some(window))?.1.upgrade()
    })
}

pub fn board_zoom(widget: &impl IsA<gtk::Widget>) -> i32 {
    of(widget).map_or(100, |host| host.board_zoom())
}

/// What the baseline keeps as `asb_*` attributes on the widget of a card.
#[derive(Debug, Default)]
pub struct Card {
    /// The ID of the session
    pub focus_key: String,
    pub parts: RefCell<CardParts>,
    /// The session, or an empty row for a sample card
    pub row: RefCell<Rc<Row>>,
    /// The view that the content is for. `None`: the card has no content yet.
    pub view: Cell<Option<BoardView>>,
    /// The zoom of the sizes that the code sets
    pub zoom: Cell<Option<i32>>,
    /// The controllers with their handlers
    pub controllers: RefCell<Vec<(gtk::EventController, Vec<glib::SignalHandlerId>)>>,
    /// The content of its tooltip. `None`: the next tooltip makes it again.
    pub tooltip: RefCell<Option<gtk::Widget>>,
    pub tooltip_key: RefCell<Option<TooltipKey>>,
    pub tooltip_handler: RefCell<Option<glib::SignalHandlerId>>,
    /// The timer that ends the light of the card
    pub light_timer: RefCell<Option<glib::SourceId>>,
    /// Counts the lights, so that an old timer does not end a new one.
    pub light_generation: Cell<u64>,
    /// The timer that ends the check mark of a Read
    pub read_timer: Source,
    pub read_generation: Cell<u64>,
    /// The time of the last Read in s, of a clock that only goes forward
    pub last_read_at: Cell<Option<f64>>,
    /// The timer that ends the check mark of a copy or of a mute
    pub copy_timer: Source,
    /// The text after a mute
    pub mute_done: RefCell<Option<String>>,
    /// The values of the last update of the corner buttons (`corner_signature`)
    pub action_signature: RefCell<Option<Value>>,
    pub corner: RefCell<Option<CornerButtons>>,
    /// The values of the last update of the times
    pub time_signature: RefCell<Option<RowTimes>>,
    /// The Working time that the card shows, or `""`
    pub duration: RefCell<String>,
    /// The accessible name without the Working time
    pub accessible_name: RefCell<String>,
    /// The title says that the session opens, and the open error of the tooltip.
    pub open_signature: RefCell<Option<(bool, String)>>,
    /// The card scrolls into the view after the next layout.
    pub is_reveal_due: Cell<bool>,
}

/// What the content of a tooltip is made from
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipKey {
    pub model: TooltipModel,
    pub has_custom_colors: bool,
    pub provider: Option<Value>,
    pub is_pending: bool,
    pub zoom: i32,
}

/// The widgets of a card that change. `None`: the view has no such part, or the card did not need it yet.
#[derive(Clone, Debug, Default)]
pub struct CardParts {
    /// The icon of the app
    pub mark: Option<gtk::Image>,
    /// The dot of the app profile
    pub badge: Option<SourceMarker>,
    /// The keycap of Ctrl+1 to Ctrl+9
    pub number: Option<gtk::Label>,
    /// `CardTitle` or `CompactTitle`
    pub title: Option<gtk::Widget>,
    pub dot: Option<gtk::Box>,
    /// The "?" or "!" in the dot
    pub glyph: Option<InkGlyph<gtk::Label>>,
    pub state: Option<gtk::Label>,
    pub limit_clock: Option<gtk::Image>,
    pub mute_glyph: Option<gtk::Image>,
    pub mute_time: Option<gtk::Label>,
    /// The box of the glyph and the time
    pub mute_box: Option<gtk::Box>,
    /// The box of the drawer glyph, and its time
    pub drawer_time: Option<(gtk::Box, gtk::Label)>,
    /// The card shows the countdown of a usage limit.
    pub is_limited: bool,
    pub background: Option<BackgroundParts>,

    // Comfortable
    pub workspace: Option<gtk::Box>,
    pub folder: Option<FolderCaption>,
    pub footer_line: Option<gtk::Box>,
    pub footer_stack: Option<gtk::Stack>,
    /// The line in the place of the footer line after a copy or a mute
    pub feedback: Option<gtk::Label>,
    pub age: Option<gtk::Label>,
    /// The end of the footer line: where the session runs, and its age
    pub where_box: Option<gtk::Box>,
    pub where_icon: Option<InkGlyph<gtk::Image>>,
    pub where_caption: Option<WhereCaption>,
    /// The choice CLI or App of an OpenCode session
    pub open_chips: Option<gtk::Box>,
    pub more_glyph: Option<gtk::Image>,
    /// The line of the multi-agent mode
    pub thread: Option<CardThread>,
    /// The box of the corner buttons
    pub actions: Option<gtk::Box>,
    pub read_slot: Option<gtk::Box>,
    pub read_button: Option<gtk::Button>,
    pub pin_button: Option<gtk::Button>,
    pub copy_button: Option<gtk::Button>,
    pub copy_tag: Option<ChoiceTag>,
    pub mute_button: Option<gtk::Button>,
    pub mute_tag: Option<ChoiceTag>,
    pub drawer_button: Option<gtk::Button>,
    pub drawer_tag: Option<ChoiceTag>,
    pub corner_spacer: Option<gtk::Box>,

    // Compact
    pub where_label: Option<gtk::Label>,
    pub mark_cell: Option<gtk::Box>,
    pub compact_pin: Option<gtk::Image>,
    pub working_time: Option<gtk::Label>,
    pub state_box: Option<gtk::Box>,
}

/// A glyph that the code centers by its ink
#[derive(Clone, Debug)]
pub struct InkGlyph<T> {
    pub widget: T,
    pub place: Rc<InkPlace>,
}

#[derive(Debug, Default)]
pub struct InkPlace {
    /// The move of the glyph in px (`INK_MOVES`), or 0
    pub moved: Cell<(i32, i32)>,
    /// The frames that still measure the glyph
    pub frames: Cell<u32>,
    /// The passive form and the letter that the place is for
    pub kind: Cell<Option<(bool, &'static str)>>,
}

/// The counts of the background work: the commands, and then the agents
#[derive(Clone, Debug)]
pub struct BackgroundParts {
    pub root: gtk::Box,
    pub items: [BackgroundItem; 2],
}

#[derive(Clone, Debug)]
pub struct BackgroundItem {
    /// `BackgroundCount::kind`
    pub kind: &'static str,
    pub root: gtk::Box,
    pub icon: InkGlyph<gtk::Image>,
    pub count: gtk::Label,
}

/// The word of a choice with one dot for each choice
#[derive(Clone, Debug)]
pub struct ChoiceTag {
    /// A `gtk::Revealer` on a card; a box in the row panel
    pub root: gtk::Widget,
    pub words: gtk::Stack,
    pub dots: Vec<gtk::Box>,
}

impl Card {
    /// Keeps the data with the widget of the card.
    pub fn attach(widget: &impl IsA<gtk::Widget>, focus_key: &str, parts: CardParts) -> Rc<Self> {
        let card = Rc::new(Self { focus_key: focus_key.into(), parts: parts.into(), ..Self::default() });
        super::ffi::set_card(widget.upcast_ref(), card.clone());
        card
    }

    pub fn of(widget: &impl IsA<gtk::Widget>) -> Option<Rc<Self>> {
        super::ffi::card(widget.upcast_ref())
    }
}
