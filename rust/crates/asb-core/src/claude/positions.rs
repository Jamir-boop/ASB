//! The saved results of the transcripts (`src/reader-positions.mjs`). The `claude` record has the committed lifecycle of a transcript larger
//! than the tail. The `claudeTail` record has the tail result of a transcript of any size: the same state, with the row fields (folder,
//! titles, model, version, entrypoint, agent name, branch) and the pending tools as IDs, names, and times. No record has message text,
//! question text, a prompt, or tool text.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::desktop::ClaudeReader;
use super::lifecycle::{AgentLink, AgentTool, Lifecycle, MAX_ENTRIES, Shell, TurnKind};
use super::signals::{SignalState, Signals, tool_use_title};
use super::transcript::{APPEND_GUARD_BYTES, CachedRead};
use super::{lock, pattern};
use crate::data_cache::StatSignature;
use crate::js;
use crate::positions_api::{PositionRecord, PositionSection, PositionSource};
use crate::thread::{IncomingMessage, PendingTool};

const MAX_INCOMING_MESSAGES: usize = 20;

static ID: LazyLock<Regex> = LazyLock::new(|| pattern("^[A-Za-z0-9_:-]{1,160}$"));
static TOOL_NAME: LazyLock<Regex> = LazyLock::new(|| pattern("^[A-Za-z0-9_.:-]{1,200}$"));
static HIDDEN_CHAR: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\x00-\x1f\x7f-\u{9f}\p{Cf}\u{2028}\u{2029}]"));

/// The object with exactly these keys, in any order.
fn object_of<'a, const N: usize>(value: &'a Value, keys: [&str; N]) -> Option<[&'a Value; N]> {
    let map = value.as_object().filter(|map| map.len() == N)?;
    let values: Vec<&Value> = keys.iter().filter_map(|key| map.get(*key)).collect();
    values.try_into().ok()
}

/// The rows of exactly `N` values, whose first values are different IDs.
fn rows_of<'a, const N: usize, T>(value: &'a Value, read: impl Fn([&'a Value; N]) -> Option<T>) -> Option<Vec<T>> {
    let rows: Vec<[&Value; N]> = value
        .as_array()?
        .iter()
        .map(|row| row.as_array()?.iter().collect::<Vec<_>>().try_into().ok())
        .collect::<Option<_>>()?;
    let ids: HashSet<&str> = rows.iter().filter_map(|row| id_of(row[0])).collect();
    if ids.len() != rows.len() {
        return None;
    }
    rows.into_iter().map(read).collect()
}

fn id_of(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| ID.is_match(id))
}

/// A whole number of 0 or more.
fn count_of(value: &Value) -> Option<f64> {
    value.as_f64().filter(|count| count.fract() == 0.0 && *count >= 0.0)
}

fn turn_kind_of(value: &Value) -> Option<TurnKind> {
    let name = value.as_str()?;
    [TurnKind::None, TurnKind::Started, TurnKind::Complete, TurnKind::Failed, TurnKind::Cancelled]
        .into_iter()
        .find(|kind| kind.name() == name)
}

/// The lifecycle in the plain form of a saved record: numbers, booleans, fixed kinds, and rows of IDs and times. The map order is kept,
/// because a full map drops its first entry.
fn encode_lifecycle(life: &Lifecycle) -> Value {
    let number = js::number;
    let agents: Vec<Value> = life
        .agents
        .iter()
        .map(|(id, agent)| {
            json!([
                id,
                number(agent.launched_at_ms),
                number(agent.started_at_ms),
                number(agent.request_started_at_ms),
                number(agent.ended_at_ms),
                agent.kind.name(),
                agent.run_id,
                number(agent.stopped_at_ms),
            ])
        })
        .collect();
    let agent_tools: Vec<Value> = life
        .agent_tools
        .iter()
        .map(|(id, tool)| {
            json!([id, number(tool.started_at_ms), number(tool.request_started_at_ms), u8::from(tool.workflow)])
        })
        .collect();
    let wrap_ups: Vec<Value> = life.wrap_ups.iter().map(|(id, ask)| json!([id, ask])).collect();
    let shells: Vec<Value> = life
        .shells
        .iter()
        .map(|(id, shell)| json!([id, number(shell.started_at_ms), number(shell.deadline_ms)]))
        .collect();
    let shell_ends: Vec<Value> = life.shell_ends.iter().map(|(id, at_ms)| json!([id, number(*at_ms)])).collect();
    let messages: Vec<Value> =
        life.messages.iter().map(|message| json!([message.from, number(message.at_ms)])).collect();
    json!({
        "running": life.running, "startedAtMs": number(life.started_at_ms),
        "promptStartedAtMs": number(life.prompt_started_at_ms), "activityAtMs": number(life.activity_at_ms),
        "eventAtMs": number(life.event_at_ms), "kind": life.kind.name(), "finalAtMs": number(life.final_at_ms),
        "endedAtMs": number(life.ended_at_ms), "endKind": life.end_kind.name(),
        "limitResetsAtMs": number(life.limit_resets_at_ms),
        "agents": agents, "agentTools": agent_tools, "wrapUps": wrap_ups, "shells": shells, "shellEnds": shell_ends,
        "messages": messages,
    })
}

/// The lifecycle of a saved record, or `None` when one of its values is not valid.
fn decode_lifecycle(value: &Value) -> Option<Lifecycle> {
    let [
        running,
        started,
        prompt_started,
        activity,
        event,
        kind,
        last_final,
        ended,
        end_kind,
        limit_resets,
        agents,
        agent_tools,
        wrap_ups,
        shells,
        shell_ends,
        messages,
    ] = object_of(
        value,
        [
            "running",
            "startedAtMs",
            "promptStartedAtMs",
            "activityAtMs",
            "eventAtMs",
            "kind",
            "finalAtMs",
            "endedAtMs",
            "endKind",
            "limitResetsAtMs",
            "agents",
            "agentTools",
            "wrapUps",
            "shells",
            "shellEnds",
            "messages",
        ],
    )?;
    let id_text = |id: &Value| Some(id_of(id)?.to_owned());
    let agents = rows_of(agents, |[id, launched, started, request_started, ended, kind, run_id, stopped]| {
        let run_id = if run_id.is_null() { None } else { Some(id_text(run_id)?) };
        let link = AgentLink {
            launched_at_ms: launched.as_f64()?,
            started_at_ms: started.as_f64()?,
            request_started_at_ms: request_started.as_f64()?,
            ended_at_ms: ended.as_f64()?,
            kind: turn_kind_of(kind).filter(|kind| *kind != TurnKind::Started)?,
            stopped_at_ms: stopped.as_f64()?,
            run_id,
        };
        Some((id.clone(), link))
    })?;
    let agent_tools = rows_of(agent_tools, |[id, started, request_started, workflow]| {
        let workflow = workflow.as_f64().filter(|flag| *flag == 0.0 || *flag == 1.0)? == 1.0;
        let tool =
            AgentTool { started_at_ms: started.as_f64()?, request_started_at_ms: request_started.as_f64()?, workflow };
        Some((id.clone(), tool))
    })?;
    let wrap_ups = rows_of(wrap_ups, |[id, ask]| Some((id_text(id)?, count_of(ask).filter(|ask| *ask <= 2.0)? as u8)))?;
    let shells = rows_of(shells, |[id, started, deadline]| {
        Some((id_text(id)?, Shell { started_at_ms: started.as_f64()?, deadline_ms: deadline.as_f64()? }))
    })?;
    let shell_ends = rows_of(shell_ends, |[id, at_ms]| Some((id_text(id)?, at_ms.as_f64()?)))?;
    let messages: Vec<IncomingMessage> = messages
        .as_array()
        .filter(|messages| messages.len() <= MAX_INCOMING_MESSAGES)?
        .iter()
        .map(|message| {
            let [from, at_ms] = message.as_array()?.as_slice() else { return None };
            Some(IncomingMessage { from: id_text(from)?, at_ms: at_ms.as_f64()? })
        })
        .collect::<Option<_>>()?;
    Some(Lifecycle {
        running: match running {
            Value::Null => None,
            Value::Bool(running) => Some(*running),
            _ => return None,
        },
        started_at_ms: started.as_f64()?,
        prompt_started_at_ms: prompt_started.as_f64()?,
        activity_at_ms: activity.as_f64()?,
        event_at_ms: event.as_f64()?,
        kind: turn_kind_of(kind)?,
        final_at_ms: last_final.as_f64()?,
        ended_at_ms: ended.as_f64()?,
        end_kind: turn_kind_of(end_kind)?,
        limit_resets_at_ms: limit_resets.as_f64()?,
        agents: IndexMap::from_iter(agents),
        agent_tools: IndexMap::from_iter(agent_tools),
        wrap_ups: IndexMap::from_iter(wrap_ups),
        shells: IndexMap::from_iter(shells),
        shell_ends: IndexMap::from_iter(shell_ends),
        messages,
    })
}

/// A signal state as plain values: the row fields, the times, the lifecycle, and the pending tools as ID, tool name, and time.
/// The question text and the title are not saved; a tool name gives the title back.
fn encode_part<'a>(fields: &Signals, pending: impl Iterator<Item = &'a PendingTool>) -> Value {
    let time = |at_ms: Option<f64>| at_ms.map_or(Value::Null, js::number);
    let pending: Vec<Value> = pending.map(|tool| json!([tool.id, tool.tool, js::number(tool.signal_at_ms)])).collect();
    json!({
        "fields": {
            "agentName": fields.agent_name, "customTitle": fields.custom_title, "cwd": fields.cwd,
            "entrypoint": fields.entrypoint, "gitBranch": fields.git_branch, "model": fields.model,
            "sessionId": fields.session_id, "version": fields.version,
        },
        "times": {
            "latestAgentFinalAtMs": time(fields.latest_agent_final_at_ms),
            "latestEventAtMs": time(fields.latest_event_at_ms),
            "latestUserMessageAtMs": time(fields.latest_user_message_at_ms),
            "oldestEventAtMs": time(fields.oldest_event_at_ms),
        },
        "lifecycle": encode_lifecycle(&fields.lifecycle),
        "pending": pending,
        "pendingToolAtMs": js::number(fields.pending_tool_at_ms),
    })
}

/// A part of a tail record, or `None` when one of its values is not valid.
fn decode_part(value: &Value) -> Option<SignalState> {
    let [fields, times, lifecycle, pending, pending_tool_at_ms] =
        object_of(value, ["fields", "times", "lifecycle", "pending", "pendingToolAtMs"])?;
    let texts = object_of(
        fields,
        ["cwd", "customTitle", "agentName", "entrypoint", "gitBranch", "model", "sessionId", "version"],
    )?;
    // A row field: a text with no control or hidden character, at most 1024 UTF-16 units for a folder or a title and 200 for the rest.
    let mut texts = texts.into_iter().enumerate().map(|(index, text)| {
        let limit = if index < 2 { 1024 } else { 200 };
        text.as_str().filter(|text| js::utf16_len(text) <= limit && !HIDDEN_CHAR.is_match(text)).map(str::to_owned)
    });
    let mut next_text = || texts.next().flatten();
    let [last_final, latest, latest_user, oldest] =
        object_of(times, ["latestAgentFinalAtMs", "latestEventAtMs", "latestUserMessageAtMs", "oldestEventAtMs"])?;
    let time = |value: &Value| if value.is_null() { Some(None) } else { value.as_f64().map(Some) };
    let fields = Signals {
        cwd: next_text()?,
        custom_title: next_text()?,
        agent_name: next_text()?,
        entrypoint: next_text()?,
        git_branch: next_text()?,
        model: next_text()?,
        session_id: next_text()?,
        version: next_text()?,
        latest_agent_final_at_ms: time(last_final)?,
        latest_event_at_ms: time(latest)?,
        latest_user_message_at_ms: time(latest_user)?,
        oldest_event_at_ms: time(oldest)?,
        pending_tools: Vec::new(),
        pending_tool_at_ms: pending_tool_at_ms.as_f64()?,
        lifecycle: Arc::new(decode_lifecycle(lifecycle)?),
    };
    let pending = rows_of(pending, |[id, tool, at_ms]| {
        let tool = tool.as_str().filter(|tool| TOOL_NAME.is_match(tool))?;
        Some(PendingTool {
            id: id_of(id)?.to_owned(),
            tool: tool.to_owned(),
            title: tool_use_title(tool),
            signal_at_ms: at_ms.as_f64()?,
            question: None,
        })
    })?;
    let pending_tools: IndexMap<_, _> = pending.into_iter().map(|tool| (tool.id.clone(), tool)).collect();
    (pending_tools.len() <= MAX_ENTRIES).then_some(SignalState { fields, pending_tools })
}

/// The identity of the file, the offset, the count of the guard bytes, and the digest of the guard.
struct Place {
    signature: StatSignature,
    offset: u64,
    guard_bytes: usize,
    guard: String,
}

/// The rules that both record types have. The store checks `k`, `guard`, and `atMs`.
fn place_of([dev, ino, size, mtime_ms, ctime_ms, offset, guard, guard_bytes]: [&Value; 8]) -> Option<Place> {
    let signature = StatSignature {
        size: count_of(size)?,
        mtime_ms: mtime_ms.as_f64()?,
        dev: count_of(dev)?,
        ino: count_of(ino)?,
        ctime_ms: ctime_ms.as_f64()?,
    };
    let (offset, guard_bytes) = (count_of(offset)?, count_of(guard_bytes)?);
    if offset > signature.size || guard_bytes != signature.size.min(APPEND_GUARD_BYTES as f64) {
        return None;
    }
    let guard = guard.as_str().unwrap_or("").to_owned();
    Some(Place { signature, offset: offset as u64, guard_bytes: guard_bytes as usize, guard })
}

/// A saved lifecycle of a large transcript.
pub(super) struct LifecycleRecord {
    pub signature: StatSignature,
    pub offset: u64,
    pub guard_bytes: usize,
    pub guard: String,
    pub lifecycle: Lifecycle,
}

impl LifecycleRecord {
    /// `None` when the record is not valid.
    pub fn read(record: &Value) -> Option<Self> {
        let [_, _, lifecycle, dev, ino, size, mtime, ctime, offset, guard, guard_bytes] = object_of(
            record,
            ["k", "atMs", "lifecycle", "dev", "ino", "size", "mtimeMs", "ctimeMs", "offset", "guard", "guardBytes"],
        )?;
        let Place { signature, offset, guard_bytes, guard } =
            place_of([dev, ino, size, mtime, ctime, offset, guard, guard_bytes])?;
        Some(Self { signature, offset, guard_bytes, guard, lifecycle: decode_lifecycle(lifecycle)? })
    }
}

/// A saved tail result: the state before the last partial line, and the visible result of a full read of the tail.
pub(super) struct TailRecord {
    pub signature: StatSignature,
    pub offset: u64,
    pub guard_bytes: usize,
    pub guard: String,
    pub max_bytes: f64,
    pub state: SignalState,
    /// `None` when the result is the one of `state`.
    pub signals: Option<SignalState>,
}

impl TailRecord {
    /// `None` when the record is not valid.
    pub fn read(record: &Value) -> Option<Self> {
        let [_, at_ms, max_bytes, state, signals, dev, ino, size, mtime, ctime, offset, guard, guard_bytes] =
            object_of(
                record,
                [
                    "k",
                    "atMs",
                    "maxBytes",
                    "state",
                    "signals",
                    "dev",
                    "ino",
                    "size",
                    "mtimeMs",
                    "ctimeMs",
                    "offset",
                    "guard",
                    "guardBytes",
                ],
            )?;
        at_ms.as_f64().filter(|at_ms| *at_ms >= 0.0)?;
        let Place { signature, offset, guard_bytes, guard } =
            place_of([dev, ino, size, mtime, ctime, offset, guard, guard_bytes])?;
        Some(Self {
            signature,
            offset,
            guard_bytes,
            guard,
            max_bytes: count_of(max_bytes).filter(|max_bytes| *max_bytes >= 1.0)?,
            state: decode_part(state)?,
            signals: if signals == "state" { None } else { Some(decode_part(signals)?) },
        })
    }
}

fn entry_of(fields: Value) -> Map<String, Value> {
    match fields {
        Value::Object(entry) => entry,
        _ => Map::new(),
    }
}

/// The lifecycle checkpoints of large transcripts. Two tail limits of one file give one record: the larger offset.
fn lifecycle_records(reads: Vec<(String, u64, Arc<CachedRead>)>) -> Vec<PositionRecord> {
    let mut by_path: IndexMap<String, (u64, PositionRecord)> = IndexMap::new();
    for (file_path, max_bytes, read) in reads {
        let Some(at_ms) = read.at_ms.filter(|_| read.signature.size > max_bytes as f64) else { continue };
        if by_path.get(&file_path).is_some_and(|(offset, _)| *offset >= read.offset) {
            continue;
        }
        let file = read.signature;
        let entry = entry_of(json!({
            "atMs": js::number(at_ms), "dev": js::number(file.dev), "ino": js::number(file.ino),
            "size": js::number(file.size), "mtimeMs": js::number(file.mtime_ms), "ctimeMs": js::number(file.ctime_ms),
            "offset": read.offset, "guard": null, "guardBytes": read.guard.len(),
            "lifecycle": encode_lifecycle(&read.state.fields.lifecycle),
        }));
        let record = PositionRecord { file_path: file_path.clone(), entry, guard: read.guard.clone() };
        by_path.insert(file_path, (read.offset, record));
    }
    by_path.into_values().map(|(_, record)| record).collect()
}

/// The newest tail result of each transcript. A pending tool whose title does not come back from its name (an unusual tool record) keeps no
/// record: that log reads in full.
fn tail_records(reads: Vec<(String, u64, Arc<CachedRead>)>) -> Vec<PositionRecord> {
    let mut newest: IndexMap<String, PositionRecord> = IndexMap::new();
    let mut times: HashMap<String, f64> = HashMap::new();
    for (file_path, max_bytes, read) in reads {
        let Some(at_ms) = read.at_ms.filter(|_| read.is_tail_result) else { continue };
        if times.get(&file_path).is_some_and(|newest| *newest > at_ms) {
            continue;
        }
        let mut tools = read.signals.pending_tools.iter().chain(read.state.pending_tools.values());
        if tools.any(|tool| tool.title != tool_use_title(&tool.tool)) {
            continue;
        }
        let state = encode_part(&read.state.fields, read.state.pending_tools.values());
        let signals = encode_part(&read.signals, read.signals.pending_tools.iter());
        let signals = if signals == state { Value::from("state") } else { signals };
        let file = read.signature;
        let entry = entry_of(json!({
            "size": js::number(file.size), "mtimeMs": js::number(file.mtime_ms), "dev": js::number(file.dev),
            "ino": js::number(file.ino), "ctimeMs": js::number(file.ctime_ms), "atMs": js::number(at_ms),
            "offset": read.offset, "guard": null, "guardBytes": read.guard.len(), "maxBytes": max_bytes,
            "state": state, "signals": signals,
        }));
        times.insert(file_path.clone(), at_ms);
        newest.insert(file_path.clone(), PositionRecord { file_path, entry, guard: read.guard.clone() });
    }
    newest.into_values().collect()
}

/// The section `claude`: `claudePositionRecords`, `validClaudeRecord`, and `useClaudePositions`.
pub struct ClaudeLifecyclePositions(pub Arc<ClaudeReader>);

impl PositionSection for ClaudeLifecyclePositions {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn version(&self) -> &'static str {
        "claude-3"
    }

    fn records(&self) -> Vec<PositionRecord> {
        lifecycle_records(self.0.transcripts.cached_reads())
    }

    fn valid(&self, record: &Value) -> bool {
        LifecycleRecord::read(record).is_some()
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        lock(&self.0.transcripts.positions).lifecycle = source;
    }
}

/// The section `claudeTail`: `claudeTailRecords`, `validClaudeTailRecord`, and `useClaudeTailPositions`.
pub struct ClaudeTailPositions(pub Arc<ClaudeReader>);

impl PositionSection for ClaudeTailPositions {
    fn name(&self) -> &'static str {
        "claudeTail"
    }

    fn version(&self) -> &'static str {
        "claude-tail-3"
    }

    fn records(&self) -> Vec<PositionRecord> {
        tail_records(self.0.transcripts.cached_reads())
    }

    fn valid(&self, record: &Value) -> bool {
        TailRecord::read(record).is_some()
    }

    fn use_positions(&self, source: Option<Arc<dyn PositionSource>>) {
        lock(&self.0.transcripts.positions).tail = source;
    }
}
