//! The engine of the board: requests, the event stream, a change of the address, the tick, the report of the open windows, and the notice.

use std::io;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};

use super::window::{Launcher, SwitchboardWindow};
use crate::net::events::{BoardEvent, EventStream};
use crate::net::request::{Method, Reply, RequestError, source_token};
use crate::net::start_thread;
use crate::ui::callback::{guard, to_main_thread};
use crate::ui::helpers::c_text;
use crate::ui::requests::request_async;

/// The first list from the launcher start, with its tag
pub type FirstReply = (Reply, Option<String>);

/// As `GLib.idle_add`
pub(super) const PRIORITY: glib::Priority = glib::Priority::DEFAULT_IDLE;
/// The longest wait for the last report when the window closes
const CLOSE_WAIT: Duration = Duration::from_millis(750);

impl SwitchboardWindow {
    /// Sends a request. `done` gets the reply and its tag, unless the window is gone by then. `false` when the system gives no thread: its line is
    /// printed, `done` never runs, and what the caller set before the call stays. The baseline has an exception there, so the callers end too.
    pub fn request(
        &self,
        route: String,
        method: Method,
        body: Option<Value>,
        etag: Option<String>,
        done: impl FnOnce(&Self, Result<Reply, RequestError>, Option<String>) + 'static,
    ) -> bool {
        let (base, window) = (self.state().base.borrow().clone(), self.downgrade());
        let done = move |reply, etag| {
            if let Some(window) = window.upgrade() {
                done(&window, reply, etag);
            }
        };
        Self::print_failure(request_async(base, route, method, body, etag, PRIORITY, done)).is_some()
    }

    /// `false` when the system gives no thread, as for `request`.
    pub(super) fn start_events(&self) -> bool {
        let state = self.state();
        let window = self.downgrade();
        let deliver = to_main_thread(PRIORITY, move |event| {
            if let Some(window) = window.upgrade() {
                window.take_event(event);
            }
        });
        // The stream tells the launcher start when the engine goes away and when it connects. This is in the thread of the stream.
        let launcher = self.fixed().launcher.clone();
        let send = move |event| {
            match (&event, &launcher) {
                (BoardEvent::Lost, Some(launcher)) => launcher.lost(),
                (BoardEvent::Found, Some(launcher)) => launcher.connected(),
                _ => {}
            }
            deliver(event);
        };
        let client = Some(self.fixed().ui_client_id.as_str());
        let stream = EventStream::start_with(&state.base.borrow(), client, self.fixed().hooks.events, send);
        let Some(stream) = Self::print_failure(stream) else { return false };
        state.events.replace(Some(stream));
        true
    }

    pub fn take_event(&self, event: BoardEvent) {
        match event {
            BoardEvent::Connected => self.stream_connected(),
            BoardEvent::Dashboard => {
                self.refresh(false, true);
            }
            BoardEvent::ShowWindow { window, client_id } => self.show_window_event(&window, &client_id),
            BoardEvent::Sound { file, client_id } => self.sound_event(&file, &client_id),
            BoardEvent::Inbox => self.refresh_inbox(),
            BoardEvent::Lost => self.sync_tick(),
            BoardEvent::Found => {}
        }
    }

    /// The first list from the launcher. `false` when another window took it.
    pub(super) fn take_first_dashboard(&self, launcher: &Launcher) -> bool {
        let window = self.downgrade();
        launcher.deliver(to_main_thread(PRIORITY, move |result: Result<FirstReply, String>| {
            if let Some(window) = window.upgrade() {
                window.first_dashboard(result.ok());
            }
        }))
    }

    /// A failed request shows no notice: the normal first refresh runs.
    fn first_dashboard(&self, reply: Option<FirstReply>) {
        if let Some((Reply::Data(dashboard), etag)) = reply {
            self.apply_dashboard(Some(dashboard), None, etag, false);
        } else {
            self.state().refresh.queue.is_loading.set(false);
            self.refresh(false, false);
        }
    }

    /// The engine is at another address.
    pub fn reconnect(&self, base: &str) {
        let state = self.state();
        if state.is_closed.get() {
            return;
        }
        state.base.replace(base.into());
        state.engine_generation.set(state.engine_generation.get() + 1);
        if let Some(preferences) = self.preferences() {
            preferences.set_base(base);
        }
        state.stop_events();
        // Without a stream nothing asks the new engine here: a read that cannot start would hold the queue, and the next tick reads the list.
        if !self.start_events() {
            return;
        }
        self.sync_tick();
        state.refresh.etag.take();
        state.report.last.take();
        state.report.is_sending.set(false);
        if self.report_ui() {
            self.refresh(false, true);
        }
    }

    fn show_window_event(&self, name: &str, client_id: &str) {
        // Only the Board that reported last opens the window, so two Boards do not both open it.
        if client_id != self.fixed().ui_client_id || self.state().is_closed.get() {
            return;
        }
        if matches!(name, "board" | "search") {
            self.present();
            if name == "search" {
                self.open_search();
            }
        } else {
            self.fixed().activity.show_activity(name, None, None);
        }
    }

    fn sound_event(&self, file: &str, client_id: &str) {
        let state = self.state();
        // Only the Board that reported last plays the sound, so two Boards do not both play it.
        let has_sounds = state.layout.borrow().sounds && !state.is_closed.get() && !self.has_saved_dashboard();
        if client_id == self.fixed().ui_client_id && has_sounds {
            (self.fixed().hooks.play_sound)(file);
        }
    }

    fn stream_connected(&self) {
        let state = self.state();
        // A first scan that ended before this stream opened sent its event to no one: a saved list then asks again at once.
        if state.refresh.dashboard.borrow().is_none() || self.has_saved_dashboard() {
            state.refresh.etag.take();
            state.messages.seen.take();
        }
        if self.refresh(false, true) {
            self.sync_tick();
        }
    }

    // The tick

    /// The stream is connected, sends each list change, and holds the UI client.
    fn stream_flags(&self) -> [bool; 3] {
        let events = self.state().events.borrow();
        events
            .as_ref()
            .map_or([false; 3], |events| [events.is_connected(), events.has_list_events(), events.holds_ui()])
    }

    fn start_timer(&self) {
        let refresh = &self.state().refresh;
        let interval = Duration::from_millis(refresh.interval_ms.get().into());
        let window = self.downgrade();
        let timer = glib::timeout_add_local(interval, move || {
            let Some(window) = window.upgrade() else { return glib::ControlFlow::Break };
            guard(None, || Some(window.tick())).unwrap_or_else(|| {
                // A tick that fails ends its timer, as in Python.
                window.state().refresh.timer.end();
                glib::ControlFlow::Break
            })
        });
        refresh.timer.set(timer);
    }

    pub(super) fn start_tick(&self) {
        self.start_timer();
    }

    /// A timer that runs takes the new interval.
    pub(super) fn restart_tick(&self) {
        if self.state().refresh.timer.is_set() {
            self.start_timer();
        }
    }

    pub fn tick(&self) -> glib::ControlFlow {
        if !self.state().is_closed.get() {
            let has_threads = self.report_ui();
            // Only a service engine that advertises list events sends each change, also after its timer scans.
            let [is_connected, has_list_events, _] = self.stream_flags();
            if has_threads && !(is_connected && has_list_events) {
                self.refresh(false, false);
            }
        }
        if self.is_tick_needed() {
            return glib::ControlFlow::Continue;
        }
        self.state().refresh.timer.end();
        glib::ControlFlow::Break
    }

    fn is_tick_needed(&self) -> bool {
        // Without list events the tick reads the list; without a held UI client report_ui must send every 25 s.
        // The Profiles editor in Preferences changes the UI report, and a failed report goes again at the next tick.
        let has_preferences = || self.preferences().is_some_and(|preferences| preferences.is_open());
        !self.state().is_closed.get()
            && (self.stream_flags() != [true; 3] || has_preferences() || self.state().report.has_failed.get())
    }

    /// Starts or stops the tick.
    pub fn sync_tick(&self) {
        let timer = &self.state().refresh.timer;
        if !self.is_tick_needed() {
            timer.stop();
        } else if !timer.is_set() {
            self.start_timer();
        }
    }

    // The report

    /// Tells the engine which window is open, and what the Profiles editor has. `false` when the system gives no thread, as for `request`.
    pub fn report_ui(&self) -> bool {
        let state = self.state();
        if state.is_closed.get() || source_token().is_empty() {
            return true;
        }
        let preferences = self.preferences();
        let profiles = preferences.as_ref().and_then(|preferences| preferences.profiles_report());
        let is_visible = preferences.is_some_and(|preferences| preferences.shows_profiles());
        let (revision, is_dirty) = profiles.map_or((None, false), |profiles| (profiles.revision, profiles.is_dirty));
        let payload = json!({
            "clientId": self.fixed().ui_client_id,
            "sourcesRevision": *state.refresh.sources_revision.borrow(),
            "profilesRevision": revision,
            "profilesVisible": is_visible,
            "dirty": is_dirty,
        });
        let generation = state.engine_generation.get();
        let (stream, holds_ui) = state.events.borrow().as_ref().map_or((None, false), |events| {
            (events.is_connected().then(|| (generation, events.connections())), events.holds_ui())
        });
        if !state.report.begin(&payload, stream, holds_ui, Instant::now()) {
            return true;
        }
        self.request("/api/agent/ui".into(), Method::POST, Some(payload), None, move |window, reply, _| {
            let state = window.state();
            if generation != state.engine_generation.get() {
                return;
            }
            state.report.end(reply.is_err());
            if reply.is_err() {
                window.sync_tick();
            } else {
                window.report_ui();
            }
        })
    }

    /// The last report of a window that closes. A slow engine must not keep the window process alive.
    pub(super) fn report_ui_closed(&self) {
        if source_token().is_empty() {
            return;
        }
        let body = json!({ "clientId": self.fixed().ui_client_id, "closed": true });
        let base = self.state().base.borrow().clone();
        let worker = request_async(base, "/api/agent/ui".into(), Method::POST, Some(body), None, PRIORITY, |_, _| {});
        Self::print_failure(worker.and_then(|worker| join_for(worker, CLOSE_WAIT)));
    }

    // The notice

    /// Shows a line below the toolbar, or hides it for an empty text. A temporary text goes after 5 s, and the same text again does not come
    /// back.
    pub fn set_notice(&self, text: &str, is_temporary: bool) {
        let (notice, line) = (&self.state().notice, &self.widgets().notice);
        let mut text = text;
        if is_temporary && notice.provider.replace(text.into()) == text {
            if notice.timer.is_set() {
                return;
            }
            text = "";
        }
        notice.timer.stop();
        let generation = notice.generation.get() + 1;
        notice.generation.set(generation);
        line.set_label(c_text(text));
        line.set_visible(!text.is_empty());
        if text.is_empty() || !is_temporary {
            return;
        }
        let window = self.downgrade();
        let timer = glib::timeout_add_local_once(self.fixed().hooks.notice, move || {
            if let Some(window) = window.upgrade()
                && generation == window.state().notice.generation.get()
            {
                window.state().notice.timer.end();
                window.widgets().notice.set_visible(false);
            }
        });
        notice.timer.set(timer);
    }
}

/// `Thread.join(timeout)`: std has no join with a time limit, so another thread waits.
fn join_for(worker: JoinHandle<()>, limit: Duration) -> io::Result<()> {
    let (sender, receiver) = std::sync::mpsc::channel();
    start_thread(move || {
        let _ = worker.join();
        let _ = sender.send(());
    })?;
    let _ = receiver.recv_timeout(limit);
    Ok(())
}
