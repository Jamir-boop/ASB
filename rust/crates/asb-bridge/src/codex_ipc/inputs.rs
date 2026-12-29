//! The user inputs of a Codex task, from the state of its conversation in the app.

use std::collections::HashSet;
use std::sync::LazyLock;

use asb_core::js::{Lossless, Units};
use indexmap::IndexMap;

use crate::zod::{self, Field, Schema, list_of, text_of, units_of};

/// An input that the task has. `client_id` is the ID that the sender gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub id: String,
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LatestInput {
    /// `undefined`: the state does not tell it.
    #[default]
    Unknown,
    /// `null`: the task has no input.
    None,
    Input(Input),
}

/// An input that was never read. The reason is the one of the agy host, so that the sender gets a clear receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithdrawnInput {
    pub input: Input,
    pub reason: Option<String>,
}

/// What a host knows about the inputs of its task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    pub latest: LatestInput,
    pub consumed: Vec<Input>,
    pub lost: Vec<Input>,
    pub withdrawn: Vec<WithdrawnInput>,
}

fn turns_schema() -> Schema {
    let id = |name| (name, Field::Optional(Schema::Nullable(zod::text().into())));
    let item = Schema::Object(vec![
        ("type", Field::Needed(zod::text())),
        ("id", Field::Needed(zod::text())),
        id("clientId"),
        id("clientUserMessageId"),
        id("serverUserMessageId"),
    ]);
    let pagination = Schema::Object(vec![("hasLoadedOldest", Field::Optional(Schema::Bool))]);
    Schema::Object(vec![
        id("turnId"),
        ("items", Field::Needed(Schema::List(item.into(), None, None))),
        ("itemsPagination", Field::Optional(pagination)),
    ])
}

fn history_schema() -> Schema {
    let list = |schema: Schema| Field::Needed(Schema::List(schema.into(), None, None));
    let boundary = || Field::Needed(Schema::Object(vec![("status", Field::Needed(zod::text()))]));
    let island = Schema::Object(vec![
        ("entries", list(Schema::Object(vec![("value", Field::Needed(zod::text()))]))),
        ("olderBoundary", boundary()),
        ("newerBoundary", boundary()),
    ]);
    Schema::Object(vec![
        ("entitiesByKey", Field::Needed(Schema::Record(turns_schema().into()))),
        ("islands", list(island)),
    ])
}

/// The turns in their order, and if the first turn is the start of the task.
fn all_turns(turns: Option<&Lossless>, turn_history: Option<&Lossless>) -> Option<(Vec<Lossless>, bool)> {
    static TURNS: LazyLock<Schema> = LazyLock::new(|| Schema::List(turns_schema().into(), None, None));
    static KIND: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("kind", Field::Needed(zod::text())), ("history", Field::Optional(Schema::Unknown))])
    });
    static HISTORY: LazyLock<Schema> = LazyLock::new(history_schema);
    let Lossless::Array(tail) = TURNS.fit(turns?)? else { return None };
    let kind = KIND.fit(turn_history?)?;
    match text_of(&kind, "kind")?.as_str() {
        "legacy" => return Some((tail, true)),
        "canonical" => {}
        _ => return None,
    }
    let history = HISTORY.fit(kind.get("history")?)?;
    let island = list_of(&history, "islands").last()?;
    let status = |boundary| text_of(island.get(boundary)?, "status");
    if status("newerBoundary")? != "exhausted" {
        return None;
    }
    let Some(Lossless::Object(entities)) = history.get("entitiesByKey") else { return None };
    let turn = |entry: &Lossless| entities.get(units_of(entry, "value")?).cloned();
    let mut turns = list_of(island, "entries").iter().map(turn).collect::<Option<Vec<Lossless>>>()?;
    // Only the app knows how it joins the items of a turn that is in both lists, so there is no guess of their order.
    // The kind of `turnId` counts too: a missing one is not `null`.
    fn id_of(turn: &Lossless) -> (bool, Option<&Units>) {
        (turn.get("turnId").is_some(), units_of(turn, "turnId"))
    }
    let known: HashSet<_> = turns.iter().map(id_of).collect();
    if tail.iter().any(|turn| known.contains(&id_of(turn))) {
        return None;
    }
    turns.extend(tail);
    Some((turns, status("olderBoundary")? == "exhausted"))
}

/// The inputs in `state.turns` and `state.turnHistory` of a conversation.
pub fn desktop_inputs(turns: Option<&Lossless>, turn_history: Option<&Lossless>) -> Inputs {
    let Some((turns, is_complete)) = all_turns(turns, turn_history) else { return Inputs::default() };
    let mut consumed: IndexMap<Units, Input> = IndexMap::new();
    let kind = |item| text_of(item, "type").unwrap_or_default();
    for item in turns.iter().flat_map(|turn| list_of(turn, "items")) {
        let (id, client_id) = match &*kind(item) {
            "userMessage" => (units_of(item, "id"), text_of(item, "clientId")),
            "steeringUserMessage" => {
                let id = units_of(item, "serverUserMessageId").filter(|id| !id.is_empty());
                (id, text_of(item, "clientUserMessageId"))
            }
            _ => continue,
        };
        if let Some(id) = id {
            consumed.insert(id.clone(), Input { id: id.to_string_lossy(), client_id });
        }
    }
    let all = || consumed.values().cloned().collect();
    for turn in turns.iter().rev() {
        let items = list_of(turn, "items").iter().rev();
        if let Some(item) = items.into_iter().find(|item| matches!(&*kind(item), "userMessage" | "steered")) {
            let input = units_of(item, "id").and_then(|id| consumed.get(id));
            let latest = input.map_or(LatestInput::Unknown, |input| LatestInput::Input(input.clone()));
            return Inputs { latest, consumed: all(), ..Inputs::default() };
        }
        let has_oldest = turn.get("itemsPagination").and_then(|pagination| pagination.get("hasLoadedOldest"));
        if has_oldest == Some(&Lossless::Bool(false)) {
            return Inputs { consumed: all(), ..Inputs::default() };
        }
    }
    let latest = if is_complete { LatestInput::None } else { LatestInput::Unknown };
    Inputs { latest, consumed: all(), ..Inputs::default() }
}
