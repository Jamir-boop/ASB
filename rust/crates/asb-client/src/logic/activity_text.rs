//! Names, colors, and formats that the Messages and Usage windows share.

use std::collections::BTreeSet;

use asb_core::js::LocalFields;
use serde_json::Value;

use super::colors::{ThemeColors, contrast, edge_color, mix_color};
use super::phone_text::table_text;
use super::py;
use super::py::time::{datetime_at, day_of, local_day, next_midnight_ms};
use super::row::{BadReply, Row, RowRead};

pub const ACTIVITY_APPS: [&str; 3] = ["codex", "claude", "opencode"];
pub const USAGE_APPS: [&str; 7] = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode"];
pub const USAGE_OTHER_MAKER: &str = "Other";
pub const ACTIVITY_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
pub const ACTIVITY_WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// These tables have the app or status as the first text of a row (`phone_text::table_text` reads one). An empty app is each other app.
pub const ACTIVITY_APP_LABELS: [(&str, &str); 8] = [
    ("codex", "Codex"),
    ("claude", "Claude Code"),
    ("opencode", "OpenCode"),
    ("", "Other"),
    ("antigravity", "Antigravity"),
    ("grok", "Grok"),
    ("pi", "Pi"),
    ("mcode", "MiniMax Code"),
];
pub const ACTIVITY_APP_ICONS: [(&str, &str); 8] = [
    ("codex", "asb-openai-symbolic"),
    ("claude", "asb-claude-symbolic"),
    ("opencode", "asb-opencode-symbolic"),
    ("", "asb-machine-symbolic"),
    ("antigravity", "asb-antigravity-symbolic"),
    ("grok", "asb-terminal-symbolic"),
    ("pi", "asb-pi-symbolic"),
    ("mcode", "asb-mcode-symbolic"),
];
pub const ACTIVITY_APP_COLORS: [(&str, &str); 8] = [
    ("codex", "#c9ccd1"),
    ("claude", "#d97757"),
    ("opencode", "#7d848c"),
    ("", "#5d6268"),
    ("antigravity", "#4f8fe0"),
    ("grok", "#e8e46a"),
    ("pi", "#c678dd"),
    ("mcode", "#e0705a"),
];
/// The text of an app in one of the tables above.
fn app_text(table: &[(&str, &'static str)], app: &str) -> &'static str {
    table_text(table, app).or_else(|| table_text(table, "")).unwrap_or_default()
}

pub fn activity_app_label(app: &str) -> &'static str {
    app_text(&ACTIVITY_APP_LABELS, app)
}

pub fn activity_app_color(app: &str) -> &'static str {
    app_text(&ACTIVITY_APP_COLORS, app)
}

pub const ACTIVITY_STATUSES: [&str; 5] = ["accepted", "written", "held", "not-sent", "unknown"];
pub const ACTIVITY_STATUS_LABELS: [(&str, &str); 5] = [
    ("accepted", "Accepted"),
    ("written", "No receipt"),
    ("held", "On hold"),
    ("not-sent", "Not sent"),
    ("unknown", "Status unknown"),
];
pub const ACTIVITY_STATUS_COLORS: [(&str, &str); 5] = [
    ("accepted", "#c9ccd1"),
    ("written", "#8c929a"),
    ("held", "#e0b45a"),
    ("not-sent", "#f5a090"),
    ("unknown", "#5d6268"),
];
pub const ACTIVITY_STATUS_ICONS: [(&str, &str); 5] = [
    ("accepted", "object-select-symbolic"),
    ("written", "mail-send-symbolic"),
    ("held", "media-playback-pause-symbolic"),
    ("not-sent", "action-unavailable-symbolic"),
    ("unknown", "dialog-question-symbolic"),
];
pub const MACHINE_HUES: [&str; 6] = ["#b692c3", "#7cc48a", "#00898a", "#d6a15e", "#e38fb0", "#b4b86c"];
pub const MESSAGE_PERIODS: [(&str, &str); 3] = [("24h", "24 hours"), ("7d", "7 days"), ("30d", "30 days")];
pub const USAGE_PERIODS: [(&str, &str); 5] =
    [("24h", "24 hours"), ("7d", "7 days"), ("30d", "30 days"), ("90d", "90 days"), ("all", "All time")];

/// `f"{n:,}"` of an `int` or a `float`: a group member can send a count with a fraction.
pub fn format_count(n: impl Into<Value>) -> String {
    let text = py::repr(&n.into());
    // `group_thousands` would count the exponent as digits.
    if text.contains('e') { text } else { py::group_thousands(&text) }
}

/// `f"{value:.{digits}f}"`: std writes `NaN`.
fn fixed(value: f64, digits: usize) -> String {
    if value.is_nan() { "nan".into() } else { format!("{value:.digits$}") }
}

pub fn format_cost(usd: Option<f64>) -> String {
    usd.map_or_else(|| "Unpriced".into(), |usd| format!("${}", py::group_thousands(&fixed(usd, 2))))
}

/// Two finite counts of a group member can add up to infinity, and Python has no whole number for it.
pub fn format_tokens(n: f64) -> Result<String, BadReply> {
    if n.is_nan() {
        return Err(BadReply("ValueError: cannot convert float NaN to integer".into()));
    }
    if n.is_infinite() {
        return Err(BadReply("OverflowError: cannot convert float infinity to integer".into()));
    }
    if n < 1000.0 {
        // The sum makes 0 of -0. A count below the range of an integer keeps its digits.
        return Ok(format!("{:.0}", n.round_ties_even() + 0.0));
    }
    // Round half up on the shown digit; a value that rounds to 1000 of a unit shows in the next unit.
    let shown = |size: f64, scale: f64| (n / size * scale + 0.5).floor() / scale;
    let (thousands, millions) = (shown(1e3, 10.0), shown(1e6, 10.0));
    Ok(if thousands < 1000.0 {
        format!("{thousands:.1}K")
    } else if millions < 1000.0 {
        format!("{millions:.1}M")
    } else {
        format!("{:.2}B", shown(1e9, 100.0))
    })
}

pub fn format_share(fraction: f64) -> String {
    format!("{}%", fixed(fraction * 100.0, 1))
}

// English names do not follow the locale.
fn short_month(at: &LocalFields) -> &'static str {
    &ACTIVITY_MONTHS[at.month as usize][..3]
}

pub fn weekday(ms: f64) -> Result<&'static str, BadReply> {
    Ok(ACTIVITY_WEEKDAYS[(datetime_at(ms)?.weekday as usize + 6) % 7])
}

/// An error for an impossible time, as each function here with a time: a group member can send each finite number.
pub fn format_clock(ms: f64) -> Result<String, BadReply> {
    let at = datetime_at(ms)?;
    Ok(format!("{:02}:{:02}", at.hours, at.minutes))
}

pub fn format_day(ms: f64) -> Result<String, BadReply> {
    let at = datetime_at(ms)?;
    Ok(format!("{} {}", short_month(&at), at.day))
}

pub fn day_line(ms: f64, now_ms: f64) -> Result<String, BadReply> {
    match local_day(now_ms)? - local_day(ms)? {
        0 => Ok("Today".into()),
        1 => Ok("Yesterday".into()),
        _ => format_day(ms),
    }
}

/// The time of a message in the ledger and the table center: the clock in 24 hours and for today, the short weekday and the clock within the
/// last 6 days, else the date and the clock.
pub fn message_time(ms: f64, now_ms: f64, period: &str) -> Result<String, BadReply> {
    let days = local_day(now_ms)? - local_day(ms)?;
    if period == "24h" || days <= 0 {
        return format_clock(ms);
    }
    let day = if days <= 6 { weekday(ms)?.into() } else { format_day(ms)? };
    Ok(format!("{day} {}", format_clock(ms)?))
}

pub fn machine_hue(index: usize) -> &'static str {
    MACHINE_HUES[index % MACHINE_HUES.len()]
}

pub fn machine_state_text(state: &str) -> &'static str {
    match state {
        "local" => "Local",
        "online" => "Connected",
        "offline" => "Offline",
        _ => "",
    }
}

pub fn machine_last_report(machine: &Row) -> Result<String, BadReply> {
    let at = machine.millis("lastReportAtMs").unwrap_or(0.0);
    if machine.text("state") == "offline" && at > 0.0 {
        Ok(format!("Last report {}, {}", format_day(at)?, format_clock(at)?))
    } else {
        Ok(String::new())
    }
}

/// The time steps of a chart, from `buckets` of a reply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Buckets {
    /// `hour`, `day`, `week`, or `month`
    pub unit: String,
    pub starts_ms: Vec<f64>,
    /// The time of the first record, for the period All time.
    pub first_ms: Option<f64>,
    pub now_ms: Option<f64>,
}

impl Buckets {
    pub fn of_reply(buckets: &Row) -> Self {
        let starts = buckets.get("startsMs").and_then(Value::as_array);
        Self {
            unit: buckets.text("unit").into(),
            starts_ms: starts.into_iter().flatten().filter_map(py::float_of).collect(),
            first_ms: buckets.millis("firstMs"),
            now_ms: buckets.millis("nowMs"),
        }
    }
}

/// True when the first week or month bucket starts before the local day of the first record (All time).
pub fn usage_partial_first(buckets: &Buckets) -> Result<bool, BadReply> {
    match (buckets.first_ms, buckets.starts_ms.first()) {
        (Some(first), Some(start)) if matches!(buckets.unit.as_str(), "week" | "month") => {
            Ok(local_day(first)? > local_day(*start)?)
        }
        _ => Ok(false),
    }
}

/// The label of a partial first bucket: `From Jul 16`, or `From Jul 16, 2024` for months.
pub fn usage_first_label(buckets: &Buckets) -> Result<String, BadReply> {
    let first = buckets.first_ms.unwrap_or(0.0);
    let year = if buckets.unit == "month" { format!(", {}", datetime_at(first)?.year) } else { String::new() };
    Ok(format!("From {}{year}", format_day(first)?))
}

/// The running part of the current (last) bucket as `day 1 of 7`, `day 26 of 31`, `hour 17 of 24`, or `minute 29 of 60`: the whole elapsed
/// units plus 1, of the units in the bucket (local time: a daylight saving day has 23 or 25 hours). Empty without a time or buckets.
pub fn usage_bucket_progress(buckets: &Buckets, now_ms: Option<f64>) -> Result<String, BadReply> {
    let (Some(&start_ms), Some(now_ms)) = (buckets.starts_ms.last(), now_ms) else { return Ok(String::new()) };
    let start = datetime_at(start_ms)?;
    let days = local_day(now_ms)? - local_day(start_ms)?;
    let elapsed = |unit_ms: f64| py::floor_div(now_ms - start_ms, unit_ms) as i64;
    let (word, done, total) = match buckets.unit.as_str() {
        "hour" => ("minute", elapsed(60_000.0), 60),
        "day" => {
            let hours = (next_midnight_ms(&start)? - start_ms) / 3_600_000.0;
            ("hour", elapsed(3_600_000.0), py::round_half_even(hours))
        }
        "week" => ("day", days, 7),
        _ if (start.year, start.month) == (9999, 11) => {
            return Err(BadReply("OverflowError: date value out of range".into()));
        }
        _ => ("day", days, day_of(start.year, start.month + 1, 1) - local_day(start_ms)?),
    };
    Ok(format!("{word} {} of {total}", total.min(done + 1).max(1)))
}

pub fn bucket_label(buckets: &Buckets, index: usize) -> Result<String, BadReply> {
    let start = buckets.starts_ms[index];
    let is_last = index + 1 == buckets.starts_ms.len();
    Ok(match buckets.unit.as_str() {
        "week" if is_last => "This week".into(),
        "month" if is_last => "This month".into(),
        "month" => {
            let at = datetime_at(start)?;
            let month = short_month(&at);
            if index == 0 || at.month == 0 { format!("{month} {}", at.year) } else { month.into() }
        }
        "hour" if is_last => "Now".into(),
        "hour" => format_clock(start)?,
        "week" => format_day(start)?,
        _ if is_last => "Today".into(),
        _ => format_day(start)?,
    })
}

/// A label below the chart, with its left x.
#[derive(Clone, Debug, PartialEq)]
pub struct AxisLabel {
    pub index: usize,
    pub text: String,
    pub left: f64,
}

/// The places of the labels below the chart.
#[derive(Clone, Copy, Debug)]
pub struct AxisLayout<'a> {
    /// The x of each bucket.
    pub centers: &'a [f64],
    pub chart_width: f64,
    /// Every step-th point from the last has a label.
    pub step: usize,
    /// The narrow chart: the first point keeps its label too.
    pub ends: bool,
    /// The room beside an end label, 16 at the normal text size.
    pub end_gap: f64,
}

impl AxisLayout<'_> {
    /// The left x of a label with this width. One point (one bucket) sits in the middle of the plot, with its label centered under it.
    fn place(&self, index: usize, width: f64) -> f64 {
        let last = self.centers.len() - 1;
        let before = if 0 < index && index < last || last == 0 {
            width / 2.0
        } else if index == last {
            width
        } else {
            0.0
        };
        (self.centers[index] - before).max(0.0).min(self.chart_width - width)
    }

    fn ticks_from_the_last(&self) -> impl Iterator<Item = usize> {
        (0..self.centers.len()).rev().step_by(self.step.max(1))
    }
}

/// The x labels of the chart: every step-th point from the last, kept inside the chart, skipped when it would end less than 4 px before the
/// label to its right, or less than `end_gap` px before an end label (the last label, or the first label that `ends` or a partial first bucket
/// keeps). The first label starts at its point, the last ends at its point, and the others are centered. Each label names its bucket, the last
/// one too (`so far` is in the header, not on the axis). Month labels name the year where it changes. With `ends`, the first point keeps its
/// label too when it fits beside the last one; labels between them make room for it.
pub fn usage_axis_labels(
    buckets: &Buckets,
    layout: &AxisLayout,
    measure: &mut dyn FnMut(&str) -> f64,
) -> Result<Vec<AxisLabel>, BadReply> {
    let Some(last) = layout.centers.len().checked_sub(1) else { return Ok(Vec::new()) };
    if buckets.unit == "hour" {
        return usage_hour_labels(&buckets.starts_ms, layout, measure);
    }
    let is_partial = usage_partial_first(buckets)?;
    let text = |index: usize, with_year: bool| {
        if index == 0 && is_partial {
            return usage_first_label(buckets);
        }
        if buckets.unit != "month" {
            return format_day(buckets.starts_ms[index]);
        }
        let at = datetime_at(buckets.starts_ms[index])?;
        Ok(if with_year { format!("{} {}", short_month(&at), at.year) } else { short_month(&at).into() })
    };
    // A month label is measured with its year, so the year rule below never makes it wider than measured.
    let mut bounds = |index: usize| {
        let width = measure(&text(index, true)?);
        let left = layout.place(index, width);
        Ok::<_, BadReply>((left, left + width))
    };
    let keep_first = layout.ends || is_partial;
    // From the last label to the first
    let mut shown: Vec<usize> = Vec::new();
    let mut limit = f64::INFINITY;
    for index in layout.ticks_from_the_last() {
        let (left, right) = bounds(index)?;
        let gap = if shown.len() == 1 || (index == 0 && keep_first) { layout.end_gap } else { 4.0 };
        if right <= limit - gap {
            shown.push(index);
            limit = left;
        }
    }
    // A partial first bucket keeps its `From …` label, as the narrow chart keeps its first label.
    if keep_first && last > 0 && shown.last() != Some(&0) {
        let (_, end) = bounds(0)?;
        if end <= bounds(last)?.0 - layout.end_gap {
            while let Some(index) = shown.last()
                && bounds(*index)?.0 < end + layout.end_gap
            {
                shown.pop();
            }
            shown.push(0);
        }
    }
    let mut year = None;
    let label = |index: usize| {
        let own_year = Some(datetime_at(buckets.starts_ms[index])?.year);
        let text = text(index, own_year != year)?;
        year = own_year;
        Ok(AxisLabel { index, left: layout.place(index, measure(&text)), text })
    };
    shown.into_iter().rev().map(label).collect()
}

/// The ticks (in order) whose hour label names its weekday: the first when its bucket is on an earlier local day than the last bucket, and each
/// one on a later local day than the tick before it.
fn usage_hour_weekdays(starts_ms: &[f64], ticks: &BTreeSet<usize>) -> Result<BTreeSet<usize>, BadReply> {
    let mut named = BTreeSet::new();
    let mut previous = None;
    for index in ticks {
        let day = local_day(starts_ms[*index])?;
        let is_named = match previous {
            Some(previous) => day > previous,
            None => day < local_day(starts_ms[starts_ms.len() - 1])?,
        };
        if is_named {
            named.insert(*index);
        }
        previous = Some(day);
    }
    Ok(named)
}

fn usage_hour_text(start_ms: f64, with_weekday: bool) -> Result<String, BadReply> {
    let clock = format_clock(start_ms)?;
    Ok(if with_weekday { format!("{} {clock}", weekday(start_ms)?) } else { clock })
}

/// The x labels of an hourly chart, as `usage_axis_labels`: the ticks are every step-th point from the last (and the first in the narrow chart),
/// and a label with a weekday or at an end keeps `end_gap` px from its neighbors: it stays, and a regular neighbor that comes nearer is
/// dropped. Regular labels keep 4 px between them. A weekday label that does not fit gives its tick up, and the weekday names are chosen again
/// over the other ticks: the next tick names the new day.
fn usage_hour_labels(
    starts_ms: &[f64],
    layout: &AxisLayout,
    measure: &mut dyn FnMut(&str) -> f64,
) -> Result<Vec<AxisLabel>, BadReply> {
    struct Kept {
        label: AxisLabel,
        right: f64,
        is_strong: bool,
    }
    let last = layout.centers.len() - 1;
    let mut ticks: BTreeSet<usize> = layout.ticks_from_the_last().chain(layout.ends.then_some(0)).collect();
    loop {
        let named = usage_hour_weekdays(starts_ms, &ticks)?;
        // The strong labels first (the last, a narrow chart's first, then the weekdays from the right), then the regular ones from the right.
        let mut order: Vec<usize> = Vec::with_capacity(ticks.len());
        let strong = [last].into_iter().chain(layout.ends.then_some(0)).chain(named.iter().rev().copied());
        for index in strong {
            if ticks.contains(&index) && !order.contains(&index) {
                order.push(index);
            }
        }
        let strong_count = order.len();
        order.extend(ticks.iter().rev().filter(|index| !order.contains(index)).copied().collect::<Vec<_>>());

        let mut kept: Vec<Kept> = Vec::new();
        for (place, &index) in order.iter().enumerate() {
            let is_strong = place < strong_count;
            let text = usage_hour_text(starts_ms[index], named.contains(&index))?;
            let width = measure(&text);
            let left = layout.place(index, width);
            let right = left + width;
            let fits = kept.iter().all(|other| {
                let gap = if is_strong || other.is_strong { layout.end_gap } else { 4.0 };
                right + gap <= other.label.left || other.right + gap <= left
            });
            if fits {
                kept.push(Kept { label: AxisLabel { index, text, left }, right, is_strong });
            }
        }
        let dropped: Vec<usize> =
            named.into_iter().filter(|index| !kept.iter().any(|other| other.label.index == *index)).collect();
        if dropped.is_empty() {
            let mut labels: Vec<AxisLabel> = kept.into_iter().map(|kept| kept.label).collect();
            labels.sort_by_key(|label| label.index);
            return Ok(labels);
        }
        ticks.retain(|index| !dropped.contains(index));
    }
}

/// The colors of the Messages and Usage windows and of the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityPalette {
    pub win: String,
    pub rule: String,
    pub track: String,
    pub divider: String,
    pub popup: String,
    /// The floating surfaces of a custom palette: the menus, the popovers, and the chart tooltip.
    pub float: String,
    pub text: String,
    pub dim: String,
    pub accent: String,
    pub light: String,
    pub warn: String,
    pub bad: String,
}

pub fn activity_palette(colors: &ThemeColors) -> ActivityPalette {
    let ThemeColors { background, text, accent, muted, divider } = colors;
    let rule = mix_color(background, text, 0.13);
    ActivityPalette {
        win: background.clone(),
        track: mix_color(background, text, 0.17),
        // A divider that hardly shows on the background (for example #030303 on #000000) draws with the rule color.
        divider: if contrast(divider, background) >= 1.3 { divider.clone() } else { rule.clone() },
        popup: edge_color(background, text, 0.36, &[background]),
        float: mix_color(background, text, 0.06),
        text: text.clone(),
        dim: muted.clone(),
        accent: accent.clone(),
        light: mix_color(accent, "#ffffff", 0.35),
        warn: "#e0b45a".into(),
        bad: "#f5a090".into(),
        rule,
    }
}
