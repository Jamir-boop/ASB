//! The Usage window without widgets: its CSS, its three layouts, and what a render shows over the tables.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

use serde_json::Value;

use super::chart::ChartSeries;
use super::number::{Number, sum};
use super::parts::BarSegment;
use super::round::{RING_SIZE, RingArc};
use super::{
    MachineUsage, Metric, USAGE_PARTS, UsageView, row_apps, usage_app_value, usage_cost_basis, usage_machine_value,
    usage_prices_text, usage_ring_note, usage_round_arcs, usage_scan_text, usage_token_ramp, usage_unpriced_note,
};
use crate::logic::activity_css::guarded_machine_hue;
use crate::logic::activity_text::{
    ACTIVITY_APP_COLORS, ACTIVITY_APPS, ActivityPalette, Buckets, MACHINE_HUES, activity_app_color, activity_app_label,
    format_cost, format_share, format_tokens, machine_last_report, machine_state_text,
};
use crate::logic::colors::{accent_guard, contrast_floor};
use crate::logic::messages::window::px;
use crate::logic::messages::{needed, needed_text, objects};
use crate::logic::py;
use crate::logic::row::{BadReply, Row, RowRead};

/// What the chart splits its lines by
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Split {
    #[default]
    App,
    Machine,
}

/// The layout for the width of the window. The small one is narrow too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Width {
    #[default]
    Wide,
    Narrow,
    Small,
}

impl Width {
    pub fn is_narrow(self) -> bool {
        self != Self::Wide
    }

    pub fn is_small(self) -> bool {
        self == Self::Small
    }
}

/// What the look of the numbers depends on
#[derive(Clone, Copy, Debug)]
pub struct Look<'a> {
    pub palette: &'a ActivityPalette,
    pub scale: f64,
    pub width: Width,
    /// The metric of the window. After a render that failed, it can differ from the metric of the shown view.
    pub metric: Metric,
}

impl Metric {
    pub fn word(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Tokens => "tokens",
        }
    }

    pub fn show(self, value: Number) -> Result<String, BadReply> {
        match self {
            Self::Cost => Ok(format_cost(Some(value.float()))),
            Self::Tokens => format_tokens(value.float()),
        }
    }
}

/// The part of a total, 0 for no total
pub(super) fn part_of(value: Number, total: Number) -> f64 {
    if total == Number::ZERO { 0.0 } else { value.ratio(total) }
}

/// The app data color; Other has 3:1 or more on the window. A color too close to the accent moves in lightness.
pub fn app_color(palette: &ActivityPalette, app: &str) -> String {
    let color = activity_app_color(app);
    let color = if app.is_empty() { contrast_floor(color, &palette.text, &palette.win, 3.0) } else { color.into() };
    accent_guard(&color, &palette.accent, &palette.win)
}

/// The class of the dot of an app key
pub fn app_class(app: &str) -> String {
    format!("asb-usage-app-{}", if app.is_empty() { "other" } else { app })
}

pub(super) fn hue_index(hue: &str) -> usize {
    MACHINE_HUES.iter().position(|known| *known == hue).unwrap_or_default()
}

/// The rules of the Usage window after the shared rules of the activity windows
pub fn palette_css(scope: &str, scale: f64, palette: &ActivityPalette) -> String {
    let ActivityPalette { win, rule, track, text, dim, accent, .. } = palette;
    let size = |value: f64| format!("{}px", py::format_general(value));
    let scaled = |value: f64| size(value * scale);
    // The check box ink ends half a pixel into its last column: 1 px more spacing leaves 8 px (times the text scale) clear before the machine
    // dot.
    let check_gap = px(scale, 8) + 1;
    let mut css = format!(
        r#"
{scope} .asb-usage-filtered image {{ color: {accent}; }}
{scope} .asb-usage-count {{ font-size: {p11}; }}
{scope} .asb-usage-heading {{ font-size: {p13}; font-weight: 600; }}
{scope} .asb-usage-small {{ font-size: {p12}; }}
{scope} .asb-usage-row {{ min-height: {p34}; border-bottom: 1px solid {rule}; }}
{scope} .asb-usage-name {{ font-size: {p13}; font-weight: normal; }}
{scope} .asb-usage-sub {{ font-size: {p11}; color: {dim}; }}
{scope} .asb-usage-value {{ font-size: {p13}; }}
{scope} .asb-usage-figure {{ font-size: {p15}; }}
{scope} .asb-usage-legend {{ min-height: {p22}; font-size: {p12}; }}
{scope} .asb-usage-cell {{ min-height: {p34}; padding-right: 10px; border-bottom: 1px solid {rule}; font-size: {p12}; }}
{scope} .asb-usage-head {{ min-height: {p30}; padding-right: 10px; border-bottom: 1px solid {rule}; font-size: {p11}; color: {dim}; }}
{scope} .asb-usage-small-layout .asb-usage-cell, {scope} .asb-usage-small-layout .asb-usage-head {{ padding-right: 6px; }}
{scope} .asb-usage-swatch {{ min-width: {p8}; min-height: {p8}; border-radius: 2px; }}
{scope} .asb-usage-key-dot {{ min-width: {p8}; min-height: {p8}; border-radius: 50%; }}
{scope} .asb-activity-dot {{ min-width: {p7}; min-height: {p7}; }}
{scope} .asb-activity-dot.asb-activity-hollow {{ min-width: {hollow}; min-height: {hollow}; }}
{scope} .asb-usage-model-key {{ font-size: {p11}; color: {dim}; }}
{scope} .asb-usage-cost {{ padding-right: 24px; }}
{scope} .asb-usage-head.asb-usage-ranked {{ color: {text}; }}
{scope} button.asb-usage-more {{ min-height: {p34}; padding: 0 10px 0 0; border-radius: 0; font-weight: normal; }}
{scope} button.asb-usage-more:hover {{ background: alpha({text}, .06); }}
{scope} .asb-usage-check check:not(:checked) {{ border: 1.5px solid {dim}; }}
{scope} .asb-usage-check > check {{ min-width: {check}; min-height: {check}; padding: 0; border-width: 1.5px; border-style: solid; }}
{scope} .linked > button:checked:disabled {{ background: {track}; color: {dim}; filter: none; }}
{scope} .linked > button:checked:disabled > * {{ filter: none; }}
{scope} asb-usage-round:focus-visible {{ outline: none; }}
{scope} asb-usage-chart {{ outline: none; }}
{scope} .asb-usage-key {{ font-size: {p12}; color: {text}; }}
{scope} .asb-usage-check {{ min-height: {p22}; font-size: {p12}; color: {text}; border-spacing: {check_gap}px; }}
{scope} .asb-usage-check:disabled {{ filter: none; opacity: 1; }}
{scope} .asb-usage-check:disabled label {{ color: {text}; }}
{scope} .asb-usage-check:disabled label.asb-dim {{ color: {dim}; }}
{scope} .asb-usage-check check:checked {{ background: {accent}; border-color: {accent}; color: {win}; }}
{scope} .asb-usage-show-all {{ min-height: {p22}; padding: 0 6px; font-size: {p12}; font-weight: normal; }}
{scope} .asb-usage-show-all label {{ color: {text}; opacity: 1; }}
{scope} .asb-usage-split button {{ min-height: {p24}; padding: 0 10px; font-size: {p12}; }}
{scope} .asb-usage-figures, {scope} .asb-usage-figures > flowboxchild, {scope} .asb-usage-keys,
{scope} .asb-usage-keys > flowboxchild {{ padding: 0; background: none; min-width: 0; min-height: 0; }}
{scope} .asb-usage-fold > box > title > expander {{ min-width: {p16}; min-height: {p16}; margin-right: 6px; color: {text}; opacity: 1; }}
{scope} progressbar.asb-usage-scan > trough {{ min-height: 2px; min-width: 0; padding: 0; border: none; border-radius: 0; background: {track}; box-shadow: none; }}
{scope} progressbar.asb-usage-scan > trough > progress {{ min-height: 2px; border: none; border-radius: 0; background: {accent}; }}
"#,
        p7 = scaled(7.0),
        p8 = scaled(8.0),
        p11 = scaled(11.0),
        p12 = scaled(12.0),
        p13 = scaled(13.0),
        p15 = scaled(15.0),
        p16 = scaled(16.0),
        p22 = scaled(22.0),
        p24 = scaled(24.0),
        p30 = scaled(30.0),
        p34 = scaled(34.0),
        hollow = size((7.0 * scale - 3.0).max(0.0)),
        check = size(20.0 * scale - 3.0),
    );
    for (part, color) in USAGE_PARTS.iter().zip(usage_token_ramp(accent, win)) {
        let _ = writeln!(css, "{scope} .asb-usage-type-{part} {{ background: {color}; }}");
    }
    for (app, _) in ACTIVITY_APP_COLORS {
        let _ = writeln!(css, "{scope} .{} {{ background: {}; }}", app_class(app), app_color(palette, app));
    }
    css
}

/// The measures of a layout
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageLayout {
    pub margin_top: i32,
    pub margin_bottom: i32,
    pub margin_side: i32,
    /// The least width of the ring column
    pub ring_column: i32,
    /// The largest ring in a stacked layout, where it follows the width
    pub ring_fill: Option<f64>,
    /// The least and the largest width of the ring keys
    pub keys: (i32, i32),
    pub least_figures_per_line: u32,
    pub block_spacing: i32,
}

impl PageLayout {
    pub fn new(width: Width, scale: f64) -> Self {
        let (is_narrow, is_small) = (width.is_narrow(), width.is_small());
        let ring = RING_SIZE as i32;
        let keys = if is_narrow { px(scale, ring) } else { ring };
        Self {
            margin_top: if is_small { 16 } else { 20 },
            margin_bottom: if is_small { 32 } else { 40 },
            margin_side: if is_small { 14 } else { 24 },
            ring_column: if is_narrow { -1 } else { 340 },
            ring_fill: is_narrow.then_some(RING_SIZE * scale),
            keys: (if is_narrow { -1 } else { keys }, keys),
            // Three figures on a line outside the small layout: the cost basis wraps under its value, it does not move a figure down.
            least_figures_per_line: if is_small { 2 } else { 3 },
            block_spacing: if is_small { 20 } else { 36 },
        }
    }
}

/// The folds of the overview: machines, apps, and providers. The choice of the user wins over the layout.
pub fn open_folds(choices: [Option<bool>; 3], width: Width) -> [bool; 3] {
    let defaults = [true, !width.is_narrow(), false];
    std::array::from_fn(|fold| choices[fold].unwrap_or(defaults[fold]))
}

/// The same reply with another reply time
pub fn is_same_but_time(data: &Row, previous: &Row) -> bool {
    let count = |row: &Row| row.len() - usize::from(row.contains_key("nowMs"));
    let mut rest = data.iter().filter(|(key, _)| *key != "nowMs");
    count(data) == count(previous)
        && rest.all(|(key, value)| previous.get(key).is_some_and(|known| py::equals(value, known)))
}

/// What the toolbar shows of the scan of the logs
#[derive(Clone, Debug, PartialEq)]
pub struct ScanPlan {
    /// Empty when no scan runs
    pub text: String,
    pub fraction: f64,
    /// A scan runs or the prices load: the window reads again every 2 s.
    pub is_busy: bool,
}

pub fn scan_plan(data: &Row) -> ScanPlan {
    let scan = data.get("scan").and_then(Value::as_object);
    let count = |key| scan.and_then(|scan| scan.get(key)).and_then(Number::of).unwrap_or(Number::ZERO);
    let (text, files) = (usage_scan_text(scan), count("files"));
    let prices = data.get("prices").and_then(Value::as_object);
    let is_loading = prices.is_some_and(|prices| prices.text("status") == "loading");
    ScanPlan { fraction: part_of(count("scannedFiles"), files).min(1.0), is_busy: !text.is_empty() || is_loading, text }
}

pub fn prices_of(data: &Row) -> Option<&Row> {
    data.get("prices").and_then(Value::as_object)
}

pub fn has_records(data: &Row) -> bool {
    data.get("records").is_some_and(py::truthy)
}

/// The machines of the reply, in its order
pub fn reply_machines(data: &Row) -> Result<Vec<&Row>, BadReply> {
    Ok(objects(Some(needed(data, "machines", Some)?))?.collect())
}

pub fn machine_ids(data: &Row) -> Result<BTreeSet<String>, BadReply> {
    reply_machines(data)?.into_iter().map(|machine| needed_text(machine, "machineId")).collect()
}

/// The machines that are not off, or all of them when each one is off
pub fn machines_on(ids: BTreeSet<String>, off: &BTreeSet<String>) -> BTreeSet<String> {
    let on: BTreeSet<String> = ids.difference(off).cloned().collect();
    if on.is_empty() { ids } else { on }
}

/// The text scale, and the ID, the name, the state, and the last report of each machine: another key makes the checks of the filter again.
#[derive(Clone, Debug)]
pub struct ChipKey(f64, Vec<[Value; 4]>);

impl PartialEq for ChipKey {
    fn eq(&self, other: &Self) -> bool {
        let is_same = |(a, b): (&[Value; 4], &[Value; 4])| a.iter().zip(b).all(|(a, b)| py::equals(a, b));
        self.0 == other.0 && self.1.len() == other.1.len() && self.1.iter().zip(&other.1).all(is_same)
    }
}

impl ChipKey {
    pub fn new(scale: f64, machines: &[&Row]) -> Self {
        let fields = ["machineId", "name", "state", "lastReportAtMs"];
        let read = |machine: &&Row| fields.map(|field| machine.get(field).cloned().unwrap_or_default());
        Self(scale, machines.iter().map(read).collect())
    }
}

/// The check of a machine in the filter
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    pub id: String,
    pub name: String,
    /// The accessible name
    pub spoken: String,
    /// The state after the name of an offline machine
    pub offline: Option<&'static str>,
}

pub fn chip(machine: &Row) -> Result<Chip, BadReply> {
    let (name, state) = (needed_text(machine, "name")?, machine.text("state"));
    Ok(Chip {
        id: needed_text(machine, "machineId")?,
        spoken: format!("{name}, {}", machine_state_text(state)),
        offline: (state == "offline").then(|| machine_state_text(state)),
        name,
    })
}

/// The tooltip of the check of a machine that can go off
pub fn chip_tooltip(machine: &Row) -> Result<String, BadReply> {
    let report = machine_last_report(machine)?;
    Ok(if report.is_empty() { machine_state_text(machine.text("state")).into() } else { report })
}

/// The title of the page for a period with no record
pub fn empty_title(period: &str, periods: &[(&str, &str)]) -> String {
    if period == "all" {
        return "No usage yet".into();
    }
    let name = periods.iter().find(|(key, _)| *key == period).map_or("", |(_, name)| name);
    format!("No usage in the last {name}")
}

/// What the ring shows
#[derive(Clone, Debug, PartialEq)]
pub struct RingPlan {
    pub arcs: Vec<RingArc>,
    pub total: String,
    pub sub: &'static str,
    pub note: String,
    /// The apps of the outer ring, in its order
    pub apps: Vec<&'static str>,
}

/// `Desk · Codex: $1.00, 50.0% of Desk`
fn segment_tip(machine: &MachineUsage, app: &str, value: Number, metric: Metric) -> Result<String, BadReply> {
    let (name, share) = (&machine.name, format_share(part_of(value, machine.value)));
    Ok(format!("{name} · {}: {}, {share} of {name}", activity_app_label(app), metric.show(value)?))
}

pub fn ring_plan(
    view: &UsageView,
    palette: &ActivityPalette,
    is_scanning: bool,
    machine_count: usize,
    on_count: usize,
) -> Result<RingPlan, BadReply> {
    let metric = view.metric;
    let (mut arcs, mut apps) = (Vec::new(), Vec::new());
    for arc in usage_round_arcs(view) {
        let value_text = metric.show(arc.value)?;
        let machine = view.machines.iter().find(|machine| machine.id == arc.machine);
        let (id, color, tip) = match (arc.app, machine) {
            (Some(app), Some(machine)) => {
                if !apps.contains(&app) {
                    apps.push(app);
                }
                let tip = segment_tip(machine, app, arc.value, metric)?;
                (format!("{}/{app}", arc.machine), app_color(palette, app), tip)
            }
            _ => {
                let share = format_share(part_of(arc.value, view.total));
                let color = guarded_machine_hue(palette, hue_index(arc.color));
                (arc.machine, color, format!("{}: {value_text}, {share} of total", arc.label))
            }
        };
        arcs.push(RingArc {
            id,
            label: arc.label,
            value: arc.value.float(),
            value_text,
            r0: arc.inner,
            r1: arc.outer,
            a0: arc.start,
            a1: arc.end,
            color,
            // As in 1.26.0, the name of a machine with `, ` leaves only its end here.
            share: tip.rsplit(", ").next().unwrap_or_default().into(),
            tip,
        });
    }
    Ok(RingPlan {
        arcs,
        total: metric.show(view.total)?,
        sub: if metric == Metric::Cost { "if paid at API prices" } else { "processed tokens" },
        note: usage_ring_note(view, is_scanning, on_count, machine_count),
        apps,
    })
}

/// The price line, and the models with no price
pub fn ring_tooltip(view: &UsageView, prices: Option<&Row>) -> Result<String, BadReply> {
    let (note, prices) = (usage_unpriced_note(view)?, usage_prices_text(prices)?);
    Ok(if note.is_empty() { prices } else { format!("{prices}\n{note}\n{}", view.unpriced_models.join(", ")) })
}

/// The machine of a row or a cell
#[derive(Clone, Debug, PartialEq)]
pub struct MachineDot {
    pub id: String,
    pub name: String,
    /// The index in `MACHINE_HUES`
    pub hue: usize,
    pub is_offline: bool,
}

impl MachineDot {
    pub fn of(machine: &MachineUsage) -> Self {
        Self {
            id: machine.id.clone(),
            name: machine.name.clone(),
            hue: hue_index(machine.hue),
            is_offline: machine.is_offline,
        }
    }

    /// The name, and the state of an offline machine
    pub fn full_name(&self) -> String {
        format!("{}{}", self.name, if self.is_offline { " (offline)" } else { "" })
    }
}

/// The part of a machine row that the other rows do not have
#[derive(Clone, Debug, PartialEq)]
pub struct MachineLine {
    pub dot: MachineDot,
    pub state: String,
    /// The app split for a screen reader, as the bar segments show it
    pub description: String,
}

/// A row of the overview. A row with no number has a dim word, no share, and an empty bar.
#[derive(Clone, Debug, PartialEq)]
pub struct RowPlan {
    pub id: String,
    pub name: String,
    pub machine: Option<MachineLine>,
    /// The app of an app row, for its icon
    pub app: Option<&'static str>,
    pub segments: Vec<BarSegment>,
    pub fraction: f64,
    pub value: String,
    pub tooltip: Option<String>,
    pub is_blank: bool,
    pub share: String,
}

struct RowValue {
    value: Option<Number>,
    share: Option<f64>,
    note: Option<&'static str>,
    tooltip: Option<String>,
}

impl RowPlan {
    fn new(
        id: &str,
        name: &str,
        number: RowValue,
        segments: Vec<BarSegment>,
        metric: Metric,
    ) -> Result<Self, BadReply> {
        let shown = number.value.filter(|_| number.note.is_none());
        let is_blank = shown.is_none();
        Ok(Self {
            id: id.into(),
            name: name.into(),
            machine: None,
            app: None,
            segments: if is_blank { Vec::new() } else { segments },
            fraction: if is_blank { 0.0 } else { number.share.unwrap_or_default() },
            value: match (number.note, shown) {
                (Some(note), _) => note.into(),
                (None, Some(value)) => metric.show(value)?,
                (None, None) => format_cost(None),
            },
            tooltip: number.tooltip,
            is_blank,
            share: if is_blank { String::new() } else { format_share(number.share.unwrap_or_default()) },
        })
    }
}

/// The rows of the machines, the apps, and the providers
pub fn overview_rows(view: &UsageView, palette: &ActivityPalette) -> Result<[Vec<RowPlan>; 3], BadReply> {
    let metric = view.metric;
    let machine_row = |machine: &MachineUsage| {
        let (mut segments, mut split) = (Vec::new(), Vec::new());
        for app in row_apps() {
            let value = machine.app(app).value(metric);
            if value > Number::ZERO {
                split.push(format!("{} {}", activity_app_label(app), metric.show(value)?));
                let tip = Some(segment_tip(machine, app, value, metric)?);
                segments.push(BarSegment { value, color: app_color(palette, app), tip });
            }
        }
        let (note, tooltip) = usage_machine_value(machine, view)?;
        let number = RowValue { value: Some(machine.value), share: Some(machine.share), note, tooltip };
        let line =
            MachineLine { dot: MachineDot::of(machine), state: machine.state.clone(), description: split.join(", ") };
        let row = RowPlan::new(&machine.id, &machine.name, number, segments, metric)?;
        Ok(RowPlan { machine: Some(line), ..row })
    };
    let machines = view.machines.iter().map(machine_row).collect::<Result<_, BadReply>>()?;
    let one = |value: Number, color: String| vec![BarSegment { value, color, tip: None }];
    let apps = view.apps.iter().map(|app| {
        let (note, tooltip) = usage_app_value(&app.amount, metric)?;
        let number = RowValue { value: Some(app.value), share: Some(app.share), note, tooltip };
        let row = RowPlan::new(app.id, app.label, number, one(app.value, app_color(palette, app.id)), metric)?;
        Ok(RowPlan { app: Some(app.id), ..row })
    });
    let apps = apps.collect::<Result<_, BadReply>>()?;
    let makers = view.makers.iter().map(|maker| {
        let number = RowValue { value: maker.value, share: maker.share, note: None, tooltip: None };
        let segments = one(maker.value.unwrap_or(Number::ZERO), palette.accent.clone());
        RowPlan::new(&maker.id, &maker.id, number, segments, metric)
    });
    Ok([machines, apps, makers.collect::<Result<_, _>>()?])
}

/// What a section title gets after it during a scan, in the dim color and the regular weight
pub const SCAN_NOTE: &str = " (still reading)";

/// `Daily cost`
pub fn chart_title(unit: &str, metric: Metric) -> Result<String, BadReply> {
    let interval = match unit {
        "hour" => "Hourly",
        "day" => "Daily",
        "week" => "Weekly",
        "month" => "Monthly",
        _ => return Err(BadReply(format!("KeyError: {}", py::repr_text(unit)))),
    };
    Ok(format!("{interval} {}", metric.word()))
}

/// A change of it moves the lines of the chart to their new places.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartKey {
    pub period: String,
    pub metric: Metric,
    pub split: Split,
    pub machines_on: BTreeSet<String>,
}

/// A view with the time steps of its reply
#[derive(Clone, Debug)]
pub struct ShownView {
    pub view: UsageView,
    pub buckets: Buckets,
}

/// The error of 1.26.0 for a switch of the split after a first reply that it cannot show
pub fn no_view() -> BadReply {
    BadReply("TypeError: 'NoneType' object is not subscriptable".into())
}

pub fn chart_series(view: &UsageView, split: Split, palette: &ActivityPalette) -> Vec<ChartSeries> {
    if split == Split::Machine {
        let series = |machine: &MachineUsage| ChartSeries {
            id: machine.id.clone(),
            label: machine.name.clone(),
            color: guarded_machine_hue(palette, hue_index(machine.hue)),
        };
        return view.machines.iter().map(series).collect();
    }
    let is_shown = |app: &&str| ACTIVITY_APPS.contains(app) || view.apps.iter().any(|row| row.id == *app);
    let series = |app| ChartSeries {
        id: String::from(app),
        label: activity_app_label(app).into(),
        color: app_color(palette, app),
    };
    row_apps().into_iter().filter(is_shown).map(series).collect()
}

pub fn chart_bars(view: &UsageView, split: Split) -> Vec<HashMap<String, Number>> {
    let bars = view.bars.iter().map(|bar| match split {
        Split::App => bar.apps.iter().map(|(app, value)| (String::from(*app), *value)).collect(),
        Split::Machine => bar.machines.clone(),
    });
    bars.collect()
}

/// The numbers of the Totals section
#[derive(Clone, Debug, PartialEq)]
pub struct TotalsPlan {
    /// The cost, the processed tokens, and the cache savings
    pub figures: [String; 3],
    /// The cost basis, as in the ring center
    pub basis: String,
    /// The tokens by type, and the cost by type
    pub blocks: [BlockPlan; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockPlan {
    pub segments: Vec<BarSegment>,
    /// The value and the share of each part
    pub lines: Vec<(String, String)>,
}

pub fn totals_plan(view: &UsageView, palette: &ActivityPalette) -> Result<TotalsPlan, BadReply> {
    let ramp = usage_token_ramp(&palette.accent, &palette.win);
    let block = |values: [Number; 4], metric: Metric| {
        let total = sum(values);
        let segment = |(value, color): (Number, &String)| BarSegment { value, color: color.clone(), tip: None };
        let line = |value: Number| Ok((metric.show(value)?, format_share(part_of(value, total))));
        Ok::<_, BadReply>(BlockPlan {
            segments: values.into_iter().zip(&ramp).map(segment).collect(),
            lines: values.into_iter().map(line).collect::<Result<_, BadReply>>()?,
        })
    };
    let cost = |value| Metric::Cost.show(value);
    Ok(TotalsPlan {
        figures: [cost(view.cost)?, Metric::Tokens.show(view.tokens)?, cost(view.savings)?],
        basis: usage_cost_basis(view),
        blocks: [block(view.parts, Metric::Tokens)?, block(view.cost_parts, Metric::Cost)?],
    })
}
