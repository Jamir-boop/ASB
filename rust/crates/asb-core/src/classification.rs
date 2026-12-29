//! Which Codex threads are subagents, and of which thread (`src/thread-classification.mjs`).

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::js::{self, NoPrimitive, is_object};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubagentInfo {
    pub is_subagent: bool,
    /// A lone surrogate in it is U+FFFD (D-37), as in the ID of a row.
    pub parent_thread_id: String,
    pub depth: Option<f64>,
    pub agent_nickname: String,
    pub agent_role: String,
}

type Object = Map<String, Value>;

/// The first key of the object with a truthy value (`a || b`), if that value is an object.
fn object_of<'a>(object: Option<&'a Object>, keys: &[&str]) -> Option<&'a Object> {
    truthy_of(object?, keys).filter(|value| is_object(value))?.as_object()
}

fn truthy_of<'a>(object: &'a Object, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|key| object.get(*key)).find(|value| js::truthy(value))
}

fn values<'a>(object: Option<&'a Object>, keys: &'a [&str]) -> impl Iterator<Item = &'a Value> {
    keys.iter().filter_map(move |key| object?.get(*key))
}

/// The first text that is not blank, without white space at its ends.
fn first_text<'a>(values: impl IntoIterator<Item = &'a Value>) -> Result<String, NoPrimitive> {
    for value in values.into_iter().filter(|value| !value.is_null()) {
        let text = js::try_string_of(value)?;
        let text = js::trim(&text);
        if !text.is_empty() {
            return Ok(text.to_owned());
        }
    }
    Ok(String::new())
}

/// The first finite number above 0.
fn first_number<'a>(values: impl IntoIterator<Item = &'a Value>) -> Result<Option<f64>, NoPrimitive> {
    for value in values {
        let number = js::try_number_of(value)?;
        if number.is_finite() && number > 0.0 {
            return Ok(Some(number));
        }
    }
    Ok(None)
}

fn has_marker(value: &Value, markers: &[&str]) -> Result<bool, NoPrimitive> {
    let text = js::try_string_of(value)?.to_lowercase();
    Ok(markers.iter().any(|marker| text.contains(marker)))
}

struct SpawnInfo {
    has_marker: bool,
    parent_thread_id: String,
    depth: Option<f64>,
    agent_nickname: String,
    agent_role: String,
}

/// `source` is a word such as `cli`, or the JSON (as text or as an object) of a spawned agent.
fn spawn_info(source: Option<&Value>) -> Result<SpawnInfo, NoPrimitive> {
    let parsed: Option<Cow<Value>> = match source {
        Some(Value::String(text)) => {
            let text = js::trim(text);
            text.starts_with('{').then(|| js::parse(text).ok()).flatten().map(Cow::Owned)
        }
        value => value.map(Cow::Borrowed),
    };
    let parsed = parsed.as_deref().and_then(Value::as_object);
    // An array is an object with no such keys, but it still counts as one.
    let marks_agent = |object: Option<&Object>, keys: &[&str]| {
        object.and_then(|object| truthy_of(object, keys)).is_some_and(is_object)
    };
    let subagent_keys = ["subagent", "subAgent"];
    let spawn_keys = ["thread_spawn", "threadSpawn"];
    let subagent = object_of(parsed, &subagent_keys);
    // `subagent.a || subagent.b || parsed.a || parsed.b`: the first truthy value decides, also when it is no object.
    let spawn_owner = subagent.filter(|object| truthy_of(object, &spawn_keys).is_some()).or(parsed);
    let spawn = object_of(spawn_owner, &spawn_keys);
    let parent_keys = ["parent_thread_id", "parentThreadId"];
    let nickname_keys = ["agent_nickname", "agentNickname"];
    let role_keys = ["agent_role", "agentRole"];
    let mut parent_thread_id = first_text(
        values(spawn, &parent_keys).chain(values(subagent, &parent_keys)).chain(values(parsed, &parent_keys)),
    )?;
    if parent_thread_id.is_empty() {
        let text = match source {
            Some(Value::String(text)) => Cow::Borrowed(text.as_str()),
            Some(value) => Cow::Owned(js::stringify(value)),
            None => Cow::Borrowed(""),
        };
        parent_thread_id = js::trim(parent_in_text(&text)).to_owned();
    }
    Ok(SpawnInfo {
        has_marker: marks_agent(parsed, &subagent_keys)
            || marks_agent(spawn_owner, &spawn_keys)
            || source.map_or(Ok(false), |source| has_marker(source, &["subagent"]))?,
        parent_thread_id,
        depth: first_number([spawn, subagent, parsed].into_iter().flat_map(|object| values(object, &["depth"])))?,
        agent_nickname: first_text(values(spawn, &nickname_keys).chain(values(subagent, &nickname_keys)))?,
        agent_role: first_text(values(spawn, &role_keys).chain(values(subagent, &role_keys)))?,
    })
}

/// The parent ID in a text that is no complete JSON.
fn parent_in_text(text: &str) -> &str {
    static PATTERNS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        ["parent_thread_id", "parentThreadId"].map(|key| {
            Regex::new(&format!(r#""{key}"[\s\u{{feff}}--\u{{85}}]*:[\s\u{{feff}}--\u{{85}}]*"([^"]+)""#))
                .expect("a constant pattern")
        })
    });
    PATTERNS.iter().find_map(|pattern| pattern.captures(text)?.get(1)).map_or("", |id| id.as_str())
}

/// `thread` is a row of the Codex `threads` table, or a thread as JSON. The error is the one of the baseline for an object with an own `toString`.
pub fn subagent_info(thread: &Object) -> Result<SubagentInfo, NoPrimitive> {
    let source_keys = ["source", "threadSource", "thread_source"];
    let info = spawn_info(truthy_of(thread, &source_keys))?;
    let mut parent_thread_id = first_text(values(Some(thread), &["parentThreadId", "parent_thread_id"]))?;
    if parent_thread_id.is_empty() {
        parent_thread_id = info.parent_thread_id;
    }
    let or = |text: String, other: String| if text.is_empty() { other } else { text };
    let markers = ["subagent", "sub-agent", "thread_spawn", "parent_thread_id"];
    let mut source_has_marker = false;
    for value in values(Some(thread), &source_keys).filter(|value| !value.is_null()) {
        source_has_marker |= has_marker(value, &markers)?;
    }
    Ok(SubagentInfo {
        is_subagent: truthy_of(thread, &["isSubagent", "isSubAgent", "subagent", "subAgent"]).is_some()
            || !parent_thread_id.is_empty()
            || info.has_marker
            || source_has_marker,
        parent_thread_id,
        depth: first_number(values(Some(thread), &["subagentDepth", "subagent_depth"]))?.or(info.depth),
        agent_nickname: or(
            first_text(values(Some(thread), &["agentNickname", "agent_nickname", "agentNickName"]))?,
            info.agent_nickname,
        ),
        agent_role: or(first_text(values(Some(thread), &["agentRole", "agent_role"]))?, info.agent_role),
    })
}
