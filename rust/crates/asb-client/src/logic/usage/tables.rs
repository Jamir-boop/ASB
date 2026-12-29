//! The Models and the Sessions table without widgets: their columns, and what each cell shows.

use super::window::{Look, MachineDot, Width};
use super::{Metric, ModelUsage, SessionRow, SessionsSection, UsageView};
use crate::logic::activity_text::{ActivityPalette, activity_app_label, format_cost, format_share, format_tokens};
use crate::logic::colors::{contrast_floor, mix_color};
use crate::logic::row::BadReply;
use crate::logic::usage::number::Number;

/// What a column shows
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell {
    /// The model or the session
    Name,
    App,
    /// The machines of a model or the machine of a session
    Machine,
    Cost,
    Share,
    Tokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    Models,
    Sessions,
}

/// The columns of both tables: the ranked measure (Cost in Cost, Tokens in Tokens), its share, then the other measure. The small layout has no
/// machine and share columns.
pub fn columns(metric: Metric, width: Width) -> &'static [Cell] {
    match (metric, width.is_small()) {
        (Metric::Cost, false) => &[Cell::Name, Cell::App, Cell::Machine, Cell::Cost, Cell::Share, Cell::Tokens],
        (Metric::Tokens, false) => &[Cell::Name, Cell::App, Cell::Machine, Cell::Tokens, Cell::Share, Cell::Cost],
        (Metric::Cost, true) => &[Cell::Name, Cell::App, Cell::Cost, Cell::Tokens],
        (Metric::Tokens, true) => &[Cell::Name, Cell::App, Cell::Tokens, Cell::Cost],
    }
}

/// The measure that ranks the rows
pub fn ranked(metric: Metric) -> Cell {
    match metric {
        Metric::Cost => Cell::Cost,
        Metric::Tokens => Cell::Tokens,
    }
}

/// A column head. The head of the ranked measure has an arrow, and the share head names its measure.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadPlan {
    pub title: String,
    pub is_ranked: bool,
    pub expands: bool,
    pub xalign: f32,
}

pub fn head(table: Table, cell: Cell, metric: Metric) -> HeadPlan {
    let title = match (cell, table) {
        (Cell::Name, Table::Models) => "Model".into(),
        (Cell::Name, Table::Sessions) => "Session".into(),
        (Cell::App, _) => "App".into(),
        (Cell::Machine, Table::Models) => "Machines".into(),
        (Cell::Machine, Table::Sessions) => "Machine".into(),
        (Cell::Cost, _) => "Cost".into(),
        (Cell::Tokens, _) => "Tokens".into(),
        (Cell::Share, _) => format!("Share of {}", metric.word()),
    };
    let (is_measure, is_ranked) = (matches!(cell, Cell::Cost | Cell::Tokens), cell == ranked(metric));
    HeadPlan {
        title,
        is_ranked,
        expands: !is_ranked && cell != Cell::Share,
        xalign: if is_measure { 1.0 } else { 0.0 },
    }
}

/// `44.4% of the tokens`: the share bar tooltip and the end of a row sentence
fn share_text(share: f64, metric: Metric) -> String {
    format!("{} of the {}", format_share(share), metric.word())
}

/// A cost, or the dim word `Unpriced`
#[derive(Clone, Debug, PartialEq)]
pub struct CostCell {
    pub text: String,
    pub is_number: bool,
}

impl CostCell {
    fn new(cost: Option<Number>) -> Self {
        Self { text: format_cost(cost.map(Number::float)), is_number: cost.is_some() }
    }
}

/// The share cell
#[derive(Clone, Debug, PartialEq)]
pub struct ShareCell {
    pub fraction: f64,
    pub text: String,
    pub tooltip: String,
}

impl ShareCell {
    fn new(fraction: f64, metric: Metric) -> Self {
        Self { fraction, text: format_share(fraction), tooltip: share_text(fraction, metric) }
    }
}

/// The slots of the machines cell: one for each shown machine, in machine order, and if the machine used the model
pub type Slots = Vec<(MachineDot, bool)>;

#[derive(Clone, Debug, PartialEq)]
pub struct ModelPlan {
    pub model: String,
    pub app: &'static str,
    pub cost: CostCell,
    pub tokens: String,
    pub slots: Slots,
    /// `None` for a model with no price in Cost
    pub share: Option<ShareCell>,
}

pub fn model_plan(model: &ModelUsage, view: &UsageView) -> Result<ModelPlan, BadReply> {
    let slot = |machine| {
        let dot = MachineDot::of(machine);
        let is_used = model.machines.contains(&dot.id);
        (dot, is_used)
    };
    Ok(ModelPlan {
        model: model.model.clone(),
        app: model.app,
        cost: CostCell::new(model.cost),
        tokens: format_tokens(model.tokens.float())?,
        slots: view.machines.iter().map(slot).collect(),
        share: model.share.map(|share| ShareCell::new(share, view.metric)),
    })
}

/// Zero-width spaces permit breaks at model separators, never inside the words.
pub fn breakable_model(model: &str) -> String {
    let mut text = String::with_capacity(model.len());
    for char in model.chars() {
        text.push(char);
        if matches!(char, '/' | '.' | ':') {
            text.push('\u{200b}');
        }
    }
    text
}

/// The names of the machines that used the model
pub fn slots_text(slots: &Slots) -> String {
    let names = slots.iter().filter(|(_, is_used)| *is_used).map(|(machine, _)| machine.full_name());
    names.collect::<Vec<_>>().join(", ")
}

/// The machines above the Models table. Another key makes the cells of the machines again.
pub type MachinesKey = (Vec<MachineDot>, f64);

pub fn machines_key(view: &UsageView, scale: f64) -> MachinesKey {
    (view.machines.iter().map(MachineDot::of).collect(), scale)
}

/// The part of a session that counts in a key. As in 1.26.0, a change of only its share does not.
type SessionKey = (String, &'static str, String, Option<String>, [Number; 3], bool);

/// The Sessions table is built again only for another key.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionsKey {
    columns: &'static [Cell],
    machines: MachinesKey,
    colors: [String; 3],
    rows: Vec<SessionKey>,
    other: Option<super::OtherSessions>,
}

impl SessionsKey {
    pub fn new(section: &SessionsSection, view: &UsageView, look: &Look) -> Self {
        let row = |row: &SessionRow| {
            let machine = view.machines.get(row.machine).map(|machine| machine.id.clone());
            let numbers = [row.value, row.cost, row.tokens];
            (row.id.clone(), row.app, row.title.clone(), machine, numbers, row.is_unpriced)
        };
        let palette = look.palette;
        Self {
            columns: columns(look.metric, look.width),
            machines: machines_key(view, look.scale),
            colors: [&palette.accent, &palette.track, &palette.dim].map(String::clone),
            rows: section.0.iter().map(row).collect(),
            other: section.1.clone(),
        }
    }
}

/// A row of the Sessions table. A screen reader reads it as its sentence.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionPlan {
    pub title: String,
    pub sentence: String,
    pub tooltip: String,
    /// The app and the machine: the rest row has none
    pub place: Option<(&'static str, MachineDot)>,
    pub share: ShareCell,
    pub bar_color: String,
    pub cost: CostCell,
    pub tokens: String,
    /// The rest row with more sessions: the name of its button that shows them
    pub more: Option<String>,
}

/// The rest row bar: the dim text mixed 50 % toward the track, moved toward the dim color until it has 3:1 on the window.
fn rest_color(palette: &ActivityPalette) -> String {
    contrast_floor(&mix_color(&palette.dim, &palette.track, 0.5), &palette.dim, &palette.win, 3.0)
}

pub fn session_plans(section: &SessionsSection, view: &UsageView, look: &Look) -> Result<Vec<SessionPlan>, BadReply> {
    let (palette, metric) = (look.palette, look.metric);
    let sentence = |facts: &[&str], value: Number, share: f64| {
        let end = [metric.show(value)?, share_text(share, metric)];
        Ok::<_, BadReply>(facts.iter().copied().chain(end.iter().map(String::as_str)).collect::<Vec<_>>().join(", "))
    };
    let mut plans = Vec::with_capacity(section.0.len() + 1);
    for row in &section.0 {
        let Some(machine) = view.machines.get(row.machine).map(MachineDot::of) else { continue };
        // A session with no priced tokens reads Unpriced, dim, as an unpriced model in the Models table.
        let is_unpriced = row.is_unpriced && row.cost == Number::ZERO;
        plans.push(SessionPlan {
            sentence: sentence(&[&row.title, activity_app_label(row.app), &machine.name], row.value, row.share)?,
            title: row.title.clone(),
            tooltip: row.title.clone(),
            place: Some((row.app, machine)),
            share: ShareCell::new(row.share, metric),
            bar_color: palette.accent.clone(),
            cost: CostCell::new((!is_unpriced).then_some(row.cost)),
            tokens: format_tokens(row.tokens.float())?,
            more: None,
        });
    }
    if let Some(other) = &section.1 {
        let plural = if other.next == 1 { "" } else { "s" };
        plans.push(SessionPlan {
            sentence: sentence(&[&other.label], other.value, other.share)?,
            title: other.label.clone(),
            tooltip: other.tip.clone(),
            place: None,
            share: ShareCell::new(other.share, metric),
            bar_color: rest_color(palette),
            cost: CostCell::new(Some(other.cost)),
            tokens: format_tokens(other.tokens.float())?,
            more: (other.next > 0).then(|| format!("Show {} more session{plural}", other.next)),
        });
    }
    Ok(plans)
}
