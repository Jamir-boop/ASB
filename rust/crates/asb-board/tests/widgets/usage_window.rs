//! The Usage window over time, ported from `UsageWindowCheck` of test/asb_native_test.py, and with a made-up engine.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::activity::window::{ActivityApp, ActivityStart, ActivityWindowImpl};
use asb_board::app::Activity;
use asb_board::logic::activity_text::{format_cost, format_tokens};
use asb_board::logic::row::Row;
use asb_board::logic::usage::number;
use asb_board::logic::usage::round::NavKey;
use asb_board::logic::usage::window::Split;
use asb_board::logic::usage::{Metric, UsageReply, UsageView, usage_view};
use asb_board::net::events::EventTimes;
use asb_board::usage::window::UsageWindow;
use gtk::{gio, glib};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::engine::Engine;
use crate::harness::{advance_clock, draw_frames, run_for, run_idle_work, settle, wait_until};
use crate::messages_scenes::{NOW_MS, NoBoard, map_of};
use crate::messages_window::{OpenBoard, Settings, labels, memory_kb, spoken, tree};
use crate::popovers::{activate, leave};
use crate::usage_window_scenes::make_reply;

pub const REPORT: &str = "/api/activity/usage";

/// As in 1.26.0, the value column is as wide as its values with the default digits of the font, and its labels have digits of one width. In a font
/// where the two differ (Cantarell), GTK warns that a value with many ones does not fit. In this font they are the same.
pub fn sample_settings() -> Settings {
    let settings = Settings::new();
    gtk::Settings::default().unwrap().set_gtk_font_name(Some("DejaVu Sans 10"));
    settings
}

/// The engine replies of the sample data
#[derive(Clone)]
pub struct Sample {
    pub data: Rc<RefCell<Value>>,
    routes: Rc<RefCell<Vec<String>>>,
}

impl Sample {
    pub fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity/usage-sample.json");
        let data = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        Self { data: Rc::new(RefCell::new(data)), routes: Rc::default() }
    }

    pub fn reply(&self, period: &str) -> Row {
        map_of(self.data.borrow()[period].clone())
    }

    pub fn read(&self, route: &str) -> Row {
        self.routes.borrow_mut().push(route.into());
        self.reply(route.split_once("?period=").unwrap().1)
    }

    fn view(&self, period: &str, machines: &[&str], metric: Metric) -> UsageView {
        let on = machines.iter().map(ToString::to_string).collect();
        usage_view(&UsageReply::read(&self.reply(period)).unwrap(), &on, metric).unwrap()
    }
}

const ALL: [&str; 3] = ["desk", "laptop", "studio"];

pub struct Shown {
    pub window: Rc<UsageWindow>,
    pub sample: Sample,
    _folder: TempDir,
    _settings: Settings,
}

impl std::ops::Deref for Shown {
    type Target = UsageWindow;
    fn deref(&self) -> &UsageWindow {
        &self.window
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.base().finish();
        self.base().window().destroy();
        run_idle_work();
    }
}

impl Shown {
    fn waiting(sample: Sample, app: Rc<dyn ActivityApp>) -> Self {
        let (settings, folder) = (sample_settings(), TempDir::new().unwrap());
        let mut start = ActivityStart::new(None, app, "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
        let reads = sample.clone();
        start.fetch = Some(Rc::new(move |route| Ok(reads.read(route))));
        let window = UsageWindow::new(start);
        window.base().window().present();
        settle(window.base().window());
        Self { window, sample, _folder: folder, _settings: settings }
    }

    /// The window with its 30 days
    fn with(sample: Sample) -> Self {
        let shown = Self::waiting(sample, Rc::new(NoBoard));
        shown.base().set_period("30d").unwrap();
        shown.rest();
        shown
    }

    pub fn new() -> Self {
        Self::with(Sample::new())
    }

    fn rest(&self) {
        settle(self.base().window());
        run_idle_work();
    }

    fn routes(&self) -> Vec<String> {
        self.sample.routes.borrow().clone()
    }

    fn period(&self) -> (String, u32) {
        (self.base().period(), self.base().period_menu().selected())
    }

    /// The value of each figure, by its title
    fn figure(&self, title: &str) -> String {
        let figures = children(&self.page.figures).into_iter().map(|figure| labels(&figure));
        figures.into_iter().find(|texts| texts[0] == title).unwrap().swap_remove(1)
    }

    pub fn machine_rows(&self) -> Vec<String> {
        children(&self.page.folds[0].rows).iter().map(|row| labels(row)[0].clone()).collect()
    }

    pub fn check(&self, id: &str) -> gtk::CheckButton {
        self.chips().into_iter().find(|(known, _)| known == id).unwrap().1
    }

    /// Runs the window shortcut with this trigger. `None` when nothing handled it.
    fn shortcut(&self, trigger: &str) -> bool {
        let window = self.base().window();
        let controllers = objects(&window.observe_controllers());
        let shortcuts: Vec<gtk::Shortcut> = controllers
            .iter()
            .filter_map(|controller| controller.downcast_ref::<gtk::ShortcutController>())
            .flat_map(objects)
            .map(|item| item.downcast::<gtk::Shortcut>().unwrap())
            .filter(|shortcut| shortcut.trigger().unwrap().to_str() == trigger)
            .collect();
        assert_eq!(shortcuts.len(), 1, "{trigger}");
        shortcuts[0].action().unwrap().activate(gtk::ShortcutActionFlags::EXCLUSIVE, window, None)
    }
}

fn objects(list: &impl IsA<gio::ListModel>) -> Vec<glib::Object> {
    (0..list.n_items()).filter_map(|index| list.item(index)).collect()
}

fn children(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    std::iter::successors(widget.first_child(), |child| child.next_sibling()).collect()
}

pub fn a_new_usage_window_reads_all_time_first() {
    let window = Shown::waiting(Sample::new(), Rc::new(OpenBoard));
    window.base().refresh();
    window.rest();
    assert_eq!(window.routes(), ["/api/activity/usage?period=all"]);
    assert_eq!(window.period(), ("all".into(), 4));
    window.base().set_period("7d").unwrap();
    window.base().close_to_hidden();
    window.base().window().present();
    window.base().refresh();
    window.rest();
    assert_eq!(window.period(), ("7d".into(), 1));
}

pub fn the_usage_toolbar_has_its_controls() {
    let window = Shown::new();
    let (base, toolbar) = (window.base(), &window.toolbar);
    assert_eq!((base.window().title().as_deref(), base.kind()), (Some("Usage"), "usage"));
    assert_eq!(window.routes(), ["/api/activity/usage?period=30d"]);
    let menu = base.period_menu();
    let model = menu.model().and_downcast::<gtk::StringList>().unwrap();
    let periods: Vec<_> = (0..model.n_items()).map(|index| model.string(index).unwrap()).collect();
    assert_eq!(periods, ["24 hours", "7 days", "30 days", "90 days", "All time"]);
    assert_eq!(menu.selected(), 2);
    let metrics = toolbar.metrics.each_ref().map(|button| (button.label().unwrap().to_string(), button.is_active()));
    assert_eq!(metrics, [("Cost".into(), true), ("Tokens".into(), false)]);
    assert_eq!(toolbar.chips.orientation(), gtk::Orientation::Vertical);
    assert_eq!(spoken(&toolbar.filter).as_deref(), Some("Machine filter"));
    let chips = window.chips();
    assert_eq!(chips.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ALL);
    // The tests run in New York time, and the baseline test in UTC.
    let wanted = [
        (vec!["Desk"], "Local", "Desk, Local"),
        (vec!["Laptop"], "Connected", "Laptop, Connected"),
        (vec!["Studio", "Offline"], "Last report Oct 25, 10:30", "Studio, Offline"),
    ];
    for ((_, chip), (texts, tooltip, name)) in chips.iter().zip(wanted) {
        assert_eq!(chip.halign(), gtk::Align::Fill);
        assert!(chip.is_active() && chip.get_sensitive());
        assert_eq!(labels(chip), texts);
        assert_eq!(chip.tooltip_text().as_deref(), Some(tooltip));
        assert_eq!(spoken(chip).as_deref(), Some(name));
    }
    let tooltip = "Prices: LiteLLM, Oct 26\n1 unpriced model: 144.2M tokens not in the cost.\nmimo-v2.6-pro";
    assert_eq!(window.page.round.tooltip_text().as_deref(), Some(tooltip));
    assert!(!labels(base.toolbar()).iter().any(|text| text.starts_with("Prices:")));
    assert!(!toolbar.scan_label.get_visible());
}

/// The window half of `test_chart_period_and_metric`
pub fn the_chart_follows_the_period_and_the_metric() {
    let window = Shown::new();
    let (page, chart) = (&window.page, &window.page.chart);
    let shown = || (chart.bar_count(), page.chart_title.label().to_string());
    assert_eq!(shown(), (30, "Daily cost".into()));
    assert_eq!(f64::from(chart.height()), chart.chart_height());
    assert_eq!(chart.axis(), ["$50", "$100", "$150"]);
    assert_eq!(chart.series_keys(), ["codex", "claude", "opencode"]);
    let total = window.sample.view("30d", &ALL, Metric::Cost).total.float();
    assert!((number::sum(chart.sums()).float() - total).abs() < 0.01);
    page.splits[1].set_active(true);
    assert_eq!(chart.series_keys(), ALL);
    assert_eq!(chart.progress(), 0.0);
    run_for(400);
    assert_eq!(chart.progress(), 1.0);
    window.base().set_period("24h").unwrap();
    assert_eq!(window.routes().last().unwrap(), "/api/activity/usage?period=24h");
    assert_eq!(shown(), (24, "Hourly cost".into()));
    window.toolbar.metrics[1].set_active(true);
    assert_eq!(window.routes().len(), 2);
    assert_eq!(shown().1, "Hourly tokens");
    assert_eq!(page.round.center(), ("99.4M".into(), "processed tokens".into()));
    assert_eq!(page.round.note_text(), "");
    assert_eq!(chart.axis(), ["2.5M", "5M", "7.5M", "10M"]);
    window.base().set_period("90d").unwrap();
    assert_eq!(shown(), (90, "Daily tokens".into()));
    assert!(page.round.center().0.ends_with(['M', 'B']));
}

/// The window half of `test_a_chip_changes_every_number_and_the_last_stays_on`
pub fn a_machine_check_changes_every_number_and_the_last_stays_on() {
    let window = Shown::new();
    assert_eq!(window.figure("Processed tokens"), "3.33B");
    let [desk, laptop, studio] = ALL.map(|id| window.check(id));
    studio.set_active(false);
    let view = window.sample.view("30d", &["desk", "laptop"], Metric::Cost);
    assert_eq!(window.routes().len(), 1);
    assert_eq!(window.page.round.center().0, "$2,096.01");
    assert_eq!(window.page.round.center().0, format_cost(Some(view.total.float())));
    assert_eq!(window.machine_rows(), ["Desk", "Laptop"]);
    assert_eq!(window.figure("Processed tokens"), format_tokens(view.tokens.float()).unwrap());
    assert_ne!(window.figure("Processed tokens"), "3.33B");
    assert!(!studio.is_active() && [&desk, &laptop, &studio].iter().all(|check| check.get_sensitive()));
    laptop.set_active(false);
    assert_eq!(window.machine_rows(), ["Desk"]);
    assert!(!desk.get_sensitive());
    assert_eq!(desk.tooltip_text().as_deref(), Some("Keep one machine"));
    assert_eq!(studio.tooltip_text().as_deref(), Some("Last report Oct 25, 10:30"));
    // A refresh keeps the filter.
    window.base().refresh();
    assert_eq!(window.machine_rows(), ["Desk"]);
    studio.set_active(true);
    assert!(desk.get_sensitive() && studio.is_active());
    assert_eq!(desk.tooltip_text().as_deref(), Some("Local"));
}

/// `test_R1_one_escape_closes_the_usage_window_after_a_reopen`: a hidden window gets no key release, so one Escape press closes it again after the next
/// open.
pub fn one_escape_closes_the_usage_window_after_a_reopen() {
    let window = Shown::waiting(Sample::new(), Rc::new(OpenBoard));
    window.base().set_period("30d").unwrap();
    window.rest();
    for _ in 0..2 {
        // The pointer of the hidden display can rest on a chart: no cursor, so Escape has only the window to close.
        window.escape_cursors().iter().for_each(|cursor| cursor.clear_hover());
        assert!(window.base().window().get_visible());
        window.base().escape_pressed();
        run_idle_work();
        assert!(!window.base().window().get_visible());
        window.base().window().present();
        window.rest();
    }
    // An arc and a bucket at the cursor take one Escape each, the chart first.
    window.page.round.set_hover(Some(0));
    window.page.chart.set_hover(Some(3));
    for left in [Some(0), None] {
        window.base().escape_pressed();
        assert_eq!((window.page.chart.hover(), window.page.round.hover()), (None, left));
    }
    assert!(window.base().window().get_visible());
}

/// The window half of `test_a_split_switch_changes_only_the_chart`
pub fn a_split_switch_keeps_the_other_widgets() {
    let window = Shown::new();
    let (page, tables) = (&window.page, &window.tables);
    let widgets = || {
        let rows = page.folds.iter().flat_map(|fold| children(&fold.rows));
        let rest =
            children(&page.figures).into_iter().chain(children(&tables.models)).chain(children(&tables.sessions));
        rows.chain(rest).chain(children(&page.round_keys)).collect::<Vec<_>>()
    };
    let before = widgets();
    page.splits[1].set_active(true);
    assert_eq!(page.chart.series_keys(), ALL);
    assert_eq!(widgets(), before);
    page.splits[0].set_active(true);
    assert_eq!(page.chart.series_keys(), ["codex", "claude", "opencode"]);
    assert_eq!(widgets(), before);
}

pub fn an_empty_usage_period_shows_the_way_to_all_time() {
    let sample = Sample::new();
    for (_, reply) in sample.data.borrow_mut().as_object_mut().unwrap() {
        reply["records"] = json!([]);
    }
    let window = Shown::with(sample);
    let empty = &window.empty;
    assert!(empty.root.get_visible() && !window.page.scroll.get_visible());
    // The page has one accent, its button.
    assert!(!window.toolbar.metrics[0].get_sensitive() && !window.toolbar.filter.get_sensitive());
    let hint =
        "Usage shows here after Codex, Claude Code, OpenCode, or another agent app runs on one of your machines.";
    assert_eq!(labels(&empty.root), ["No usage in the last 30 days", hint, "Show all time"]);
    assert_eq!((empty.root.halign(), empty.root.valign()), (gtk::Align::Center, gtk::Align::Center));
    assert!(empty.title.has_css_class("asb-error-title"));
    let line = empty.title.next_sibling().and_then(|clamp| clamp.first_child()).unwrap();
    assert!(line.has_css_class("asb-dim") && line.has_css_class("asb-error-text"));
    let icon = empty.icon.gicon().and_downcast::<gio::FileIcon>().unwrap().file().basename().unwrap();
    assert_eq!((icon.to_str(), empty.icon.pixel_size()), (Some("asb-usage-symbolic.svg"), 128));
    assert!(empty.icon.has_css_class("asb-dim"));
    assert!(empty.all_time.has_css_class("suggested-action") && empty.all_time.has_css_class("pill"));
    assert_eq!(window.chips().len(), 3);
    window.base().set_period("24h").unwrap();
    assert_eq!(empty.title.label(), "No usage in the last 24 hours");
    empty.all_time.emit_clicked();
    assert_eq!(window.period(), ("all".into(), 4));
    assert_eq!(window.routes().last().unwrap(), "/api/activity/usage?period=all");
    assert_eq!(empty.title.label(), "No usage yet");
    assert!(!empty.all_time.get_visible());
}

pub fn the_shortcuts_of_the_usage_window_and_its_period_rows() {
    let window = Shown::new();
    assert!(window.shortcut("<Control>2"));
    assert_eq!(window.period(), ("7d".into(), 1));
    window.shortcut("<Control>5");
    assert_eq!(window.period(), ("all".into(), 4));
    window.shortcut("<Control>1");
    assert_eq!(window.period(), ("24h".into(), 0));
    let state = || {
        let is_active = |button: &gtk::ToggleButton| button.is_active();
        (window.metric(), window.split(), is_active(&window.toolbar.metrics[1]), is_active(&window.page.splits[1]))
    };
    for (trigger, wanted) in [
        ("<Control>t", (Metric::Tokens, Split::App, true, false)),
        ("<Control>t", (Metric::Cost, Split::App, false, false)),
        ("<Control>b", (Metric::Cost, Split::Machine, false, true)),
        ("<Control>b", (Metric::Cost, Split::App, false, false)),
    ] {
        assert!(window.shortcut(trigger));
        assert_eq!(state(), wanted, "{trigger}");
    }
    let buttons = window.toolbar.metrics.iter().chain(&window.page.splits);
    let tooltips: Vec<_> = buttons.map(|button| button.tooltip_text().unwrap()).collect();
    let wanted = ["Show cost (Ctrl+T)", "Show tokens (Ctrl+T)", "Split by app (Ctrl+B)", "Split by machine (Ctrl+B)"];
    assert_eq!(tooltips, wanted);
    // Nothing happens while a text entry has the focus.
    let entry = gtk::Entry::new();
    window.base().data_page().append(&entry);
    entry.grab_focus();
    run_idle_work();
    for trigger in ["<Control>3", "<Control>t", "<Control>b"] {
        assert!(!window.shortcut(trigger), "{trigger}");
    }
    assert_eq!((window.period().0, state().0, state().1), ("24h".into(), Metric::Cost, Split::App));
    window.base().data_page().remove(&entry);
}

/// The Usage half of `test_every_dropdown_and_profile_combo_has_no_grab`, and the filter
pub fn the_usage_menus_have_no_grab() {
    let window = Shown::new();
    let widgets = tree(window.base().window().upcast_ref());
    assert_eq!(widgets.iter().filter(|widget| widget.is::<gtk::DropDown>()).count(), 1);
    let popovers: Vec<_> = widgets.iter().filter_map(|widget| widget.downcast_ref::<gtk::Popover>()).collect();
    assert_eq!(popovers.len(), 2);
    assert!(popovers.iter().all(|popover| !popover.is_autohide()));
}

/// `test_machine_filter_no_grab_escape_focus_inactive_unmap_and_close`: the Escape is in `real_input`
pub fn the_machine_filter_closes_with_the_focus_and_with_its_window() {
    let shown = Shown::waiting(Sample::new(), Rc::new(OpenBoard));
    shown.base().set_period("30d").unwrap();
    let (window, filter) = (shown.base().window(), &shown.toolbar.filter);
    let (popover, outside) = (filter.popover().unwrap(), &shown.toolbar.metrics[1]);
    let focus = || gtk::prelude::GtkWindowExt::focus(window).unwrap();
    let open = || {
        window.present();
        activate(window.upcast_ref());
        filter.popup();
        shown.rest();
        assert!(popover.is_mapped() && !popover.is_autohide());
        assert!(focus().is_ancestor(&popover));
    };
    open();
    outside.grab_focus();
    wait_until(|| !popover.get_visible());
    assert_eq!(focus(), *outside.upcast_ref::<gtk::Widget>());
    open();
    let other = leave(window.upcast_ref());
    assert!(!popover.get_visible());
    other.destroy();
    open();
    window.set_visible(false);
    wait_until(|| !popover.get_visible());
    open();
    window.close();
    wait_until(|| !popover.get_visible());
}

/// A reply that 1.26.0 cannot show ends the redraw for a new palette, and the callback of the board with it.
pub fn a_palette_change_fails_for_a_reply_with_a_bad_amount() {
    let window = Shown::new();
    let is_failed = || {
        window.base().set_palette(None);
        window.window.palette_failed()
    };
    assert!(!is_failed());
    window.sample.data.borrow_mut()["30d"]["records"][0]["tokens"]["output"] = Value::Null;
    window.base().refresh();
    // The numbers stay as they were.
    assert_eq!(window.figure("Processed tokens"), "3.33B");
    assert!(is_failed());
    window.base().set_period("7d").unwrap();
    assert!(!is_failed());
}

/// While a render takes away the widget with the focus or the cursor, the handlers of the focus change nothing. GTK prints no warning.
pub fn a_refresh_that_removes_the_focused_widget_is_quiet() {
    let window = Shown::new();
    let (page, sample) = (&window.page, &window.sample);
    let change = |change: fn(&mut Value)| {
        change(&mut sample.data.borrow_mut()["30d"]);
        window.base().refresh();
        window.rest();
    };
    // The Sessions table is built again.
    let more = window.tables.more_button().unwrap();
    assert!(more.grab_focus());
    change(|reply| reply["sessions"]["rows"][0]["title"] = json!("Another title"));
    assert!(more.root().is_none() && window.tables.more_button().is_some_and(|button| button != more));
    // A machine goes away while its check in the open filter has the focus.
    window.toolbar.filter.popup();
    window.rest();
    let check = window.check("studio");
    assert!(check.grab_focus());
    change(|reply| drop(reply["machines"].as_array_mut().unwrap().pop()));
    assert!(check.root().is_none());
    assert_eq!(window.chips().len(), 2);
    window.toolbar.filter.popdown();
    // The page with the ring and the chart goes away at the keyboard cursor.
    for is_ring in [true, false] {
        let records = sample.reply("30d")["records"].clone();
        let widget: &gtk::Widget = if is_ring { page.round.upcast_ref() } else { page.chart.upcast_ref() };
        assert!(widget.grab_focus());
        let is_used = if is_ring { page.round.key_press(NavKey::Right) } else { page.chart.key_press(NavKey::Right) };
        assert!(is_used && page.round.hover().or(page.chart.hover()).is_some());
        change(|reply| reply["records"] = json!([]));
        assert!(!widget.is_mapped() && !widget.has_focus());
        sample.data.borrow_mut()["30d"]["records"] = records;
        window.base().refresh();
        window.rest();
        assert_eq!((page.round.hover(), page.chart.hover()), (None, None));
    }
}

/// The page holds its place in each frame after more sessions, and then it scrolls again.
pub fn more_sessions_keep_the_place_of_the_page() {
    let window = Shown::new();
    let adjustment = window.page.scroll.vadjustment();
    adjustment.set_value(adjustment.upper());
    window.rest();
    let offset = adjustment.value();
    assert!(offset > 0.0);
    let count = || children(&window.tables.sessions).len();
    let (rows, button) = (count(), window.tables.more_button().unwrap());
    assert!(button.grab_focus());
    window.rest();
    assert_eq!(adjustment.value(), offset);
    let offsets = Rc::new(RefCell::new(BTreeSet::new()));
    let (seen, shown) = (offsets.clone(), adjustment.clone());
    let clock = window.base().window().frame_clock().unwrap();
    let handler = clock.connect_after_paint(move |_| {
        seen.borrow_mut().insert(shown.value().to_string());
    });
    button.emit_clicked();
    let next = window.tables.more_button().unwrap();
    assert!(next.has_focus() && next != button && count() > rows);
    draw_frames(window.base().window(), 8);
    clock.disconnect(handler);
    assert_eq!(offsets.take(), BTreeSet::from([offset.to_string()]));
    adjustment.set_value(0.0);
    assert_eq!(adjustment.value(), 0.0);
    // At the last sessions, the focus goes to the Tab stop before the button.
    for _ in 0..200 {
        let Some(button) = window.tables.more_button() else { break };
        assert!(button.grab_focus());
        button.emit_clicked();
    }
    let focus = gtk::prelude::GtkWindowExt::focus(window.base().window()).unwrap();
    assert!(focus == window.page.chart, "{focus:?}");
}

// The window with a made-up engine.

struct Live {
    window: Rc<UsageWindow>,
    engine: Engine,
    sample: Sample,
    _folder: TempDir,
    _settings: Settings,
}

impl Live {
    fn new(change: impl FnOnce(&mut Row)) -> Self {
        let (settings, folder, engine) = (sample_settings(), TempDir::new().unwrap(), Engine::new());
        let sample = Sample::new();
        let mut reply = sample.reply("30d");
        change(&mut reply);
        engine.say_with(REPORT, 200, &Value::Object(reply), Some("\"first\""));
        let mut start =
            ActivityStart::new(None, Rc::new(OpenBoard), engine.base.clone(), folder.path().join("theme.json"));
        start.event_times = EventTimes { reply: Duration::from_secs(100), retry: Duration::from_secs(100) };
        let window = UsageWindow::new(start);
        window.base().window().present();
        wait_until(|| engine.count(REPORT) == 1 && window.base().stack().visible_child_name().unwrap() != "loading");
        settle(window.base().window());
        Self { window, engine, sample, _folder: folder, _settings: settings }
    }

    fn count(&self) -> usize {
        self.engine.count(REPORT)
    }

    fn page(&self) -> String {
        self.window.base().stack().visible_child_name().unwrap().into()
    }

    fn total(&self) -> String {
        self.window.page.round.center().0
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.engine.hold(false);
        self.window.base().finish();
        self.window.base().window().destroy();
        run_idle_work();
    }
}

pub fn the_usage_window_reads_the_engine_and_keeps_its_page_for_a_304() {
    let live = Live::new(|_| ());
    let base = live.window.base();
    assert_eq!(live.engine.routes().iter().filter(|route| route.contains(REPORT)).count(), 1);
    let rows = || children(&live.window.page.folds[0].rows);
    let (before, total) = (rows(), live.total());
    base.refresh();
    wait_until(|| live.count() == 2);
    run_for(100);
    assert!(live.engine.requests().iter().any(|line| line.contains("if-none-match=\"first\"")));
    assert_eq!((rows(), live.total(), live.page()), (before.clone(), total.clone(), "data".into()));
    // An error keeps the numbers, and the next reply counts again.
    live.engine.say_with(REPORT, 500, &json!({"error": "Example fault."}), None);
    base.refresh();
    wait_until(|| live.count() == 3);
    run_for(100);
    assert_eq!((live.page(), live.total()), ("data".into(), total.clone()));
    // A period with no reply yet shows the error.
    base.set_period("7d").unwrap();
    wait_until(|| live.page() == "error");
    assert!(!live.window.toolbar.metrics[0].get_sensitive());
    live.engine.say(REPORT, &Value::Object(live.sample.reply("7d")));
    base.refresh();
    wait_until(|| live.page() == "data");
    assert!(live.window.toolbar.metrics[0].get_sensitive());
    assert_ne!(live.total(), total);
}

pub fn a_new_period_during_a_read_drops_the_old_reply() {
    let live = Live::new(|_| ());
    let base = live.window.base();
    live.engine.hold(true);
    base.refresh();
    wait_until(|| live.count() == 2);
    base.set_period("7d").unwrap();
    // The split and the metric change with no reply.
    live.window.page.splits[1].set_active(true);
    live.window.toolbar.metrics[1].set_active(true);
    assert_eq!((live.count(), live.page()), (2, "loading".into()));
    live.engine.hold(false);
    wait_until(|| live.page() == "data");
    assert_eq!(live.count(), 3);
    assert!(live.engine.routes().last().unwrap().ends_with("period=7d"));
    assert_eq!(live.window.page.chart.series_keys(), ALL);
    assert_eq!(live.window.page.round.center().1, "processed tokens");
}

pub fn a_scan_or_a_price_load_reads_every_2_seconds() {
    for is_scan in [true, false] {
        let live = Live::new(|reply| {
            if is_scan {
                reply["scan"] = json!({"complete": false, "files": 200, "scannedFiles": 50});
            } else {
                reply["prices"]["status"] = json!("loading");
            }
        });
        let toolbar = &live.window.toolbar;
        assert_eq!((toolbar.scan_label.get_visible(), toolbar.scan_bar.get_visible()), (is_scan, is_scan));
        if is_scan {
            assert_eq!(toolbar.scan_label.label(), "Reading usage: 50 of 200 files");
            assert_eq!(toolbar.scan_bar.fraction(), 0.25);
        }
        let count = live.count();
        // The slow timer of 15 s is gone.
        advance_clock(Duration::from_millis(3000));
        wait_until(|| live.count() == count + 1);
        run_for(100);
        live.engine.say_with(REPORT, 200, &Value::Object(live.sample.reply("30d")), Some("\"second\""));
        advance_clock(Duration::from_millis(3000));
        wait_until(|| live.count() == count + 2 && !toolbar.scan_bar.get_visible());
        run_for(100);
        advance_clock(Duration::from_millis(5000));
        run_for(200);
        assert_eq!(live.count(), count + 2);
        advance_clock(Duration::from_millis(12_000));
        wait_until(|| live.count() == count + 3);
    }
}

pub fn a_hidden_usage_window_reads_again_at_its_next_show() {
    let live = Live::new(|_| ());
    let base = live.window.base();
    wait_until(|| live.engine.open_streams() == 1);
    live.window.chips()[2].1.set_active(false);
    let total = live.total();
    base.window().close();
    assert!(!base.window().get_visible() && !base.is_closed());
    assert!(!base.has_events() && !base.has_poll_timer());
    base.window().present();
    wait_until(|| live.count() == 2);
    run_for(100);
    // The filter stays.
    assert_eq!(live.total(), total);
    assert!(base.has_events() && base.has_poll_timer());
    // Another engine
    let other = Engine::new();
    other.say(REPORT, &Value::Object(live.sample.reply("7d")));
    base.reconnect(&other.base);
    wait_until(|| other.count(REPORT) == 1 && live.total() != total);
    assert_eq!(live.count(), 2);
}

// The end of a window during its work

fn assert_ends(prepare: impl FnOnce(&Live)) {
    let live = Live::new(|_| ());
    prepare(&live);
    let (window, widget) = (Rc::downgrade(&live.window), live.window.base().window().downgrade());
    let (page, tables) = (&live.window.page, &live.window.tables);
    let parts: [glib::WeakRef<gtk::Widget>; 5] = [
        page.round.upcast_ref::<gtk::Widget>().downgrade(),
        page.chart.upcast_ref::<gtk::Widget>().downgrade(),
        page.scroll.upcast_ref::<gtk::Widget>().downgrade(),
        tables.sessions.upcast_ref::<gtk::Widget>().downgrade(),
        live.window.toolbar.filter.upcast_ref::<gtk::Widget>().downgrade(),
    ];
    drop(live);
    wait_until(|| window.upgrade().is_none() && widget.upgrade().is_none());
    wait_until(|| parts.iter().all(|part| part.upgrade().is_none()));
}

pub fn a_closed_usage_window_goes_during_its_work() {
    assert_ends(|_| ());
    assert_ends(|live| {
        live.engine.hold(true);
        live.window.base().refresh();
        wait_until(|| live.count() == 2);
    });
    // The growth of the chart and the raise of an arc
    assert_ends(|live| {
        live.window.page.splits[1].set_active(true);
        live.window.page.round.set_hover(Some(0));
        assert_eq!(live.window.page.chart.progress(), 0.0);
    });
    // The page holds its place after more sessions.
    assert_ends(|live| {
        let button = live.window.tables.more_button().unwrap();
        button.grab_focus();
        button.emit_clicked();
    });
    assert_ends(|live| {
        live.window.toolbar.filter.popup();
        settle(live.window.base().window());
        assert!(live.window.toolbar.filter.popover().unwrap().is_mapped());
    });
}

pub fn fifty_opens_and_closes_of_the_usage_window_keep_no_memory() {
    let (_settings, folder) = (sample_settings(), TempDir::new().unwrap());
    let sample = Sample::new();
    let round = || {
        let mut start =
            ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
        let reads = sample.clone();
        start.fetch = Some(Rc::new(move |route| Ok(reads.read(route))));
        let window = UsageWindow::new(start);
        window.base().window().present();
        window.base().refresh();
        settle(window.base().window());
        window.base().window().close();
        let (weak, widget) = (Rc::downgrade(&window), window.base().window().downgrade());
        drop(window);
        wait_until(|| weak.upgrade().is_none() && widget.upgrade().is_none());
        sample.routes.take();
    };
    (0..15).for_each(|_| round());
    let before = memory_kb();
    (0..50).for_each(|_| round());
    let growth = memory_kb().saturating_sub(before);
    println!("50 opens and closes: {growth} KB more");
    assert!(growth < 6000, "{growth} KB");
}

/// The numbers of 1.26.0 come from `make-board-usage-window.py speed`.
pub fn a_reply_with_60_models_and_200_sessions_shows_at_once() {
    let (_settings, folder) = (sample_settings(), TempDir::new().unwrap());
    let midnight = NOW_MS - (11 * 60 + 30) * 60_000;
    let machines: Vec<_> = (0..4)
        .map(|index| {
            json!({
                "machineId": format!("{:016x}", index + 1), "name": format!("Machine {index}"), "state": "online",
                "lastReportAtMs": NOW_MS,
            })
        })
        .collect();
    let starts: Vec<_> = (0..30).map(|index| midnight - (29 - index) * 86_400_000).collect();
    let reply = |records: u32| {
        let reply = json!({
            "seed": 77, "machines": machines, "unit": "day", "startsMs": starts, "firstMs": null, "nowMs": NOW_MS, "models": 60,
            "records": records, "sessions": 200, "apps": 1, "size": 8, "priced": 90, "moreSessions": 0, "hasUntied": false,
            "hasBadRecord": false, "scan": null, "prices": null,
        });
        make_reply(&reply, "all", 0)
    };
    let shown = Rc::new(RefCell::new(reply(2000)));
    let mut start =
        ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
    let read = shown.clone();
    start.fetch = Some(Rc::new(move |_| Ok(read.borrow().clone())));
    let window = UsageWindow::new(start);
    let widget = window.base().window();
    widget.present();
    settle(widget);
    for (name, records) in [("first render", 2000), ("refresh", 2001), ("same numbers", 2001)] {
        shown.replace(reply(records));
        let begin = Instant::now();
        window.base().refresh();
        let rendered = begin.elapsed();
        let is_drawn = Rc::new(Cell::new(false));
        let drawn = is_drawn.clone();
        widget.queue_draw();
        let clock = widget.frame_clock().unwrap();
        let handler = clock.connect_after_paint(move |_| drawn.set(true));
        wait_until(|| is_drawn.get());
        println!("{name}: {rendered:?}, painted {:?}", begin.elapsed());
        clock.disconnect(handler);
        settle(widget);
    }
    assert_eq!(window.shown_view().unwrap().view.models.len(), 60);
    window.base().finish();
    widget.destroy();
    run_idle_work();
}

/// `Escape` through the shortcut of the window, and not through a method
pub fn the_escape_shortcut_closes_the_usage_window() {
    let window = Shown::new();
    window.escape_cursors().iter().for_each(|cursor| cursor.clear_hover());
    assert!(window.shortcut("Escape"));
    assert!(window.base().is_closed());
}
