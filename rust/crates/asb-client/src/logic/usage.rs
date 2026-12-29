//! The Usage window without widgets: the numbers of a usage reply, the round chart, the axis, the colors, and the texts.

pub mod chart;
pub mod number;
pub mod parts;
pub mod round;
pub mod tables;
pub mod window;

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use super::activity_text::{
    USAGE_APPS, USAGE_OTHER_MAKER, activity_app_color, activity_app_label, format_clock, format_day, format_tokens,
    machine_hue, machine_state_text,
};
use super::colors::{contrast, oklab, oklch_color};
use super::curve::{hypot, power};
use super::messages::{needed, needed_text, numbers, objects};
use super::py;
use super::row::{BadReply, Row, RowRead};
use number::{Number, sum};

/// The token parts, in the order of the chart and of each list of four numbers here
pub const USAGE_PARTS: [&str; 4] = ["cacheRead", "cacheWrite", "uncached", "output"];
pub const USAGE_PART_LABELS: [&str; 4] = ["Cache read", "Cache write", "Uncached input", "Output"];
pub const USAGE_SESSION_ROWS: usize = 8;

/// The apps of the rows, with `""` for the other ones at the end
fn row_apps() -> [&'static str; USAGE_APPS.len() + 1] {
    std::array::from_fn(|index| USAGE_APPS.get(index).copied().unwrap_or(""))
}

fn app_index(app: &str) -> usize {
    USAGE_APPS.iter().position(|item| *item == app).unwrap_or(USAGE_APPS.len())
}

/// What the values and the shares of the window count
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// Only the records with a price
    Cost,
    /// The processed tokens
    Tokens,
}

#[derive(Clone, Debug, PartialEq)]
struct Machine {
    id: String,
    name: String,
    state: String,
    last_report_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cost {
    total: Number,
    savings: Number,
    parts: [Number; 4],
}

/// The price of a record. An empty object counts as no price, but its maker then shows a cost of 0 and not a missing one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Price {
    Missing,
    Empty,
    Known(Cost),
}

#[derive(Clone, Debug, PartialEq)]
struct Record {
    machine_id: String,
    bucket: i64,
    app: String,
    model: String,
    maker: String,
    /// Two finite counts of a group member can add up to infinity, which is `null` in the reply. The baseline fails for it only when it adds the
    /// record up, so a machine that is off does no harm.
    amounts: Result<([Number; 4], Price), BadReply>,
}

#[derive(Clone, Debug, PartialEq)]
struct Session {
    id: String,
    machine_id: String,
    app: String,
    title: String,
    /// An error as in `Record::amounts`
    tokens: Result<Number, BadReply>,
    cost: Number,
    is_unpriced: bool,
}

/// `GET /api/usage` (activity contract)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReply {
    machines: Vec<Machine>,
    records: Vec<Record>,
    /// The bucket unit, and the start of each bucket
    unit: String,
    starts: Vec<f64>,
    sessions: Vec<Session>,
    /// The number of sessions of each machine, also of those that the reply does not name
    session_counts: HashMap<String, f64>,
    /// The machines that can have tokens that ASB cannot tie to a session, and if they have. An error as in `Record::amounts`
    untied: HashMap<String, Result<bool, BadReply>>,
}

fn four_parts(row: &Row) -> Result<[Number; 4], BadReply> {
    let mut parts = [Number::ZERO; 4];
    for (part, key) in parts.iter_mut().zip(USAGE_PARTS) {
        *part = needed(row, key, Number::of)?;
    }
    Ok(parts)
}

impl Machine {
    fn read(row: &Row) -> Result<Self, BadReply> {
        Ok(Self {
            id: needed_text(row, "machineId")?,
            name: needed_text(row, "name")?,
            state: row.text("state").into(),
            last_report_ms: row.millis("lastReportAtMs").unwrap_or(0.0),
        })
    }
}

impl Record {
    fn read(row: &Row) -> Result<Self, BadReply> {
        let (tokens, cost) = (needed(row, "tokens", Value::as_object)?, needed(row, "cost", Some)?);
        let price = || {
            Ok(match cost {
                Value::Object(cost) if cost.is_empty() => Price::Empty,
                Value::Object(cost) => Price::Known(Cost {
                    total: needed(cost, "total", Number::of)?,
                    savings: needed(cost, "savings", Number::of)?,
                    parts: four_parts(cost)?,
                }),
                _ => Price::Missing,
            })
        };
        Ok(Self {
            machine_id: needed_text(row, "machineId")?,
            bucket: needed(row, "bucket", Value::as_i64)?,
            app: needed_text(row, "app")?,
            model: needed_text(row, "model")?,
            maker: Some(row.text("maker")).filter(|maker| !maker.is_empty()).unwrap_or(USAGE_OTHER_MAKER).into(),
            amounts: four_parts(tokens).and_then(|tokens| Ok((tokens, price()?))),
        })
    }
}

impl Session {
    fn read(row: &Row) -> Result<Self, BadReply> {
        Ok(Self {
            id: needed_text(row, "id")?,
            machine_id: row.text("machineId").into(),
            app: needed_text(row, "app")?,
            title: needed_text(row, "title")?,
            tokens: four_parts(needed(row, "tokens", Value::as_object)?).map(sum),
            cost: row.get("cost").and_then(Number::of).unwrap_or(Number::ZERO),
            is_unpriced: row.get("unpriced") == Some(&Value::Bool(true)),
        })
    }
}

impl UsageReply {
    pub fn read(reply: &Row) -> Result<Self, BadReply> {
        let empty = Row::new();
        let buckets = needed(reply, "buckets", Value::as_object)?;
        needed(buckets, "startsMs", Value::as_array)?;
        let machines = needed(reply, "machines", Some)?;
        let records = needed(reply, "records", Some)?;
        let object = |row: &'_ Row, key: &str| row.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
        let sessions = reply.get("sessions").and_then(Value::as_object).unwrap_or(&empty);
        let has_tokens = |(machine, none): (String, Value)| {
            let tokens = none.get("tokens").and_then(Value::as_object)?;
            let counts: Option<Vec<f64>> = tokens.values().map(py::float_of).collect();
            let has_some = counts.map(|counts| counts.iter().sum::<f64>() > 0.0);
            Some((machine, has_some.ok_or_else(|| BadReply("TypeError: 'none'".into()))))
        };
        let counts = object(sessions, "counts").into_iter();
        Ok(Self {
            machines: objects(Some(machines))?.map(Machine::read).collect::<Result<_, _>>()?,
            records: objects(Some(records))?.map(Record::read).collect::<Result<_, _>>()?,
            unit: buckets.text("unit").into(),
            starts: numbers(buckets.get("startsMs"))?,
            sessions: objects(sessions.get("rows"))?.map(Session::read).collect::<Result<_, _>>()?,
            session_counts: counts.filter_map(|(machine, count)| Some((machine, py::float_of(&count)?))).collect(),
            untied: object(sessions, "none").into_iter().filter_map(has_tokens).collect(),
        })
    }
}

/// The cost and the tokens of a group of records. The cost has only the records with a price.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Amount {
    pub cost: Number,
    pub tokens: Number,
    /// A record of the group has a price.
    pub is_priced: bool,
    /// The tokens of its records with no price
    pub unpriced_tokens: Number,
}

impl Amount {
    const ZERO: Self =
        Self { cost: Number::ZERO, tokens: Number::ZERO, is_priced: false, unpriced_tokens: Number::ZERO };

    fn add(&mut self, tokens: Number, price: &Price) {
        self.tokens += tokens;
        if let Price::Known(cost) = price {
            self.cost += cost.total;
            self.is_priced = true;
        } else {
            self.unpriced_tokens += tokens;
        }
    }

    pub fn value(&self, metric: Metric) -> Number {
        match metric {
            Metric::Cost => self.cost,
            Metric::Tokens => self.tokens,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MachineUsage {
    pub id: String,
    pub name: String,
    pub hue: &'static str,
    pub is_offline: bool,
    pub state: String,
    pub last_report_ms: f64,
    pub amount: Amount,
    /// The amount of each app of the rows
    apps: [Amount; USAGE_APPS.len() + 1],
    pub value: Number,
    pub share: f64,
}

impl MachineUsage {
    fn new(index: usize, machine: &Machine) -> Result<Self, BadReply> {
        let (at, is_offline) = (machine.last_report_ms, machine.state == "offline");
        let state = if is_offline && at > 0.0 {
            format!("Offline · seen {}, {}", format_day(at)?, format_clock(at)?)
        } else {
            machine_state_text(&machine.state).into()
        };
        Ok(Self {
            id: machine.id.clone(),
            name: machine.name.clone(),
            hue: machine_hue(index),
            is_offline,
            state,
            last_report_ms: at,
            amount: Amount::ZERO,
            apps: [Amount::ZERO; USAGE_APPS.len() + 1],
            value: Number::ZERO,
            share: 0.0,
        })
    }

    pub fn app(&self, app: &str) -> Amount {
        self.apps[app_index(app)]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppUsage {
    pub id: &'static str,
    pub label: &'static str,
    pub amount: Amount,
    pub value: Number,
    pub share: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MakerUsage {
    /// The ID is also the name.
    pub id: String,
    pub cost: Number,
    pub tokens: Number,
    pub is_priced: bool,
    /// `None` in Cost when no record of the maker has a price
    pub value: Option<Number>,
    pub share: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelUsage {
    pub model: String,
    pub app: &'static str,
    /// The IDs in the order of the rows
    pub machines: Vec<String>,
    pub cost: Option<Number>,
    pub tokens: Number,
    pub value: Option<Number>,
    pub share: Option<f64>,
}

/// The values of one bucket of the chart, by app and by machine ID
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bar {
    pub apps: HashMap<&'static str, Number>,
    pub machines: HashMap<String, Number>,
}

/// Every number of the Usage window for the machines that are on.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageView {
    pub metric: Metric,
    pub cost: Number,
    pub tokens: Number,
    /// The cost or the tokens, by the metric
    pub total: Number,
    pub machines: Vec<MachineUsage>,
    pub apps: Vec<AppUsage>,
    pub makers: Vec<MakerUsage>,
    pub models: Vec<ModelUsage>,
    /// The tokens and the cost of each part of `USAGE_PARTS`
    pub parts: [Number; 4],
    pub cost_parts: [Number; 4],
    pub savings: Number,
    pub unpriced_tokens: Number,
    pub unpriced_models: Vec<String>,
    pub unit: String,
    pub starts: Vec<f64>,
    pub bars: Vec<Bar>,
}

/// An error when a machine that is on has a last report with an impossible time, or a record with an amount that is no number.
pub fn usage_view(reply: &UsageReply, machines_on: &BTreeSet<String>, metric: Metric) -> Result<UsageView, BadReply> {
    let apps = row_apps();
    let shown = reply.machines.iter().enumerate().filter(|(_, machine)| machines_on.contains(&machine.id));
    let mut machines: Vec<MachineUsage> =
        shown.map(|(index, machine)| MachineUsage::new(index, machine)).collect::<Result<_, _>>()?;
    let mut total = Amount::ZERO;
    let mut app_amounts = [Amount::ZERO; USAGE_APPS.len() + 1];
    let mut makers: Vec<MakerUsage> = Vec::new();
    let mut models: Vec<ModelUsage> = Vec::new();
    let mut bars = vec![Bar::default(); reply.starts.len()];
    let (mut parts, mut cost_parts, mut savings) = ([Number::ZERO; 4], [Number::Float(0.0); 4], Number::ZERO);
    let mut unpriced_models: Vec<String> = Vec::new();
    for record in &reply.records {
        let machine = machines.iter_mut().find(|machine| machine.id == record.machine_id);
        let bar = usize::try_from(record.bucket).ok().and_then(|bucket| bars.get_mut(bucket));
        let (Some(machine), Some(bar)) = (machine, bar) else { continue };
        let (token_parts, price) = record.amounts.as_ref().map_err(Clone::clone)?;
        let app = app_index(&record.app);
        let tokens = sum(*token_parts);
        let known = if let Price::Known(cost) = price { Some(cost) } else { None };
        let spent = known.map_or(Number::ZERO, |cost| cost.total);
        for amount in [&mut total, &mut machine.amount, &mut machine.apps[app], &mut app_amounts[app]] {
            amount.add(tokens, price);
        }
        let value = if metric == Metric::Cost { spent } else { tokens };
        *bar.apps.entry(apps[app]).or_insert(Number::ZERO) += value;
        *bar.machines.entry(machine.id.clone()).or_insert(Number::ZERO) += value;

        let maker = find_or_add(&mut makers, |maker| maker.id == record.maker, || MakerUsage::new(&record.maker));
        maker.cost += spent;
        maker.tokens += tokens;
        maker.is_priced |= *price != Price::Missing;

        let is_model = |model: &ModelUsage| model.model == record.model && model.app == apps[app];
        let model = find_or_add(&mut models, is_model, || ModelUsage::new(&record.model, apps[app]));
        if !model.machines.contains(&machine.id) {
            model.machines.push(machine.id.clone());
        }
        model.tokens += tokens;
        add_parts(&mut parts, token_parts);
        if let Some(cost) = known {
            model.cost = Some(model.cost.unwrap_or(Number::ZERO) + spent);
            savings += cost.savings;
            add_parts(&mut cost_parts, &cost.parts);
        } else if !unpriced_models.contains(&record.model) {
            unpriced_models.push(record.model.clone());
        }
    }
    let value = total.value(metric);
    let share = |item: Number| if value == Number::ZERO { 0.0 } else { item.ratio(value) };
    for machine in &mut machines {
        machine.value = machine.amount.value(metric);
        machine.share = share(machine.value);
    }
    let app_rows =
        apps.into_iter().zip(app_amounts).filter(|(_, amount)| amount.tokens > Number::ZERO).map(|(id, amount)| {
            let value = amount.value(metric);
            AppUsage { id, label: activity_app_label(id), amount, value, share: share(value) }
        });
    makers.retain(|maker| maker.tokens > Number::ZERO);
    for maker in &mut makers {
        maker.value = if metric == Metric::Tokens { Some(maker.tokens) } else { maker.is_priced.then_some(maker.cost) };
        maker.share = maker.value.map(share);
    }
    makers.sort_by(|a, b| {
        let last = |maker: &MakerUsage| (maker.id == USAGE_OTHER_MAKER, maker.value.is_none());
        let size = |maker: &MakerUsage| maker.value.unwrap_or(maker.tokens);
        last(a).cmp(&last(b)).then(size(b).cmp(&size(a))).then_with(|| a.id.cmp(&b.id))
    });
    let place = |id: &String| machines.iter().position(|machine| machine.id == *id);
    for model in &mut models {
        model.machines.sort_by_key(place);
        model.value = if metric == Metric::Tokens { Some(model.tokens) } else { model.cost };
        model.share = model.value.map(share);
    }
    models.sort_by(|a, b| {
        let size = |model: &ModelUsage| model.value.unwrap_or(Number::ZERO);
        a.value.is_none().cmp(&b.value.is_none()).then(size(b).cmp(&size(a)))
    });
    Ok(UsageView {
        metric,
        cost: total.cost,
        tokens: total.tokens,
        total: value,
        machines,
        apps: app_rows.collect(),
        makers,
        models,
        parts,
        cost_parts,
        savings,
        unpriced_tokens: total.unpriced_tokens,
        unpriced_models,
        unit: reply.unit.clone(),
        starts: reply.starts.clone(),
        bars,
    })
}

fn add_parts(sums: &mut [Number; 4], parts: &[Number; 4]) {
    for (sum, part) in sums.iter_mut().zip(parts) {
        *sum += *part;
    }
}

fn find_or_add<T>(items: &mut Vec<T>, is_it: impl Fn(&T) -> bool, new: impl FnOnce() -> T) -> &mut T {
    let index = items.iter().position(is_it).unwrap_or(items.len());
    if index == items.len() {
        items.push(new());
    }
    &mut items[index]
}

impl MakerUsage {
    fn new(id: &str) -> Self {
        Self { id: id.into(), cost: Number::ZERO, tokens: Number::ZERO, is_priced: false, value: None, share: None }
    }
}

impl ModelUsage {
    fn new(model: &str, app: &'static str) -> Self {
        Self {
            model: model.into(),
            app,
            machines: Vec::new(),
            cost: None,
            tokens: Number::ZERO,
            value: None,
            share: None,
        }
    }
}

/// The text in place of the number, and the tooltip of a value cell
pub type ValueCell = (Option<&'static str>, Option<String>);

/// The value cell of an app row: in Cost `Unpriced` for a row whose tokens all have no price, and only a tooltip for some unpriced tokens.
pub fn usage_app_value(amount: &Amount, metric: Metric) -> Result<ValueCell, BadReply> {
    if metric != Metric::Cost || amount.unpriced_tokens == Number::ZERO {
        return Ok((None, None));
    }
    let tokens = format_tokens(amount.unpriced_tokens.float())?;
    Ok(if amount.is_priced {
        (None, Some(format!("Without {tokens} unpriced tokens")))
    } else {
        (Some("Unpriced"), Some(format!("{tokens} tokens with no price")))
    })
}

/// The value cell of a machine row: `No data` for an offline machine with no tokens whose last report is before the period, else as for an app.
pub fn usage_machine_value(machine: &MachineUsage, view: &UsageView) -> Result<ValueCell, BadReply> {
    let is_before = view.starts.first().is_some_and(|start| machine.last_report_ms < *start);
    if machine.is_offline && machine.amount.tokens == Number::ZERO && is_before {
        return Ok((Some("No data"), Some(format!("No report from {} in this period", machine.name))));
    }
    usage_app_value(&machine.amount, view.metric)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRow {
    pub id: String,
    pub app: &'static str,
    pub title: String,
    /// The index in the machines of the view
    pub machine: usize,
    pub value: Number,
    pub cost: Number,
    pub tokens: Number,
    pub is_unpriced: bool,
    pub share: f64,
}

/// The rest of the totals of the shown machines
#[derive(Clone, Debug, PartialEq)]
pub struct OtherSessions {
    pub label: String,
    pub tip: String,
    pub value: Number,
    pub cost: Number,
    pub tokens: Number,
    pub share: f64,
    /// How many more sessions a click shows: at most `USAGE_SESSION_ROWS`, 0 when the reply has no other session with a value
    pub next: usize,
}

/// The rows of the Sessions section, and its Other row
pub type SessionsSection = (Vec<SessionRow>, Option<OtherSessions>);

/// The Sessions section for the machines of the view: the `shown` sessions with the highest value (ties go to the title, then the ID), then an
/// Other row with the rest of the totals, so the rows add up to the totals. `None` when no shown machine has a session in the period. An error
/// when a session of a shown machine has an amount that is no number.
pub fn usage_sessions(
    reply: &UsageReply,
    view: &UsageView,
    metric: Metric,
    shown: usize,
) -> Result<Option<SessionsSection>, BadReply> {
    let machines = view.machines.iter();
    let count =
        machines.map(|machine| reply.session_counts.get(&machine.id).copied().unwrap_or(0.0)).sum::<f64>() as i64;
    if count == 0 {
        return Ok(None);
    }
    let metric_value = |cost: Number, tokens: Number| if metric == Metric::Cost { cost } else { tokens };
    let share = |value: Number| if view.total == Number::ZERO { 0.0 } else { value.ratio(view.total) };
    let mut rows = Vec::new();
    for session in &reply.sessions {
        let Some(machine) = view.machines.iter().position(|machine| machine.id == session.machine_id) else { continue };
        let tokens = session.tokens.clone()?;
        let value = metric_value(session.cost, tokens);
        if value > Number::ZERO {
            rows.push(SessionRow {
                id: session.id.clone(),
                app: row_apps()[app_index(&session.app)],
                title: session.title.clone(),
                machine,
                value,
                cost: session.cost,
                tokens,
                is_unpriced: session.is_unpriced,
                share: share(value),
            });
        }
    }
    rows.sort_by(|a, b| b.value.cmp(&a.value).then_with(|| (&a.title, &a.id).cmp(&(&b.title, &b.id))));
    let ready = rows.len();
    rows.truncate(shown);
    let more = count - rows.len() as i64;
    // The member sessions cover the member's own hours, so the rest is never below 0.
    let rest = |all: Number, shown: Number| {
        // Infinity less infinity has no value, and counts as 0 too.
        if (all - shown).float() > 0.0 { all - shown } else { Number::ZERO }
    };
    let cost = rest(view.cost, sum(rows.iter().map(|row| row.cost)));
    let tokens = rest(view.tokens, sum(rows.iter().map(|row| row.tokens)));
    let value = metric_value(cost, tokens);
    let mut untied = false;
    for has_some in view.machines.iter().filter_map(|machine| reply.untied.get(&machine.id)) {
        untied = has_some.clone()?;
        if untied {
            break;
        }
    }
    let other = (more > 0 || untied && value > Number::ZERO).then(|| {
        let sessions = format!("{more} more session{}", if more == 1 { "" } else { "s" });
        OtherSessions {
            // With no other session, the row holds only the usage with no session.
            label: if more != 0 { format!("Other sessions ({more})") } else { "Usage with no session".into() },
            tip: match (untied, more != 0) {
                (true, true) => format!("{sessions}, and usage that ASB cannot tie to a session"),
                (true, false) => "Usage that ASB cannot tie to a session".into(),
                (false, _) => sessions,
            },
            value,
            cost,
            tokens,
            share: share(value),
            next: USAGE_SESSION_ROWS.min(ready - rows.len()),
        }
    });
    Ok(Some((rows, other)))
}

/// The machines that are on after a chip click. The last machine that is on stays on.
pub fn usage_toggle(machines_on: &BTreeSet<String>, machine_id: &str) -> BTreeSet<String> {
    let mut changed = machines_on.clone();
    if !changed.remove(machine_id) {
        changed.insert(machine_id.into());
    }
    if changed.is_empty() { machines_on.clone() } else { changed }
}

/// An arc of the round chart. The angles are degrees from the right, clockwise.
#[derive(Clone, Debug, PartialEq)]
pub struct Arc {
    /// The machine, and the app on the outer ring
    pub machine: String,
    pub app: Option<&'static str>,
    pub label: String,
    pub value: Number,
    pub inner: f64,
    pub outer: f64,
    pub start: f64,
    pub end: f64,
    pub color: &'static str,
}

/// The arcs of the round chart: machines on the inner ring, their apps on the outer ring, from -90 degrees, clockwise.
pub fn usage_round_arcs(view: &UsageView) -> Vec<Arc> {
    let shown: Vec<&MachineUsage> = view.machines.iter().filter(|machine| machine.value > Number::ZERO).collect();
    let total = sum(shown.iter().map(|machine| machine.value));
    let gap = if shown.len() > 1 { 1.5 } else { 0.0 };
    let available = if shown.len() > 1 { Number::Float(360.0 - gap * shown.len() as f64) } else { Number::Int(360) };
    let (mut arcs, mut start) = (Vec::new(), -90.0);
    for machine in shown {
        let span = (available * machine.value).ratio(total);
        if span >= 0.5 {
            arcs.push(Arc {
                machine: machine.id.clone(),
                app: None,
                label: machine.name.clone(),
                value: machine.value,
                inner: 109.0,
                outer: 131.0,
                start,
                end: start + span,
                color: machine.hue,
            });
        }
        let apps: Vec<(&'static str, Number)> = row_apps()
            .into_iter()
            .map(|app| (app, machine.app(app).value(view.metric)))
            .filter(|(_, value)| *value > Number::ZERO)
            .collect();
        let app_span = span - 0.6 * apps.len().saturating_sub(1) as f64;
        let mut app_start = start;
        for (app, value) in apps {
            let part = app_span * value.float() / machine.value.float();
            if part >= 0.5 {
                arcs.push(Arc {
                    machine: machine.id.clone(),
                    app: Some(app),
                    label: format!("{} on {}", activity_app_label(app), machine.name),
                    value,
                    inner: 134.0,
                    outer: 146.0,
                    start: app_start,
                    end: app_start + part,
                    color: activity_app_color(app),
                });
            }
            app_start += part + 0.6;
        }
        start += span + gap;
    }
    arcs
}

/// `size * 10 ** exponent >= limit` for a whole size and a limit that is so large that it is whole too
fn whole_reaches(size: f64, exponent: usize, limit: f64) -> bool {
    let (whole, limit) = (format!("{size}{:0<exponent$}", ""), format!("{limit:.0}"));
    (whole.len(), whole) >= (limit.len(), limit)
}

/// The step and the labels of the chart axis: 3 or 4 gridlines at multiples of the smallest round step (1, 2, 2.5, or 5 times a power of 10)
/// whose fourth line reaches the largest value; 3 lines when the third reaches it. An error for a value or a label near the limits of a float: the
/// counts of a group member can add up to one.
pub fn usage_axis(largest: f64, metric: Metric) -> Result<(f64, Vec<String>), BadReply> {
    let (mut step, mut lines) = (1.0, 3);
    if largest > 0.0 {
        if largest / 4.0 == 0.0 {
            return Err(BadReply("ValueError: math domain error".into()));
        }
        let exponent = (largest / 4.0).log10().floor();
        // Python has an `int` for each step but 2.5 times the power, and a float is not exact from 5e22 up.
        let is_exact = |size: f64| (22.0..400.0).contains(&exponent) && size.fract() == 0.0;
        let value = |size: f64| {
            let decimal = |size: f64| format!("{size}e{exponent}").parse().unwrap_or(f64::INFINITY);
            if is_exact(size) {
                decimal(size)
            } else {
                size * if exponent < 0.0 { power(10.0, exponent) } else { decimal(1.0) }
            }
        };
        let reaches = |size: f64, count: f64, limit: f64| {
            if is_exact(size) {
                whole_reaches(size * count, exponent as usize, limit)
            } else {
                value(size) * count >= limit
            }
        };
        let sizes = [1.0, 2.0, 2.5, 5.0, 10.0];
        let size = sizes.into_iter().find(|size| reaches(*size, 1.0, largest / 4.0 - 1e-12)).unwrap_or(10.0);
        step = value(size);
        lines = if reaches(size, 3.0, largest - 1e-9) { 3 } else { 4 };
    }
    if !(step * f64::from(lines)).is_finite() {
        return Err(BadReply("OverflowError: int too large to convert to float".into()));
    }
    let number = |value: f64| {
        let digits: f64 = py::format_general(value).parse().unwrap_or(value);
        let shown = py::group_thousands(&format!("{digits:.2}"));
        shown.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let text = |value: f64| match metric {
        Metric::Cost => format!("${}", number(value)),
        Metric::Tokens if value >= 1e9 => number(value / 1e9) + "B",
        Metric::Tokens if value >= 1e6 => number(value / 1e6) + "M",
        Metric::Tokens if value >= 1e3 => number(value / 1e3) + "K",
        Metric::Tokens => number(value),
    };
    Ok((step, (1..=lines).map(|line| text(step * f64::from(line))).collect()))
}

/// The tops of the chart end labels, all of one height, in the order of the centers: each keeps the y of its line where it can, and they move
/// apart so that no two overlap (2 px between them), inside top to bottom.
pub fn usage_end_label_tops(centers: &[f64], height: f64, top: f64, bottom: f64) -> Vec<f64> {
    const GAP: f64 = 2.0;
    let mut order: Vec<usize> = (0..centers.len()).collect();
    order.sort_by(|a, b| centers[*a].total_cmp(&centers[*b]));
    let mut tops = vec![0.0; centers.len()];
    let mut previous = top - GAP;
    for index in &order {
        tops[*index] = (centers[*index] - height / 2.0).max(previous + GAP);
        previous = tops[*index] + height;
    }
    let mut limit = bottom;
    for index in order.into_iter().rev() {
        tops[index] = tops[index].min(limit - height).max(top);
        limit = tops[index] - GAP;
    }
    tops
}

/// The colors of the token parts: a ramp of the accent in OKLCH (cache read, cache write, uncached input, output) in even lightness steps from the
/// floor to the accent. The floor is the lowest lightness from 0.30 up (0.005 steps) at which the cache read color has 3:1 on the window. Chroma
/// scales with lightness; the output step is the accent itself.
pub fn usage_token_ramp(accent: &str, window: &str) -> [String; 4] {
    let (accent_lightness, a, b) = oklab(accent);
    let (chroma, hue) = (hypot(&[a, b]), py::floor_rem(b.atan2(a).to_degrees(), 360.0));
    let step = |lightness: f64| {
        let chroma = if accent_lightness != 0.0 { chroma * lightness / accent_lightness } else { 0.0 };
        oklch_color(lightness, chroma, hue)
    };
    let mut floor = 0.30;
    while contrast(&step(floor), window) < 3.0 && floor < 1.0 {
        floor = py::round_digits(floor + 0.005, 3);
    }
    let part = |index: f64| step(floor + index * (accent_lightness - floor) / 3.0);
    [part(0.0), part(1.0), part(2.0), accent.into()]
}

fn unpriced_models_text(view: &UsageView) -> String {
    let count = view.unpriced_models.len();
    format!("without {count} unpriced model{}", if count == 1 { "" } else { "s" })
}

/// The third center line of the ring: `still reading` while a scan runs, `2 of 3 machines` while some machines are off, and
/// `without 1 unpriced model` in Cost when the view has unpriced tokens, joined by ` · `. The words of a part are joined with no-break spaces, so
/// the line breaks only at ` · `.
pub fn usage_ring_note(view: &UsageView, is_scanning: bool, shown: usize, total: usize) -> String {
    let parts = [
        is_scanning.then(|| "still reading".into()),
        (shown < total).then(|| format!("{shown} of {total} machines")),
        (view.metric == Metric::Cost && view.unpriced_tokens > Number::ZERO).then(|| unpriced_models_text(view)),
    ];
    parts.into_iter().flatten().map(|part| part.replace(' ', "\u{a0}")).collect::<Vec<_>>().join(" · ")
}

/// The dim line under the Totals Cost: `if paid at API prices`, then the unpriced models when the period has unpriced tokens (in either metric).
pub fn usage_cost_basis(view: &UsageView) -> String {
    let basis = "if paid at API prices";
    if view.unpriced_tokens > Number::ZERO {
        format!("{basis} · {}", unpriced_models_text(view))
    } else {
        basis.into()
    }
}

/// The lines of facts joined by ` · ` in at most the width (`measure` gives a text width): a line breaks only between two facts, and the ` · ` at a
/// break is dropped.
pub fn facts_lines(facts: &[&str], width: f64, measure: impl Fn(&str) -> f64) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for fact in facts {
        let longer = lines.last().map(|line| format!("{line} · {fact}")).filter(|line| measure(line) <= width);
        match (lines.last_mut(), longer) {
            (Some(line), Some(longer)) => *line = longer,
            _ => lines.push((*fact).into()),
        }
    }
    lines
}

pub fn usage_unpriced_note(view: &UsageView) -> Result<String, BadReply> {
    let count = view.unpriced_models.len();
    if view.metric != Metric::Cost || view.unpriced_tokens <= Number::ZERO {
        return Ok(String::new());
    }
    let plural = if count == 1 { "" } else { "s" };
    let tokens = format_tokens(view.unpriced_tokens.float())?;
    Ok(format!("{count} unpriced model{plural}: {tokens} tokens not in the cost."))
}

/// The line about the price list: the `prices` of the reply
pub fn usage_prices_text(prices: Option<&Row>) -> Result<String, BadReply> {
    let empty = Row::new();
    let prices = prices.unwrap_or(&empty);
    let fetched = prices.millis("fetchedAtMs").filter(|at| *at != 0.0);
    Ok(match (prices.text("status"), fetched) {
        ("fresh" | "cached", Some(at)) => {
            let source = Some(prices.text("source")).filter(|source| !source.is_empty()).unwrap_or("LiteLLM");
            format!("Prices: {source}, {}", format_day(at)?)
        }
        ("loading", _) => "Prices: loading".into(),
        _ => "Prices: not available".into(),
    })
}

/// The line about the scan of the logs: the `scan` of the reply. Empty when it is complete.
pub fn usage_scan_text(scan: Option<&Row>) -> String {
    let Some(scan) = scan.filter(|scan| scan.contains_key("complete") && !scan.truthy("complete")) else {
        return String::new();
    };
    // A member can send counts with a fraction.
    let count = |key| scan.get(key).and_then(Number::of).filter(|count| *count != Number::ZERO);
    let Some(files) = count("files") else { return "Reading usage".into() };
    let scanned = count("scannedFiles").unwrap_or(Number::ZERO);
    format!("Reading usage: {} of {} files", scanned.grouped(), files.grouped())
}
