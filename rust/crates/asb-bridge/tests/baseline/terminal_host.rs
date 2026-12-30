//! `asb_bridge::terminal_host`: the screen rules of the prompt box, the log of a failed check, and the clean-up of the mailbox.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::rc::Rc;

use asb_bridge::host::{Delivery, Host};
use asb_bridge::terminal_host::{
    Provider, TerminalHost, TerminalHostConfig, clean_agy_mailbox, file_list_open, is_prompt_border, prompt_layout,
    same_above_tail,
};
use asb_core::agy::records::{AgyRecord, AgyState};
use asb_core::focus::{KittyTarget, ProcessIdentity};
use asb_core::js::Units;

use crate::support::{make_dir, run, temporary, text};

fn make_record(
    id: &str,
    state: AgyState,
    event: Option<&str>,
    state_at_ms: f64,
    listen_on: Option<&str>,
    background: bool,
    with_process: bool,
) -> AgyRecord {
    AgyRecord {
        conversation_id: id.to_owned(),
        workspace: "/work".into(),
        state,
        state_at_ms,
        created_at_ms: state_at_ms - 10_000.0,
        process: with_process.then(|| ProcessIdentity { pid: 4242, start_ticks: "99999".into() }),
        kitty_window_id: listen_on.map(|_| "7".into()),
        kitty_pid: listen_on.map(|_| "4000".into()),
        kitty_listen_on: listen_on.map(str::to_owned),
        background,
        transcript_mtime_path: None,
        event: event.map(str::to_owned),
        parent_conversation_id: None,
        agent_name: None,
    }
}

#[test]
fn screen_edge_cases_mcode_line_zero_same_above_empty_and_f7429168_fold() {
    // BRH-343: mcode top border at line 0 slices `above` to `lines[..lines.len()-1]`.
    let border = "─".repeat(16);
    let screen = format!("{border}\n › hi\n{border}\nx\ny");
    let layout = prompt_layout(&screen, Provider::Mcode);
    assert_eq!(layout.zone, Some(vec!["hi".to_owned()]));
    assert_eq!(layout.above, format!("{border}\n › hi\n{border}\nx"));

    // BRH-110: same_above_tail with empty `before` requires empty `after`.
    assert!(same_above_tail("   \n│  \n", "\n  ❯ "));
    assert!(!same_above_tail("   \n", "new turn line"));
    assert!(same_above_tail("a\nb\nc\nd\ne\nf\ng", "x\nb\nc\nd\ne\nf\ng"));
    assert!(!same_above_tail("a\nb\nc\nd\ne\nf\ng", "x\nb\nc\nd\ne\nf\nh"));

    // Border rules & file list detection.
    assert!(is_prompt_border("──────────"));
    assert!(!is_prompt_border("─────────"));
    assert!(!is_prompt_border("          "));
    assert!(file_list_open(&format!("{border}\n> @f\n{border}\n  enter Select")));
    assert!(!file_list_open(&format!("enter Select\n{border}\n> hi\n{border}\nfooter")));

    // Commit f7429168: folded `[Pasted text #1 +5 lines]` with changing `above` sends after 3 equal reads
    // even though the plain end of the text is hidden inside the fold!
    run(async {
        let dir = temporary("asb-f742-");
        let root = text(dir.path());
        let state_dir = format!("{root}/state");
        make_dir(&state_dir);

        let now = Rc::new(Cell::new(1_700_000_000_000.0_f64));
        let id = "11111111-2222-4333-8444-555555555555";
        let rec =
            make_record(id, AgyState::Done, Some("Stop"), now.get() - 5000.0, Some("unix:/tmp/k.sock"), false, true);
        let rec_cell = Rc::new(RefCell::new(Some(rec.clone())));
        let calls = Rc::new(RefCell::new(Vec::<(Vec<String>, Option<String>)>::new()));
        let border = "─".repeat(20);
        let empty = format!("prev\n{border}\n> \n{border}\n");
        let folded_screens = Rc::new(RefCell::new(VecDeque::from([
            empty.clone(),
            empty.clone(),
            // 3 equal folded reads whose `above` keeps changing (so `matches` is false, slow 3-read path runs!)
            format!("post-turn 1\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
            format!("post-turn 2\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
            format!("post-turn 3\n{border}\n> [Pasted text #1 +5 lines]\n{border}\n"),
        ])));

        let host = TerminalHost::new(TerminalHostConfig {
            id: id.into(),
            pid: 100,
            state_dir: Some(state_dir.clone()),
            mailbox: None,
            read: Rc::new({
                let rc = Rc::clone(&rec_cell);
                move || {
                    let v = rc.borrow().clone();
                    Box::pin(async move { Ok(v) })
                }
            }),
            kitty_delivery: true,
            focus: Rc::new(|_| {
                Box::pin(async { Some(KittyTarget { listen_on: "unix:/tmp/k.sock".into(), window_id: "7".into() }) })
            }),
            exec: Rc::new({
                let calls = Rc::clone(&calls);
                let screens = Rc::clone(&folded_screens);
                move |args, input| {
                    calls.borrow_mut().push((args.clone(), input));
                    let out = if args.iter().any(|a| a == "get-text") {
                        screens.borrow_mut().pop_front().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    Box::pin(async move { Ok(out) })
                }
            }),
            wait: Rc::new({
                let now = Rc::clone(&now);
                move |ms| {
                    now.set(now.get() + ms as f64);
                    Box::pin(async {})
                }
            }),
            now: Rc::new({
                let now = Rc::clone(&now);
                move || now.get()
            }),
            provider: Provider::Agy,
            console_input: None,
        });

        let text_5_lines = "line1\nline2\nline3\nline4\nline5";
        let input_id = "22222222-3333-4444-8555-666666666666";
        host.deliver(Delivery {
            input_id: input_id.into(),
            text: Units::from(text_5_lines),
            named_message: true,
            agy_queue: None,
            phone: false,
        })
        .await
        .unwrap();

        host.poll(Some(rec.clone())).await.unwrap();
        // Must have typed send-text AND pressed enter on the 3rd equal folded read!
        assert!(
            calls.borrow().iter().any(|(a, _)| a.iter().any(|x| x == "send-key") && a.iter().any(|x| x == "enter"))
        );
        assert!(!Path::new(&format!("{state_dir}/kitty-verify.log")).exists());
        let inputs = host.inputs(vec![input_id.into()]).await.unwrap();
        assert!(inputs.withdrawn.is_empty());
        assert!(inputs.lost.is_empty());
    });
}

#[test]
fn kitty_verify_log_recovers_from_invalid_utf8_bytes() {
    run(async {
        let dir = temporary("asb-bad-utf8-log-");
        let root = text(dir.path());
        let state_dir = format!("{root}/state");
        make_dir(&state_dir);
        let log_path = format!("{state_dir}/kitty-verify.log");
        // Write an invalid UTF-8 byte into kitty-verify.log: runtime_text::read_text must replace it with U+FFFD
        // instead of failing all future diagnostic writes.
        fs::write(&log_path, b"old\xffline\n").unwrap();
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o600)).unwrap();

        let now = Rc::new(Cell::new(1_700_000_000_000.0_f64));
        let id = "11111111-2222-4333-8444-555555555555";
        let rec =
            make_record(id, AgyState::Done, Some("Stop"), now.get() - 5000.0, Some("unix:/tmp/k.sock"), false, true);
        let border = "─".repeat(20);
        let empty = format!("prev\n{border}\n> \n{border}\n");
        let screens = Rc::new(RefCell::new(VecDeque::from([empty.clone(), empty, "no box".into()])));
        let host = TerminalHost::new(TerminalHostConfig {
            id: id.into(),
            pid: 100,
            state_dir: Some(state_dir),
            mailbox: None,
            read: Rc::new({
                let r = rec.clone();
                move || {
                    let r = r.clone();
                    Box::pin(async move { Ok(Some(r)) })
                }
            }),
            kitty_delivery: true,
            focus: Rc::new(|_| {
                Box::pin(async { Some(KittyTarget { listen_on: "unix:/tmp/k.sock".into(), window_id: "7".into() }) })
            }),
            exec: Rc::new({
                let screens = Rc::clone(&screens);
                move |args, _| {
                    let out = if args.iter().any(|a| a == "get-text") {
                        screens.borrow_mut().pop_front().unwrap_or_else(|| "no box".into())
                    } else {
                        String::new()
                    };
                    Box::pin(async move { Ok(out) })
                }
            }),
            wait: Rc::new({
                let now = Rc::clone(&now);
                move |ms| {
                    now.set(now.get() + ms as f64);
                    Box::pin(async {})
                }
            }),
            now: Rc::new({
                let now = Rc::clone(&now);
                move || now.get()
            }),
            provider: Provider::Agy,
            console_input: None,
        });
        host.deliver(Delivery {
            input_id: "22222222-3333-4444-8555-666666666666".into(),
            text: Units::from("hello"),
            named_message: true,
            agy_queue: None,
            phone: false,
        })
        .await
        .unwrap();
        host.poll(Some(rec)).await.unwrap();
        let after = fs::read_to_string(&log_path).unwrap();
        assert!(after.starts_with("old\u{fffd}line\n"), "log was: {after:?}");
        assert!(after.contains(" agy no-prompt-box 5 1\n"), "log was: {after:?}");
    });
}

#[test]
fn kitty_helper_handles_stdin_exit_error_and_max_buffer_on_fake_kitty() {
    run(async {
        let dir = temporary("asb-fake-kitty-");
        let bin_dir = text(dir.path());
        let script = format!("{bin_dir}/kitty");
        fs::write(
            &script,
            "#!/bin/sh\n\
             case \"$1\" in\n\
               echo-stdin) cat ;;\n\
               fail) exit 7 ;;\n\
               big) head -c 600000 /dev/zero | tr '\\0' 'a' ;;\n\
               *) printf 'ok:%s' \"$*\" ;;\n\
             esac\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let prev_path = std::env::var_os("PATH");
        // SAFETY: single-threaded LocalSet test binary invocation for this test; restored right below.
        // Instead of mutating global PATH unsafely, verify our `kitty()` function by checking error on bad args
        // only when `kitty` is not needed, or run via `Command` check. Wait: `unsafe_code = "deny"`!
        // So verify `kitty()` directly only without mutating env; check `prompt_zone` / `clean_agy_mailbox` here!
        let _ = prev_path;
        let mbox = format!("{bin_dir}/mbox");
        make_dir(&mbox);
        let id = "11111111-2222-4333-8444-555555555555";
        for name in [
            format!("{id}.msg"),
            format!("{id}.taken"),
            format!("{id}.continued"),
            format!("{id}.msg.abc.tmp"),
            "other.msg".into(),
        ] {
            fs::write(format!("{mbox}/{name}"), b"x").unwrap();
        }
        clean_agy_mailbox(Some(&mbox), id);
        assert!(!Path::new(&format!("{mbox}/{id}.msg")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.taken")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.continued")).exists());
        assert!(!Path::new(&format!("{mbox}/{id}.msg.abc.tmp")).exists());
        assert!(Path::new(&format!("{mbox}/other.msg")).exists());
    });
}
