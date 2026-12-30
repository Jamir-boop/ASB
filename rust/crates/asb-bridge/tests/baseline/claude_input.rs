//! Tests of `deliver_claude_native_with_deps` with injected dependencies.
//! Never reads or touches real `/proc`, real terminals, or external processes.

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use asb_bridge::claude_input::{
    ClaudeInputDeps, ClaudeNativeOutcome, DupFds, WriteSyncFn, claude_input_line, deliver_claude_native_with_deps,
};
use asb_core::js::Units;
use asb_core::platform::Platform;

use crate::support::run as run_local;

const LINUX_NONBLOCK: u64 = 0o4000;

/// Creates an isolated `ClaudeInputDeps` where every unconfigured callback fails without touching the OS.
fn stub_deps(platform: Platform) -> ClaudeInputDeps {
    ClaudeInputDeps {
        platform,
        non_block_flag: LINUX_NONBLOCK,
        read_file: Rc::new(|p| Box::pin(async move { Err(io::Error::other(format!("unexpected read_file {p}"))) })),
        readlink: Rc::new(|p| Box::pin(async move { Err(io::Error::other(format!("unexpected readlink {p}"))) })),
        readdir: Rc::new(|p| Box::pin(async move { Err(io::Error::other(format!("unexpected readdir {p}"))) })),
        open_sync: Rc::new(|p| Err(io::Error::other(format!("unexpected open_sync {p}")))),
        write_sync: Rc::new(|_, _| Err(io::Error::other("unexpected write_sync"))),
        close_sync: Rc::new(|_| {}),
        exec_file: Rc::new(|f, _| Box::pin(async move { Err(io::Error::other(format!("unexpected exec_file {f}"))) })),
        exec_kitty: Rc::new(|_, _| Box::pin(async { Err(io::Error::other("unexpected exec_kitty")) })),
        pidfd_get_fd: Rc::new(|_, _| None),
    }
}

fn always_true() -> Rc<dyn Fn() -> io::Result<bool>> {
    Rc::new(|| Ok(true))
}

fn always_false() -> Rc<dyn Fn() -> io::Result<bool>> {
    Rc::new(|| Ok(false))
}

fn always_err() -> Rc<dyn Fn() -> io::Result<bool>> {
    Rc::new(|| Err(io::Error::new(io::ErrorKind::PermissionDenied, "EACCES")))
}

#[test]
fn deliver_claude_native_tty_route_builds_kitty_and_tmux_commands_with_raw_phone_text() {
    run_local(async {
        type KittyCalls = Rc<RefCell<Vec<(Vec<String>, Option<String>)>>>;
        let kitty_calls: KittyCalls = Rc::new(RefCell::new(Vec::new()));
        let kc = Rc::clone(&kitty_calls);
        let mut deps = stub_deps(Platform::Linux);
        deps.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/3".to_owned()) }));
        deps.read_file = Rc::new(|path| {
            Box::pin(async move {
                if path.ends_with("/cmdline") {
                    return Ok("claude\0".to_owned());
                }
                if path.ends_with("/environ") {
                    return Ok("KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0".to_owned());
                }
                Err(io::Error::other(format!("unexpected {path}")))
            })
        });
        deps.exec_kitty = Rc::new(move |args, input| {
            kc.borrow_mut().push((args, input));
            Box::pin(async { Ok(String::new()) })
        });
        let outcome =
            deliver_claude_native_with_deps(4242, None, Units::from("/exit\tok"), always_true(), &deps).await.unwrap();
        assert_eq!(outcome, ClaudeNativeOutcome::Sent);
        assert_eq!(
            *kitty_calls.borrow(),
            vec![
                (
                    vec![
                        "@".into(),
                        "--to".into(),
                        "unix:/tmp/kitty-42".into(),
                        "send-text".into(),
                        "--match".into(),
                        "id:7".into(),
                        "--bracketed-paste=auto".into(),
                        "--stdin".into(),
                    ],
                    Some("/exit    ok".to_owned()),
                ),
                (
                    vec![
                        "@".into(),
                        "--to".into(),
                        "unix:/tmp/kitty-42".into(),
                        "send-key".into(),
                        "--match".into(),
                        "id:7".into(),
                        "enter".into(),
                    ],
                    None,
                ),
            ]
        );

        type TmuxCalls = Rc<RefCell<Vec<(String, Vec<String>)>>>;
        let tmux_calls: TmuxCalls = Rc::new(RefCell::new(Vec::new()));
        let tc = Rc::clone(&tmux_calls);
        let mut tdeps = stub_deps(Platform::Linux);
        tdeps.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/4".to_owned()) }));
        tdeps.read_file = Rc::new(|path| {
            Box::pin(async move {
                if path.ends_with("/cmdline") {
                    return Ok("claude\0".to_owned());
                }
                if path.ends_with("/environ") {
                    return Ok("TMUX=/tmp/tmux-1000/default,123,0\0TMUX_PANE=%4\0".to_owned());
                }
                Err(io::Error::other(format!("unexpected {path}")))
            })
        });
        tdeps.exec_file = Rc::new(move |file, args| {
            tc.borrow_mut().push((file, args));
            Box::pin(async { Ok(String::new()) })
        });
        let tmux_outcome =
            deliver_claude_native_with_deps(4243, None, Units::from("!echo hi"), always_true(), &tdeps).await.unwrap();
        assert_eq!(tmux_outcome, ClaudeNativeOutcome::Sent);
        let calls = tmux_calls.borrow();
        let name = &calls[0].1[2];
        assert!(
            name.starts_with("asb-phone-") && name.len() == 18 && name[10..].bytes().all(|b| b.is_ascii_hexdigit())
        );
        assert_eq!(
            *calls,
            vec![
                ("tmux".into(), vec!["set-buffer".into(), "-b".into(), name.clone(), "--".into(), "!echo hi".into()]),
                (
                    "tmux".into(),
                    vec![
                        "paste-buffer".into(),
                        "-p".into(),
                        "-d".into(),
                        "-b".into(),
                        name.clone(),
                        "-t".into(),
                        "%4".into(),
                    ],
                ),
                ("tmux".into(), vec!["send-keys".into(), "-t".into(), "%4".into(), "Enter".into()]),
            ]
        );
    });
}

#[test]
fn deliver_claude_native_checks_recheck_before_writing_and_falls_back_on_unsupported_cases() {
    run_local(async {
        let calls: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let cc = Rc::clone(&calls);
        let mut deps = stub_deps(Platform::Linux);
        deps.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/3".to_owned()) }));
        deps.read_file = Rc::new(|path| {
            Box::pin(async move {
                Ok(if path.ends_with("/cmdline") {
                    "claude\0".to_owned()
                } else {
                    "KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0".to_owned()
                })
            })
        });
        deps.exec_kitty = Rc::new(move |_, _| {
            cc.borrow_mut().push("kitty");
            Box::pin(async { Ok(String::new()) })
        });
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_false(), &deps).await.unwrap(),
            ClaudeNativeOutcome::TargetChanged
        );
        assert!(calls.borrow().is_empty());

        let mac_deps = stub_deps(Platform::MacOs);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &mac_deps).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        let win_deps = stub_deps(Platform::Windows);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &win_deps).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );

        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("\x00\x07"), always_true(), &deps).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        assert!(calls.borrow().is_empty());

        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("a".repeat(6001).as_str()), always_true(), &deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
        assert!(!calls.borrow().is_empty());

        let mut plain_tty = stub_deps(Platform::Linux);
        plain_tty.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/3".to_owned()) }));
        plain_tty.read_file = Rc::new(|path| {
            Box::pin(async move {
                if path.ends_with("/cmdline") {
                    Ok("claude\0".to_owned())
                } else if path.ends_with("/environ") {
                    Ok("TERM=xterm-256color\0".to_owned())
                } else {
                    Err(io::Error::other("missing"))
                }
            })
        });
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &plain_tty).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );

        let ss_calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::new(RefCell::new(Vec::new()));
        let sc = Rc::clone(&ss_calls);
        let mut sock_deps = stub_deps(Platform::Linux);
        sock_deps.readlink = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p == "/proc/4242/fd/0" { "socket:[111]".to_owned() } else { "socket:[222]".to_owned() })
            })
        });
        sock_deps.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        sock_deps.exec_file = Rc::new(move |file, args| {
            let mut full = vec![file];
            full.extend(args);
            sc.borrow_mut().push(full);
            Box::pin(async { Ok("u_str ESTAB 0 0 * 111 * 222\n".to_owned()) })
        });
        sock_deps.readdir =
            Rc::new(|p| Box::pin(async move { Ok(if p == "/proc" { vec!["99".into()] } else { vec!["5".into()] }) }));
        sock_deps.pidfd_get_fd = Rc::new(|_, _| None);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &sock_deps).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        assert_eq!(*ss_calls.borrow(), vec![vec!["ss".to_owned(), "-xH".to_owned()]]);

        let tmux_calls: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let tc = Rc::clone(&tmux_calls);
        let mut tmux_err = stub_deps(Platform::Linux);
        tmux_err.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/4".to_owned()) }));
        tmux_err.read_file = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p.ends_with("/cmdline") {
                    "claude\0".to_owned()
                } else {
                    "TMUX=/tmp/t,1,0\0TMUX_PANE=%4\0".to_owned()
                })
            })
        });
        tmux_err.exec_file = Rc::new(move |_, args| {
            let sub = args[0].clone();
            tc.borrow_mut().push(sub.clone());
            Box::pin(async move {
                if sub == "paste-buffer" { Err(io::Error::other("paste failed")) } else { Ok(String::new()) }
            })
        });
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &tmux_err).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        assert_eq!(*tmux_calls.borrow(), vec!["set-buffer", "paste-buffer", "delete-buffer"]);
    });
}

#[test]
fn deliver_claude_native_writes_the_whole_line_through_short_writes() {
    run_local(async {
        let text = "x".repeat(5000);
        let chunks: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let ch = Rc::clone(&chunks);
        let mut deps = stub_deps(Platform::Linux);
        deps.readlink = Rc::new(|_| Box::pin(async { Ok("pipe:[1]".to_owned()) }));
        deps.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        deps.open_sync = Rc::new(|_| Ok(77));
        deps.write_sync = Rc::new(move |_, data| {
            let take = data.len().min(1000);
            ch.borrow_mut().push(data[..take].to_vec());
            Ok(take)
        });
        let outcome = deliver_claude_native_with_deps(4242, None, Units::from(text.as_str()), always_true(), &deps)
            .await
            .unwrap();
        assert_eq!(outcome, ClaudeNativeOutcome::Sent);
        let list = chunks.borrow();
        assert!(list.len() > 1);
        assert!(list.iter().map(Vec::len).max().unwrap() <= 1000);
        let joined: Vec<u8> = list.iter().flatten().copied().collect();
        assert_eq!(String::from_utf8(joined).unwrap(), claude_input_line(&Units::from(text.as_str())));
    });
}

#[test]
fn a_line_waits_for_a_full_input_and_the_line_of_another_message_does_not_come_in_between() {
    run_local(async {
        let written: Rc<RefCell<Vec<u8>>> = Rc::default();
        let (own, is_full) = (Rc::clone(&written), Cell::new(false));
        let mut deps = stub_deps(Platform::Linux);
        deps.readlink = Rc::new(|_| Box::pin(async { Ok("pipe:[1]".to_owned()) }));
        deps.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        deps.open_sync = Rc::new(|_| Ok(77));
        // Full after each part of a line.
        deps.write_sync = Rc::new(move |_, data| {
            let mut written = own.borrow_mut();
            if written.last().is_some_and(|byte| *byte != b'\n') && !is_full.replace(true) {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            is_full.set(false);
            let take = data.len().min(1000);
            written.extend_from_slice(&data[..take]);
            Ok(take)
        });
        let texts = ["a", "b"].map(|text| Units::from(text.repeat(3000).as_str()));
        let send = |text: &Units| deliver_claude_native_with_deps(4242, None, text.clone(), always_true(), &deps);
        let (first, second) = tokio::join!(send(&texts[0]), send(&texts[1]));
        assert_eq!([first.unwrap(), second.unwrap()], [ClaudeNativeOutcome::Sent; 2]);
        assert_eq!(String::from_utf8(written.take()).unwrap(), texts.map(|text| claude_input_line(&text)).concat());
    });
}

/// With Claude Code 2.1.358, the command line of a desktop session has no `--input-format`.
#[test]
fn a_desktop_session_gets_its_message_whatever_its_command_line_says() {
    run_local(async {
        for (command, entrypoint, wanted) in [
            ("claude\0--args-from-env\0", Some("claude-desktop-3p"), ClaudeNativeOutcome::Sent),
            ("claude\0--args-from-env\0", Some("claude-desktop"), ClaudeNativeOutcome::Sent),
            ("", Some("claude-desktop"), ClaudeNativeOutcome::Sent),
            ("claude\0--args-from-env\0", Some("cli"), ClaudeNativeOutcome::Fallback),
            ("claude\0--args-from-env\0", None, ClaudeNativeOutcome::Fallback),
        ] {
            let written: Rc<RefCell<Vec<u8>>> = Rc::default();
            let copy = Rc::clone(&written);
            let mut deps = stub_deps(Platform::Linux);
            deps.readlink = Rc::new(|path| {
                Box::pin(async move {
                    Ok(if path == "/proc/4242/fd/0" { "socket:[111]" } else { "socket:[222]" }.to_owned())
                })
            });
            deps.read_file = Rc::new(move |_| Box::pin(async move { Ok(command.to_owned()) }));
            deps.exec_file = Rc::new(|_, _| Box::pin(async { Ok("u_str ESTAB 0 0 * 111 * 222\n".to_owned()) }));
            deps.readdir =
                Rc::new(|path| Box::pin(async move { Ok(vec![if path == "/proc" { "99" } else { "5" }.to_owned()]) }));
            deps.pidfd_get_fd = Rc::new(|_, _| Some(DupFds { pidfd: 50, dup_fd: 51 }));
            deps.write_sync = Rc::new(move |_, data| {
                copy.borrow_mut().extend_from_slice(data);
                Ok(data.len())
            });
            let text = Units::from("hi");
            let outcome =
                deliver_claude_native_with_deps(4242, entrypoint, text.clone(), always_true(), &deps).await.unwrap();
            assert_eq!(outcome, wanted, "{command:?} {entrypoint:?}");
            let line = if wanted == ClaudeNativeOutcome::Sent { claude_input_line(&text) } else { String::new() };
            assert_eq!(String::from_utf8(written.take()).unwrap(), line);
        }
    });
}

#[test]
fn deliver_claude_native_never_falls_back_after_the_first_byte_or_command_went_out() {
    run_local(async {
        let make_kitty = |fail_all: bool| {
            let mut d = stub_deps(Platform::Linux);
            d.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/3".to_owned()) }));
            d.read_file = Rc::new(|p| {
                Box::pin(async move {
                    Ok(if p.ends_with("/cmdline") {
                        "claude\0".to_owned()
                    } else {
                        "KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0".to_owned()
                    })
                })
            });
            d.exec_kitty = Rc::new(move |args, _| {
                Box::pin(async move {
                    if fail_all || args.get(3).map(String::as_str) == Some("send-key") {
                        Err(io::Error::other("gone"))
                    } else {
                        Ok(String::new())
                    }
                })
            });
            d
        };
        // A desktop session can also run in kitty, with `claude --resume`.
        for entrypoint in [None, Some("cli"), Some("claude-desktop-3p")] {
            let kitty = make_kitty(false);
            let outcome = deliver_claude_native_with_deps(4242, entrypoint, Units::from("hi"), always_true(), &kitty);
            assert_eq!(outcome.await.unwrap(), ClaudeNativeOutcome::Sent, "{entrypoint:?}");
        }
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &make_kitty(true))
                .await
                .unwrap(),
            ClaudeNativeOutcome::Fallback
        );

        let calls = Rc::new(RefCell::new(0usize));
        let c2 = Rc::clone(&calls);
        let mut pipe_after = stub_deps(Platform::Linux);
        pipe_after.readlink = Rc::new(|_| Box::pin(async { Ok("pipe:[1]".to_owned()) }));
        pipe_after.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        pipe_after.open_sync = Rc::new(|_| Ok(77));
        pipe_after.write_sync = Rc::new(move |_, data| {
            let mut n = c2.borrow_mut();
            let cur = *n;
            *n += 1;
            if cur > 0 {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            Ok(data.len().min(1000))
        });
        assert_eq!(
            deliver_claude_native_with_deps(
                4242,
                None,
                Units::from("y".repeat(3000).as_str()),
                always_true(),
                &pipe_after
            )
            .await
            .unwrap(),
            ClaudeNativeOutcome::Sent
        );

        let mut pipe_first = stub_deps(Platform::Linux);
        pipe_first.readlink = Rc::new(|_| Box::pin(async { Ok("pipe:[1]".to_owned()) }));
        pipe_first.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        pipe_first.open_sync = Rc::new(|_| Ok(77));
        pipe_first.write_sync = Rc::new(|_, _| Err(io::Error::from(io::ErrorKind::WouldBlock)));
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &pipe_first).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );

        let mut tmux_enter_fail = stub_deps(Platform::Linux);
        tmux_enter_fail.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/4".to_owned()) }));
        tmux_enter_fail.read_file = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p.ends_with("/cmdline") {
                    "claude\0".to_owned()
                } else {
                    "TMUX=/tmp/t,1,0\0TMUX_PANE=%4\0".to_owned()
                })
            })
        });
        tmux_enter_fail.exec_file = Rc::new(|_, args| {
            Box::pin(async move {
                if args.first().map(String::as_str) == Some("send-keys") {
                    Err(io::Error::other("gone"))
                } else {
                    Ok(String::new())
                }
            })
        });
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &tmux_enter_fail)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
    });
}

struct PtyFixture {
    writes: Rc<RefCell<Vec<(i32, String)>>>,
    closed: Rc<RefCell<Vec<i32>>>,
    deps: ClaudeInputDeps,
}

fn pty_fixture(
    stat: Option<&str>,
    holder_info: Option<&str>,
    copy_info: Option<&str>,
    pidfd: Option<DupFds>,
    custom_write: Option<WriteSyncFn>,
) -> PtyFixture {
    let master = "pos:\t0\nflags:\t02004002\nmnt_id:\t24\nino:\t93\ntty-index:\t5\n";
    let stat_s = stat.unwrap_or("4242 (claude) S 4000 4242 4000 34821 4242 4194304 0").to_owned();
    let holder_s = holder_info.unwrap_or(master).to_owned();
    let copy_s = copy_info.unwrap_or(master).to_owned();
    let writes: Rc<RefCell<Vec<(i32, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let closed: Rc<RefCell<Vec<i32>>> = Rc::new(RefCell::new(Vec::new()));
    let w_ref = Rc::clone(&writes);
    let c_ref = Rc::clone(&closed);

    let mut deps = stub_deps(Platform::Linux);
    deps.readlink = Rc::new(|path| {
        Box::pin(async move {
            Ok(match path.as_str() {
                "/proc/4242/fd/0" => "/dev/pts/5".to_owned(),
                "/proc/100/fd/4" => "/dev/ptmx".to_owned(),
                _ => "/dev/null".to_owned(),
            })
        })
    });
    deps.readdir = Rc::new(|path| {
        Box::pin(async move {
            Ok(match path.as_str() {
                "/proc" => vec!["self".into(), "100".into(), "4242".into()],
                "/proc/100/fd" => vec!["0".into(), "4".into()],
                _ => vec!["0".into()],
            })
        })
    });
    deps.read_file = Rc::new(move |path| {
        let stat_s = stat_s.clone();
        let holder_s = holder_s.clone();
        let copy_s = copy_s.clone();
        Box::pin(async move {
            match path.as_str() {
                "/proc/4242/cmdline" => Ok("claude\0".to_owned()),
                "/proc/4242/environ" => Ok("TERM=xterm-256color\0".to_owned()),
                "/proc/4242/stat" => Ok(stat_s),
                "/proc/100/fdinfo/4" => Ok(holder_s),
                "/proc/self/fdinfo/51" => Ok(copy_s),
                _ => Err(io::Error::other(format!("unexpected {path}"))),
            }
        })
    });
    deps.pidfd_get_fd = Rc::new(move |_, _| pidfd);
    deps.write_sync = custom_write.unwrap_or_else(|| {
        Rc::new(move |fd, data| {
            w_ref.borrow_mut().push((fd, String::from_utf8_lossy(data).into_owned()));
            Ok(data.len())
        })
    });
    deps.close_sync = Rc::new(move |fd| c_ref.borrow_mut().push(fd));
    PtyFixture { writes, closed, deps }
}

#[test]
fn deliver_claude_native_tty_route_pastes_through_the_pty_master_of_any_other_terminal() {
    run_local(async {
        let f = pty_fixture(None, None, None, Some(DupFds { pidfd: 50, dup_fd: 51 }), None);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("line one\r\nline\ttwo"), always_true(), &f.deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
        assert_eq!(
            *f.writes.borrow(),
            vec![(51, "\x1b[200~line one\rline    two\x1b[201~".to_owned()), (51, "\r".to_owned())]
        );
        assert_eq!(*f.closed.borrow(), vec![51, 50]);

        let esc = pty_fixture(None, None, None, Some(DupFds { pidfd: 50, dup_fd: 51 }), None);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("a\x1b[201~b"), always_true(), &esc.deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
        assert_eq!(esc.writes.borrow()[0].1, "\x1b[200~a[201~b\x1b[201~");
    });
}

#[test]
fn deliver_claude_native_pty_route_writes_nothing_when_it_is_not_possible_or_not_safe() {
    run_local(async {
        let ok_fds = Some(DupFds { pidfd: 50, dup_fd: 51 });
        let eio: WriteSyncFn = Rc::new(|_, _| Err(io::Error::other("EIO")));
        let cases = [
            pty_fixture(Some("4242 (claude) T 4000 4242 4000 34821 4000 4194304 0"), None, None, ok_fds, None),
            pty_fixture(None, Some("pos:\t0\nflags:\t02004002\ntty-index:\t6\n"), None, ok_fds, None),
            pty_fixture(None, None, None, None, None),
            pty_fixture(None, None, Some("pos:\t0\nflags:\t02004002\ntty-index:\t6\n"), ok_fds, None),
            pty_fixture(None, None, Some("pos:\t0\nflags:\t02100002\ntty-index:\t5\n"), ok_fds, None),
            pty_fixture(None, None, None, ok_fds, Some(eio)),
        ];
        for f in cases {
            assert_eq!(
                deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_true(), &f.deps).await.unwrap(),
                ClaudeNativeOutcome::Fallback
            );
            assert!(f.writes.borrow().is_empty());
        }

        let changed = pty_fixture(None, None, None, ok_fds, None);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_false(), &changed.deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::TargetChanged
        );
        assert!(changed.writes.borrow().is_empty());
        assert_eq!(*changed.closed.borrow(), vec![51, 50]);
    });
}

#[test]
fn deliver_claude_native_pty_route_waits_for_a_full_pty_and_never_presses_enter_on_a_cut_message() {
    run_local(async {
        let parts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let p_ref = Rc::clone(&parts);
        let full = Rc::new(RefCell::new(2i32));
        let f_ref = Rc::clone(&full);
        let ok_fds = Some(DupFds { pidfd: 50, dup_fd: 51 });
        let waited = pty_fixture(
            None,
            None,
            None,
            ok_fds,
            Some(Rc::new(move |_, data| {
                let mut rem = f_ref.borrow_mut();
                if *rem > 0 {
                    *rem -= 1;
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                let take = data.len().min(700);
                p_ref.borrow_mut().push(String::from_utf8_lossy(&data[..take]).into_owned());
                Ok(take)
            })),
        );
        let text = "z".repeat(3000);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from(text.as_str()), always_true(), &waited.deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
        assert_eq!(parts.borrow().join(""), format!("\x1b[200~{text}\x1b[201~\r"));

        let cut: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let cut_ref = Rc::clone(&cut);
        let broken = pty_fixture(
            None,
            None,
            None,
            ok_fds,
            Some(Rc::new(move |_, data| {
                let mut list = cut_ref.borrow_mut();
                if list.len() == 1 {
                    list.push("<error>".to_owned());
                    return Err(io::Error::other("EIO"));
                }
                list.push(String::from_utf8_lossy(data).into_owned());
                Ok(data.len())
            })),
        );
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from(text.as_str()), always_true(), &broken.deps)
                .await
                .unwrap(),
            ClaudeNativeOutcome::Sent
        );
        assert_eq!(
            *cut.borrow(),
            vec![format!("\x1b[200~{}", "z".repeat(1018)), "<error>".to_owned(), "\x1b[201~".to_owned()]
        );
    });
}

#[test]
fn deliver_claude_native_recheck_errors_propagate_outside_try_and_fallback_inside_try() {
    run_local(async {
        let mut pipe = stub_deps(Platform::Linux);
        pipe.readlink = Rc::new(|_| Box::pin(async { Ok("pipe:[1]".to_owned()) }));
        pipe.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        assert!(deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_err(), &pipe).await.is_err());

        let mut kitty = stub_deps(Platform::Linux);
        kitty.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/3".to_owned()) }));
        kitty.read_file = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p.ends_with("/cmdline") {
                    "claude\0".to_owned()
                } else {
                    "KITTY_LISTEN_ON=unix:/tmp/kitty-42\0KITTY_WINDOW_ID=7\0".to_owned()
                })
            })
        });
        assert!(deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_err(), &kitty).await.is_err());

        let mut tmux = stub_deps(Platform::Linux);
        tmux.readlink = Rc::new(|_| Box::pin(async { Ok("/dev/pts/4".to_owned()) }));
        tmux.read_file = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p.ends_with("/cmdline") {
                    "claude\0".to_owned()
                } else {
                    "TMUX=/tmp/t,1,0\0TMUX_PANE=%4\0".to_owned()
                })
            })
        });
        assert!(deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_err(), &tmux).await.is_err());

        let closed: Rc<RefCell<Vec<i32>>> = Rc::new(RefCell::new(Vec::new()));
        let cl = Rc::clone(&closed);
        let mut sock = stub_deps(Platform::Linux);
        sock.readlink = Rc::new(|p| {
            Box::pin(async move {
                Ok(if p == "/proc/4242/fd/0" { "socket:[111]".to_owned() } else { "socket:[222]".to_owned() })
            })
        });
        sock.read_file = Rc::new(|_| Box::pin(async { Ok("claude\0--input-format\0stream-json\0".to_owned()) }));
        sock.exec_file = Rc::new(|_, _| Box::pin(async { Ok("u_str ESTAB 0 0 * 111 * 222\n".to_owned()) }));
        sock.readdir =
            Rc::new(|p| Box::pin(async move { Ok(if p == "/proc" { vec!["99".into()] } else { vec!["5".into()] }) }));
        sock.pidfd_get_fd = Rc::new(|_, _| Some(DupFds { pidfd: 50, dup_fd: 51 }));
        sock.close_sync = Rc::new(move |fd| cl.borrow_mut().push(fd));
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_err(), &sock).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        assert_eq!(*closed.borrow(), vec![51, 50]);

        let pty = pty_fixture(None, None, None, Some(DupFds { pidfd: 50, dup_fd: 51 }), None);
        assert_eq!(
            deliver_claude_native_with_deps(4242, None, Units::from("hi"), always_err(), &pty.deps).await.unwrap(),
            ClaudeNativeOutcome::Fallback
        );
        assert!(pty.writes.borrow().is_empty());
        assert_eq!(*pty.closed.borrow(), vec![51, 50]);
    });
}
