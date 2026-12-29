//! The state of a session with its background agents, workflow runs, and background shells.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use super::desktop::{ClaudeReader, SIGNAL_CONCURRENCY};
use super::index::{IndexedFile, ProjectIndex, transcript_name};
use super::lifecycle::{AgentLink, Lifecycle, Shell, TurnKind};
use super::question::{QUESTION_TOOL, WRAP_UP_ID, is_claude_question_tool};
use super::signals::Signals;
use super::transcript::ReadOptions;
use crate::concurrency::map_with_concurrency;
use crate::path;

const ACTIVITY_WINDOW_MS: f64 = 6.0 * 60.0 * 60.0 * 1000.0;
/// A subagent log writes its end before the task notification reaches the root, so an open link stays open work for this time.
const CHILD_END_GRACE_MS: f64 = 10_000.0;

/// The open background work of a session. `apply_claude_background` counts what the live process started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackgroundWork {
    pub shells: Vec<Shell>,
    /// The launch times of the open agents and workflows.
    pub agents: Vec<f64>,
}

/// The signals of a transcript with the state of its group. The default is a session with no transcript.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RootSignals {
    pub signals: Arc<Signals>,
    pub question_non_blocking: bool,
    pub lifecycle_running: Option<bool>,
    /// See `Thread::is_lifecycle_null`. A session with no transcript has `false`.
    pub is_lifecycle_null: bool,
    pub child_work_unknown: bool,
    pub child_end_grace_at_ms: f64,
    /// The oldest last activity of a running child: a child that wrote nothing since can wait for an approval.
    pub child_wait_at_ms: f64,
    pub background: BackgroundWork,
    pub latest_task_started_at_ms: f64,
    pub latest_task_ended_at_ms: f64,
    pub latest_task_end_kind: TurnKind,
    pub group_task_ended_at_ms: f64,
    pub group_task_end_kind: TurnKind,
    pub agent_started_at_ms: f64,
    pub agent_activity_at_ms: f64,
    pub latest_lifecycle_at_ms: f64,
    pub latest_lifecycle_kind: TurnKind,
    pub latest_agent_final_at_ms: f64,
    pub subagent_count: usize,
    /// Only the turn records of a linked child give a time: the file time of a child log also moves with no turn (a copy, an open).
    pub subagents_updated_at_ms: f64,
}

/// The turn of the session or of one linked agent or run.
#[derive(Clone, Copy, Default)]
struct Work {
    is_root: bool,
    running: Option<bool>,
    kind: TurnKind,
    started_at_ms: f64,
    /// The start for the end of the group, when it is not `started_at_ms`.
    task_started_at_ms: Option<f64>,
    activity_at_ms: f64,
    event_at_ms: f64,
    final_at_ms: f64,
    ended_at_ms: f64,
    end_kind: TurnKind,
}

impl Work {
    fn of(lifecycle: &Lifecycle) -> Self {
        Self {
            is_root: false,
            running: lifecycle.running,
            kind: lifecycle.kind,
            started_at_ms: lifecycle.started_at_ms,
            task_started_at_ms: None,
            activity_at_ms: lifecycle.activity_at_ms,
            event_at_ms: lifecycle.event_at_ms,
            final_at_ms: lifecycle.final_at_ms,
            ended_at_ms: lifecycle.ended_at_ms,
            end_kind: lifecycle.end_kind,
        }
    }

    fn open(started_at_ms: f64, at_ms: f64) -> Self {
        Self {
            running: Some(true),
            kind: TurnKind::Started,
            started_at_ms,
            activity_at_ms: at_ms,
            event_at_ms: at_ms,
            ..Self::default()
        }
    }

    fn ended(link: &AgentLink) -> Self {
        let at_ms = link.ended_at_ms;
        Self {
            running: Some(false),
            kind: link.kind,
            event_at_ms: at_ms,
            ended_at_ms: at_ms,
            end_kind: link.kind,
            final_at_ms: if link.kind == TurnKind::Complete { at_ms } else { 0.0 },
            ..Self::default()
        }
    }
}

/// `a || b || …`
fn first_known(times: &[f64]) -> f64 {
    times.iter().copied().find(|time| *time != 0.0).unwrap_or(0.0)
}

/// The earliest time, where 0 is none.
fn note_earliest(earliest: &mut f64, at_ms: f64) {
    *earliest = if *earliest == 0.0 { at_ms } else { earliest.min(at_ms) };
}

fn latest(times: impl Iterator<Item = f64>) -> f64 {
    times.fold(f64::NEG_INFINITY, f64::max)
}

/// The first of the items with the largest time.
fn newest<T>(items: impl Iterator<Item = T>, time: impl Fn(&T) -> f64) -> Option<T> {
    items.reduce(|newest, item| if time(&item) > time(&newest) { item } else { newest })
}

/// A log with its current file time; -1 when it has none.
struct TimedLog {
    file_path: String,
    mtime_ms: f64,
}

/// The read of one group: the logs of the linked agents and runs, and what they say.
struct GroupRead<'a> {
    reader: &'a ClaudeReader,
    options: &'a ReadOptions<'a>,
    index: &'a ProjectIndex,
    root_path: &'a str,
    root: &'a Lifecycle,
    children: HashMap<&'a str, &'a Arc<IndexedFile>>,
    /// The logs of each run, read once.
    run_logs: HashMap<String, Arc<Vec<TimedLog>>>,
    work: Vec<Work>,
    is_unknown: bool,
    child_end_grace_at_ms: f64,
    child_wait_at_ms: f64,
    updated_at_ms: f64,
    /// The open background shells of the root and its linked agents, each ID once (a resumed agent writes to the same log).
    shells: IndexMap<String, Shell>,
}

impl ClaudeReader {
    /// The signals of the transcript `entry` with the state of its group (`readClaudeRootSignals`).
    pub fn read_root_signals(&self, entry: &IndexedFile, index: &ProjectIndex, options: &ReadOptions) -> RootSignals {
        let signals = self.transcripts.read(&self.files, &entry.file_path, options);
        let root = signals.lifecycle.clone();
        let subagents = index.subagents_by_session.get(&entry.file_path).map_or(&[][..], Vec::as_slice);
        let mut read = GroupRead {
            reader: self,
            options,
            index,
            root_path: &entry.file_path,
            root: &root,
            children: subagents.iter().map(|child| (transcript_name(&child.file_path), child)).collect(),
            run_logs: HashMap::new(),
            work: vec![Work { is_root: true, ..Work::of(&root) }],
            is_unknown: false,
            child_end_grace_at_ms: 0.0,
            child_wait_at_ms: 0.0,
            updated_at_ms: 0.0,
            shells: IndexMap::new(),
        };
        read.add_shells(&root, f64::NEG_INFINITY);
        for (agent_id, link) in &root.agents {
            read.add_link(agent_id, link);
        }
        read.add_run_shells();
        read.finish(signals, subagents.len())
    }
}

impl GroupRead<'_> {
    /// Adds the shells of a log, without the ones that a stop of their agent killed with no end record, and the ones whose end is in the root:
    /// a TaskStop or a queued end there ends a shell in a child log too.
    fn add_shells(&mut self, lifecycle: &Lifecycle, stopped_at_ms: f64) {
        for (id, shell) in &lifecycle.shells {
            let is_ended = self.root.shell_ends.get(id).is_some_and(|at_ms| *at_ms >= shell.started_at_ms);
            if shell.started_at_ms > stopped_at_ms && !is_ended {
                self.shells.insert(id.clone(), *shell);
            }
        }
    }

    fn read(&self, file_path: &str) -> Arc<Signals> {
        self.reader.transcripts.read(&self.reader.files, file_path, self.options)
    }

    /// The cached file index does not refresh stats, so each log gets a current one.
    fn timed(&self, file_path: &str) -> TimedLog {
        let stat = self.reader.files.stat(file_path, self.options.scan, self.options.cache_scope);
        TimedLog { file_path: file_path.to_owned(), mtime_ms: stat.map_or(-1.0, |stat| stat.mtime_ms) }
    }

    fn logs_of(&self, key: &str) -> &[Arc<IndexedFile>] {
        let key = format!("{}\n{key}", path::dirname(self.root_path));
        self.index.agent_logs.get(&key).map_or(&[], Vec::as_slice)
    }

    /// The log of an agent. The app can give a chat a new session ID, and the logs of its subagents stay in the folder of the old ID.
    fn child_log(&self, agent_id: &str) -> Option<String> {
        if let Some(child) = self.children.get(format!("agent-{agent_id}").as_str()) {
            return Some(child.file_path.clone());
        }
        match self.logs_of(agent_id) {
            [] => None,
            [log] => Some(log.file_path.clone()),
            logs => {
                newest(logs.iter().map(|log| self.timed(&log.file_path)), |log| log.mtime_ms).map(|log| log.file_path)
            }
        }
    }

    /// The logs of a run with their current file times: its own folder first, else the candidates of the project folder.
    fn logs_of_run(&mut self, run_id: &str) -> Arc<Vec<TimedLog>> {
        if let Some(logs) = self.run_logs.get(run_id) {
            return logs.clone();
        }
        let session_folder = self.root_path.strip_suffix(".jsonl").unwrap_or(self.root_path);
        let own_folder = path::join(&[session_folder, "subagents", "workflows", run_id]);
        let logs = self.logs_of(&format!("workflows/{run_id}"));
        let is_own = |log: &&Arc<IndexedFile>| path::dirname(&log.file_path) == own_folder;
        let has_own = logs.iter().any(|log| is_own(&log));
        let timed = logs.iter().filter(|log| !has_own || is_own(log)).map(|log| self.timed(&log.file_path)).collect();
        let timed = Arc::new(timed);
        self.run_logs.insert(run_id.to_owned(), Arc::clone(&timed));
        timed
    }

    fn add_link(&mut self, agent_id: &Value, link: &AgentLink) {
        let agent_id = crate::js::string_of(agent_id);
        if link.ended_at_ms != 0.0 {
            self.work.push(Work::ended(link));
            // An ended agent can leave shells that run on. Only the shells of the live process count, so only links that ended in it are read.
            let is_of_live_process = self.options.live_started_at_ms.is_some_and(|start| link.ended_at_ms >= start);
            if link.run_id.is_none()
                && is_of_live_process
                && let Some(log) = self.child_log(&agent_id)
            {
                self.add_shells(&self.read(&log).lifecycle.clone(), link.stopped_at_ms);
            }
        } else if let Some(run_id) = &link.run_id {
            self.add_run(run_id, link);
        } else {
            self.add_agent(&agent_id, link);
        }
    }

    /// A run has no end record in its logs, so a current file time at or after the launch call is its open work.
    fn add_run(&mut self, run_id: &str, link: &AgentLink) {
        let at_ms = latest(self.logs_of_run(run_id).iter().map(|log| log.mtime_ms)).max(-1.0);
        if at_ms < link.started_at_ms {
            self.is_unknown = true;
            return;
        }
        self.work.push(Work::open(first_known(&[link.request_started_at_ms, link.started_at_ms]), at_ms));
        note_earliest(&mut self.child_wait_at_ms, at_ms);
    }

    fn add_agent(&mut self, agent_id: &str, link: &AgentLink) {
        let Some(log) = self.child_log(agent_id) else {
            self.is_unknown = true;
            return;
        };
        let signals = self.read(&log);
        let lifecycle = &signals.lifecycle;
        self.add_shells(lifecycle, link.stopped_at_ms);
        self.updated_at_ms = self.updated_at_ms.max(signals.latest_event_at_ms.unwrap_or(0.0));
        if lifecycle.running.is_none() || lifecycle.event_at_ms < link.started_at_ms {
            self.is_unknown = true;
            return;
        }
        let started_at_ms = first_known(&[link.request_started_at_ms, lifecycle.started_at_ms, link.started_at_ms]);
        if lifecycle.running == Some(false) && self.options.now_ms - lifecycle.event_at_ms <= CHILD_END_GRACE_MS {
            note_earliest(&mut self.child_end_grace_at_ms, lifecycle.event_at_ms + CHILD_END_GRACE_MS);
            self.work.push(Work::open(started_at_ms, lifecycle.event_at_ms));
            return;
        }
        if lifecycle.running == Some(true) {
            note_earliest(&mut self.child_wait_at_ms, first_known(&[lifecycle.activity_at_ms, lifecycle.event_at_ms]));
        }
        let is_new_turn = lifecycle.ended_at_ms != 0.0 && lifecycle.started_at_ms > lifecycle.ended_at_ms;
        self.work.push(Work {
            started_at_ms,
            task_started_at_ms: Some(if is_new_turn { lifecycle.started_at_ms } else { started_at_ms }),
            ..Work::of(lifecycle)
        });
    }

    /// The shells of workflow runs, only for the counts of a live process. A relaunch gets a new task ID with the same run ID and folder, so
    /// each run is read once, with the latest stop time of its links: a shell that a stop killed stays ended. A run is read when a link is
    /// open or ended in the live process, and only its logs written since that start.
    fn add_run_shells(&mut self) {
        let Some(live_started_at_ms) = self.options.live_started_at_ms else { return };
        let mut runs: IndexMap<&str, (bool, f64)> = IndexMap::new();
        for link in self.root.agents.values() {
            let Some(run_id) = &link.run_id else { continue };
            let (is_read, stopped_at_ms) = runs.entry(run_id).or_default();
            *is_read |= link.ended_at_ms == 0.0 || link.ended_at_ms >= live_started_at_ms;
            *stopped_at_ms = stopped_at_ms.max(link.stopped_at_ms);
        }
        let mut logs: Vec<(String, f64)> = Vec::new();
        for (run_id, (_, stopped_at_ms)) in runs.into_iter().filter(|(_, (is_read, _))| *is_read) {
            let run_logs = self.logs_of_run(run_id);
            let new_logs = run_logs.iter().filter(|log| log.mtime_ms >= live_started_at_ms);
            logs.extend(new_logs.map(|log| (log.file_path.clone(), stopped_at_ms)));
        }
        let reads = map_with_concurrency(&logs, SIGNAL_CONCURRENCY, |(file_path, _), _| self.read(file_path));
        for (signals, (_, stopped_at_ms)) in reads.iter().zip(&logs) {
            self.add_shells(&signals.lifecycle, *stopped_at_ms);
        }
    }

    fn finish(self, signals: Arc<Signals>, subagent_count: usize) -> RootSignals {
        let (root, work, now_ms) = (self.root, &self.work, self.options.now_ms);
        let active: Vec<&Work> = work.iter().filter(|item| item.running == Some(true)).collect();
        let is_recent = |item: &&&Work| item.activity_at_ms > 0.0 && now_ms - item.activity_at_ms <= ACTIVITY_WINDOW_MS;
        let recent: Vec<&Work> = active.iter().filter(is_recent).copied().collect();
        let latest_end = newest(work.iter().filter(|item| item.running == Some(false)), |item| item.event_at_ms);
        let last_ended = newest(work.iter().filter(|item| item.ended_at_ms != 0.0), |item| item.ended_at_ms);
        let group_end = last_ended.filter(|end| {
            let is_later = |item: &&Work| item.task_started_at_ms.unwrap_or(item.started_at_ms) > end.ended_at_ms;
            !self.is_unknown && active.iter().all(is_later)
        });
        let lifecycle_running = match (active.is_empty(), self.is_unknown) {
            (false, _) => Some(true),
            (true, true) => None,
            (true, false) => root.running,
        };
        let has_recent_child = recent.iter().any(|item| !item.is_root);
        let is_running = lifecycle_running == Some(true);
        let agent_starts = recent.iter().map(|item| item.started_at_ms).filter(|start| *start != 0.0);
        let is_done = latest_end.is_some_and(|end| end.kind == TurnKind::Complete);
        RootSignals {
            question_non_blocking: is_question_non_blocking(&signals, has_recent_child, is_running),
            lifecycle_running,
            is_lifecycle_null: lifecycle_running.is_none() && !self.is_unknown,
            child_work_unknown: self.is_unknown,
            child_end_grace_at_ms: self.child_end_grace_at_ms,
            child_wait_at_ms: self.child_wait_at_ms,
            background: BackgroundWork {
                // A Monitor with no end record stops at its deadline.
                shells: self
                    .shells
                    .values()
                    .filter(|shell| shell.deadline_ms == 0.0 || shell.deadline_ms > now_ms)
                    .copied()
                    .collect(),
                agents: root
                    .agents
                    .values()
                    .filter(|link| link.ended_at_ms == 0.0)
                    .map(|link| link.launched_at_ms)
                    .collect(),
            },
            latest_task_started_at_ms: root.prompt_started_at_ms,
            latest_task_ended_at_ms: root.ended_at_ms,
            latest_task_end_kind: root.end_kind,
            group_task_ended_at_ms: group_end.map_or(0.0, |end| end.ended_at_ms),
            group_task_end_kind: group_end.map_or(TurnKind::None, |end| end.end_kind),
            agent_started_at_ms: if recent.is_empty() { 0.0 } else { agent_starts.fold(f64::INFINITY, f64::min) },
            agent_activity_at_ms: if active.is_empty() {
                0.0
            } else {
                latest(active.iter().map(|item| item.activity_at_ms))
            },
            latest_lifecycle_at_ms: if active.is_empty() {
                latest_end.map_or(0.0, |end| end.event_at_ms)
            } else {
                latest(active.iter().map(|item| item.event_at_ms))
            },
            latest_lifecycle_kind: if active.is_empty() {
                latest_end.map_or(TurnKind::None, |end| end.kind)
            } else {
                TurnKind::Started
            },
            latest_agent_final_at_ms: if !active.is_empty() || self.is_unknown {
                0.0
            } else if is_done {
                latest(work.iter().map(|item| item.final_at_ms))
            } else {
                signals.latest_agent_final_at_ms.unwrap_or(0.0)
            },
            subagent_count,
            subagents_updated_at_ms: self.updated_at_ms,
            signals,
        }
    }
}

/// Only questions are pending and a linked child has recent open work: the question does not stop the group. A wrap-up ask with
/// `blocked: true` stops it: the work waits for the owner's answer. One without it asks for nothing while a turn runs, but only when every
/// pending tool is a wrap-up ask (a real AskUserQuestion next to it waits for the owner).
fn is_question_non_blocking(signals: &Signals, has_recent_child: bool, is_running: bool) -> bool {
    let tools = &signals.pending_tools;
    let wrap_up_ids: Vec<&str> = tools
        .iter()
        .filter(|tool| tool.tool == QUESTION_TOOL)
        .filter_map(|tool| tool.id.strip_prefix(WRAP_UP_ID))
        .collect();
    let is_blocked = wrap_up_ids.iter().any(|id| signals.lifecycle.wrap_ups.get(*id) == Some(&2));
    let has_only_wrap_ups = !wrap_up_ids.is_empty() && wrap_up_ids.len() == tools.len();
    !is_blocked
        && !tools.is_empty()
        && tools.iter().all(|tool| is_claude_question_tool(&tool.tool))
        && (has_recent_child || (is_running && has_only_wrap_ups))
}
