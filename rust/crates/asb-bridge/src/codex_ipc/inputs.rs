//! The user inputs of a Codex task, from the state of its conversation in the app.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::Value;

use crate::zod::{self, Field, Schema, list_of};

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
fn all_turns(turns: Option<&Value>, turn_history: Option<&Value>) -> Option<(Vec<Value>, bool)> {
    static TURNS: LazyLock<Schema> = LazyLock::new(|| Schema::List(turns_schema().into(), None, None));
    static KIND: LazyLock<Schema> = LazyLock::new(|| {
        Schema::Object(vec![("kind", Field::Needed(zod::text())), ("history", Field::Optional(Schema::Unknown))])
    });
    static HISTORY: LazyLock<Schema> = LazyLock::new(history_schema);
    let Value::Array(tail) = TURNS.fit(turns?)? else { return None };
    let kind = KIND.fit(turn_history?)?;
    match kind["kind"].as_str()? {
        "legacy" => return Some((tail, true)),
        "canonical" => {}
        _ => return None,
    }
    let history = HISTORY.fit(kind.get("history")?)?;
    let island = list_of(&history, "islands").last()?;
    let status = |boundary: &str| island[boundary]["status"].as_str();
    if status("newerBoundary")? != "exhausted" {
        return None;
    }
    let Some(Value::Object(entities)) = history.get("entitiesByKey") else { return None };
    let turn = |entry: &Value| entities.get(entry["value"].as_str()?).cloned();
    let mut turns = list_of(island, "entries").iter().map(turn).collect::<Option<Vec<Value>>>()?;
    // Only the app knows how it joins the items of a turn that is in both lists, so there is no guess of their order.
    // The kind of `turnId` counts too: a missing one is not `null`.
    fn id_of(turn: &Value) -> (bool, Option<&str>) {
        (turn.get("turnId").is_some(), turn["turnId"].as_str())
    }
    let known: HashSet<_> = turns.iter().map(id_of).collect();
    if tail.iter().any(|turn| known.contains(&id_of(turn))) {
        return None;
    }
    turns.extend(tail);
    Some((turns, status("olderBoundary")? == "exhausted"))
}

/// The inputs in `state.turns` and `state.turnHistory` of a conversation.
pub fn desktop_inputs(turns: Option<&Value>, turn_history: Option<&Value>) -> Inputs {
    let Some((turns, is_complete)) = all_turns(turns, turn_history) else { return Inputs::default() };
    let mut consumed: IndexMap<&str, Input> = IndexMap::new();
    for item in turns.iter().flat_map(|turn| list_of(turn, "items")) {
        let (id, client_id) = match item["type"].as_str().unwrap_or_default() {
            "userMessage" => (item["id"].as_str(), item["clientId"].as_str()),
            "steeringUserMessage" => {
                let id = item["serverUserMessageId"].as_str().filter(|id| !id.is_empty());
                (id, item["clientUserMessageId"].as_str())
            }
            _ => continue,
        };
        if let Some(id) = id {
            consumed.insert(id, Input { id: id.to_owned(), client_id: client_id.map(str::to_owned) });
        }
    }
    let all = || consumed.values().cloned().collect();
    for turn in turns.iter().rev() {
        let items = list_of(turn, "items").iter().rev();
        if let Some(item) =
            items.into_iter().find(|item| matches!(item["type"].as_str(), Some("userMessage" | "steered")))
        {
            let input = item["id"].as_str().and_then(|id| consumed.get(id));
            let latest = input.map_or(LatestInput::Unknown, |input| LatestInput::Input(input.clone()));
            return Inputs { latest, consumed: all(), ..Inputs::default() };
        }
        if turn["itemsPagination"]["hasLoadedOldest"] == false {
            return Inputs { consumed: all(), ..Inputs::default() };
        }
    }
    let latest = if is_complete { LatestInput::None } else { LatestInput::Unknown };
    Inputs { latest, consumed: all(), ..Inputs::default() }
}
