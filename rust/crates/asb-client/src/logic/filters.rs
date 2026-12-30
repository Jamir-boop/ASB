//! Which cards the board shows, in which order and columns, and the Filters popover with its chips.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};

use serde_json::{Value, json};

use super::cards::bridge::objects;
use super::cards::{MORE_ID, RowMark, STATES, app_name, attention_indicator, is_true, state_name_word};
use super::py;
use super::row::{Row, RowRead};

const PREFIXES: [(&str, &str); 8] = [
    ("cl", "claude-desktop-code"),
    ("claude", "claude-desktop-code"),
    ("cx", "codex"),
    ("codex", "codex"),
    ("oc", "opencode"),
    ("opencode", "opencode"),
    ("pi", "pi"),
    ("mcode", "mcode"),
];

/// The search text to compare, and the app of a prefix such as `cx:`.
///
/// `pı:x` or `pİ:x` (a Turkish i) is a text with no prefix: the pattern of the baseline takes it as `pi:`, and its table of the apps
/// then raises a `KeyError`, so no draw of the board works.
pub fn provider_query(query: &str) -> (String, Option<&'static str>) {
    let (name, rest) = query.split_once(':').unwrap_or(("", query));
    let name = name.trim();
    let app = PREFIXES.iter().find(|(prefix, _)| name.eq_ignore_ascii_case(prefix)).map(|(_, app)| *app);
    let words = if app.is_some() { rest } else { query };
    (words.trim().to_lowercase(), app)
}

/// App order in the Filters popover and in profile chips: Codex, Claude, OpenCode, Pi, MiniMax Code. Each other app comes after them.
pub const APP_ORDER: [&str; 5] = ["codex", "claude-desktop-code", "opencode", "pi", "mcode"];

fn order_of(provider: &str) -> usize {
    APP_ORDER.iter().position(|app| *app == provider).unwrap_or(APP_ORDER.len())
}

pub fn profile_key(machine: &str, source_id: &str) -> String {
    format!("{machine}|{source_id}")
}

/// The value as a text; empty for a missing or empty one.
fn text_or_empty(row: &Row, key: &str) -> String {
    row.get(key).filter(|value| py::truthy(value)).map_or("".into(), py::str_of).into_owned()
}

fn first_text(texts: impl IntoIterator<Item = String>) -> String {
    texts.into_iter().find(|text| !text.is_empty()).unwrap_or_default()
}

/// The machine of a remote row, or "" for this machine
fn row_machine(row: &Row) -> String {
    if is_true(row, "remote") { text_or_empty(row, "machineId") } else { String::new() }
}

fn row_source_id(row: &Row) -> String {
    first_text(["sourceId", "provider"].map(|key| text_or_empty(row, key)))
}

/// A row is in the profile (machine, sourceId): remote rows use their machineId, local rows are this machine.
pub fn row_profile_key(row: &Row) -> String {
    profile_key(&row_machine(row), &row_source_id(row))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub key: String,
    pub label: String,
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppProfiles {
    pub provider: String,
    pub profiles: Vec<Profile>,
}

/// A section of the Filters popover. The machine ID of this machine is "".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineProfiles {
    pub machine: String,
    pub machine_name: String,
    pub apps: Vec<AppProfiles>,
}

/// A profile with its app
type ProfileEntry = (String, Profile);

/// The profiles by app, in the order of the apps.
fn by_app(profiles: Vec<ProfileEntry>) -> Vec<AppProfiles> {
    let mut apps: Vec<AppProfiles> = Vec::new();
    for (provider, profile) in profiles {
        match apps.iter_mut().find(|app| app.provider == provider) {
            Some(app) => app.profiles.push(profile),
            None => apps.push(AppProfiles { provider, profiles: vec![profile] }),
        }
    }
    apps.sort_by_key(|app| order_of(&app.provider));
    apps
}

/// The popover profile model: this machine first, then other machines by name. Apps follow APP_ORDER; profiles keep source order.
pub fn filter_profiles(dashboard: &Row) -> Vec<MachineProfiles> {
    let rows = || objects(dashboard.get("threads"));
    let mut seen = HashSet::new();
    let mut local = Vec::new();
    for entry in objects(dashboard.get("providers")).filter(|entry| entry.truthy("provider")) {
        if !seen.insert(entry.get("id").map_or("".into(), py::str_of).into_owned()) {
            continue;
        }
        let profile = Profile {
            key: profile_key("", &text_or_empty(entry, "id")),
            label: text_or_empty(entry, "label"),
            color: text_or_empty(entry, "color"),
        };
        local.push((text_or_empty(entry, "provider"), profile));
    }
    let local_name = rows()
        .filter(|row| !is_true(row, "remote"))
        .map(|row| text_or_empty(row, "machineName"))
        .find(|name| !name.is_empty());
    let mut machines: Vec<(String, String, Vec<ProfileEntry>)> = Vec::new();
    for row in rows().filter(|row| is_true(row, "remote")) {
        let key = row_profile_key(row);
        if !seen.insert(key.clone()) {
            continue;
        }
        let (machine, source_id, provider) = (row_machine(row), row_source_id(row), text_or_empty(row, "provider"));
        let own_name = if source_id == provider { app_name(&provider).unwrap_or(&provider) } else { &source_id };
        let label = first_text([text_or_empty(row, "sourceLabel"), own_name.to_owned()]);
        let entry = (provider, Profile { key, label, color: text_or_empty(row, "sourceColor") });
        match machines.iter_mut().find(|(known, ..)| *known == machine) {
            Some((.., entries)) => entries.push(entry),
            None => {
                let name = first_text([text_or_empty(row, "machineName"), machine.clone()]);
                machines.push((machine, name, vec![entry]));
            }
        }
    }
    machines.sort_by(|(id, name, _), (other_id, other_name, _)| (name, id).cmp(&(other_name, other_id)));
    let this_machine = MachineProfiles {
        machine: String::new(),
        machine_name: local_name.unwrap_or_else(|| "This machine".into()),
        apps: by_app(local),
    };
    let remote = machines.into_iter().map(|(machine, machine_name, mut entries)| {
        entries.sort_by(|(app, profile), (other_app, other)| {
            (order_of(app), &profile.label).cmp(&(order_of(other_app), &other.label))
        });
        MachineProfiles { machine, machine_name, apps: by_app(entries) }
    });
    [this_machine].into_iter().chain(remote).collect()
}

/// The filters of the board. An empty set of apps, states, or profiles means each of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardFilter {
    pub query: String,
    pub apps: BTreeSet<String>,
    /// Some of `STATES`
    pub states: BTreeSet<&'static str>,
    pub archived: bool,
    pub pending_only: bool,
    pub drawer_only: bool,
    /// Keys of `profile_key`
    pub profiles: BTreeSet<String>,
}

/// The rows that pass all filters, in the order of the board.
pub fn filtered_rows<'a>(dashboard: &'a Row, filter: &BoardFilter) -> Vec<&'a Row> {
    let (query, app) = provider_query(&filter.query);
    let has_app = |provider: &str| match app {
        Some(app) => provider == app,
        None => filter.apps.is_empty() || filter.apps.contains(provider),
    };
    let working_or_unread = filter.pending_only && filter.states.iter().eq(&["working"]);
    let has_state = |row: &Row| {
        let state = row.text("state");
        if working_or_unread {
            state == "working" || ["pending", "unread", "questionAttention"].iter().any(|key| row.truthy(key))
        } else {
            (if filter.states.is_empty() { STATES.contains(&state) } else { filter.states.contains(state) })
                && (!filter.pending_only || row.truthy("pending"))
        }
    };
    let has_query = |row: &Row| {
        query.is_empty() || {
            let texts = ["title", "projectName", "cwd", "providerLabel", "sourceLabel"]
                .map(|key| row.get(key).map_or("".into(), py::str_of));
            texts.join("\n").to_lowercase().contains(&query)
        }
    };
    let mut ids = HashSet::new();
    let mut rows: Vec<(SortKey, &Row)> = objects(dashboard.get("threads"))
        .filter(|row| {
            (filter.archived || !row.truthy("archived"))
                && (!filter.drawer_only || row.truthy("drawer"))
                && has_app(row.text("provider"))
                && (filter.profiles.is_empty() || filter.profiles.contains(&row_profile_key(row)))
                && has_state(row)
                && has_query(row)
        })
        // One card for each ID: the first row wins. A card in a column twice makes GTK list it twice, with no warning.
        .filter(|row| ids.insert(row.text("id")))
        .map(|row| (SortKey::of(row), row))
        .collect();
    rows.sort_by(|(key, _), (other, _)| key.compare(other));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// The place of a row in the board. The numbers have a total order, also NaN.
struct SortKey<'a> {
    is_pinned: bool,
    /// The pin index, or the group of a row that is not a pin
    group: f64,
    mark: u8,
    moment: f64,
    id: &'a str,
}

impl<'a> SortKey<'a> {
    fn of(row: &'a Row) -> Self {
        let is_pinned = row.truthy("pinned");
        let id = row.text("id");
        if is_pinned {
            return Self { is_pinned, group: row.millis("pinIndex").unwrap_or(0.0), mark: 0, moment: 0.0, id };
        }
        let is_working = row.text("state") == "working";
        let group = match row.text("state") {
            _ if row.truthy("pending") => 0.0,
            "working" => 1.0,
            "idle" | "waiting" => 2.0,
            _ => 3.0,
        };
        // Pending rows sort by the mark that the card shows: a Working ?, any other ?, !, the dot, then the rest.
        let indicator = row.truthy("pending").then(|| attention_indicator(row, true));
        let mark = match indicator {
            None => 0,
            Some(Some(RowMark::Question)) if is_working => 0,
            Some(Some(RowMark::Question)) => 1,
            Some(Some(RowMark::Alert)) => 2,
            Some(Some(RowMark::Dot)) => 3,
            Some(_) => 4,
        };
        let moment = if is_working {
            // Output changes updatedAtMs at each scan; the task start keeps a Working row in its place.
            row.millis("workingSinceMs").filter(|start| *start > 0.0).unwrap_or(0.0)
        } else {
            // A muted row waits with the Idle rows from the time of its mute, as if it had just finished.
            row.millis("updatedAtMs").unwrap_or(0.0).max(row.millis("mutedAtMs").unwrap_or(0.0))
        };
        Self { is_pinned, group, mark, moment, id }
    }

    fn compare(&self, other: &Self) -> Ordering {
        (other.is_pinned.cmp(&self.is_pinned))
            .then(self.group.total_cmp(&other.group))
            .then(self.mark.cmp(&other.mark))
            .then(other.moment.total_cmp(&self.moment))
            .then(self.id.cmp(other.id))
    }
}

/// The first `limit` rows and one More row for the rest. A limit of 0 or show_all keeps every row.
pub fn limit_rows(mut rows: Vec<&Row>, limit: usize, show_all: bool) -> Vec<Cow<'_, Row>> {
    if limit == 0 || show_all || rows.len() <= limit {
        return rows.into_iter().map(Cow::Borrowed).collect();
    }
    let rest = rows.split_off(limit);
    let mut rows: Vec<_> = rows.into_iter().map(Cow::Borrowed).collect();
    let updated = |row: &Row| row.millis("updatedAtMs").unwrap_or(0.0);
    let newest = rest.iter().max_by(|a, b| updated(a).total_cmp(&updated(b))).and_then(|row| row.get("updatedAtMs"));
    let more = json!({
        "id": MORE_ID, "provider": "", "providerLabel": "", "title": "More sessions", "state": "idle", "canOpen": false,
        "updatedAtMs": newest.unwrap_or(&json!(0)), "asbMore": rest.len(), "asbLimit": limit,
        "asbFirst": rest.first().map_or("", |row| row.text("id")),
    });
    if let Value::Object(more) = more {
        rows.push(Cow::Owned(more));
    }
    rows
}

/// The columns of the board
#[derive(Clone, Debug, PartialEq)]
pub struct PackedColumns<'a, T> {
    /// How many columns fit in the view
    pub columns: usize,
    /// How many cards fit in a column
    pub capacity: usize,
    pub parts: Vec<&'a [T]>,
}

/// The rows in columns, from top to bottom and then from left to right.
pub fn pack_columns<T>(
    rows: &[T],
    width: f64,
    height: f64,
    column_width: i32,
    row_height: i32,
) -> PackedColumns<'_, T> {
    let fits = |space: f64, size: i32| (space / f64::from(size)).floor().max(1.0) as usize;
    let capacity = fits(height - 4.0, row_height);
    PackedColumns { columns: fits(width + 12.0, column_width + 12), capacity, parts: rows.chunks(capacity).collect() }
}

/// A chip in the toolbar for one active filter value
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterChip {
    /// `pending`, `state:<state>`, `profile:<profile key>`, `archive`, or `all`
    pub key: String,
    pub label: String,
    pub detail: String,
    pub color: String,
}

/// One chip per active filter value, in toolbar order. `shown_over_limit` is the card limit, or `None` when the board does not show all cards.
pub fn filter_chips(
    filter: &BoardFilter,
    model: &[MachineProfiles],
    shown_over_limit: Option<usize>,
) -> Vec<FilterChip> {
    let chip = |key: String, label: &str, color: &str| FilterChip {
        key,
        label: label.into(),
        detail: format!("Remove filter: {label}"),
        color: color.into(),
    };
    let mut chips = Vec::new();
    if filter.pending_only {
        chips.push(chip("pending".into(), "Pending", ""));
    }
    let states = STATES.iter().filter(|state| filter.states.contains(*state));
    chips.extend(states.map(|state| chip(format!("state:{state}"), state_name_word(state), "")));
    let all = model
        .iter()
        .flat_map(|machine| machine.apps.iter().flat_map(|app| &app.profiles).map(move |profile| (machine, profile)));
    let all: Vec<_> = all.collect();
    for (_, chosen) in all.iter().filter(|(_, profile)| filter.profiles.contains(&profile.key)) {
        // Two profiles with one key both show the last one.
        let Some((machine, profile)) = all.iter().rev().find(|(_, profile)| profile.key == chosen.key) else {
            continue;
        };
        let on_machine =
            if machine.machine.is_empty() { String::new() } else { format!(" · {}", machine.machine_name) };
        let name = format!("{}{on_machine}", profile.label);
        chips.push(chip(format!("profile:{}", profile.key), &name, &profile.color));
    }
    if filter.archived {
        chips.push(chip("archive".into(), "Include archived", ""));
    }
    if let Some(limit) = shown_over_limit.filter(|limit| *limit != 0) {
        chips.push(FilterChip {
            detail: format!("Show only the first {limit} cards"),
            ..chip("all".into(), "All cards", "")
        });
    }
    chips
}
