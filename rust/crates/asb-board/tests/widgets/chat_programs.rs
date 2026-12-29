//! The chat pane against the baseline: the programs of `tests/fixtures/make-board-chat.py`, line by line. That file says what a state has.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use asb_board::board::window::SwitchboardWindow;
use asb_board::chat::cards::{QuestionParts, RequestCard};
use asb_board::chat::view::RemoteChat;
use asb_board::logic::chat_cards::CardStatus;
use asb_board::logic::chat_pane::Delivery;
use asb_board::logic::colors::ThemeColors;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::comparison::{is_same_environment, short_hash};
use crate::harness::{advance_clock, draw_frames, run_idle_work, set_work_time, wait_until, with_still_clock};
use crate::window_scenes::{CUSTOM, Scene, Settings, dashboard, picture, tree};

const ROW_ID: &str = "m:studio:one";
const ROUTE: &str = "/api/threads/m%3Astudio%3Aone";
const STEP: Duration = Duration::from_secs(3);
/// A timer of the pane ends in this time after a step, so a run that is slower than this starts again.
const SLOW: Duration = Duration::from_millis(950);
/// A turn of the main loop takes nearly no time, so no frame comes between two steps of the idle fill (see `make-board-chat.py`).
const WORK_TIME: Duration = Duration::from_micros(1);
/// After this time the next change of the window gets its layout at once, before the idle work.
const FRAME_IS_DUE: Duration = Duration::from_millis(40);
/// The actions of the session that can wait in the engine
const ACTIONS: [&str; 3] = ["message", "answer", "chat"];

/// The step was too slow for the timers.
struct TooSlow;

struct Player {
    scene: Scene,
    window: SwitchboardWindow,
    row: Value,
    /// The blocks and the cards of the last state
    blocks: Vec<gtk::Widget>,
    cards: Vec<gtk::Widget>,
    message_ids: HashMap<String, usize>,
    /// The replies that wait for longer than a step
    held: HashSet<&'static str>,
    /// The reads of closed panes that wait in the engine
    old_reads: usize,
    step_start: Instant,
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn index(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn short(text: &str) -> String {
    let count = text.chars().count();
    if count <= 60 { text.into() } else { format!("{count}:{}", short_hash(text.as_bytes())) }
}

fn children(widget: &gtk::Box) -> Vec<gtk::Widget> {
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling).collect()
}

fn descendants(widget: &gtk::Widget, class: &str) -> Vec<gtk::Widget> {
    let mut found: Vec<_> = widget.has_css_class(class).then(|| widget.clone()).into_iter().collect();
    let children = std::iter::successors(widget.first_child(), WidgetExt::next_sibling);
    found.extend(children.flat_map(|child| descendants(&child, class)));
    found
}

fn colors(index: usize) -> Option<Rc<ThemeColors>> {
    let [background, text, accent, muted, divider] = CUSTOM;
    let (background, divider) = if index == 2 { ("#101418", "#2c343c") } else { (background, divider) };
    let [background, text, accent, muted, divider] = [background, text, accent, muted, divider].map(String::from);
    (index > 0).then(|| Rc::new(ThemeColors { background, text, accent, muted, divider }))
}

fn status_name(status: &CardStatus) -> (&'static str, &str) {
    match status {
        CardStatus::Ready => ("ready", ""),
        CardStatus::Sending => ("sending", ""),
        CardStatus::Sent => ("sent", ""),
        CardStatus::Closed => ("closed", ""),
        CardStatus::Replaced => ("replaced", ""),
        CardStatus::Off => ("off", ""),
        CardStatus::Refused => ("refused", ""),
        CardStatus::Text(text) => ("text", text),
    }
}

fn status_of(card: &RequestCard) -> CardStatus {
    match card {
        RequestCard::Approval(card) => card.status.borrow().clone(),
        RequestCard::Question(card) => card.state.borrow().status.clone(),
    }
}

/// A hidden widget keeps the place of its last layout, and this can be a layout that only one of the two boards had time for.
fn without_hidden_places(mut lines: Vec<String>) -> Vec<String> {
    let mut hidden_depth = usize::MAX;
    for line in &mut lines {
        let mut words = line.splitn(5, ' ');
        let depth: usize = words.next().unwrap().parse().unwrap();
        if words.next() == Some("+") {
            continue;
        }
        if depth <= hidden_depth {
            hidden_depth = if line.contains(" visible=0") { depth } else { usize::MAX };
        }
        if hidden_depth != usize::MAX {
            let place = words.nth(1).unwrap().to_owned();
            *line = line.replacen(&place, "hidden", 1);
        }
    }
    lines
}

/// The old place of each widget, or `n` for a new one
fn kept(old: &[gtk::Widget], new: &[gtk::Widget]) -> Vec<Value> {
    new.iter().map(|item| old.iter().position(|known| known == item).map_or("n".into(), Value::from)).collect()
}

impl Player {
    fn new(program: &Value) -> Self {
        let mut scene = Scene::new(text(&program["name"]));
        let row = program["row"].clone();
        scene.engine().say("/api/dashboard", &dashboard(json!({ "threads": [row] })));
        scene.open();
        let window = scene.window().clone();
        window.set_can_target(false);
        let size = [0, 1].map(|side| index(&program["size"][side]) as i32);
        window.set_default_size(size[0], size[1]);
        wait_until(|| window.width() == size[0] && window.card_for(ROW_ID).is_some() && scene.is_idle());
        scene.engine().take_requests();
        let (blocks, cards, message_ids, held) = (Vec::new(), Vec::new(), HashMap::new(), HashSet::new());
        Self { scene, window, row, blocks, cards, message_ids, held, old_reads: 0, step_start: Instant::now() }
    }

    fn chat(&self) -> Option<Rc<RemoteChat>> {
        self.window.state().chat.borrow().clone()
    }

    fn cards(&self) -> Vec<(String, RequestCard)> {
        self.chat().map(|chat| chat.request_cards.borrow().clone()).unwrap_or_default()
    }

    fn is_quiet(&self) -> bool {
        let (chat, engine) = (self.chat(), self.scene.engine());
        let reads = self.old_reads + usize::from(chat.as_ref().is_some_and(|chat| chat.is_loading.get()));
        let outboxes = &self.window.state().chat_memory.outboxes;
        let is_sending = |item: &&Rc<asb_board::logic::chat_pane::SentItem>| item.delivery.get() == Delivery::Sending;
        let sending: usize =
            outboxes.borrow().values().map(|items| items.borrow().iter().filter(is_sending).count()).sum();
        let answers = self.cards().iter().filter(|(_, card)| status_of(card) == CardStatus::Sending).count();
        self.scene.is_idle()
            && !chat.is_some_and(|chat| chat.fill_idle.is_set())
            && reads == engine.waiting("chat")
            && sending == engine.waiting("message")
            && answers <= engine.waiting("answer")
    }

    fn draw(&self) {
        wait_until(|| self.is_quiet());
        if self.window.is_mapped() {
            draw_frames(&self.window, 3);
        }
        run_idle_work();
        wait_until(|| self.is_quiet());
    }

    fn quiet(&self) {
        self.draw();
        // A long tool text gets its button at an idle after its map: before or after its first layout. So each text maps again after the layout.
        let details: Vec<_> = self.tool_buttons("detail").iter().filter_map(WidgetExt::prev_sibling).collect();
        for detail in details.iter().filter(|detail| detail.is_mapped()) {
            detail.set_child_visible(false);
            detail.set_child_visible(true);
        }
        if !details.is_empty() {
            self.draw();
        }
        // The tick of the board reads the list.
        self.window.state().refresh.timer.stop();
    }

    /// A reply can come before or after the next layout. So the replies wait until the pane had its layout.
    fn hold(&self) {
        for action in ACTIONS {
            self.scene.engine().hold_action(action, true);
        }
    }

    fn settle(&mut self) {
        self.quiet();
        for action in ACTIONS {
            if self.held.contains(action) {
                continue;
            }
            if action == "chat" {
                self.old_reads = 0;
            }
            let has_waiting = self.scene.engine().waiting(action) > 0;
            advance_clock(FRAME_IS_DUE);
            self.scene.engine().hold_action(action, false);
            if has_waiting {
                self.quiet();
            }
        }
    }

    /// The buttons of the tool runs or of the long tool texts
    fn tool_buttons(&self, kind: &str) -> Vec<gtk::ToggleButton> {
        let Some(chat) = self.chat() else { return Vec::new() };
        let is_kind = |button: &gtk::ToggleButton| (button.size_request().1 == 48) == (kind == "run");
        let buttons = descendants(chat.parts.blocks.upcast_ref(), "flat");
        buttons.into_iter().filter_map(|button| button.downcast().ok()).filter(is_kind).collect()
    }

    fn requests(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        for line in self.scene.engine().take_requests() {
            let (start, rest) = line.split_once(" [").unwrap();
            if !start.contains(" /api/threads/") {
                continue;
            }
            let mut line = format!("{start} {}", rest.split_once("] ").unwrap().1);
            if let Some((_, rest)) = line.split_once("\"messageId\": \"") {
                let identity = rest[..32].to_owned();
                assert!(identity.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
                let count = self.message_ids.len();
                let number = *self.message_ids.entry(identity.clone()).or_insert(count);
                line = line.replace(&identity, &number.to_string());
            }
            lines.push(line);
        }
        lines.sort();
        lines
    }

    fn pane_state(&mut self) -> Value {
        let memory = &self.window.state().chat_memory;
        let mut drafts: Vec<_> =
            memory.drafts.borrow().iter().map(|(name, text)| (name.clone(), short(text).into())).collect();
        drafts.sort_by(|one: &(String, Value), other| one.0.cmp(&other.0));
        let drafts = Value::Object(drafts.into_iter().collect());
        let Some(chat) = self.chat() else {
            self.blocks.clear();
            self.cards.clear();
            return json!({ "drafts": drafts });
        };
        let request_cards = self.cards();
        let blocks = children(&chat.parts.blocks);
        let cards: Vec<gtk::Widget> = request_cards.iter().map(|(_, card)| card.widget().clone().upcast()).collect();
        let (adjustment, turns, built) = (chat.adjustment(), chat.turns.borrow(), chat.built.get());
        let scroll = [adjustment.value(), adjustment.page_size(), adjustment.upper()];
        let sent: Vec<Value> = chat
            .outbox
            .borrow()
            .iter()
            .map(|item| {
                let delivery = match item.delivery.get() {
                    Delivery::Sending => "sending",
                    Delivery::Sent => "sent",
                    Delivery::Failed => "failed",
                    Delivery::Unknown => "unknown",
                };
                json!([short(&item.text), delivery, *item.reason.borrow()])
            })
            .collect();
        let card_lines: Vec<Value> = request_cards
            .iter()
            .map(|(key, card)| {
                let status = status_of(card);
                let (status, words) = status_name(&status);
                match card {
                    RequestCard::Approval(card) => json!([key, status, words, card.is_armed.get()]),
                    RequestCard::Question(card) => {
                        let state = card.state.borrow();
                        json!([key, status, words, state.selected, state.other])
                    }
                }
            })
            .collect();
        let state = json!({
            "drafts": drafts, "loading": chat.is_loading.get(), "queued": chat.is_queued.get(), "active": chat.is_active.get(),
            "poll": chat.poll_period.get(), "afterSend": chat.after_send.is_set(), "pinned": chat.is_pinned.get(),
            "newReply": chat.has_new_reply.get(), "anchor": chat.anchor.get().is_some(), "jump": *chat.jump_request.borrow(),
            "stale": chat.is_stale.get(), "sendOnly": chat.is_send_only.get(), "cursor": turns.cursor, "more": turns.has_more,
            "latest": turns.latest.as_ref().map(Vec::len), "prefix": turns.prefix.len(), "entries": chat.entries.borrow().len(),
            "built": [built.0, built.1], "kept": kept(&self.blocks, &blocks), "scroll": scroll.map(|value| format!("{value:.2}")),
            "draft": short(&chat.draft()), "preedit": chat.has_preedit.get(), "sent": sent, "keptCards": kept(&self.cards, &cards),
            "cards": card_lines,
        });
        (self.blocks, self.cards) = (blocks, cards);
        state
    }

    fn take(&mut self, program: &Value) -> Vec<String> {
        let mut lines = self.requests();
        lines.push(self.pane_state().to_string());
        if let Some(chat) = self.chat() {
            let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
            lines.push(format!("focus {}", focus.map_or("-".into(), |focus| focus.css_name())));
            let mut tree = without_hidden_places(tree(&chat.widget()));
            if program["hasDigest"] == true {
                lines.push(short_hash(tree.join("\n").as_bytes()));
            } else {
                lines.append(&mut tree);
            }
            if program["hasPicture"] == true {
                lines.push(format!("picture {}", picture(&chat.widget())));
            }
        }
        lines
    }

    /// The clock goes on, and the timers that end in this time run.
    fn jump(&mut self) -> Result<(), TooSlow> {
        let elapsed = self.step_start.elapsed();
        if elapsed >= SLOW {
            println!("a step of {elapsed:?} is too slow");
            return Err(TooSlow);
        }
        advance_clock(STEP - elapsed);
        self.step_start = Instant::now();
        Ok(())
    }

    fn step(&mut self, program: &Value, actions: &[Value]) -> Result<[Vec<String>; 2], TooSlow> {
        self.hold();
        advance_clock(FRAME_IS_DUE);
        for action in actions {
            let action = action.as_array().unwrap();
            let (name, arguments) = (text(&action[0]), &action[1..]);
            if ["settle", "size"].contains(&name) {
                self.act(name, arguments);
            } else {
                with_still_clock(|| self.act(name, arguments));
            }
        }
        self.settle();
        let first = with_still_clock(|| self.take(program));
        self.hold();
        self.jump()?;
        self.settle();
        Ok([first, with_still_clock(|| self.take(program))])
    }

    fn say_row(&self, is_there: bool) {
        let rows: Vec<_> = is_there.then_some(&self.row).into_iter().collect();
        self.scene.engine().say("/api/dashboard", &dashboard(json!({ "threads": rows })));
    }

    fn act(&mut self, name: &str, arguments: &[Value]) {
        let window = self.window.clone();
        let engine = self.scene.engine();
        let action = |value: &Value| ACTIONS.into_iter().find(|action| value == action).unwrap();
        match name {
            "row" => {
                let fields = arguments[0].as_object().unwrap().clone();
                self.row.as_object_mut().unwrap().extend(fields);
                self.say_row(true);
                window.refresh(false, false);
            }
            "gone" => {
                self.say_row(false);
                window.refresh(false, false);
            }
            "reply" => {
                let route = if arguments[0] == "older" { "chat?before" } else { text(&arguments[0]) };
                let status = index(&arguments[1]) as u16;
                engine.say_with(&format!("{ROUTE}/{route}"), status, &arguments[2], None);
            }
            "hold" => {
                self.held.insert(action(&arguments[0]));
            }
            "release" => {
                self.held.remove(action(&arguments[0]));
            }
            // Ends the work of the actions before it, also the replies.
            "settle" => {
                self.settle();
                self.hold();
            }
            "size" => {
                window.set_default_size(index(&arguments[0]) as i32, index(&arguments[1]) as i32);
                if window.is_mapped() {
                    draw_frames(&window, 6);
                }
            }
            "hide" => window.set_visible(false),
            "show" => window.present(),
            "open" => {
                if let Some(card) = window.card_for(ROW_ID) {
                    window.open_row(&card, None);
                }
            }
            "close" => {
                if let Some(chat) = self.chat() {
                    self.old_reads += usize::from(chat.is_loading.get());
                    window.close_chat();
                }
            }
            "colors" => assert!(window.set_palette(colors(index(&arguments[0])))),
            "scheme" => {
                let is_dark = arguments[0] == true;
                let scheme = if is_dark { adw::ColorScheme::ForceDark } else { adw::ColorScheme::ForceLight };
                adw::StyleManager::default().set_color_scheme(scheme);
            }
            "scale" => set_text_scale(arguments[0].as_f64().unwrap()),
            _ => {
                if let Some(chat) = self.chat() {
                    self.act_in_pane(&chat, name, arguments);
                }
            }
        }
    }

    fn act_in_pane(&self, chat: &RemoteChat, name: &str, arguments: &[Value]) {
        let parts = &chat.parts;
        let card = || self.cards()[index(&arguments[0])].1.clone();
        let question = |work: &dyn Fn(&QuestionParts)| match card() {
            RequestCard::Question(card) => work(card.parts.get().unwrap()),
            RequestCard::Approval(_) => panic!("no question card"),
        };
        match name {
            "update" => {
                let mut row = chat.row.borrow().clone();
                row.extend(arguments[0].as_object().unwrap().clone());
                chat.update_row(row);
            }
            "fetch" => chat.fetch(None),
            "set" => chat.buffer().set_text(text(&arguments[0])),
            "insert" => chat.buffer().insert_at_cursor(text(&arguments[0])),
            "preedit" => parts.entry.emit_by_name::<()>("preedit-changed", &[&text(&arguments[0])]),
            "key" => {
                let has_shift = arguments.get(1) == Some(&true.into());
                let modifiers = if has_shift { gdk::ModifierType::SHIFT_MASK } else { gdk::ModifierType::empty() };
                chat.entry_key(gdk::Key::from_name(text(&arguments[0])).unwrap(), modifiers);
            }
            "click" => {
                let button = match text(&arguments[0]) {
                    "send" => &parts.send_button,
                    "retry" => &parts.retry_button,
                    "edit" => &parts.edit_button,
                    "dismiss" => &parts.dismiss_button,
                    "older" => &parts.older,
                    "jump" => &parts.jump_button,
                    other => panic!("no button {other}"),
                };
                if button.get_sensitive() && button.get_visible() {
                    button.emit_clicked();
                }
            }
            "choose" => question(&|parts| {
                parts.buttons[index(&arguments[1])][index(&arguments[2])].1.activate();
            }),
            "other" => question(&|parts| {
                parts.entries[index(&arguments[1])].as_ref().unwrap().set_text(text(&arguments[2]));
            }),
            "enter" => question(&|parts| {
                parts.entries[index(&arguments[1])].as_ref().unwrap().emit_activate();
            }),
            "send" => question(&|parts| parts.send_button.emit_clicked()),
            "note" | "decide" => match card() {
                RequestCard::Approval(card) if name == "note" => {
                    card.entry.as_ref().unwrap().set_text(text(&arguments[1]));
                }
                RequestCard::Approval(card) => card.buttons[index(&arguments[1])].emit_clicked(),
                RequestCard::Question(_) => panic!("no approval card"),
            },
            "scroll" => {
                let (adjustment, value) = (chat.adjustment(), arguments[0].as_f64().unwrap());
                let end = adjustment.upper() - adjustment.page_size();
                adjustment.set_value(if value >= 0.0 { value } else { end + value + 1.0 });
            }
            "toggle" => {
                let (kind, blocks) = (text(&arguments[0]), parts.blocks.upcast_ref());
                if kind == "code" {
                    let buttons = descendants(blocks, "chat-code-toggle");
                    if !buttons.is_empty() {
                        let button = &buttons[index(&arguments[1]) % buttons.len()];
                        button.downcast_ref::<gtk::Button>().unwrap().emit_clicked();
                    }
                    return;
                }
                let buttons = self.tool_buttons(kind);
                if !buttons.is_empty() {
                    let button = &buttons[index(&arguments[1]) % buttons.len()];
                    button.set_active(!button.is_active());
                }
            }
            other => panic!("no action {other}"),
        }
    }

    fn end(mut self) {
        self.held.clear();
        self.act("close", &[]);
        self.settle();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        set_text_scale(1.0);
        self.window.close();
        self.window.on_close();
        self.window.destroy();
        std::env::set_current_dir("/").unwrap();
    }
}

fn set_text_scale(scale: f64) {
    gtk::Settings::default().unwrap().set_gtk_xft_dpi((96.0 * 1024.0 * scale) as i32);
}

/// `true` when each state is equal
fn play(program: &Value, lines: &[Value]) -> Result<bool, TooSlow> {
    let mut player = Player::new(program);
    let (steps, states) = (program["steps"].as_array().unwrap(), program["states"].as_array().unwrap());
    let mut result = Ok(true);
    for (number, (actions, expected)) in steps.iter().zip(states.chunks(2)).enumerate() {
        let found = match player.step(program, actions.as_array().unwrap()) {
            Ok(found) => found,
            Err(TooSlow) => {
                result = Err(TooSlow);
                break;
            }
        };
        let expected = [0, 1].map(|half| -> Vec<&str> {
            expected[half].as_array().unwrap().iter().map(|line| text(&lines[index(line)])).collect()
        });
        let half = (0..2).find(|half| found[*half] != expected[*half]);
        if let Some(half) = half {
            let (found, expected) = (&found[half], &expected[half]);
            println!("{}, step {number}, half {half}: {}", program["name"], actions);
            println!("    {} lines here, {} lines of the baseline", found.len(), expected.len());
            let places = (0..found.len().max(expected.len()))
                .filter(|place| found.get(*place).map(String::as_str) != expected.get(*place).copied());
            for place in places.take(6) {
                println!(
                    "    line {place}\n        baseline {:?}\n        Rust     {:?}",
                    expected.get(place),
                    found.get(place)
                );
            }
            result = Ok(false);
            break;
        }
    }
    player.end();
    result
}

/// Runs the test in a process of its own. `false` in that process. The timed waits of the standard library give the kernel an end on the clock of the
/// tests, so after `advance_clock` each later wait of the process is too long.
fn runs_in_own_process(name: &str) -> bool {
    const CHILD: &str = "ASB_TEST_CLOCK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return false;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    assert!(command.arg(name).env(CHILD, "1").status().unwrap().success());
    true
}

pub fn the_programs_of_the_pane_are_equal() {
    if !is_same_environment() || runs_in_own_process("the_programs_of_the_pane_are_equal") {
        return;
    }
    let _settings = Settings::new();
    set_work_time(WORK_TIME);
    // The overlay scrollbars fade in real time.
    let provider = gtk::CssProvider::new();
    provider.load_from_string(".asb-chat scrollbar { opacity: 0; }");
    let (display, priority) = (gdk::Display::default().unwrap(), gtk::STYLE_PROVIDER_PRIORITY_USER + 1);
    gtk::style_context_add_provider_for_display(&display, &provider, priority);
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-chat.json");
    let file = std::env::var_os("ASB_BOARD_CHAT").unwrap_or(fixture.into());
    let data: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let wanted = std::env::var("ASB_CHAT_PROGRAM").unwrap_or_default();
    let programs =
        data["programs"].as_array().unwrap().iter().filter(|program| text(&program["name"]).contains(&wanted));
    let (mut count, mut different) = (0, Vec::new());
    for program in programs {
        let result = (0..5).find_map(|_| play(program, data["lines"].as_array().unwrap()).ok());
        if result != Some(true) {
            println!("{}: {}", program["name"], if result.is_none() { "too slow" } else { "different" });
            different.push(text(&program["name"]));
        }
        count += 1;
    }
    println!("{count} programs of the chat pane");
    assert!(different.is_empty(), "{} of {count} programs are different: {different:?}", different.len());
}

/// The clock of the tests moves the timers of GLib.
pub fn the_clock_of_the_timers_goes_on() {
    if runs_in_own_process("the_clock_of_the_timers_goes_on") {
        return;
    }
    let has_ended = Rc::new(std::cell::Cell::new(false));
    let end = has_ended.clone();
    glib::timeout_add_local_once(Duration::from_secs(5), move || end.set(true));
    advance_clock(Duration::from_millis(4900));
    run_idle_work();
    assert!(!has_ended.get());
    advance_clock(Duration::from_millis(100));
    run_idle_work();
    assert!(has_ended.get());
}
