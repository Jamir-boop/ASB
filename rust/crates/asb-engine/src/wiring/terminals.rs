//! The keys that ASB types into agy and mcode, and the watch of an agy approval (`answerAgy`, `approveAgy`, `answerMcode`, `approveMcode`, and
//! `watchAgyApproval`).

use std::rc::Rc;

use asb_core::agy::request::{Approval, KeyOutcome};
use asb_core::agy::screen::{
    AGY_WATCH_INTERVAL, ApprovalWatch, WatchStep, agy_approval_shown, answer_agy_in_kitty, approve_agy_in_kitty,
};
use asb_core::mcode::console::{
    HELPER_TIMEOUT, answer_mcode_in_console, approve_mcode_in_console, run_console_helper, run_helper_program,
};
use asb_core::mcode::kitty::{answer_mcode_in_kitty, approve_mcode_in_kitty};
use asb_core::path;
use asb_core::platform_paths::records_dir;
use asb_core::row::{Row, key};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{MissedTickBehavior, interval};

use super::Switchboard;
use crate::questions::RequestContent;
use crate::server::{TypeAnswer, TypedAnswer, WatchAgy};

impl Switchboard {
    fn agy_records_dir(&self) -> String {
        let options = self.options();
        records_dir("agy", &options.env, &options.home, options.platform)
    }

    /// Windows types into the console of the live mcode (Windows Terminal); Linux into the kitty window of agy or mcode.
    pub(super) fn answer_typer(&self) -> TypeAnswer {
        let board = self.clone();
        Rc::new(move |row: Row, answer, request_at_ms| {
            let (kitty, mcode) = (board.0.kitty.clone(), board.0.mcode.clone());
            let agy_records_dir = board.agy_records_dir();
            let helper = path::join(&[&board.options().root, "scripts", "asb-console-input.ps1"]);
            let is_windows = board.options().platform.is_windows();
            let type_keys = move || {
                let (id, at_ms) = (row.text(key::EXTERNAL_ID), Some(request_at_ms as f64));
                if row.text(key::PROVIDER) != "mcode" {
                    let source_dir = row.hidden.source_dir.as_deref().filter(|folder| !folder.is_empty());
                    let folder = source_dir.unwrap_or(&agy_records_dir);
                    return Ok(match &answer {
                        TypedAnswer::Items(questions, items) => {
                            answer_agy_in_kitty(folder, id, questions, items, &kitty)
                        }
                        TypedAnswer::Decision(approval, decision) => {
                            approve_agy_in_kitty(folder, id, approval, *decision, &kitty)
                        }
                    });
                }
                let folder = &mcode.records_dir;
                if !is_windows {
                    return Ok(match &answer {
                        TypedAnswer::Items(questions, items) => {
                            answer_mcode_in_kitty(folder, id, questions, items, at_ms, &kitty)
                        }
                        TypedAnswer::Decision(approval, decision) => {
                            approve_mcode_in_kitty(folder, id, approval, *decision, at_ms, &kitty)
                        }
                    });
                }
                let run = |input: &_| {
                    let find = |name: &str| (mcode.find_executable)(name);
                    run_console_helper(input, &helper, find, run_helper_program, HELPER_TIMEOUT)
                };
                match &answer {
                    TypedAnswer::Items(questions, items) => {
                        answer_mcode_in_console(folder, id, questions, items, at_ms, &kitty.home, run)
                    }
                    TypedAnswer::Decision(approval, decision) => {
                        approve_mcode_in_console(folder, id, approval, *decision, at_ms, &kitty.home, run)
                    }
                }
            };
            Box::pin(async move { spawn_blocking(type_keys).await.unwrap_or(Ok(KeyOutcome::Failed)) })
        })
    }

    /// The card of an agy approval shows only while agy has its dialog on the screen.
    pub(super) fn agy_watcher(&self) -> WatchAgy {
        let board = self.clone();
        Rc::new(move |request_id, session_key, _| {
            let requests = board.options().requests.clone();
            let request = requests.open_requests().into_iter().find(|request| request.request_id == request_id)?;
            let RequestContent::Approval(approval) = &request.content else { return None };
            let approval: Approval = approval.into();
            let (board, session_key) = (board.clone(), session_key.to_owned());
            let mut task = JoinSet::new();
            task.spawn_local(async move {
                let is_open = || requests.open_requests().iter().any(|open| open.request_id == request.request_id);
                let mut watch = ApprovalWatch::new(board.now());
                let mut ticks = interval(AGY_WATCH_INTERVAL);
                ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
                loop {
                    ticks.tick().await;
                    if !is_open() {
                        return;
                    }
                    let (folder, kitty) = (board.agy_records_dir(), board.0.kitty.clone());
                    let (id, approval) = (session_key.clone(), approval.clone());
                    let shown = spawn_blocking(move || agy_approval_shown(&folder, &id, &approval, &kitty)).await;
                    if !is_open() {
                        return;
                    }
                    match watch.next(shown.unwrap_or_default(), board.now()) {
                        WatchStep::Wait => {}
                        WatchStep::Matched => drop(requests.set_on_screen(&request.request_id, true)),
                        WatchStep::Gone => return requests.close(&request.request_id),
                    }
                }
            });
            Some(Box::new(task))
        })
    }
}
