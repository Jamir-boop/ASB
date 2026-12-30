//! The chat pane over real requests to the made-up engine, ported from test/asb_native_test.py: `test_remote_chat_jump_and_tools`,
//! `test_remote_chat_requests`, `test_chat_opens_only_for_remote_cards`, `test_chat_draft_and_failure`, `test_chat_older_and_pin`,
//! `test_chat_markdown`, and `test_remote_chat`. The cases of `answer_outcome` are in tests/baseline/text/oracle.rs.

use std::rc::Rc;

use asb_board::board::window::SwitchboardWindow;
use asb_board::chat::cards::{ApprovalCard, QuestionCard, QuestionParts, RequestCard};
use asb_board::chat::view::RemoteChat;
use asb_board::logic::chat_cards::CardStatus;
use asb_board::logic::chat_pane::{Delivery, PaneEntry};
use asb_board::logic::chat_rules::{CHAT_NONE, CHAT_REFRESH_FAILED, chat_run_label};
use asb_board::logic::row::RowRead;
use gtk::prelude::*;
use gtk::{gdk, glib, graphene};
use serde_json::{Value, json};

use crate::cards::{board_of, session};
use crate::harness::{accessible_text, dashboard, focus, run_for, settle, wait_until, without_new_threads};
use crate::panels::say_list;
use crate::window::{Board, NOW};

pub fn remote(id: &str, fields: Value) -> Value {
    let mut row =
        json!({ "remote": true, "machineName": "Studio", "canOpen": false, "chat": true, "canMessage": true });
    row.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    session(id, row)
}

fn turn(role: &str, text: &str, at: i64) -> Value {
    json!({ "role": role, "text": text, "atMs": at })
}

pub fn page(turns: &[Value]) -> Value {
    json!({ "turns": turns })
}

/// The reply of an action of a session. `older` is the one of the page before a turn.
pub fn say(board: &Board, id: &str, action: &str, status: u16, reply: &Value) {
    let action = if action == "older" { "chat?before" } else { action };
    board.engine.say_with(&format!("/api/threads/{id}/{action}"), status, reply, None);
}

fn chat(window: &SwitchboardWindow) -> Rc<RemoteChat> {
    window.state().chat.borrow().clone().unwrap()
}

/// Waits until the pane has all its replies and all its blocks.
pub fn wait(board: &Board, chat: &RemoteChat) {
    let is_sending = |card: &RequestCard| match card {
        RequestCard::Approval(card) => *card.status.borrow() == CardStatus::Sending,
        RequestCard::Question(card) => card.state.borrow().status == CardStatus::Sending,
    };
    let is_quiet = || {
        !chat.is_loading.get()
            && !chat.fill_idle.is_set()
            && !chat.outbox.borrow().iter().any(|item| item.delivery.get() == Delivery::Sending)
            && !chat.request_cards.borrow().iter().any(|(_, card)| is_sending(card))
    };
    wait_until(is_quiet);
    settle(&board.window);
    run_for(20);
    wait_until(is_quiet);
    board.wait();
}

/// Opens the pane of a session and waits for its turns.
pub fn open(board: &Board, id: &str) -> Rc<RemoteChat> {
    board.window.open_row(&board.window.card_for(id).unwrap(), None);
    let chat = chat(&board.window);
    wait(board, &chat);
    chat
}

/// The pane reads the turns again.
fn read(board: &Board, chat: &RemoteChat, id: &str, turns: &[Value]) {
    say(board, id, "chat", 200, &page(turns));
    chat.fetch(None);
    wait(board, chat);
}

/// The engine has another list, and the board reads it.
fn change_list(board: &Board, rows: &[Value]) {
    say_list(board, rows);
    board.window.refresh(false, true);
    board.wait();
    wait(board, &chat(&board.window));
}

/// The requests of the pane since the last call, with their bodies
fn requests(board: &Board) -> Vec<(String, Value)> {
    let lines = board.engine.take_requests();
    let lines = lines.iter().filter(|line| line.contains(" /api/threads/")).map(|line| {
        let (start, rest) = line.split_once(" [").unwrap();
        let body = rest.split_once("] ").unwrap().1;
        (start.to_owned(), serde_json::from_str(body).unwrap_or_default())
    });
    lines.collect()
}

fn children(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    std::iter::successors(widget.first_child(), WidgetExt::next_sibling).collect()
}

fn blocks(chat: &RemoteChat) -> Vec<gtk::Widget> {
    children(&chat.parts.blocks)
}

fn text_of(widget: &gtk::Widget) -> String {
    widget.downcast_ref::<gtk::Label>().unwrap().text().into()
}

fn first(widget: &gtk::Widget) -> gtk::Widget {
    widget.first_child().unwrap()
}

fn last(widget: &gtk::Widget) -> gtk::Widget {
    widget.last_child().unwrap()
}

fn label_of(widget: &impl IsA<gtk::Widget>) -> String {
    accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).unwrap_or_default()
}

/// The width with the border, as `get_allocated_width`
fn whole_width(widget: &gtk::Widget) -> f32 {
    widget.compute_bounds(widget).unwrap().width()
}

fn is_shown(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.get_visible()
}

pub fn remote_chat_jump_and_tools() {
    let board = board_of(&[remote("a", json!({ "provider": "mcode" }))], 1, (680, 420));
    let mut turns: Vec<_> = (0..30).map(|index| turn("assistant", &format!("message {index}"), index)).collect();
    turns.extend([
        json!({ "role": "tool", "name": "Read", "state": "failed", "text": "test" }),
        json!({ "role": "tool", "name": "Edit", "state": "stopped" }),
        json!({ "role": "tool", "more": 2 }),
    ]);
    say(&board, "a", "chat", 200, &page(&turns));
    let chat = open(&board, "a");
    let parts = &chat.parts;
    chat.buffer().set_text(&"a".repeat(4001));
    assert_eq!(parts.limit_note.text(), "Shorten to 4,000 characters to send.");
    assert!(chat.is_at_end());
    let run = last(blocks(&chat).last().unwrap());
    let toggle: gtk::ToggleButton = first(&run).downcast().unwrap();
    assert!(is_shown(&toggle.next_sibling().unwrap()) && !is_shown(&last(&run)));
    toggle.set_active(true);
    assert!(is_shown(&last(&run)));
    assert_eq!(text_of(&last(&run)), "and 2 more");
    settle(&board.window);
    assert!(!is_shown(&parts.jump));
    chat.adjustment().set_value(0.0);
    assert!(is_shown(&parts.jump) && !is_shown(&parts.jump_dot));
    assert_eq!((parts.jump.halign(), parts.jump.valign()), (gtk::Align::End, gtk::Align::End));
    assert_eq!(label_of(&parts.jump_button), "Jump to latest");
    let before = blocks(&chat);
    // A reply with no change does no widget work.
    chat.fetch(None);
    wait(&board, &chat);
    assert_eq!(blocks(&chat), before);
    turns.push(json!({ "role": "assistant", "text": "reply" }));
    read(&board, &chat, "a", &turns);
    assert_eq!(blocks(&chat)[..33 - 2], before[..31]);
    assert!(is_shown(&parts.jump) && is_shown(&parts.jump_dot));
    assert_eq!(label_of(&parts.jump_button), "New reply · Jump to latest");
    turns.push(json!({ "role": "peer", "text": "more" }));
    read(&board, &chat, "a", &turns);
    assert!(is_shown(&parts.jump_dot));
    assert_eq!(chat.adjustment().value(), 0.0);
    parts.jump_button.emit_clicked();
    assert!(chat.is_at_end() && !is_shown(&parts.jump) && !is_shown(&parts.jump_dot));
    say(&board, "a", "chat", 503, &json!({}));
    chat.fetch(None);
    wait(&board, &chat);
    assert_eq!(parts.error.text(), CHAT_REFRESH_FAILED);
    assert_eq!(chat.entries.borrow().len(), 33);
}

fn question_request() -> Value {
    let option = |label: &str, description: &str| json!({ "label": label, "description": description });
    let first = [
        option("Lint", "Check the style of the sample files."),
        option("Unit tests", "Run the fast sample tests."),
        option("Docs", ""),
    ];
    json!({ "requestId": "a".repeat(32), "questions": [
        { "header": "Checks", "question": "Which made-up checks should run?", "multiSelect": true, "allowOther": true, "options": first },
        { "header": "", "question": "Which sample branch?", "multiSelect": false, "allowOther": true,
          "options": [option("main", ""), option("next", "")] },
    ] })
}

pub fn approval_request(id: &str, fields: Value) -> Value {
    let mut request = json!({ "requestId": id.repeat(32), "kind": "tool", "title": "Run a made-up command?",
        "display": [{ "label": "Command", "text": "npm run sample-check", "mono": true }], "note": true });
    request.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    request
}

pub fn approval_card(chat: &RemoteChat) -> Rc<ApprovalCard> {
    let cards = chat.request_cards.borrow();
    let card = cards.iter().find_map(|(_, card)| match card {
        RequestCard::Approval(card) => Some(card.clone()),
        RequestCard::Question(_) => None,
    });
    card.unwrap()
}

fn question_card(chat: &RemoteChat) -> Rc<QuestionCard> {
    let cards = chat.request_cards.borrow();
    let card = cards.iter().find_map(|(_, card)| match card {
        RequestCard::Question(card) => Some(card.clone()),
        RequestCard::Approval(_) => None,
    });
    card.unwrap()
}

fn card_keys(chat: &RemoteChat) -> Vec<String> {
    chat.request_cards.borrow().iter().map(|(key, _)| key.clone()).collect()
}

/// The text and whether it works, for each button
fn buttons(card: &ApprovalCard) -> Vec<(String, bool)> {
    card.buttons.iter().map(|button| (button.label().unwrap().into(), button.get_sensitive())).collect()
}

fn all(labels: &[&str], is_sensitive: bool) -> Vec<(String, bool)> {
    labels.iter().map(|label| ((*label).into(), is_sensitive)).collect()
}

/// The top of a card in the list
fn card_top(chat: &RemoteChat, card: &RequestCard) -> f64 {
    let feed = chat.parts.requests.parent().unwrap();
    f64::from(card.widget().compute_point(&feed, &graphene::Point::zero()).unwrap().y())
}

pub fn remote_chat_requests() {
    let row = |approval: &Value| {
        remote("a", json!({ "provider": "claude-desktop-code", "question": question_request(), "approval": approval }))
    };
    let board = board_of(&[row(&approval_request("b", json!({})))], 1, (900, 820));
    let turns: Vec<_> = (0..15).map(|index| turn("assistant", &format!("Made-up turn {index}."), index)).collect();
    say(&board, "a", "chat", 200, &page(&turns));
    board.engine.take_requests();
    board.window.open_row(&board.window.card_for("a").unwrap(), None);
    let chat = chat(&board.window);
    let approval = approval_card(&chat);
    // The buttons work 1 s after the card shows.
    assert_eq!(buttons(&approval), all(&["Deny", "Allow once"], false));
    wait(&board, &chat);
    // The open of the pane reads the list again, with the texts of the requests.
    assert!(board.engine.count("/api/dashboard") > 0);
    // Android order: the approval card, then the question card, below the turns.
    let [approval_key, question_key] = [format!("approval:{}", "b".repeat(32)), format!("question:{}", "a".repeat(32))];
    assert_eq!(card_keys(&chat), [approval_key, question_key.clone()]);
    let question = question_card(&chat);
    let widgets: Vec<gtk::Widget> =
        chat.request_cards.borrow().iter().map(|(_, card)| card.widget().clone().upcast()).collect();
    assert_eq!(children(&chat.parts.requests), widgets);
    assert_eq!(chat.parts.requests.parent(), chat.parts.blocks.parent());
    let note = approval.entry.clone().unwrap();
    assert_eq!(note.placeholder_text().as_deref(), Some("Note for the agent (sent with Deny)"));
    wait_until(|| approval.is_armed.get());
    assert_eq!(buttons(&approval), all(&["Deny", "Allow once"], true));
    // Send needs a valid answer to each question.
    let QuestionParts { buttons: choices, entries, note: line, send_button } = question.parts.get().unwrap();
    let (checks, branches) = (&choices[0], &choices[1]);
    let selected = |index: usize| question.state.borrow().selected[index].clone();
    assert!(!send_button.get_sensitive());
    checks[0].1.set_active(true);
    checks[2].1.set_active(true);
    assert_eq!(selected(0), ["Lint", "Docs"]);
    assert!(!send_button.get_sensitive());
    branches[1].1.set_active(true);
    assert_eq!(selected(1), ["next"]);
    // Single select: the Other text clears the choice, and a choice clears the text.
    let [checks_other, branch_other] = [0, 1].map(|index| entries[index].clone().unwrap());
    branch_other.set_text("feature");
    assert!(selected(1).is_empty() && !branches[1].1.is_active());
    branches[0].1.set_active(true);
    assert_eq!((selected(1), branch_other.text().as_str()), (vec!["main".into()], ""));
    checks_other.set_text("Spell check");
    assert!(send_button.get_sensitive());
    requests(&board);
    say(&board, "a", "answer", 200, &json!({ "answered": true }));
    board.engine.hold_action("answer", true);
    send_button.emit_clicked();
    assert_eq!((line.text().as_str(), send_button.get_sensitive()), ("Sending", false));
    assert!(!checks[0].1.get_sensitive());
    wait_until(|| board.engine.waiting("answer") == 1);
    let body = json!({ "requestId": "a".repeat(32), "answers": [{ "selected": ["Lint", "Docs"], "other": "Spell check" }, { "selected": ["main"] }] });
    assert_eq!(board.engine.count("/api/dashboard"), 0);
    let answers = |board: &Board| -> Vec<Value> {
        let sent = requests(board).into_iter().filter(|(route, _)| route == "POST /api/threads/a/answer");
        sent.map(|(_, body)| body).collect()
    };
    assert_eq!(answers(&board), [body]);
    board.engine.hold_action("answer", false);
    wait(&board, &chat);
    assert_eq!(line.text(), "Sent");
    assert!(board.engine.count("/api/dashboard") > 0);
    // The deny note goes only with a deny, and a replaced request shows the text of Android.
    note.set_text("Use the sample script.");
    say(&board, "a", "answer", 409, &json!({ "error": "Replaced by a newer request." }));
    approval.buttons[0].emit_clicked();
    wait(&board, &chat);
    let body = json!({ "requestId": "b".repeat(32), "decision": "deny", "note": "Use the sample script." });
    assert_eq!(answers(&board), [body]);
    assert_eq!((approval.line.text().as_str(), note.text().as_str()), ("Replaced by a newer request.", ""));
    assert_eq!(buttons(&approval), all(&["Deny", "Allow once"], false));
    // A card goes when the session no longer has its request. The other card stays as it is.
    change_list(&board, &[row(&Value::Null)]);
    assert_eq!(card_keys(&chat), [question_key]);
    assert!(Rc::ptr_eq(&question_card(&chat), &question));
    assert!(widgets[0].parent().is_none());
    // A new approval comes while the reader is higher up: the dot shows, and the jump goes to the request first.
    chat.adjustment().set_value(0.0);
    settle(&board.window);
    assert!(!chat.is_pinned.get());
    let plan = json!({ "kind": "plan", "title": "Approve the made-up plan?", "display": [], "note": false });
    change_list(&board, &[row(&approval_request("c", plan))]);
    let plan = approval_card(&chat);
    let labels = ["Keep planning", "Approve plan"];
    assert_eq!(plan.buttons.iter().map(|button| button.label().unwrap()).collect::<Vec<_>>(), labels);
    assert_eq!(*chat.jump_request.borrow(), Some(format!("approval:{}", "c".repeat(32))));
    assert!(is_shown(&chat.parts.jump_dot));
    wait_until(|| plan.is_armed.get());
    chat.parts.jump_button.emit_clicked();
    // The jump moved the card under the pointer: its buttons wait again.
    assert_eq!(buttons(&plan), all(&labels, false));
    settle(&board.window);
    let (adjustment, top) = (chat.adjustment(), card_top(&chat, &RequestCard::Approval(plan.clone())));
    assert_eq!(adjustment.value(), top.min(adjustment.upper() - adjustment.page_size()));
    assert!(!is_shown(&chat.parts.jump_dot));
    // Always allow shows only with its label, and it follows the state of the card as the other two buttons do.
    change_list(&board, &[row(&approval_request("d", json!({ "allowAlwaysLabel": "Always allow" })))]);
    let always = approval_card(&chat);
    let labels = ["Deny", "Allow once", "Always allow"];
    always.arm();
    assert_eq!(buttons(&always), all(&labels, false));
    wait_until(|| always.is_armed.get());
    assert_eq!(buttons(&always), all(&labels, true));
    say(&board, "a", "answer", 200, &json!({ "answered": true }));
    requests(&board);
    always.buttons[2].emit_clicked();
    assert_eq!(buttons(&always), all(&labels, false));
    wait(&board, &chat);
    assert_eq!(answers(&board), [json!({ "requestId": "d".repeat(32), "decision": "allow_always" })]);
    board.window.close_chat();
    assert!(board.window.state().chat.borrow().is_none());
}

pub fn chat_opens_only_for_remote_cards() {
    let local = session(
        "local",
        json!({ "chat": true, "canMessage": true, "provider": "claude-desktop-code", "providerLabel": "Claude" }),
    );
    let board = board_of(&[local, remote("remote", json!({}))], 1, (680, 420));
    say(&board, "remote", "chat", 200, &page(&[]));
    let routes = || requests(&board).into_iter().map(|(route, _)| route).collect::<Vec<_>>();
    let window = &board.window;
    routes();
    window.open_row(&window.card_for("local").unwrap(), None);
    assert!(window.state().chat.borrow().is_none());
    wait_until(|| window.state().opening.sessions.borrow().is_empty());
    board.wait();
    assert_eq!(routes(), ["POST /api/threads/local/open"]);
    let chat = open(&board, "remote");
    assert_eq!(chat.row.borrow().text("id"), "remote");
    assert_eq!(routes(), ["GET /api/threads/remote/chat?tools=1"]);
    // A second open of the same card only gives the text field the focus.
    let focus = || gtk::prelude::GtkWindowExt::focus(window);
    assert_eq!(focus().as_ref(), Some(chat.parts.entry.upcast_ref()));
    gtk::prelude::GtkWindowExt::set_focus(window, gtk::Widget::NONE);
    assert!(Rc::ptr_eq(&open(&board, "remote"), &chat));
    assert_eq!(focus().as_ref(), Some(chat.parts.entry.upcast_ref()));
    assert!(routes().is_empty());
}

pub fn the_chat_covers_the_whole_window() {
    let others = (0..60).map(|index| session(&format!("s{index}"), json!({})));
    let rows: Vec<_> = std::iter::once(remote("a", json!({}))).chain(others).collect();
    let board = board_of(&rows, 1, (1000, 420));
    say(&board, "a", "chat", 200, &page(&[]));
    let window = &board.window;
    let (content, search) = (&window.widgets().content_overlay, &window.widgets().search);
    let cards = content.child().unwrap();
    let is_taken = |key| window.window_key(key, gdk::ModifierType::empty()).is_stop();
    for width in [1000, 420] {
        window.set_default_size(width, 420);
        wait_until(|| window.width() == width);
        window.check_geometry();
        board.rest();
        let card = window.card_for("a").unwrap();
        // The board can be at another place than the card.
        let adjustment = window.widgets().scroll.hadjustment();
        adjustment.set_value(adjustment.upper());
        let position = adjustment.value();
        assert!(position > 0.0);
        let chat = open(&board, "a");
        let size = chat.widget().compute_bounds(content).unwrap();
        assert_eq!(
            [size.x(), size.y(), size.width(), size.height()],
            [0.0, 0.0, width as f32, content.height() as f32]
        );
        assert_eq!((content.width(), content.height()), (window.width(), window.height()));
        assert!(!cards.is_sensitive());
        assert!(!is_taken(gdk::Key::a));
        assert!(!window.widgets().search_row.reveals_child() && search.text().is_empty());
        assert!(is_taken(gdk::Key::Escape));
        assert!(window.state().chat.borrow().is_none() && chat.widget().parent().is_none());
        assert!(cards.is_sensitive());
        assert_eq!(focus(window), Some(card));
        settle(window);
        assert_eq!(adjustment.value(), position);
        open(&board, "a");
        window.open_search();
        assert!(window.state().chat.borrow().is_none() && cards.is_sensitive());
        assert!(window.widgets().search_focus.contains_focus());
        window.clear_search();
    }
}

pub fn chat_draft_and_failure() {
    let board = board_of(&[remote("a", json!({})), remote("b", json!({}))], 1, (900, 600));
    let window = &board.window;
    for id in ["a", "b"] {
        say(&board, id, "chat", 200, &page(&[]));
        say(&board, id, "message", 400, &json!({ "error": "Refused" }));
    }
    let chat = open(&board, "a");
    let editor = chat.parts.entry.parent().unwrap();
    let single = editor.height();
    chat.buffer().set_text(&"line\n".repeat(12));
    settle(window);
    let highest = (16.0 + 114.0 * window.state().geometry.text_scale.get()).round_ties_even();
    assert!(editor.height() > single);
    assert_eq!(f64::from(editor.height()), highest);
    chat.buffer().set_text("draft");
    assert_eq!(open(&board, "b").draft(), "");
    let chat = open(&board, "a");
    let parts = &chat.parts;
    assert_eq!(chat.draft(), "draft");
    let messages = |board: &Board| -> Vec<Value> {
        requests(board).into_iter().filter(|(route, _)| route.ends_with("/message")).map(|(_, body)| body).collect()
    };
    messages(&board);
    parts.entry.emit_by_name::<()>("preedit-changed", &[&"a"]);
    assert!(!chat.entry_key(gdk::Key::Return, gdk::ModifierType::empty()));
    parts.entry.emit_by_name::<()>("preedit-changed", &[&""]);
    chat.send();
    chat.send();
    wait(&board, &chat);
    let sent = messages(&board);
    assert_eq!(sent.len(), 1);
    assert_eq!(parts.status.text(), "Refused");
    assert!(parts.status.has_css_class("chat-error"));
    assert_eq!(parts.delivery.parent(), parts.composer.parent());
    assert_eq!(parts.retry_button.label().as_deref(), Some("Retry"));
    parts.retry_button.emit_clicked();
    wait(&board, &chat);
    assert_eq!(messages(&board), sent);
    parts.edit_button.emit_clicked();
    assert_eq!(chat.draft(), "draft");
    assert!(chat.entries.borrow().is_empty());
    chat.send();
    wait(&board, &chat);
    parts.dismiss_button.emit_clicked();
    assert!(chat.entries.borrow().is_empty());
    assert_eq!(chat.draft(), "");
    // The failure of a closed pane shows at its next open.
    chat.buffer().set_text("later");
    board.engine.hold_action("message", true);
    chat.send();
    open(&board, "b");
    board.engine.hold_action("message", false);
    let outbox = chat.outbox.clone();
    wait_until(|| outbox.borrow()[0].delivery.get() == Delivery::Failed);
    let chat = open(&board, "a");
    assert_eq!(chat.parts.status.text(), "Refused");
    window.set_visible(false);
    requests(&board);
    chat.fetch(None);
    assert!(!chat.is_loading.get());
    assert_eq!(chat.poll_period.get(), None);
    // One read when the board shows again. A second one waits for its reply.
    board.engine.hold_action("chat", true);
    window.present();
    wait_until(|| board.engine.waiting("chat") == 1);
    settle(window);
    assert_eq!(requests(&board).len(), 1);
    board.engine.hold_action("chat", false);
    wait(&board, &chat);
}

pub fn chat_older_and_pin() {
    let board = board_of(&[remote("a", json!({}))], 1, (680, 420));
    let time = |index: i64| 1_700_000_000_000 + index;
    let mut turns: Vec<_> = (0..25).map(|index| turn("assistant", &"test".repeat(20), time(index))).collect();
    let with_older = |turns: &[Value]| json!({ "turns": turns, "older": "a" });
    say(&board, "a", "chat", 200, &with_older(&turns));
    let chat = open(&board, "a");
    let first_turn = last(&blocks(&chat)[0]);
    assert!(f64::from(first_turn.width()) >= f64::from(chat.widget().width()) * 0.85);
    let look = (first_turn.margin_start(), first_turn.margin_end(), first_turn.tooltip_text());
    assert_eq!(look, (12, 12, None));
    let older = &chat.parts.older;
    assert!(older.has_css_class("chat-older"));
    let adjustment = chat.adjustment();
    adjustment.set_value(adjustment.upper() - adjustment.page_size() - 23.0);
    assert!(chat.is_pinned.get());
    turns.push(json!({ "role": "assistant", "text": "next" }));
    say(&board, "a", "chat", 200, &with_older(&turns));
    chat.fetch(None);
    wait(&board, &chat);
    assert!(chat.is_at_end());
    // The viewport shows the value that `resized` set inside the allocation of the scroller.
    settle(&board.window);
    let feed = first(&first(chat.parts.scroll.upcast_ref()));
    let top = feed.compute_point(&chat.parts.scroll, &graphene::Point::zero()).unwrap().y();
    assert_eq!(f64::from(top), f64::from(feed.margin_top()) - adjustment.value());
    adjustment.set_value(0.0);
    assert!(!chat.is_pinned.get());
    let height = adjustment.upper();
    say(&board, "a", "older", 500, &json!({ "error": "Failed" }));
    older.emit_clicked();
    wait(&board, &chat);
    assert_eq!(older.label().as_deref(), Some("Cannot load older turns. Tap to retry."));
    assert!(older.has_css_class("chat-error"));
    say(&board, "a", "older", 200, &page(&turns[..5]));
    older.emit_clicked();
    assert!(!older.has_css_class("chat-error"));
    wait(&board, &chat);
    wait_until(|| chat.anchor.get().is_none());
    assert!(adjustment.value() > 0.0);
    assert!((adjustment.value() - (adjustment.upper() - height)).abs() <= 1.0);
}

/// `CHAT_MARKDOWN` of the baseline test
fn markdown() -> String {
    let code = (0..30).map(|index| {
        format!("print({index})  # a long line that needs the horizontal scroll to read in a narrow chat")
    });
    let start = [
        "# Release notes",
        "### Smaller heading",
        "Plain <b>tag</b> & <span>x</span> with **bold**, *italic*, ~~strike~~, `code`,",
        "[a site](https://example.test/a?b=1&c=2) and [a script](javascript:alert) <mailto:someone@example.test>.",
        "",
        "```python",
    ];
    let end = [
        "```",
        "- first item",
        "  - [x] a done task",
        "  - [ ] an open task",
        "1. numbered item",
        "",
        "> A quote with *style*",
        "> > and a nested quote",
        "",
        "---",
        "",
        "| Name | Count | State |",
        "|:--|--:|:-:|",
        "| alpha | 12 | ok |",
        "| beta | 3 | **slow** |",
    ];
    start.into_iter().map(String::from).chain(code).chain(end.map(String::from)).collect::<Vec<_>>().join("\n")
}

/// A program of the test gets the web links, so no browser starts.
#[cfg(target_os = "linux")]
fn take_web_links() -> std::path::PathBuf {
    use gtk::gio;
    let [data, config] =
        ["XDG_DATA_HOME", "XDG_CONFIG_HOME"].map(|name| std::path::PathBuf::from(std::env::var(name).unwrap()));
    let opened = data.join("opened-link");
    let (applications, script) = (data.join("applications"), data.join("open-link"));
    std::fs::create_dir_all(&applications).unwrap();
    std::fs::write(&script, format!("printf %s \"$1\" > {}\n", opened.display())).unwrap();
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Test\nExec=/bin/sh {} %u\nMimeType=x-scheme-handler/https;\n",
        script.display()
    );
    std::fs::write(applications.join("asb-test-link.desktop"), entry).unwrap();
    std::fs::write(
        config.join("mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/https=asb-test-link.desktop\n",
    )
    .unwrap();
    wait_until(|| {
        gio::AppInfo::default_for_uri_scheme("https").and_then(|app| app.id()).as_deref()
            == Some("asb-test-link.desktop")
    });
    opened
}

pub fn chat_markdown() {
    let board = board_of(&[remote("a", json!({}))], 1, (680, 600));
    let phone = "[Sent from the owner's phone (Pixel) through ASB.]\n**hi**";
    let turns = [
        turn("assistant", &markdown(), NOW),
        json!({ "role": "peer", "name": "user", "fromPhone": true, "text": phone, "atMs": NOW + 1 }),
    ];
    say(&board, "a", "chat", 200, &page(&turns));
    let chat = open(&board, "a");
    let markdown_blocks = |chat: &RemoteChat| children(&last(&last(&blocks(chat)[0])));
    assert_eq!(label_of(&last(&blocks(&chat)[0])), "Codex");
    let parts = markdown_blocks(&chat);
    let [heading, small, paragraph, code, items, quote, rule, table] = &parts[..] else { panic!("{}", parts.len()) };
    assert_eq!((text_of(heading), heading.accessible_role()), ("Release notes".into(), gtk::AccessibleRole::Heading));
    assert!(heading.has_css_class("chat-h1") && small.has_css_class("chat-h3"));
    // The text of a turn is escaped: tags and entities show as text, and only an http(s) link has a link tag.
    assert!(text_of(paragraph).starts_with("Plain <b>tag</b> & <span>x</span> with bold, italic, strike, code,"));
    let paragraph = paragraph.downcast_ref::<gtk::Label>().unwrap();
    let markup = paragraph.label();
    assert!(markup.contains("&lt;b&gt;tag&lt;/b&gt; &amp; &lt;span&gt;"));
    let links: Vec<_> = markup.split("<a href=\"").skip(1).map(|rest| rest.split('"').next().unwrap()).collect();
    assert_eq!(links, ["https://example.test/a?b=1&amp;c=2"]);
    assert!(paragraph.is_selectable());
    let click = |uri: &str| paragraph.emit_by_name::<bool>("activate-link", &[&uri]);
    assert!(click("javascript:alert"));
    #[cfg(target_os = "linux")]
    {
        let opened = take_web_links();
        assert!(click("https://example.test/a?b=1&c=2"));
        wait_until(|| std::fs::read_to_string(&opened).is_ok_and(|link| !link.is_empty()));
        assert_eq!(std::fs::read_to_string(&opened).unwrap(), "https://example.test/a?b=1&c=2");
    }
    let items = children(items);
    assert_eq!(items.iter().map(|item| text_of(&first(item))).collect::<Vec<_>>(), ["-", "☑", "☐", "1."]);
    assert_eq!(items.iter().map(WidgetExt::margin_start).collect::<Vec<_>>(), [0, 16, 16, 0]);
    assert_eq!(text_of(&last(&items[3])), "numbered item");
    assert!(first(quote).has_css_class("chat-quote-bar"));
    assert!(rule.is::<gtk::Separator>());
    let grid: gtk::Grid = first(&first(table)).downcast().unwrap();
    let cells = |line| [0, 1, 2].map(|column| text_of(&grid.child_at(column, line).unwrap()));
    assert_eq!(
        (cells(0), cells(4)),
        (["Name", "Count", "State"].map(String::from), ["beta", "3", "slow"].map(String::from))
    );
    assert_eq!(grid.child_at(1, 2).and_downcast::<gtk::Label>().unwrap().xalign(), 1.0);
    assert!(grid.child_at(0, 3).unwrap().has_css_class("chat-table-faint"));
    // The turn from the phone drops its first line.
    assert_eq!(text_of(&first(&last(&last(&blocks(&chat)[1])))), "hi");
    // A long code block shows 10 lines. It stays open when its turn is built again.
    let code_state = |code: &gtk::Widget| {
        let text: gtk::Label = first(&first(&first(code))).downcast().unwrap();
        let toggle = last(code).downcast::<gtk::Button>().unwrap();
        (text.text().matches('\n').count(), toggle.label().unwrap().to_string(), text.is_selectable())
    };
    assert_eq!(code_state(code), (9, "Show all 30 lines".into(), true));
    last(code).downcast::<gtk::Button>().unwrap().emit_clicked();
    assert_eq!(code_state(code), (29, "Show fewer lines".into(), true));
    chat.fetch(None);
    wait(&board, &chat);
    assert_eq!(markdown_blocks(&chat), parts);
    chat.restyle();
    wait(&board, &chat);
    let again = markdown_blocks(&chat);
    assert_ne!(again[3], parts[3]);
    assert_eq!(code_state(&again[3]), (29, "Show fewer lines".into(), true));
}

pub fn a_double_click_on_send_posts_the_draft_once() {
    let board = board_of(&[remote("a", json!({}))], 1, (900, 550));
    say(&board, "a", "chat", 200, &page(&[]));
    say(&board, "a", "message", 200, &json!({ "sent": true }));
    let chat = open(&board, "a");
    chat.buffer().set_text("First line\nSecond line");
    chat.parts.send_button.emit_clicked();
    chat.parts.send_button.emit_clicked();
    wait(&board, &chat);
    let texts: Vec<_> = requests(&board)
        .into_iter()
        .filter(|(route, _)| route == "POST /api/threads/a/message")
        .map(|(_, body)| body["text"].clone())
        .collect();
    assert_eq!(texts, ["First line\nSecond line"]);
    assert_eq!(chat.draft(), "");
}

pub fn remote_chat() {
    let row = |stamp: i64| [remote("a", json!({ "updatedAtMs": stamp })), remote("b", json!({ "canMessage": false }))];
    let board = board_of(&row(NOW), 1, (500, 550));
    let window = &board.window;
    let phone = "[Sent from the owner's phone (Pixel) through ASB.]\nhello";
    let turns = vec![
        json!({ "role": "user", "text": "hello" }),
        json!({ "role": "peer", "name": "user", "fromPhone": true, "text": phone }),
        json!({ "role": "tool", "state": "failed" }),
        json!({ "role": "tool", "state": "done" }),
        json!({ "role": "peer", "name": "test", "text": "reply" }),
    ];
    let with_older = |turns: &[Value]| json!({ "turns": turns, "older": "abc+" });
    say(&board, "a", "chat", 200, &with_older(&turns));
    requests(&board);
    let chat = open(&board, "a");
    let parts = &chat.parts;
    let routes = |board: &Board| requests(board).into_iter().map(|(route, _)| route).collect::<Vec<_>>();
    assert_eq!(routes(&board), ["GET /api/threads/a/chat?tools=1"]);
    let cards = window.widgets().content_overlay.child().unwrap();
    assert!(!cards.is_sensitive());
    let shown = blocks(&chat);
    let mine = last(&shown[1]);
    assert_eq!(first(&shown[0]), last(&shown[0]));
    assert_eq!(text_of(&first(&last(&shown[0]))), "You");
    // The turn from the phone: "You" without the first line, as a band over the full width, with no divider next to it.
    assert_eq!(text_of(&first(&mine)), "You");
    assert!(first(&mine).has_css_class("chat-you"));
    assert_eq!(text_of(&first(&last(&mine))), "hello");
    assert_eq!((mine.halign(), mine.margin_start(), mine.margin_end()), (gtk::Align::Fill, 0, 0));
    assert!(mine.has_css_class("chat-yours") && !mine.has_css_class("chat-bubble"));
    assert_eq!(label_of(&mine), "You");
    assert_eq!((first(&shown[1]), first(&shown[2])), (mine.clone(), last(&shown[2])));
    assert_eq!([0, 1, 2, 3].map(|index| shown[index].margin_top()), [0, 2, 2, 0]);
    let divider = first(&shown[3]);
    assert!(divider.is::<gtk::Separator>());
    let margins = [divider.margin_start(), divider.margin_end(), divider.margin_top(), divider.margin_bottom()];
    assert_eq!(margins, [12, 12, 2, 2]);
    assert_eq!(parts.blocks.spacing(), 8);
    assert!(!is_shown(&parts.status));
    assert!(parts.send_button.get_sensitive());
    assert_eq!(parts.send_button.tooltip_text().as_deref(), Some("Write a message first"));
    let run = chat.entries.borrow().iter().find_map(PaneEntry::tools).map(chat_run_label);
    assert_eq!(run.as_deref(), Some("2 tool calls, 1 failed"));
    let peer = last(&shown[3]);
    assert_eq!(text_of(&first(&peer)), "Peer · test");
    assert!(first(&peer).has_css_class("chat-sender") && !first(&peer).has_css_class("chat-you"));
    assert!(!peer.has_css_class("chat-yours"));
    assert_eq!((peer.margin_start(), peer.margin_end()), (12, 12));
    window.set_default_size(900, 550);
    wait_until(|| window.width() == 900);
    window.check_geometry();
    settle(window);
    assert_eq!(whole_width(&chat.widget()), 900.0);
    assert!(!cards.is_sensitive());
    // A list with the same time of the session reads nothing.
    change_list(&board, &row(NOW));
    assert!(routes(&board).is_empty());
    let more = [&turns[..], &[json!({ "role": "assistant", "text": "ok" })]].concat();
    say(&board, "a", "chat", 200, &with_older(&more));
    change_list(&board, &row(NOW + 1));
    assert_eq!(routes(&board), ["GET /api/threads/a/chat?tools=1"]);
    assert_eq!(blocks(&chat)[..4], shown);
    say(&board, "a", "older", 200, &page(&[json!({ "role": "assistant", "text": "first" })]));
    parts.older.emit_clicked();
    wait(&board, &chat);
    assert_eq!(routes(&board), ["GET /api/threads/a/chat?tools=1&before=abc%2B"]);
    assert!(!is_shown(&parts.older));
    chat.buffer().set_text(&"a".repeat(20_001));
    assert_eq!(chat.buffer().char_count(), 20_000);
    assert!(is_shown(&parts.cut_note));
    assert_eq!(parts.limit_note.text(), "Shorten to 12,000 characters to send.");
    assert!(!parts.send_button.get_sensitive());
    chat.buffer().set_text("text\nmore");
    assert!(!is_shown(&parts.cut_note));
    assert!(!chat.entry_key(gdk::Key::Return, gdk::ModifierType::SHIFT_MASK));
    let unconfirmed = "Not confirmed. Try again: the session gets it only once.";
    say(&board, "a", "message", 504, &json!({ "error": unconfirmed }));
    assert!(chat.entry_key(gdk::Key::Return, gdk::ModifierType::empty()));
    assert_eq!(parts.status.text(), "Sending");
    assert!(!parts.send_button.get_sensitive());
    wait(&board, &chat);
    assert_eq!(parts.status.text(), unconfirmed);
    assert_eq!(parts.retry_button.label().as_deref(), Some("Send again"));
    let messages = |board: &Board| -> Vec<Value> {
        requests(board)
            .into_iter()
            .filter(|(route, _)| route == "POST /api/threads/a/message")
            .map(|(_, body)| body)
            .collect()
    };
    let sent = messages(&board);
    assert_eq!((sent.len(), &sent[0]["text"]), (1, &json!("text\nmore")));
    let identity = sent[0]["messageId"].as_str().unwrap();
    assert!(identity.len() == 32 && identity.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    say(&board, "a", "message", 200, &json!({ "sent": true }));
    parts.retry_button.emit_clicked();
    wait(&board, &chat);
    assert_eq!(messages(&board), sent);
    assert_eq!((parts.status.text().as_str(), chat.draft().as_str()), ("Sent.", ""));
    // The late reply of another pane changes nothing.
    board.engine.hold_action("chat", true);
    chat.fetch(None);
    wait_until(|| board.engine.waiting("chat") == 1);
    window.open_row(&window.card_for("b").unwrap(), None);
    let other = self::chat(window);
    assert!(!is_shown(&other.parts.composer) && !other.parts.entry.get_sensitive());
    assert_eq!(other.parts.footer_note.text(), "This session cannot get messages.");
    say(&board, "b", "chat", 404, &json!({ "error": "x" }));
    board.engine.hold_action("chat", false);
    wait(&board, &other);
    assert!(chat.is_loading.get());
    assert_eq!(other.parts.error.text(), CHAT_NONE);
    // Escape closes the pane, and then it clears the search.
    window.widgets().search.set_text("summer");
    let escape = || window.window_key(gdk::Key::Escape, gdk::ModifierType::empty()).is_stop();
    assert!(escape());
    assert!(window.state().chat.borrow().is_none());
    assert_eq!(window.widgets().search.text(), "summer");
    assert!(escape());
    assert_eq!(window.widgets().search.text(), "");
    requests(&board);
    say_list(&board, &row(NOW + 2));
    window.refresh(false, true);
    board.wait();
    chat.fetch(None);
    run_for(50);
    assert!(routes(&board).is_empty());
}

// The end of a pane

fn long_turns(count: i64) -> Vec<Value> {
    (0..count).map(|index| turn("assistant", &format!("**Turn** {index}\n\n```\ncode\n```"), index)).collect()
}

/// Closes the pane during some work. Nothing may keep it.
fn assert_pane_ends(board: &Board, prepare: impl FnOnce(&RemoteChat)) {
    let chat = open(board, "a");
    prepare(&chat);
    let parts = &chat.parts;
    let root = chat.widget().downgrade();
    let widgets: [&gtk::Widget; 4] = [
        parts.blocks.upcast_ref(),
        parts.entry.upcast_ref(),
        parts.requests.upcast_ref(),
        parts.jump_button.upcast_ref(),
    ];
    let (widgets, pane) = (widgets.map(ObjectExt::downgrade), Rc::downgrade(&chat));
    board.window.close_chat();
    drop(chat);
    let is_gone = |widget: &glib::WeakRef<gtk::Widget>| widget.upgrade().is_none();
    wait_until(|| pane.upgrade().is_none() && is_gone(&root) && widgets.iter().all(is_gone));
    // The replies that come now find no pane.
    for action in ["chat", "message", "answer"] {
        board.engine.hold_action(action, false);
    }
    run_for(50);
}

pub fn a_closed_pane_goes_during_its_work() {
    let row = remote("a", json!({ "question": question_request(), "approval": approval_request("b", json!({})) }));
    let board = board_of(&[row], 1, (900, 700));
    say(&board, "a", "chat", 200, &page(&long_turns(40)));
    let engine = &board.engine;
    assert_pane_ends(&board, |_| {});
    assert_pane_ends(&board, |chat| {
        engine.hold_action("chat", true);
        chat.fetch(None);
        wait_until(|| engine.waiting("chat") == 1);
    });
    assert_pane_ends(&board, |chat| {
        engine.hold_action("message", true);
        chat.buffer().set_text("a message");
        chat.send();
        wait_until(|| engine.waiting("message") == 1);
    });
    // The two reads after a message, and the wait of the second one
    assert_pane_ends(&board, |chat| {
        chat.outbox.borrow_mut().clear();
        chat.buffer().set_text("a message");
        chat.send();
        wait(&board, chat);
        assert!(chat.after_send.is_set());
    });
    assert_pane_ends(&board, |chat| {
        engine.hold_action("answer", true);
        let card = approval_card(chat);
        wait_until(|| card.is_armed.get());
        card.buttons[1].emit_clicked();
        wait_until(|| engine.waiting("answer") == 1);
    });
    assert_pane_ends(&board, |chat| {
        chat.restyle();
        assert!(chat.fill_idle.is_set());
    });
    assert_pane_ends(&board, |chat| {
        approval_card(chat).arm();
        assert!(!approval_card(chat).is_armed.get());
    });
    // A read and a layout that wait, with the place of the reader held
    say(&board, "a", "chat", 200, &json!({ "turns": long_turns(40), "older": "a" }));
    say(&board, "a", "older", 200, &page(&long_turns(60)));
    assert_pane_ends(&board, |chat| {
        chat.adjustment().set_value(0.0);
        chat.parts.older.emit_clicked();
        wait_until(|| chat.anchor.get().is_some());
    });
}

/// D-98: the pane keeps its state of 1.26.0, and the board draws the cards of the list.
pub fn a_read_that_gets_no_thread_leaves_the_pane_and_the_cards_work() {
    let rows = |stamp: i64, title: &str| {
        [remote("a", json!({ "updatedAtMs": stamp, "title": title })), remote("b", json!({ "title": title }))]
    };
    let board = board_of(&rows(NOW, "Old"), 1, (900, 700));
    say(&board, "a", "chat", 200, &page(&long_turns(3)));
    let (window, chat) = (&board.window, open(&board, "a"));
    let Value::Object(list) = dashboard(json!({ "threads": rows(NOW + 1, "New") })) else { unreachable!() };
    say_list(&board, &rows(NOW + 1, "New"));
    requests(&board);
    if without_new_threads(|| window.apply_dashboard(Some(list), None, None, false)).is_none() {
        return;
    }
    assert!(chat.is_loading.get() && !chat.is_queued.get() && chat.poll_period.get().is_none());
    assert_eq!((chat.parts.title.text().as_str(), chat.entries.borrow().len()), ("New", 3));
    let names = ["a", "b"].map(|id| label_of(&window.card_for(id).unwrap()));
    assert!(names.iter().all(|name| name.contains("New")), "{names:?}");
    // The pane reads again only after a new open.
    chat.fetch(None);
    assert!(chat.is_queued.get() && requests(&board).is_empty());
    window.close_chat();
    assert!(!open(&board, "a").is_loading.get());
    assert_eq!(requests(&board).len(), 1);
}

/// The memory of this program in MB
#[cfg(target_os = "linux")]
fn memory() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("RssAnon:")).unwrap();
    line.trim().trim_end_matches(" kB").parse::<f64>().unwrap() / 1024.0
}

#[cfg(target_os = "linux")]
pub fn a_hundred_opens_and_closes_keep_no_memory() {
    let row = remote("a", json!({ "question": question_request(), "approval": approval_request("b", json!({})) }));
    let board = board_of(&[row], 1, (900, 700));
    say(&board, "a", "chat", 200, &page(&long_turns(30)));
    let open_many = |count: usize| {
        for _ in 0..count {
            let pane = Rc::downgrade(&open(&board, "a"));
            board.window.close_chat();
            wait_until(|| pane.upgrade().is_none());
        }
        memory()
    };
    let (first, second) = (open_many(50), open_many(50));
    println!("    {first:.1} MB after 50 opens, {second:.1} MB after 100");
    assert!(second - first < 4.0, "{first} MB, then {second} MB");
}

#[cfg(not(target_os = "linux"))]
pub fn a_hundred_opens_and_closes_keep_no_memory() {}

/// Each wait of the pane ends with the pane.
pub fn a_closed_pane_reads_nothing_more() {
    let board = board_of(&[remote("a", json!({ "state": "working" }))], 1, (900, 700));
    say(&board, "a", "chat", 200, &page(&long_turns(3)));
    let chat = open(&board, "a");
    assert_eq!(chat.poll_period.get(), Some(2000));
    board.window.close_chat();
    requests(&board);
    run_for(2200);
    assert!(requests(&board).is_empty());
    assert_eq!(chat.poll_period.get(), None);
}
