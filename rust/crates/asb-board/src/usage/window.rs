//! The Usage window: cost and tokens by machine, app, model, session, and time.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{glib, pango};

use super::chart::UsageChart;
use super::parts::{BoldWidthLayout, FactsLabel, KeyLineLayout, LinkedBox, UsageBar, UsageRowLayout, UsageRowWidgets};
use super::round::UsageRound;
use super::tables::Tables;
use super::{app_mark, machine_dot, section_heading, silent_text, text};
use crate::activity::window::{ActivitySpec, ActivityStart, ActivityWindow, ActivityWindowImpl, EscapeCursor};
use crate::logic::activity_text::{ActivityPalette, Buckets, MACHINE_HUES, USAGE_PERIODS, activity_app_label};
use crate::logic::messages::window::{breakpoints, no_reply, px};
use crate::logic::row::{BadReply, Row, RowRead};
use crate::logic::usage::window::{
    ChartKey, ChipKey, Look, PageLayout, RowPlan, SCAN_NOTE, ShownView, Split, TotalsPlan, Width, app_class,
    chart_bars, chart_series, chart_title, chip, chip_tooltip, empty_title, has_records, is_same_but_time, machine_ids,
    machines_on, no_view, open_folds, overview_rows, palette_css, prices_of, reply_machines, ring_plan, ring_tooltip,
    scan_plan, totals_plan,
};
use crate::logic::usage::{
    Metric, SessionsSection, USAGE_PART_LABELS, USAGE_PARTS, USAGE_SESSION_ROWS, UsageReply, usage_sessions,
    usage_toggle, usage_view,
};
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::{c_text, remove_children, rgba, set_accessible_label, set_css_class};
use crate::ui::icons::set_icon;
use crate::ui::popover::non_autohide_popover;

pub const USAGE_SPEC: ActivitySpec = ActivitySpec {
    kind: "usage",
    title: "Usage",
    route: "/api/activity/usage",
    periods: &USAGE_PERIODS,
    default_period: "all",
    default_size: (948, 760),
    poll_seconds: 15,
};
/// While a scan runs or the prices load
const FAST_POLL_SECONDS: u32 = 2;
/// How long the page keeps its place after new session rows
const OFFSET_FRAMES: usize = 3;

const EMPTY_HINT: &str =
    "Usage shows here after Codex, Claude Code, OpenCode, or another agent app runs on one of your machines.";
const FIGURES: [(&str, &str); 3] = [
    ("Cost", "What these tokens would cost at each provider's API prices."),
    ("Processed tokens", "All input, cache, and output tokens."),
    (
        "Cache savings",
        "What the cache reads saved: their tokens at the uncached input price, less their cache read price.",
    ),
];

/// The work for a callback of a widget, while the window is there. An error only ends this callback.
pub(super) fn call(
    this: &Weak<UsageWindow>,
    work: impl Fn(&UsageWindow) -> Result<(), BadReply> + 'static,
) -> impl Fn() + 'static {
    let this = this.clone();
    move || {
        guard((), || {
            if let Some(window) = this.upgrade()
                && let Err(error) = work(&window)
            {
                print_error(error);
            }
        });
    }
}

/// The controls of the toolbar, and the scan bar under it
pub struct Toolbar {
    /// Cost and Tokens
    pub metrics: [gtk::ToggleButton; 2],
    pub filter: gtk::MenuButton,
    filter_image: gtk::Image,
    filter_count: gtk::Label,
    pub chips: gtk::Box,
    pub show_all: gtk::Button,
    pub scan_label: gtk::Label,
    pub scan_bar: gtk::ProgressBar,
}

/// A row of the overview. It stays for its machine, app, or provider.
struct OverviewRow {
    id: String,
    root: gtk::Box,
    dot: Option<gtk::Box>,
    name: gtk::Label,
    state: Option<FactsLabel>,
    bar: UsageBar,
    value: gtk::Label,
    share: gtk::Label,
    layout: UsageRowLayout,
}

pub struct Fold {
    pub expander: gtk::Expander,
    pub rows: gtk::Box,
    shown: RefCell<Vec<Rc<OverviewRow>>>,
}

/// The page with the numbers
pub struct Page {
    pub scroll: gtk::ScrolledWindow,
    pub content: gtk::Box,
    overview: gtk::Box,
    round_cell: gtk::Box,
    pub round: UsageRound,
    pub round_keys: gtk::Box,
    round_keys_layout: KeyLineLayout,
    round_keys_clamp: adw::Clamp,
    /// Machines, Apps, and Providers
    pub folds: [Fold; 3],
    pub show_all: gtk::Button,
    pub chart_title: gtk::Label,
    /// By app and By machine
    pub splits: [gtk::ToggleButton; 2],
    pub chart: UsageChart,
    totals_title: gtk::Label,
    pub figures: gtk::FlowBox,
    pub blocks: gtk::Box,
}

/// The page for a period with no record
pub struct EmptyPage {
    pub root: gtk::Box,
    pub icon: gtk::Image,
    pub title: gtk::Label,
    pub all_time: gtk::Button,
}

/// The labels of the Totals section, made at its first render
struct Totals {
    figures: [gtk::Label; 3],
    basis: FactsLabel,
    blocks: [Block; 2],
}

struct Block {
    bar: UsageBar,
    /// The line of each part, its value, and its share
    lines: Vec<(gtk::Box, gtk::Label, gtk::Label)>,
}

/// The check of a machine in the filter, and its tooltip while it can go off
struct ChipCheck {
    id: String,
    button: gtk::CheckButton,
    tooltip: String,
    /// A check gets its state after all checks are made. Before that, and while it gets a state, a click does nothing.
    is_ready: Rc<Cell<bool>>,
}

pub struct UsageWindow {
    this: Weak<Self>,
    base: Rc<ActivityWindow>,
    pub toolbar: Toolbar,
    pub page: Page,
    pub empty: EmptyPage,
    pub tables: Tables,
    totals: OnceCell<Totals>,
    /// Libadwaita applies only the last breakpoint that matches, so "small" means narrow too.
    breakpoints: [adw::Breakpoint; 2],
    pub(crate) palette_failed: Cell<bool>,

    metric: Cell<Metric>,
    split: Cell<Split>,
    machines_off: RefCell<BTreeSet<String>>,
    width: Cell<Width>,
    fold_choices: Cell<[Option<bool>; 3]>,
    /// The folds change without the user.
    is_setting: Cell<bool>,
    reply: RefCell<Option<Rc<UsageReply>>>,
    view: RefCell<Option<Rc<ShownView>>>,
    chips: RefCell<Rc<Vec<ChipCheck>>>,
    chip_key: RefCell<Option<ChipKey>>,
    key_apps: RefCell<Option<(Vec<&'static str>, f64)>>,
    row_size: Cell<Option<(Width, f64)>>,
    chart_key: RefCell<Option<ChartKey>>,
    /// The Sessions rows that the rest row button added, for one period, metric, and machine filter
    session_extra: Cell<usize>,
    session_scope: RefCell<Option<(String, Metric, BTreeSet<String>)>>,
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

fn line(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn wrapped(label: gtk::Label) -> gtk::Label {
    label.set_wrap(true);
    label
}

fn centered(text: gtk::Label) -> gtk::Label {
    text.set_justify(gtk::Justification::Center);
    wrapped(text)
}

fn conditions(scale: f64) -> [adw::BreakpointCondition; 2] {
    breakpoints(scale).map(|text| adw::BreakpointCondition::parse(&text).expect("a width in px is a condition"))
}

/// Two toggles, of which one is active. Each one runs its work when it becomes active.
fn linked_toggles(
    this: &Weak<UsageWindow>,
    texts: [(&str, &str); 2],
    choose: fn(&UsageWindow, usize) -> Result<(), BadReply>,
) -> (LinkedBox, [gtk::ToggleButton; 2]) {
    let linked = LinkedBox::new();
    linked.set_valign(gtk::Align::Center);
    linked.add_css_class("linked");
    let buttons = texts.map(|(text, tooltip)| {
        let button = gtk::ToggleButton::builder().label(text).tooltip_text(tooltip).build();
        // The unchecked label is regular and the checked one bold: each button keeps the width of its bold label.
        button.set_layout_manager(Some(BoldWidthLayout::new()));
        button
    });
    buttons[0].set_active(true);
    buttons[1].set_group(Some(&buttons[0]));
    for (index, button) in buttons.iter().enumerate() {
        let chosen = call(this, move |window| choose(window, index));
        button.connect_toggled(move |button| {
            if button.is_active() {
                chosen();
            }
        });
        linked.append(button);
    }
    (linked, buttons)
}

fn show_all_button(this: &Weak<UsageWindow>) -> gtk::Button {
    let button = gtk::Button::builder().label("Show all").visible(false).valign(gtk::Align::Center).build();
    button.add_css_class("flat");
    button.add_css_class("asb-usage-show-all");
    let show = call(this, UsageWindow::show_all_machines);
    button.connect_clicked(move |_| show());
    button
}

impl Toolbar {
    fn new(this: &Weak<UsageWindow>, base: &ActivityWindow) -> Self {
        let texts = [("Cost", "Show cost (Ctrl+T)"), ("Tokens", "Show tokens (Ctrl+T)")];
        let choose = |window: &UsageWindow, index| window.set_metric([Metric::Cost, Metric::Tokens][index]);
        let (linked, metrics) = linked_toggles(this, texts, choose);
        base.toolbar_start().append(&linked);

        let filter =
            gtk::MenuButton::builder().valign(gtk::Align::Center).visible(false).tooltip_text("Machines").build();
        let filter_image = gtk::Image::builder().pixel_size(px(base.text_scale(), 16)).build();
        set_icon(&filter_image, Some("asb-filter-symbolic"));
        let filter_count = text("", &["asb-usage-count"], 0.0);
        filter_count.set_visible(false);
        let content = line(4);
        content.append(&filter_image);
        content.append(&filter_count);
        filter.set_child(Some(&content));
        filter.add_css_class("flat");
        filter.add_css_class("asb-usage-filter");
        set_accessible_label(&filter, "Machine filter");
        let filters = column(4);
        filters.set_margin_start(8);
        filters.set_margin_end(8);
        filters.set_margin_top(8);
        filters.set_margin_bottom(8);
        filters.append(&text("Machines", &["asb-usage-small", "asb-dim"], 0.0));
        let chips = column(2);
        filters.append(&chips);
        let show_all = show_all_button(this);
        filters.append(&show_all);
        // The popover ends at the right edge of its button, so it stays inside the window. No arrow, as the period menus.
        let popover =
            gtk::Popover::builder().child(&filters).autohide(false).halign(gtk::Align::End).has_arrow(false).build();
        filter.set_popover(Some(&popover));
        non_autohide_popover(base.window(), &popover, &filter);
        let scan_label = text("", &["asb-usage-small", "asb-dim"], 0.0);
        scan_label.set_visible(false);
        scan_label.set_valign(gtk::Align::Center);
        base.toolbar_end().append(&scan_label);
        base.toolbar_end().append(&filter);

        // The scan bar lies over the top edge of the content, along the bottom edge of the toolbar: nothing below it moves.
        let scan_bar = gtk::ProgressBar::builder().valign(gtk::Align::Start).visible(false).can_target(false).build();
        scan_bar.add_css_class("asb-usage-scan");
        base.toolbar_view().set_content(None::<&gtk::Widget>);
        let overlay = gtk::Overlay::builder().child(base.stack()).build();
        overlay.add_overlay(&scan_bar);
        base.toolbar_view().set_content(Some(&overlay));
        Self { metrics, filter, filter_image, filter_count, chips, show_all, scan_label, scan_bar }
    }
}

impl EmptyPage {
    fn new(this: &Weak<UsageWindow>, scale: f64) -> Self {
        let root = column(12);
        root.set_vexpand(true);
        root.set_valign(gtk::Align::Center);
        root.set_halign(gtk::Align::Center);
        root.set_visible(false);
        let icon = gtk::Image::builder().pixel_size(px(scale, 128)).build();
        set_icon(&icon, Some("asb-usage-symbolic"));
        icon.add_css_class("asb-dim");
        root.append(&icon);
        let title = centered(text("", &["asb-error-title"], 0.5));
        root.append(&title);
        // Two lines of about 50 characters.
        let hint = centered(text(EMPTY_HINT, &["asb-dim", "asb-error-text"], 0.5));
        hint.set_max_width_chars(52);
        root.append(&adw::Clamp::builder().maximum_size(560).child(&hint).build());
        let all_time = gtk::Button::builder().label("Show all time").halign(gtk::Align::Center).build();
        all_time.add_css_class("suggested-action");
        all_time.add_css_class("pill");
        let show = call(this, |window| {
            if let Err(error) = window.base.set_period("all") {
                print_error(error);
            }
            Ok(())
        });
        all_time.connect_clicked(move |_| show());
        root.append(&all_time);
        Self { root, icon, title, all_time }
    }
}

impl Page {
    fn new(this: &Weak<UsageWindow>, tables: &Tables) -> Self {
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build();
        let content = column(28);
        let clamp = adw::Clamp::builder().maximum_size(1240).tightening_threshold(1240).child(&content).build();
        scroll.set_child(Some(&clamp));

        let overview = line(36);
        let round = UsageRound::new();
        let round_cell = column(0);
        round_cell.set_width_request(340);
        round_cell.append(&round);
        // The app keys of the outer ring, 10 px under it: centered lines that wrap, centered on the ring.
        let round_keys = line(0);
        round_keys.set_margin_top(10);
        let round_keys_layout = KeyLineLayout::default();
        round_keys.set_layout_manager(Some(round_keys_layout.clone()));
        round_keys.add_css_class("asb-usage-keys");
        let round_keys_clamp = adw::Clamp::builder().child(&round_keys).build();
        round_cell.append(&round_keys_clamp);
        overview.append(&round_cell);
        let side = column(0);
        side.set_hexpand(true);
        side.set_valign(gtk::Align::Start);
        let show_all = show_all_button(this);
        let mut fold = 0..;
        let folds = ["Machines", "Apps", "Providers"].map(|title| {
            let fold = Fold::new(this, fold.next().unwrap_or_default(), title, &show_all);
            side.append(&fold.expander);
            fold
        });
        overview.append(&side);
        content.append(&overview);

        let chart_section = column(0);
        let header = line(12);
        header.set_margin_bottom(12);
        let chart_title = wrapped(section_heading("Daily cost"));
        chart_title.set_margin_bottom(0);
        chart_title.set_hexpand(true);
        header.append(&chart_title);
        let texts = [("By app", "Split by app (Ctrl+B)"), ("By machine", "Split by machine (Ctrl+B)")];
        let choose = |window: &UsageWindow, index| window.set_split([Split::App, Split::Machine][index]);
        let (linked, splits) = linked_toggles(this, texts, choose);
        linked.add_css_class("asb-usage-split");
        header.append(&linked);
        chart_section.append(&header);
        let chart = UsageChart::new();
        chart_section.append(&chart);
        content.append(&chart_section);

        let totals = column(0);
        let totals_title = section_heading("Totals");
        totals.append(&totals_title);
        let figures = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(3)
            .column_spacing(16)
            .row_spacing(16)
            .build();
        figures.add_css_class("asb-usage-figures");
        totals.append(&figures);
        let blocks = gtk::Box::builder().homogeneous(true).spacing(36).margin_top(20).build();
        totals.append(&blocks);
        content.append(&totals);
        content.append(&tables.model_section);
        content.append(&tables.session_section);
        Self {
            scroll,
            content,
            overview,
            round_cell,
            round,
            round_keys,
            round_keys_layout,
            round_keys_clamp,
            folds,
            show_all,
            chart_title,
            splits,
            chart,
            totals_title,
            figures,
            blocks,
        }
    }
}

impl Fold {
    fn new(this: &Weak<UsageWindow>, index: usize, text: &str, show_all: &gtk::Button) -> Self {
        let heading = section_heading(text);
        heading.set_margin_bottom(0);
        let rows = column(0);
        rows.set_margin_top(8);
        let is_first = index == 0;
        let title: gtk::Widget = if is_first {
            // While some machines are off, a flat Show all button ends the title row.
            let title = gtk::Box::builder().hexpand(true).build();
            heading.set_hexpand(true);
            title.append(&heading);
            title.append(show_all);
            title.upcast()
        } else {
            heading.upcast()
        };
        let expander = gtk::Expander::builder()
            .label_widget(&title)
            .child(&rows)
            .expanded(index != 2)
            .margin_top(if is_first { 0 } else { 10 })
            .build();
        let this = this.clone();
        expander.connect_expanded_notify(move |expander| {
            guard((), || {
                if let Some(window) = this.upgrade().filter(|window| !window.is_setting.get()) {
                    let mut choices = window.fold_choices.get();
                    choices[index] = Some(expander.is_expanded());
                    window.fold_choices.set(choices);
                }
            });
        });
        expander.add_css_class("asb-usage-fold");
        Self { expander, rows, shown: RefCell::default() }
    }

    fn clear(&self) {
        remove_children(&self.rows);
        self.shown.take();
    }

    /// The rows in the order of the plans. A row keeps its widgets and moves only to another place.
    fn render(&self, plans: &[RowPlan], value_width: i32, look: &Look) {
        let known = self.shown.take();
        for row in known.iter().filter(|row| !plans.iter().any(|plan| plan.id == row.id)) {
            self.rows.remove(&row.root);
        }
        let mut previous: Option<gtk::Widget> = None;
        let mut shown = Vec::with_capacity(plans.len());
        for plan in plans {
            let row = known.iter().find(|row| row.id == plan.id).cloned().unwrap_or_else(|| {
                let row = Rc::new(OverviewRow::new(plan, look));
                self.rows.append(&row.root);
                row
            });
            row.show(plan, value_width, look.palette);
            if row.root.prev_sibling() != previous {
                self.rows.reorder_child_after(&row.root, previous.as_ref());
            }
            previous = Some(row.root.clone().upcast());
            shown.push(row);
        }
        self.shown.replace(shown);
    }
}

impl OverviewRow {
    fn new(plan: &RowPlan, look: &Look) -> Self {
        let scale = look.scale;
        let root = line(0);
        root.add_css_class("asb-usage-row");
        let slot = line(0);
        slot.set_width_request(px(scale, 16));
        slot.set_halign(gtk::Align::Center);
        slot.set_valign(gtk::Align::Center);
        let dot = plan.machine.as_ref().map(|machine| machine_dot(&machine.dot, scale));
        if let Some(dot) = &dot {
            slot.append(dot);
        }
        if let Some(app) = plan.app {
            slot.append(&app_mark(app, px(scale, 14)));
        }
        let name = text("", &["asb-usage-name"], 0.0);
        name.set_ellipsize(pango::EllipsizeMode::End);
        // The machine state breaks only between its facts and never cuts the seen time.
        let state = plan.machine.is_some().then(FactsLabel::new);
        if let Some(state) = &state {
            state.add_css_class("asb-usage-sub");
        }
        let bar = UsageBar::new(10, Some(&look.palette.track), -1, 0.0);
        let value = text("", &["asb-usage-value"], 1.0);
        let share = text("", &["asb-usage-small", "asb-dim", "asb-mono"], 1.0);
        let widgets = UsageRowWidgets {
            slot: slot.upcast(),
            name: name.clone().upcast(),
            state: state.clone().map(Cast::upcast),
            bar: bar.clone().upcast(),
            value: value.clone().upcast(),
            share: share.clone().upcast(),
        };
        let children = [Some(&widgets.slot), Some(&widgets.name), widgets.state.as_ref(), Some(&widgets.bar)];
        for child in children.into_iter().flatten().chain([&widgets.value, &widgets.share]) {
            root.append(child);
        }
        let layout = UsageRowLayout::new(&widgets, look.width.is_small(), scale);
        root.set_layout_manager(Some(layout.clone()));
        Self { id: plan.id.clone(), root, dot, name, state, bar, value, share, layout }
    }

    fn show(&self, plan: &RowPlan, value_width: i32, palette: &ActivityPalette) {
        // One value column for the three folds: as wide as the widest value, so each value follows its bar 16 px later.
        self.layout.set_value_width(value_width);
        self.root.queue_resize();
        self.name.set_label(c_text(&plan.name));
        if let (Some(machine), Some(state), Some(dot)) = (&plan.machine, &self.state, &self.dot) {
            state.set_label(&machine.state);
            state.set_tooltip_text(Some(&machine.state));
            self.root.update_property(&[gtk::accessible::Property::Description(&machine.description)]);
            for hue in 0..MACHINE_HUES.len() {
                dot.remove_css_class(&format!("asb-activity-hue-{hue}"));
            }
            dot.add_css_class(&format!("asb-activity-hue-{}", machine.dot.hue));
            set_css_class(dot, "asb-activity-hollow", machine.dot.is_offline);
        }
        self.bar.set_track(Some(&palette.track));
        self.bar.set_segments(plan.segments.iter().cloned(), plan.fraction);
        self.value.set_label(&plan.value);
        self.value.set_tooltip_text(plan.tooltip.as_deref().map(c_text));
        set_css_class(&self.value, "asb-mono", !plan.is_blank);
        set_css_class(&self.value, "asb-dim", plan.is_blank);
        self.share.set_label(&plan.share);
    }
}

impl Totals {
    fn new(page: &Page) -> Self {
        let basis = FactsLabel::new();
        basis.add_css_class("asb-usage-sub");
        let figures = FIGURES.map(|(title, tooltip)| {
            let figure = column(0);
            // The title breaks between its words when two figures do not fit a line of the smallest window (Large Text, a wide font).
            figure.append(&wrapped(text(title, &["asb-usage-small", "asb-dim"], 0.0)));
            let value = text("", &["asb-mono", "asb-usage-figure"], 0.0);
            figure.append(&value);
            page.figures.append(&figure);
            if let Some(child) = figure.parent() {
                child.set_focusable(false);
            }
            figure.set_tooltip_text(Some(tooltip));
            match title {
                "Cache savings" => figure.append(&wrapped(text("vs. uncached input price", &["asb-usage-sub"], 0.0))),
                // The cost basis, as in the ring center; it breaks only between its parts.
                "Cost" => figure.append(&basis),
                _ => (),
            }
            value
        });
        let blocks = ["Tokens by type", "Cost by type"].map(|title| {
            let block = column(0);
            let heading = text(title, &["asb-usage-small", "asb-dim"], 0.0);
            heading.set_margin_bottom(8);
            block.append(&heading);
            let bar = UsageBar::new(10, None, -1, 0.0);
            bar.set_margin_bottom(10);
            block.append(&bar);
            let lines = USAGE_PARTS.iter().zip(USAGE_PART_LABELS).map(|(part, label)| {
                let line = line(8);
                line.add_css_class("asb-usage-legend");
                let swatch = gtk::Box::builder().valign(gtk::Align::Center).build();
                swatch.add_css_class("asb-usage-swatch");
                swatch.add_css_class(&format!("asb-usage-type-{part}"));
                line.append(&swatch);
                // The part name breaks between its words when the line is short (Large Text in the smallest window), never cut.
                let name = wrapped(text(label, &[], 0.0));
                name.set_hexpand(true);
                line.append(&name);
                let value = text("", &["asb-mono"], 1.0);
                line.append(&value);
                let share = text("", &["asb-mono", "asb-dim"], 1.0);
                share.set_width_request(52);
                line.append(&share);
                block.append(&line);
                (line, value, share)
            });
            let block_lines = lines.collect();
            page.blocks.append(&block);
            Block { bar, lines: block_lines }
        });
        Self { figures, basis, blocks }
    }

    fn show(&self, plan: TotalsPlan, scale: f64) {
        for (label, text) in self.figures.iter().zip(&plan.figures) {
            label.set_label(text);
        }
        self.basis.set_label(&plan.basis);
        for (block, plan) in self.blocks.iter().zip(plan.blocks) {
            block.bar.set_segments(plan.segments, 1.0);
            for ((line, value, share), (value_text, share_text)) in block.lines.iter().zip(&plan.lines) {
                line.set_spacing(px(scale, 8));
                value.set_label(value_text);
                share.set_label(share_text);
            }
        }
    }
}

impl UsageWindow {
    pub fn new(start: ActivityStart) -> Rc<Self> {
        let base = ActivityWindow::new(USAGE_SPEC, start);
        let scale = base.text_scale();
        let window = Rc::new_cyclic(|this: &Weak<Self>| {
            // Before the shortcuts of the window
            Self::add_escape(&base);
            let toolbar = Toolbar::new(this, &base);
            let tables = Tables::new(this);
            let page = Page::new(this, &tables);
            let empty = EmptyPage::new(this, scale);
            base.data_page().append(&page.scroll);
            base.data_page().append(&empty.root);
            Self {
                this: this.clone(),
                base,
                toolbar,
                page,
                empty,
                tables,
                totals: OnceCell::new(),
                breakpoints: conditions(scale).map(adw::Breakpoint::new),
                palette_failed: Cell::new(false),
                metric: Cell::new(Metric::Cost),
                split: Cell::default(),
                machines_off: RefCell::default(),
                width: Cell::default(),
                fold_choices: Cell::default(),
                is_setting: Cell::default(),
                reply: RefCell::default(),
                view: RefCell::default(),
                chips: RefCell::default(),
                chip_key: RefCell::default(),
                key_apps: RefCell::default(),
                row_size: Cell::default(),
                chart_key: RefCell::default(),
                session_extra: Cell::default(),
                session_scope: RefCell::default(),
            }
        });
        window.connect();
        window
    }

    fn add_escape(base: &Rc<ActivityWindow>) {
        let weak = Rc::downgrade(base);
        let action = gtk::CallbackAction::new(move |_, _| {
            guard(false, || weak.upgrade().is_some_and(|base| base.escape_pressed())).into()
        });
        let shortcuts = gtk::ShortcutController::new();
        shortcuts.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string("Escape"), Some(action)));
        base.window().add_controller(shortcuts);
    }

    fn connect(&self) {
        let base = &self.base;
        let changed = self.call(|window| {
            window.state_controls();
            Ok(())
        });
        base.stack().connect_visible_child_name_notify(move |_| changed());
        // Ctrl+T switches Cost and Tokens, Ctrl+B By app and By machine, while their toggles are sensitive.
        let switch = self.call(|window| {
            window.set_metric(if window.metric.get() == Metric::Cost { Metric::Tokens } else { Metric::Cost })
        });
        let button = self.toolbar.metrics[0].downgrade();
        let is_sensitive = move || button.upgrade().is_some_and(|button| button.get_sensitive());
        base.add_window_shortcut("<Control>t", switch, Some(Box::new(is_sensitive)));
        let switch = self.call(|window| {
            window.set_split(if window.split.get() == Split::App { Split::Machine } else { Split::App })
        });
        let this = self.this.clone();
        let has_chart = move || {
            this.upgrade().is_some_and(|window| {
                let page = window.base.stack().visible_child_name();
                page.as_deref() == Some("data") && window.page.scroll.get_visible()
            })
        };
        base.add_window_shortcut("<Control>b", switch, Some(Box::new(has_chart)));

        self.layout_content();
        for breakpoint in &self.breakpoints {
            base.window().add_breakpoint(breakpoint.clone());
        }
        let changed = self.call(Self::breakpoint_changed);
        base.window().connect_current_breakpoint_notify(move |_| changed());
        let delegate: Weak<dyn ActivityWindowImpl> = self.this.clone();
        base.set_delegate(delegate);
        base.apply_current_palette();
    }

    fn call(&self, work: impl Fn(&Self) -> Result<(), BadReply> + 'static) -> impl Fn() + 'static {
        call(&self.this, work)
    }

    pub fn base(&self) -> &Rc<ActivityWindow> {
        &self.base
    }

    pub fn metric(&self) -> Metric {
        self.metric.get()
    }

    pub fn split(&self) -> Split {
        self.split.get()
    }

    pub fn width(&self) -> Width {
        self.width.get()
    }

    pub fn shown_view(&self) -> Option<Rc<ShownView>> {
        self.view.borrow().clone()
    }

    /// The machines of the filter and their checks, in the order of the reply
    pub fn chips(&self) -> Vec<(String, gtk::CheckButton)> {
        self.chips.borrow().iter().map(|chip| (chip.id.clone(), chip.button.clone())).collect()
    }

    /// While the error page or the empty page shows, the metric toggles and the machine filter are insensitive, so the page has one accent (its
    /// button).
    fn state_controls(&self) {
        let page = self.base.stack().visible_child_name();
        let is_empty = page.as_deref() == Some("data") && self.empty.root.get_visible();
        let is_on = !is_empty && page.as_deref() != Some("error");
        self.toolbar.metrics.iter().for_each(|button| button.set_sensitive(is_on));
        self.toolbar.filter.set_sensitive(is_on);
    }

    pub fn set_metric(&self, metric: Metric) -> Result<(), BadReply> {
        if metric == self.metric.replace(metric) {
            return Ok(());
        }
        self.toolbar.metrics[usize::from(metric == Metric::Tokens)].set_active(true);
        self.render_view()
    }

    pub fn set_split(&self, split: Split) -> Result<(), BadReply> {
        if split == self.split.replace(split) {
            return Ok(());
        }
        self.page.splits[usize::from(split == Split::Machine)].set_active(true);
        // Only the chart series change.
        let Some(data) = self.base.data() else { return Ok(()) };
        let shown = self.view.borrow().clone().ok_or_else(no_view)?;
        self.render_chart(&data, &shown)
    }

    fn show_all_machines(&self) -> Result<(), BadReply> {
        self.machines_off.take();
        self.render_view()
    }

    fn machines_on(&self, data: &Row) -> Result<BTreeSet<String>, BadReply> {
        Ok(machines_on(machine_ids(data)?, &self.machines_off.borrow()))
    }

    fn toggle_machine(&self, id: &str) -> Result<(), BadReply> {
        let data = self.base.data().ok_or_else(no_view)?;
        let on = usage_toggle(&self.machines_on(&data)?, id);
        self.machines_off.replace(machine_ids(&data)?.difference(&on).cloned().collect());
        self.render_view()
    }

    // Layout.
    fn breakpoint_name(&self) -> Width {
        let current = self.base.window().current_breakpoint();
        let is_current = |index: usize| current.as_ref() == Some(&self.breakpoints[index]);
        if is_current(1) {
            Width::Small
        } else if is_current(0) {
            Width::Narrow
        } else {
            Width::Wide
        }
    }

    fn breakpoint_changed(&self) -> Result<(), BadReply> {
        self.width.set(self.breakpoint_name());
        self.layout_content();
        self.render_view()
    }

    fn layout_content(&self) {
        let (page, width) = (&self.page, self.width.get());
        let layout = PageLayout::new(width, self.base.text_scale());
        page.content.set_margin_top(layout.margin_top);
        page.content.set_margin_bottom(layout.margin_bottom);
        page.content.set_margin_start(layout.margin_side);
        page.content.set_margin_end(layout.margin_side);
        // The small Models table has no Machines column: no machine key stands above it.
        self.tables.model_keys.set_visible(!width.is_small());
        set_css_class(&page.content, "asb-usage-small-layout", width.is_small());
        let is_narrow = width.is_narrow();
        let across = |is_stacked| if is_stacked { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal };
        let place = if is_narrow { gtk::Align::Center } else { gtk::Align::Start };
        page.overview.set_orientation(across(is_narrow));
        page.round_cell.set_size_request(layout.ring_column, -1);
        page.round_cell.set_valign(place);
        page.round.set_hexpand(is_narrow);
        if let Some(limit) = layout.ring_fill {
            page.round.set_halign(gtk::Align::Fill);
            page.round.set_fill(limit);
        } else {
            page.round.set_halign(gtk::Align::Start);
            page.round.set_size(UsageRound::SIZE);
        }
        let (least, largest) = layout.keys;
        page.round_keys_clamp.set_halign(place);
        page.round_keys_clamp.set_size_request(least, -1);
        page.round_keys_clamp.set_maximum_size(largest);
        page.round_keys_clamp.set_tightening_threshold(largest);
        self.is_setting.set(true);
        for (fold, is_open) in page.folds.iter().zip(open_folds(self.fold_choices.get(), width)) {
            fold.expander.set_expanded(is_open);
        }
        self.is_setting.set(false);
        page.figures.set_min_children_per_line(layout.least_figures_per_line);
        page.blocks.set_orientation(across(width.is_small()));
        page.blocks.set_spacing(layout.block_spacing);
    }

    // Data.
    fn usage_reply(&self, data: &Row) -> Result<Rc<UsageReply>, BadReply> {
        if let Some(reply) = &*self.reply.borrow() {
            return Ok(reply.clone());
        }
        let reply = Rc::new(UsageReply::read(data)?);
        self.reply.replace(Some(reply.clone()));
        Ok(reply)
    }

    fn render_chips(&self, data: &Row, on: &BTreeSet<String>) -> Result<(), BadReply> {
        let toolbar = &self.toolbar;
        let machines = reply_machines(data)?;
        let (total, count) = (machines.len(), on.len());
        let is_filtered = count < total;
        let shown = if is_filtered { format!("Machines: {count} of {total} shown") } else { String::new() };
        toolbar.filter.set_visible(total >= 2);
        set_css_class(&toolbar.filter, "asb-usage-filtered", is_filtered);
        toolbar.filter.set_tooltip_text(Some(if is_filtered { &shown } else { "Machines" }));
        toolbar.filter.update_property(&[gtk::accessible::Property::Description(&shown)]);
        toolbar.filter_count.set_label(&format!("{count}/{total}"));
        toolbar.filter_count.set_visible(is_filtered);
        toolbar.show_all.set_visible(is_filtered);
        self.page.show_all.set_visible(is_filtered);
        let key = Some(ChipKey::new(self.base.text_scale(), &machines));
        if *self.chip_key.borrow() != key {
            self.chip_key.replace(key);
            remove_children(&toolbar.chips);
            self.chips.take();
            let mut checks = Vec::with_capacity(total);
            let built = machines.iter().enumerate().try_for_each(|(index, machine)| {
                checks.push(self.new_chip(index, machine)?);
                Ok(())
            });
            self.chips.replace(Rc::new(checks));
            built?;
        }
        let checks = self.chips.borrow().clone();
        for chip in checks.iter() {
            let is_on = on.contains(&chip.id);
            chip.is_ready.set(false);
            chip.button.set_active(is_on);
            chip.is_ready.set(true);
            let is_last = is_on && count == 1;
            chip.button.set_sensitive(!is_last);
            let tooltip = if is_last { "Keep one machine" } else { &chip.tooltip };
            chip.button.set_tooltip_text(Some(tooltip).filter(|text| !text.is_empty()));
        }
        Ok(())
    }

    /// A check per machine: checked means shown.
    fn new_chip(&self, index: usize, machine: &Row) -> Result<ChipCheck, BadReply> {
        let (plan, scale) = (chip(machine)?, self.base.text_scale());
        let tooltip = chip_tooltip(machine)?;
        let button = gtk::CheckButton::builder().valign(gtk::Align::Center).halign(gtk::Align::Fill).build();
        button.add_css_class("asb-usage-check");
        let inner = line(px(scale, 6));
        let dot = ActivityWindow::hue_dot(index, plan.offline.is_some());
        dot.set_size_request(px(scale, 7), px(scale, 7));
        inner.append(&dot);
        inner.append(&text(&plan.name, &["asb-usage-chip-name"], 0.0));
        if let Some(state) = plan.offline {
            inner.append(&text(state, &["asb-dim"], 0.0));
        }
        button.set_child(Some(&inner));
        set_accessible_label(&button, &plan.spoken);
        let (id, is_ready) = (plan.id.clone(), Rc::new(Cell::new(false)));
        let is_shown = is_ready.clone();
        let toggle = self.call(move |window| if is_shown.get() { window.toggle_machine(&id) } else { Ok(()) });
        button.connect_toggled(move |_| toggle());
        self.toolbar.chips.append(&button);
        Ok(ChipCheck { id: plan.id, button, tooltip, is_ready })
    }

    /// One key per app of the outer ring, in its order: the app dot and name.
    fn render_keys(&self, apps: Vec<&'static str>) {
        let scale = self.base.text_scale();
        let key = Some((apps, scale));
        if *self.key_apps.borrow() == key {
            return;
        }
        let keys = &self.page.round_keys;
        self.page.round_keys_layout.set_column(px(scale, 12));
        remove_children(keys);
        // The key names its band: a dim 11 px caption stands 8 px before the first entry, on its line; a screen reader gets it as the name of the
        // key.
        set_accessible_label(keys, "Apps");
        for (index, app) in key.iter().flat_map(|(apps, _)| apps).enumerate() {
            let entry = line(px(scale, 6));
            let dot = gtk::Box::builder().valign(gtk::Align::Center).build();
            dot.set_size_request(px(scale, 8), px(scale, 8));
            dot.add_css_class("asb-usage-key-dot");
            dot.add_css_class(&app_class(app));
            entry.append(&dot);
            entry.append(&text(activity_app_label(app), &["asb-usage-key"], 0.0));
            if index > 0 {
                keys.append(&entry);
                continue;
            }
            let first = line(px(scale, 8));
            first.append(&silent_text("Apps", &["asb-usage-model-key"], 0.0));
            first.append(&entry);
            keys.append(&first);
        }
        keys.queue_resize();
        self.key_apps.replace(key);
    }

    fn render_view(&self) -> Result<(), BadReply> {
        let Some(data) = self.base.data() else { return Ok(()) };
        let on = self.machines_on(&data)?;
        self.render_chips(&data, &on)?;
        let (page, empty, is_empty) = (&self.page, &self.empty, !has_records(&data));
        page.scroll.set_visible(!is_empty);
        empty.root.set_visible(is_empty);
        self.state_controls();
        let period = self.base.period();
        empty.title.set_label(&empty_title(&period, self.base.periods()));
        empty.all_time.set_visible(period != "all");

        let (reply, metric) = (self.usage_reply(&data)?, self.metric.get());
        let view = usage_view(&reply, &on, metric)?;
        let palette = self.base.palette();
        let look = self.look(&palette);
        let is_scanning = !scan_plan(&data).text.is_empty();
        let ring = ring_plan(&view, &palette, is_scanning, reply_machines(&data)?.len(), on.len())?;
        page.round.set_arcs(ring.arcs, ring.total, ring.sub.into(), ring.note);
        page.round.set_tooltip_text(Some(c_text(&ring_tooltip(&view, prices_of(&data))?)));
        self.render_keys(ring.apps);
        self.render_rows(&overview_rows(&view, &palette)?, &look);
        set_title_note(&page.chart_title, &chart_title(&view.unit, metric)?, is_scanning, &palette);
        let buckets = data.get("buckets").and_then(|buckets| buckets.as_object()).map(Buckets::of_reply);
        let shown = Rc::new(ShownView { view, buckets: buckets.unwrap_or_default() });
        self.view.replace(Some(shown.clone()));
        self.render_chart(&data, &shown)?;
        let view = &shown.view;
        set_title_note(&page.totals_title, "Totals", is_scanning, &palette);
        self.totals.get_or_init(|| Totals::new(page)).show(totals_plan(view, &palette)?, look.scale);
        self.tables.render_models(view, &look)?;
        self.render_sessions(&data, &shown)
    }

    fn look<'a>(&self, palette: &'a ActivityPalette) -> Look<'a> {
        Look { palette, scale: self.base.text_scale(), width: self.width.get(), metric: self.metric.get() }
    }

    fn render_chart(&self, data: &Row, shown: &ShownView) -> Result<(), BadReply> {
        let (view, split) = (&shown.view, self.split.get());
        let key = ChartKey {
            period: self.base.period(),
            metric: self.metric.get(),
            split,
            machines_on: self.machines_on(data)?,
        };
        let is_moving = self.chart_key.borrow().as_ref().is_some_and(|known| *known != key);
        let series = chart_series(view, split, &self.base.palette());
        // The reply time gives the running part of the current bucket.
        let buckets = Buckets { now_ms: data.millis("nowMs"), ..shown.buckets.clone() };
        self.page.chart.set_data(series, chart_bars(view, split), buckets, key.metric, is_moving)?;
        self.chart_key.replace(Some(key));
        Ok(())
    }

    fn render_rows(&self, plans: &[Vec<RowPlan>; 3], look: &Look) {
        let size = Some((look.width, look.scale));
        if self.row_size.replace(size) != size {
            self.page.folds.iter().for_each(Fold::clear);
        }
        // The style of the label counts only inside the window.
        let measure = text("", &["asb-mono", "asb-usage-value"], 0.0);
        self.page.content.append(&measure);
        let widths = plans.iter().flatten().map(|row| measure.create_pango_layout(Some(&row.value)).pixel_size().0);
        let value_width = widths.max().unwrap_or_default();
        self.page.content.remove(&measure);
        for (fold, plans) in self.page.folds.iter().zip(plans) {
            fold.render(plans, value_width, look);
        }
    }

    fn sessions(&self, data: &Row, shown: &ShownView) -> Result<Option<SessionsSection>, BadReply> {
        let reply = self.usage_reply(data)?;
        usage_sessions(&reply, &shown.view, self.metric.get(), USAGE_SESSION_ROWS + self.session_extra.get())
    }

    fn render_sessions(&self, data: &Row, shown: &ShownView) -> Result<(), BadReply> {
        // The rows that the rest row button added stay over a live refresh, not over a new period, metric, or machine filter.
        let scope = Some((self.base.period(), self.metric.get(), self.machines_on(data)?));
        if *self.session_scope.borrow() != scope {
            self.session_scope.replace(scope);
            self.session_extra.set(0);
        }
        let palette = self.base.palette();
        self.tables.render_sessions(self.sessions(data, shown)?.as_ref(), &shown.view, &self.look(&palette))
    }

    /// The rest row button: the next sessions in rank order. The page keeps its scroll offset and the focus stays on the button; when the button goes
    /// away, the focus moves to the Tab stop before it.
    pub(super) fn more_sessions(&self, button: &gtk::Button) -> Result<(), BadReply> {
        let (has_focus, offset) = (button.has_focus(), self.page.scroll.vadjustment().value());
        // The rows count also for a click with no reply: they show with the next reply of the same period.
        self.session_extra.set(self.session_extra.get() + USAGE_SESSION_ROWS);
        let data = self.base.data().ok_or_else(no_reply)?;
        let shown = self.view.borrow().clone().ok_or_else(no_view)?;
        let section = self.sessions(&data, &shown)?;
        let has_more = section.is_some_and(|(_, other)| other.is_some_and(|other| other.next > 0));
        if has_focus
            && !has_more
            && let Some(stop) = tab_stop_before(self.base.window().upcast_ref(), button.upcast_ref())
        {
            stop.grab_focus();
        }
        self.render_sessions(&data, &shown)?;
        if has_focus && let Some(button) = self.tables.more_button() {
            button.grab_focus();
        }
        self.keep_offset(offset);
        Ok(())
    }

    /// Holds the page at the offset while the next frames lay out the new rows (a focus move would scroll to its widget).
    fn keep_offset(&self, offset: f64) {
        let adjustment = self.page.scroll.vadjustment();
        adjustment.set_value(offset);
        let handler = adjustment.connect_value_changed(move |changed| {
            if changed.value() != offset {
                changed.set_value(offset);
            }
        });
        let (frames, handler) = (Cell::new(0), Cell::new(Some(handler)));
        self.page.scroll.add_tick_callback(move |_, _| {
            frames.set(frames.get() + 1);
            if frames.get() < OFFSET_FRAMES {
                return glib::ControlFlow::Continue;
            }
            if let Some(handler) = handler.take() {
                adjustment.disconnect(handler);
            }
            glib::ControlFlow::Break
        });
    }
}

/// The nearest Tab stop before a widget, in widget order
fn tab_stop_before(root: &gtk::Widget, end: &gtk::Widget) -> Option<gtk::Widget> {
    fn visit(widget: &gtk::Widget, end: &gtk::Widget, last: &mut Option<gtk::Widget>) -> bool {
        if widget == end {
            return true;
        }
        if widget.is_focusable() && widget.can_focus() && widget.is_mapped() && widget.is_sensitive() {
            *last = Some(widget.clone());
        }
        let mut children = std::iter::successors(widget.first_child(), |child| child.next_sibling());
        children.any(|child| visit(&child, end, last))
    }
    let mut last = None;
    visit(root, end, &mut last);
    last
}

/// A section title, with ` (still reading)` after it during a scan in the dim color and the regular weight. The label (and so the accessible name)
/// keeps the whole text.
fn set_title_note(title: &gtk::Label, text: &str, is_scanning: bool, palette: &ActivityPalette) {
    let attributes = pango::AttrList::new();
    if is_scanning {
        let dim = rgba(&palette.dim);
        let channel = |value: f32| (f64::from(value) * f64::from(u16::MAX)).round() as u16;
        let mut weight = pango::AttrInt::new_weight(pango::Weight::Normal);
        let mut color = pango::AttrColor::new_foreground(channel(dim.red()), channel(dim.green()), channel(dim.blue()));
        let (start, end) = (text.len() as u32, (text.len() + SCAN_NOTE.len()) as u32);
        weight.set_start_index(start);
        weight.set_end_index(end);
        color.set_start_index(start);
        color.set_end_index(end);
        attributes.insert(weight);
        attributes.insert(color);
    }
    title.set_label(&format!("{text}{}", if is_scanning { SCAN_NOTE } else { "" }));
    title.set_attributes(Some(&attributes));
}

impl ActivityWindowImpl for UsageWindow {
    fn render(&self, data: &Rc<Row>, previous: Option<&Rc<Row>>) -> Result<(), BadReply> {
        self.reply.take();
        // A refresh comes after each dashboard event: the same numbers with a new reply time keep the shown view.
        if previous.is_some_and(|previous| is_same_but_time(data, previous)) {
            return self.time_changed();
        }
        let scan = scan_plan(data);
        let (label, bar, is_scanning) = (&self.toolbar.scan_label, &self.toolbar.scan_bar, !scan.text.is_empty());
        label.set_label(&scan.text);
        label.set_visible(is_scanning);
        bar.set_fraction(scan.fraction);
        bar.update_property(&[gtk::accessible::Property::Description(&scan.text)]);
        bar.set_visible(is_scanning);
        self.base.set_poll_seconds(if scan.is_busy { FAST_POLL_SECONDS } else { USAGE_SPEC.poll_seconds });
        self.render_view()
    }

    /// The running part of the current bucket follows the reply time.
    fn time_changed(&self) -> Result<(), BadReply> {
        self.page.chart.set_now(self.base.data().and_then(|data| data.millis("nowMs")))
    }

    fn palette_css(&self, palette: &ActivityPalette) -> String {
        palette_css(self.base.css_scope(), self.base.text_scale(), palette)
    }

    fn on_palette_changed(&self, palette: &Rc<ActivityPalette>, has_custom_colors: bool) {
        let (page, scale) = (&self.page, self.base.text_scale());
        // Drawn widgets keep their render nodes until they draw again, and their text follows the text scale.
        self.toolbar.filter_image.set_pixel_size(px(scale, 16));
        page.round.set_text_scale(scale);
        if page.chart.text_scale() != scale {
            page.chart.set_text_scale(scale);
        }
        self.base.size_status_pages();
        self.layout_content();
        page.round.set_palette(palette.clone());
        page.chart.set_palette(palette.clone(), has_custom_colors);
        for (breakpoint, condition) in self.breakpoints.iter().zip(conditions(scale)) {
            breakpoint.set_condition(Some(&condition));
        }
        // The kept Models rows take their share bar color only when they render.
        let result = self.render_view();
        self.palette_failed.set(result.is_err());
        if let Err(error) = result {
            print_error(error);
        }
    }

    fn escape_cursors(&self) -> Vec<Box<dyn EscapeCursor>> {
        vec![Box::new(self.page.chart.clone()), Box::new(self.page.round.clone())]
    }

    fn empty_icon(&self) -> Option<gtk::Image> {
        Some(self.empty.icon.clone())
    }

    fn on_period_changing(&self, _key: &str) {
        self.reply.take();
    }

    fn is_status_compact(&self) -> bool {
        self.breakpoint_name() == Width::Small
    }
}

impl EscapeCursor for UsageChart {
    fn has_hover(&self) -> bool {
        self.hover().is_some()
    }

    fn is_mapped(&self) -> bool {
        WidgetExt::is_mapped(self)
    }

    fn clear_hover(&self) {
        self.set_hover(None);
        self.trigger_tooltip_query();
    }
}

impl EscapeCursor for UsageRound {
    fn has_hover(&self) -> bool {
        self.hover().is_some()
    }

    fn is_mapped(&self) -> bool {
        WidgetExt::is_mapped(self)
    }

    fn clear_hover(&self) {
        self.set_hover(None);
        self.trigger_tooltip_query();
    }
}
