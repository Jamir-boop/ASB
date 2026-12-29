//! The rows of the agy sessions, from the hook records of ASB (`loadAntigravityDashboard` of `src/antigravity-data.mjs`). A live row in a kitty
//! with remote control can focus its kitty window. The transcript of agy is only looked at for its time.

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use super::records::{AgyRecord, AgyState, agy_chat_transcript_path, read_agy_record, read_agy_title};
use super::screen::{AGY_NO_FORM, AGY_QUIET_REASON, KittyTools, KittyWindow, agy_screen_interrupted, has_form_header};
use crate::concurrency::map_with_concurrency;
use crate::data_cache::mtime_ms;
use crate::focus::{KittyTarget, ProcessIdentity};
use crate::folder::read_dir_sorted;
use crate::path;
use crate::platform::Platform;
use crate::process::{RunError, drop_old_windows_starts, error_code};
use crate::reader::{
    FileChange, FileScan, LoadError, Loaded, ProviderState, ProviderStatus, ReaderSource, SourceReader,
};
use crate::references::is_uuid;
use crate::runtime_text::{remove_file, uninterrupted};
use crate::thread::{Thread, ThreadStatus};

const MAX_FILES: usize = 500;
const KEEP_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const NO_NEWS_MS: f64 = 10.0 * 60_000.0;
/// agy fires no event when it ends, so a live row is checked again at the next 30 s mark.
pub(crate) const LIVE_CHECK_MS: f64 = 30_000.0;
const FORM_RECHECK: Duration = Duration::from_millis(1000);
/// A load waits for PowerShell or kitty only for live sessions, so this is more than enough.
const MAX_READS: usize = 64;

/// What the kitty screen of a session showed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenState {
    pub interrupted: bool,
    /// Only for a question: `Some(false)` when two reads about 1 s apart show no form and no interrupt, and `None` when it is not known.
    pub form_shown: Option<bool>,
}

/// What a load knows of a session beside its record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgyRowState {
    pub live: bool,
    /// The last change of the transcript, or 0.
    pub transcript_at_ms: f64,
    pub now_ms: f64,
    pub can_focus: bool,
    pub title: String,
    pub screen: ScreenState,
    /// When the screen must be read again.
    pub screen_check_at_ms: Option<f64>,
    pub home: String,
}

fn status(state: &'static str, reason: &str) -> Option<ThreadStatus> {
    Some(ThreadStatus { state, reason: reason.to_owned() })
}

/// The next 30 s mark.
pub(crate) fn next_live_check(now_ms: f64) -> f64 {
    ((now_ms / LIVE_CHECK_MS).floor() + 1.0) * LIVE_CHECK_MS
}

pub fn agy_thread(record: &AgyRecord, row: &AgyRowState) -> Thread {
    let (id, workspace, at_ms) = (&record.conversation_id, &record.workspace, record.state_at_ms);
    let parent = record.parent_conversation_id.as_ref();
    let nickname = record.agent_name.clone().filter(|_| parent.is_some()).unwrap_or_default();
    let short_id: String = id.chars().take(8).collect();
    let title = match (nickname.as_str(), row.title.as_str(), path::basename(workspace)) {
        ("", "", "") => format!("{workspace} · {short_id}"),
        ("", "", folder) => format!("{folder} · {short_id}"),
        ("", title, _) => title.to_owned(),
        (name, ..) => name.to_owned(),
    };
    let transcript = record.transcript_mtime_path.as_deref().unwrap_or_default();
    let mut thread = Thread {
        id: format!("agy:{id}"),
        external_id: id.clone(),
        provider: "antigravity".to_owned(),
        provider_label: "Antigravity CLI".to_owned(),
        source: "agy-cli".to_owned(),
        surface: "cli".to_owned(),
        title,
        cwd: workspace.clone(),
        created_at_ms: record.created_at_ms,
        updated_at_ms: at_ms,
        transcript_activity_at_ms: at_ms,
        agy_transcript_path: Some(agy_chat_transcript_path(transcript, Some(id), &row.home))
            .filter(|path| !path.is_empty()),
        is_subagent: parent.is_some(),
        parent_thread_id: parent.map(|parent| format!("agy:{parent}")).unwrap_or_default(),
        agent_nickname: nickname,
        cli_no_transcript: record.state == AgyState::Idle,
        can_focus: row.live && row.can_focus,
        ..Thread::default()
    };
    apply_turn(&mut thread, record, row);
    if row.live {
        apply_live_status(&mut thread, record, row);
    } else if thread.lifecycle_running == Some(true) {
        thread.agy_status = status("unknown", "The agy process ended during a task.");
    } else {
        thread.agy_status = status("idle", "The agy process ended.");
    }
    thread
}

fn apply_turn(thread: &mut Thread, record: &AgyRecord, row: &AgyRowState) {
    let at_ms = record.state_at_ms;
    match record.state {
        AgyState::Idle => {}
        AgyState::Working | AgyState::Question => {
            thread.lifecycle_running = Some(true);
            thread.agent_activity_at_ms = Some(at_ms.max(row.transcript_at_ms));
            thread.latest_lifecycle_at_ms = at_ms;
            // An interrupted question (the screen shows the interrupt line, and no hook fires) asks nothing now.
            if record.state == AgyState::Question && !row.screen.interrupted {
                thread.user_question_blocking = true;
                thread.latest_blocking_question_at_ms = at_ms;
                thread.awaiting_user_input = true;
                thread.latest_user_question_at_ms = at_ms;
            }
        }
        AgyState::Done | AgyState::Failed => {
            let kind = if record.state == AgyState::Done { "task_complete" } else { "failed" };
            thread.lifecycle_running = Some(false);
            thread.latest_lifecycle_kind = kind.to_owned();
            thread.latest_lifecycle_at_ms = at_ms;
            thread.latest_task_ended_at_ms = at_ms;
        }
    }
}

fn apply_live_status(thread: &mut Thread, record: &AgyRecord, row: &AgyRowState) {
    let question = record.state == AgyState::Question;
    if question {
        thread.agy_status = status("waiting", "The current tool is waiting for an answer.");
    }
    // agy can resume a pending question without its form (for example after a kitty restart): the phone cannot answer it.
    if question && !row.screen.interrupted && row.screen.form_shown == Some(false) {
        thread.question_unavailable = Some(AGY_NO_FORM.to_owned());
        thread.agy_status = status("waiting", AGY_NO_FORM);
    }
    let news_at_ms = record.state_at_ms.max(row.transcript_at_ms);
    let quiet = record.state == AgyState::Working && !record.background;
    if row.screen.interrupted {
        thread.lifecycle_running = Some(false);
        thread.latest_lifecycle_kind = "turn_aborted".to_owned();
        thread.agy_status = status("idle", "The agy turn was interrupted.");
    } else if quiet && row.now_ms - news_at_ms > NO_NEWS_MS {
        thread.agy_status = status("unknown", AGY_QUIET_REASON);
    }
    let quiet_end = if quiet && thread.agy_status.is_none() { news_at_ms + NO_NEWS_MS } else { f64::INFINITY };
    thread.cli_process_check_at_ms =
        next_live_check(row.now_ms).min(row.screen_check_at_ms.unwrap_or(f64::INFINITY)).min(quiet_end);
}

/// The subagent threads that work now, by parent thread ID: a running turn, and no status or Waiting.
pub fn agy_working_child_counts(threads: &[Thread]) -> HashMap<String, u32> {
    let mut counts = HashMap::new();
    let works = |thread: &&Thread| {
        thread.is_subagent
            && thread.lifecycle_running == Some(true)
            && thread.agy_status.as_ref().is_none_or(|status| status.state == "waiting")
    };
    for thread in threads.iter().filter(works) {
        *counts.entry(thread.parent_thread_id.clone()).or_default() += 1;
    }
    counts
}

/// The turn and the window that a screen check is for.
#[derive(Clone, Debug, PartialEq)]
struct ScreenTurn {
    process: Option<ProcessIdentity>,
    state_at_ms: f64,
    news_at_ms: f64,
    target: KittyTarget,
}

/// Only the result of a check is kept, not the screen.
#[derive(Clone)]
struct ScreenCheck {
    turn: ScreenTurn,
    next_at_ms: f64,
    /// Empty while the first load reads the screen; a load at the same time waits for its answer.
    result: Arc<OnceLock<ScreenState>>,
}

/// The reader of the agy records.
pub struct AgyReader<'a> {
    platform: Platform,
    tools: KittyTools<'a>,
    checks: Mutex<HashMap<String, ScreenCheck>>,
}

impl<'a> AgyReader<'a> {
    pub fn system(home: &str) -> Self {
        Self::new(Platform::CURRENT, KittyTools::system(home))
    }

    /// `platform` selects the Windows rules for the files and the process checks: the start ticks come from `tools`.
    pub fn new(platform: Platform, tools: KittyTools<'a>) -> Self {
        Self { platform, tools, checks: Mutex::default() }
    }

    fn checks(&self) -> MutexGuard<'_, HashMap<String, ScreenCheck>> {
        self.checks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the hook records (at most 500 files of 16 KiB each); a bad file is skipped. Removes its own records that are not live and older
    /// than 7 days.
    pub fn load_folder(&self, data_dir: &str, now_ms: i64) -> Result<Loaded, LoadError> {
        if self.platform.is_windows() {
            drop_old_windows_starts(now_ms);
        }
        let now_ms = now_ms as f64;
        self.checks().retain(|_, check| check.next_at_ms > now_ms);
        let names = match read_dir_sorted(data_dir) {
            Ok(names) => names,
            Err(error) if error_code(&error) == "ENOENT" => {
                let provider =
                    ProviderState { installed: false, status: ProviderStatus::Missing, ..ProviderState::default() };
                return Ok(Loaded { provider, threads: Vec::new() });
            }
            Err(error) => return Err(error.into()),
        };
        // shortcut: the first 500 names in sort order, not the newest; the 7-day removal keeps the folder small, sort by time if users keep
        // more.
        let mut ids: Vec<&str> =
            names.iter().filter_map(|name| name.strip_suffix(".json")).filter(|id| is_uuid(id)).collect();
        ids.sort_unstable();
        ids.truncate(MAX_FILES);
        let mut threads: Vec<Thread> =
            map_with_concurrency(&ids, MAX_READS, |id, _| self.read_session(data_dir, id, now_ms))
                .into_iter()
                .flatten()
                .collect();
        // A root counts its direct subagent records that work now.
        let counts = agy_working_child_counts(&threads);
        for thread in threads.iter_mut().filter(|thread| !thread.is_subagent) {
            thread.background_agents = counts.get(&thread.id).copied().unwrap_or(0);
        }
        let provider = ProviderState { thread_count: Some(threads.len()), ..ProviderState::default() };
        Ok(Loaded { provider, threads: threads.into_iter().map(Arc::new).collect() })
    }

    fn read_session(&self, data_dir: &str, id: &str, now_ms: f64) -> Option<Thread> {
        let record = read_agy_record(data_dir, id, &self.tools.home, self.platform)?;
        // Windows: a record without an agy process (the lookup failed) still shows its state from the hook events, and the 10-minute Unknown
        // rule of a quiet Working row is its only liveness check.
        let live =
            if record.process.is_some() { record.is_live(&self.tools.start_of) } else { self.platform.is_windows() };
        let file = |extension: &str| path::join(&[data_dir, &format!("{id}.{extension}")]);
        if (record.process.is_none() || !live) && now_ms - record.state_at_ms > KEEP_MS {
            for extension in ["json", "title"] {
                // A file that cannot go is tried again at the next load.
                let _ = remove_file(file(extension));
            }
            return None;
        }
        let transcript = record.transcript_mtime_path.as_deref().filter(|_| live && record.process.is_some());
        let transcript_at_ms = transcript.map_or(0.0, transcript_mtime);
        // kitty focus is Linux only.
        let target = if live && !self.platform.is_windows() { record.focus_target(&self.tools.proc_dir) } else { None };
        let (screen, screen_check_at_ms) =
            self.check_screen(&file("json"), &record, target.as_ref(), transcript_at_ms, now_ms);
        let row = AgyRowState {
            live,
            transcript_at_ms,
            now_ms,
            can_focus: target.is_some(),
            title: read_agy_title(&file("title"), self.platform),
            screen,
            screen_check_at_ms,
            home: self.tools.home.clone(),
        };
        Some(agy_thread(&record, &row))
    }

    /// The screen of a live turn, read at most once in 30 s, and the time of the next read. The time is reserved before the read starts, also
    /// for a load at the same time.
    fn check_screen(
        &self,
        file: &str,
        record: &AgyRecord,
        target: Option<&KittyTarget>,
        transcript_at_ms: f64,
        now_ms: f64,
    ) -> (ScreenState, Option<f64>) {
        let question = record.state == AgyState::Question;
        let checked = (record.state == AgyState::Working || question)
            && !record.background
            && record.parent_conversation_id.is_none();
        let Some(target) = target.filter(|_| checked) else { return (ScreenState::default(), None) };
        let news_at_ms = record.state_at_ms.max(transcript_at_ms);
        let turn = ScreenTurn {
            process: record.process.clone(),
            state_at_ms: record.state_at_ms,
            news_at_ms,
            target: target.clone(),
        };
        let check = {
            let mut checks = self.checks();
            let last = checks.get(file);
            let check_at_ms = last.map_or(0.0, |last| last.next_at_ms).max(news_at_ms + LIVE_CHECK_MS);
            if now_ms >= check_at_ms {
                let next = ScreenCheck { turn, next_at_ms: now_ms + LIVE_CHECK_MS, result: Arc::default() };
                checks.insert(file.to_owned(), next.clone());
                next
            } else {
                match last.filter(|last| last.turn == turn) {
                    Some(last) => ScreenCheck { next_at_ms: check_at_ms, ..last.clone() },
                    None => return (ScreenState::default(), Some(check_at_ms)),
                }
            }
        };
        let window = KittyWindow::new(target, &self.tools);
        // The load that reserved the time and a load at the same time have the same turn, so either one can do the read for both.
        let state = check.result.get_or_init(|| self.read_screen(&window, question).unwrap_or_default());
        (*state, Some(check.next_at_ms))
    }

    /// No form counts only when a second read about 1 s later shows none too.
    fn read_screen(&self, window: &KittyWindow, question: bool) -> Result<ScreenState, RunError> {
        let read = || {
            let screen = window.screen()?;
            let form_shown = question.then(|| has_form_header(&screen));
            Ok(ScreenState { interrupted: agy_screen_interrupted(&screen), form_shown })
        };
        let first = read()?;
        if first.interrupted || first.form_shown != Some(false) {
            return Ok(first);
        }
        (self.tools.wait)(FORM_RECHECK);
        read()
    }
}

/// The time of a regular file, not through a link.
fn transcript_mtime(file: &str) -> f64 {
    uninterrupted(|| fs::symlink_metadata(file)).ok().filter(fs::Metadata::is_file).map_or(0.0, |info| mtime_ms(&info))
}

impl SourceReader for AgyReader<'_> {
    fn load(&self, source: &ReaderSource, _scan: &FileScan, now_ms: i64) -> Result<Loaded, LoadError> {
        self.load_folder(&source.data_dir, now_ms)
    }

    /// No file is cached: only the screen checks, which have their own time.
    fn invalidate(&self, _change: Option<&FileChange>) {}

    fn retain_sources(&self, _sources: &[ReaderSource]) {}
}
