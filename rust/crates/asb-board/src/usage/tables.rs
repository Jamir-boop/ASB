//! The Models and the Sessions table of the Usage window. They share the widths of their columns.

use std::cell::{Cell as StdCell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk::pango;
use gtk::prelude::*;

use super::parts::UsageBar;
use super::window::{UsageWindow, call};
use super::{app_mark, machine_dot, section_heading, silent_text, text};
use crate::logic::activity_text::{ActivityPalette, activity_app_label};
use crate::logic::messages::window::px;
use crate::logic::row::BadReply;
use crate::logic::usage::number::Number;
use crate::logic::usage::parts::BarSegment;
use crate::logic::usage::tables::{
    Cell, MachinesKey, ModelPlan, SessionPlan, SessionsKey, ShareCell, Slots, Table, breakable_model, columns, head,
    machines_key, model_plan, ranked, session_plans, slots_text,
};
use crate::logic::usage::window::Look;
use crate::logic::usage::{SessionsSection, UsageView};
use crate::ui::helpers::{c_text, remove_children, set_accessible_label, set_css_class};

/// The cells of a model. The small layout has no machines and no share.
struct ModelRow {
    name: gtk::Label,
    app: gtk::Box,
    machines: Option<gtk::Box>,
    cost: gtk::Label,
    share: Option<gtk::Box>,
    tokens: gtk::Label,
    /// The slots that the machines cell shows, and their text scale
    slots: RefCell<Option<(Slots, f64)>>,
}

pub struct Tables {
    this: Weak<UsageWindow>,
    pub model_section: gtk::Box,
    pub model_keys: gtk::FlowBox,
    pub models: gtk::Grid,
    pub session_section: gtk::Box,
    pub sessions: gtk::Grid,
    /// One width for each column over the cells of both grids
    column_groups: [gtk::SizeGroup; 6],
    machines_key: RefCell<Option<MachinesKey>>,
    model_columns: StdCell<Option<&'static [Cell]>>,
    model_heads: RefCell<Vec<gtk::Widget>>,
    model_rows: RefCell<HashMap<(String, &'static str), Rc<ModelRow>>>,
    sessions_key: RefCell<Option<SessionsKey>>,
    more_button: RefCell<Option<gtk::Button>>,
}

fn children_of(parent: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    std::iter::successors(parent.first_child(), |child| child.next_sibling()).collect()
}

fn clear_grid(grid: &gtk::Grid) {
    children_of(grid).iter().for_each(|child| grid.remove(child));
}

/// The place of a cell in its grid
fn place_of(grid: &gtk::Grid, cell: &gtk::Widget) -> gtk::GridLayoutChild {
    let layout = grid.layout_manager().expect("a grid has a layout");
    layout.layout_child(cell).downcast().expect("a grid places its children in columns")
}

fn line(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

/// A box whose content a screen reader does not get
fn silent_line(spacing: i32) -> gtk::Box {
    gtk::Box::builder().spacing(spacing).accessible_role(gtk::AccessibleRole::Presentation).build()
}

/// The share track: a share above 0 fills 2 px or more.
fn share_bar(palette: &ActivityPalette, scale: f64) -> UsageBar {
    UsageBar::new(6, Some(&palette.track), px(scale, 120), 2.0)
}

fn whole_segment(color: &str) -> [BarSegment; 1] {
    [BarSegment { value: Number::Int(1), color: color.into(), tip: None }]
}

fn table_head(table: Table, cell: Cell, look: &Look) -> gtk::Widget {
    let (plan, scale) = (head(table, cell, look.metric), look.scale);
    let widget: gtk::Widget = if plan.is_ranked {
        let role = gtk::AccessibleRole::ColumnHeader;
        let tooltip = format!("Ranked by {}", look.metric.word());
        let head = gtk::Box::builder().hexpand(plan.expands).accessible_role(role).tooltip_text(tooltip).build();
        let inner = gtk::Box::builder().spacing(px(scale, 4)).halign(gtk::Align::End).hexpand(true).build();
        inner.set_valign(gtk::Align::Center);
        // The arrow in a 12 px column, so the column keeps the width it had with the old arrow icon.
        let arrow = silent_text("↓", &[], 1.0);
        arrow.set_width_request(px(scale, 12));
        inner.append(&arrow);
        inner.append(&silent_text(&plan.title, &[], 1.0));
        head.append(&inner);
        head.add_css_class("asb-usage-ranked");
        set_accessible_label(&head, &format!("{}, sorted from high to low", plan.title));
        if !look.width.is_small() {
            head.add_css_class("asb-usage-cost");
        }
        head.upcast()
    } else {
        let head = text(&plan.title, &[], plan.xalign);
        head.set_hexpand(plan.expands);
        head.upcast()
    };
    widget.add_css_class("asb-usage-head");
    widget
}

impl ModelRow {
    fn new(model: &ModelPlan, look: &Look) -> Self {
        let is_small = look.width.is_small();
        // A long model name wraps in a narrow window (at Large Text) in place of being cut.
        let name = text(&breakable_model(&model.model), &["asb-mono"], 0.0);
        name.set_wrap(true);
        name.set_wrap_mode(pango::WrapMode::Word);
        set_accessible_label(&name, &model.model);
        let label = activity_app_label(model.app);
        let app = line(px(look.scale, 6));
        app.set_tooltip_text(Some(label));
        app.append(&app_mark(model.app, 14));
        if !is_small {
            app.append(&text(label, &[], 0.0));
        }
        let image = gtk::AccessibleRole::Img;
        let row = Self {
            name,
            app,
            machines: (!is_small).then(|| gtk::Box::builder().spacing(4).accessible_role(image).build()),
            cost: text("", &[], 1.0),
            share: (!is_small).then(|| line(8)),
            tokens: text("", &["asb-mono"], 1.0),
            slots: RefCell::default(),
        };
        let cells = [Cell::Name, Cell::App, Cell::Machine, Cell::Cost, Cell::Share, Cell::Tokens];
        for cell in cells.into_iter().filter_map(|cell| row.cell(cell)) {
            cell.add_css_class("asb-usage-cell");
        }
        row
    }

    fn cell(&self, cell: Cell) -> Option<&gtk::Widget> {
        match cell {
            Cell::Name => Some(self.name.upcast_ref()),
            Cell::App => Some(self.app.upcast_ref()),
            Cell::Machine => self.machines.as_ref().map(Cast::upcast_ref),
            Cell::Cost => Some(self.cost.upcast_ref()),
            Cell::Share => self.share.as_ref().map(Cast::upcast_ref),
            Cell::Tokens => Some(self.tokens.upcast_ref()),
        }
    }

    fn show(&self, model: ModelPlan, look: &Look) {
        self.cost.set_label(&model.cost.text);
        set_css_class(&self.cost, "asb-dim", !model.cost.is_number);
        set_css_class(&self.cost, "asb-mono", model.cost.is_number);
        self.tokens.set_label(&model.tokens);
        self.show_slots(model.slots, look.scale);
        self.show_share(model.share.as_ref(), look);
    }

    /// One fixed slot for each shown machine, in machine order: a machine without this model leaves its slot empty.
    fn show_slots(&self, slots: Slots, scale: f64) {
        let Some(machines) = &self.machines else { return };
        let slots = Some((slots, scale));
        if *self.slots.borrow() == slots {
            return;
        }
        machines.set_spacing(px(scale, 4));
        remove_children(machines);
        if let Some((slots, _)) = &slots {
            let names = slots_text(slots);
            set_accessible_label(machines, &names);
            machines.set_tooltip_text(Some(c_text(&names)));
            for (machine, is_used) in slots {
                let empty = || gtk::Box::builder().width_request(px(scale, 7)).height_request(px(scale, 7)).build();
                machines.append(&if *is_used { machine_dot(machine, scale) } else { empty() });
            }
        }
        self.slots.replace(slots);
    }

    fn show_share(&self, share: Option<&ShareCell>, look: &Look) {
        let Some(cell) = &self.share else { return };
        let Some(share) = share else {
            remove_children(cell);
            cell.set_tooltip_text(None);
            return;
        };
        if cell.first_child().is_none() {
            cell.append(&share_bar(look.palette, look.scale));
            let percent = text("", &["asb-mono"], 1.0);
            percent.set_width_chars(6);
            cell.append(&percent);
        }
        if let Some(bar) = cell.first_child().and_downcast::<UsageBar>() {
            bar.set_track(Some(&look.palette.track));
            bar.set_size_request(px(look.scale, 120), 6);
            bar.set_segments(whole_segment(&look.palette.accent), share.fraction);
        }
        if let Some(percent) = cell.last_child().and_downcast::<gtk::Label>() {
            percent.set_label(&share.text);
        }
        cell.set_tooltip_text(Some(&share.tooltip));
    }
}

impl Tables {
    pub(super) fn new(this: &Weak<UsageWindow>) -> Self {
        let section = |title: &str| {
            let section = gtk::Box::new(gtk::Orientation::Vertical, 0);
            section.append(&section_heading(title));
            section
        };
        let model_section = section("Models");
        let model_keys = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(12)
            .row_spacing(4)
            .max_children_per_line(12)
            .halign(gtk::Align::Start)
            .margin_bottom(8)
            .build();
        model_keys.add_css_class("asb-usage-keys");
        model_section.append(&model_keys);
        let models = gtk::Grid::new();
        model_section.append(&models);
        // Sessions: the top sessions of the period in the Models row style; hidden when the period has no session.
        let session_section = section("Sessions");
        session_section.set_visible(false);
        let sessions = gtk::Grid::new();
        session_section.append(&sessions);
        Self {
            this: this.clone(),
            model_section,
            model_keys,
            models,
            session_section,
            sessions,
            column_groups: std::array::from_fn(|_| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal)),
            machines_key: RefCell::default(),
            model_columns: StdCell::default(),
            model_heads: RefCell::default(),
            model_rows: RefCell::default(),
            sessions_key: RefCell::default(),
            more_button: RefCell::default(),
        }
    }

    /// The button of the rest row that shows more sessions
    pub fn more_button(&self) -> Option<gtk::Button> {
        self.more_button.borrow().clone()
    }

    fn render_model_keys(&self, view: &UsageView, scale: f64) {
        let key = Some(machines_key(view, scale));
        if *self.machines_key.borrow() == key {
            return;
        }
        self.model_keys.remove_all();
        for machine in key.iter().flat_map(|(machines, _)| machines) {
            let entry = line(px(scale, 6));
            entry.append(&machine_dot(machine, scale));
            entry.append(&text(&machine.name, &["asb-usage-model-key"], 0.0));
            self.model_keys.append(&entry);
            if let Some(child) = entry.parent() {
                child.set_focusable(false);
            }
        }
        self.machines_key.replace(key);
    }

    /// A metric change only reorders the measure columns: the rows keep their cells. The small layout has other cells.
    fn change_model_columns(&self, look: &Look) {
        let (columns, old) = (columns(look.metric, look.width), self.model_columns.get());
        if old == Some(columns) {
            return;
        }
        if old.map(<[Cell]>::len) != Some(columns.len()) {
            clear_grid(&self.models);
            self.model_rows.borrow_mut().clear();
            self.model_heads.borrow_mut().clear();
        }
        self.model_heads.take().iter().for_each(|head| self.models.remove(head));
        self.model_columns.set(Some(columns));
        for (column, cell) in (0..).zip(columns) {
            let head = table_head(Table::Models, *cell, look);
            self.models.attach(&head, column, 0, 1, 1);
            self.model_heads.borrow_mut().push(head);
        }
    }

    /// Each (model, app) row keeps its widgets: a refresh changes their texts and order in place.
    pub(super) fn render_models(&self, view: &UsageView, look: &Look) -> Result<(), BadReply> {
        self.render_model_keys(view, look.scale);
        self.change_model_columns(look);
        let columns = columns(look.metric, look.width);
        let is_there =
            |(name, app): &(String, &str)| view.models.iter().any(|model| model.model == *name && model.app == *app);
        let gone: Vec<_> = self.model_rows.borrow_mut().extract_if(|key, _| !is_there(key)).collect();
        for cell in gone.iter().flat_map(|(_, row)| columns.iter().filter_map(|cell| row.cell(*cell))) {
            self.models.remove(cell);
        }
        let mut previous = self.model_heads.borrow().last().cloned();
        for (line, model) in (1..).zip(&view.models) {
            let (plan, key) = (model_plan(model, view)?, (model.model.clone(), model.app));
            let known = self.model_rows.borrow().get(&key).cloned();
            let row = known.unwrap_or_else(|| {
                let row = Rc::new(ModelRow::new(&plan, look));
                for (column, cell) in (0..).zip(columns.iter().filter_map(|cell| row.cell(*cell))) {
                    self.models.attach(cell, column, line, 1, 1);
                }
                self.model_rows.borrow_mut().insert(key, row.clone());
                row
            });
            let cells = || (0..).zip(columns).filter_map(|(column, cell)| Some((column, cell, row.cell(*cell)?)));
            for (column, cell, widget) in cells() {
                // The ranked measure keeps the place and the 24 px gutter before the share.
                let is_ranked = *cell == ranked(look.metric) && !look.width.is_small();
                set_css_class(widget, "asb-usage-cost", is_ranked);
                let place = place_of(&self.models, widget);
                if place.column() != column {
                    place.set_column(column);
                }
            }
            row.show(plan, look);
            // Keep the child order in the row order too: the screen reader reads the children in that order.
            for (_, _, widget) in cells() {
                if widget.prev_sibling() != previous {
                    widget.insert_after(&self.models, previous.as_ref());
                }
                let place = place_of(&self.models, widget);
                if place.row() != line {
                    place.set_row(line);
                }
                previous = Some(widget.clone());
            }
        }
        Ok(())
    }

    /// The top sessions under the machine filter, then the dim Other sessions row. The table is built again only when its numbers, the metric, the
    /// layout, or the colors change.
    pub(super) fn render_sessions(
        &self,
        section: Option<&SessionsSection>,
        view: &UsageView,
        look: &Look,
    ) -> Result<(), BadReply> {
        self.session_section.set_visible(section.is_some());
        for group in &self.column_groups {
            group.widgets().iter().for_each(|widget| group.remove_widget(widget));
        }
        let Some(section) = section else {
            self.sessions_key.take();
            self.more_button.take();
            return Ok(());
        };
        let key = Some(SessionsKey::new(section, view, look));
        if *self.sessions_key.borrow() != key {
            self.sessions_key.replace(key);
            self.build_sessions(section, view, look)?;
        }
        // Models keeps its own cells (render_models may add some on each render), so the groups take the current cells each time.
        for grid in [&self.models, &self.sessions] {
            for child in children_of(grid) {
                if let Some(group) = self.column_groups.get(place_of(grid, &child).column() as usize) {
                    group.add_widget(&child);
                }
            }
        }
        Ok(())
    }

    fn build_sessions(&self, section: &SessionsSection, view: &UsageView, look: &Look) -> Result<(), BadReply> {
        clear_grid(&self.sessions);
        let columns = columns(look.metric, look.width);
        for (column, cell) in (0..).zip(columns) {
            self.sessions.attach(&table_head(Table::Sessions, *cell, look), column, 0, 1, 1);
        }
        self.more_button.take();
        for (line, plan) in (1..).zip(session_plans(section, view, look)?) {
            for (column, cell) in (0..).zip(columns) {
                let widget = self.session_cell(&plan, *cell, look);
                if *cell == ranked(look.metric) && !look.width.is_small() {
                    widget.add_css_class("asb-usage-cost");
                }
                widget.add_css_class("asb-usage-cell");
                self.sessions.attach(&widget, column, line, 1, 1);
            }
        }
        Ok(())
    }

    /// Each row reads as one sentence to a screen reader: only its name has a text for it.
    fn session_cell(&self, plan: &SessionPlan, cell: Cell, look: &Look) -> gtk::Widget {
        let (scale, is_rest) = (look.scale, plan.place.is_none());
        let number = |value: &str, is_number: bool| {
            let label = silent_text(value, if is_number { &["asb-mono"] } else { &[] }, 1.0);
            if is_rest || !is_number {
                label.add_css_class("asb-dim");
            }
            label
        };
        match cell {
            Cell::Name => self.session_name(plan, scale),
            Cell::App => {
                let line = silent_line(px(scale, 6));
                if let Some((app, _)) = &plan.place {
                    let label = activity_app_label(app);
                    line.set_tooltip_text(Some(label));
                    line.append(&app_mark(app, px(scale, 14)));
                    if !look.width.is_small() {
                        line.append(&silent_text(label, &[], 0.0));
                    }
                }
                line.upcast()
            }
            Cell::Machine => {
                let line = silent_line(px(scale, 6));
                if let Some((_, machine)) = &plan.place {
                    // The machine dot and name, cut in the middle; the whole name (and the offline state) in the tooltip.
                    line.set_tooltip_text(Some(c_text(&machine.full_name())));
                    line.append(&machine_dot(machine, scale));
                    let name = silent_text(&machine.name, &[], 0.0);
                    name.set_ellipsize(pango::EllipsizeMode::Middle);
                    line.append(&name);
                }
                line.upcast()
            }
            Cell::Share => {
                let line = silent_line(8);
                line.set_tooltip_text(Some(&plan.share.tooltip));
                let bar = share_bar(look.palette, scale);
                bar.set_segments(whole_segment(&plan.bar_color), plan.share.fraction);
                line.append(&bar);
                let percent = number(&plan.share.text, true);
                percent.set_width_chars(6);
                line.append(&percent);
                line.upcast()
            }
            Cell::Cost => number(&plan.cost.text, plan.cost.is_number).upcast(),
            Cell::Tokens => number(&plan.tokens, true).upcast(),
        }
    }

    fn session_name(&self, plan: &SessionPlan, scale: f64) -> gtk::Widget {
        if let Some(more) = &plan.more {
            return self.more_sessions_button(plan, more, scale).upcast();
        }
        // A title is a name and is cut in the middle; the Other label wraps, so the window never cuts it.
        let name = if plan.place.is_some() {
            let name = text(&plan.title, &[], 0.0);
            name.set_ellipsize(pango::EllipsizeMode::Middle);
            name.set_width_chars(8);
            name
        } else {
            let name = text(&plan.title, &["asb-dim"], 0.0);
            name.set_wrap(true);
            name.set_wrap_mode(pango::WrapMode::Word);
            name
        };
        name.set_tooltip_text(Some(c_text(&plan.tooltip)));
        set_accessible_label(&name, &plan.sentence);
        name.upcast()
    }

    /// More sessions with a value: the rest row name is a button that shows the next ones.
    fn more_sessions_button(&self, plan: &SessionPlan, more: &str, scale: f64) -> gtk::Button {
        let label = silent_text(&plan.title, &["asb-dim"], 0.0);
        label.set_wrap(true);
        label.set_wrap_mode(pango::WrapMode::Word);
        // The box measures the label at the row height, where it would wrap: it asks for one line, and wraps only when the column is narrower.
        label.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
        let content = gtk::Box::builder().spacing(px(scale, 6)).halign(gtk::Align::Start).build();
        content.append(&label);
        let arrow = gtk::Image::builder()
            .icon_name("pan-down-symbolic")
            .pixel_size(px(scale, 12))
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        arrow.add_css_class("asb-dim");
        content.append(&arrow);
        let button = gtk::Button::builder().child(&content).tooltip_text(more).build();
        button.add_css_class("flat");
        button.add_css_class("asb-usage-more");
        button.update_property(&[
            gtk::accessible::Property::Label(more),
            gtk::accessible::Property::Description(c_text(&plan.sentence)),
        ]);
        let weak = button.downgrade();
        let show = call(&self.this, move |window| match weak.upgrade() {
            Some(button) => window.more_sessions(&button),
            None => Ok(()),
        });
        button.connect_clicked(move |_| show());
        self.more_button.replace(Some(button.clone()));
        button
    }
}
