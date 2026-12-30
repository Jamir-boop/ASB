//! The relay of `asb-bridge` as tasks of this engine.

use std::io;
use std::rc::Rc;

use asb_bridge::relay::receipts::ForwardError;
use asb_bridge::relay::server::{EngineCall, Relay, RelayConfig};
use asb_core::js::Lossless;
use asb_core::program::caught;
use tokio::sync::{mpsc::unbounded_channel, oneshot};
use tokio::task::{LocalSet, spawn_local};

use crate::tasks::catch_panic;
use crate::usage::LocalFuture;

/// One call to the relay. It goes on when its caller goes away: a session must not get half a message. `None`: refused before any write. An error is
/// no proof that nothing went out.
pub type RelayCall = Box<dyn Fn(&'static str, Option<Lossless>) -> LocalFuture<io::Result<Option<Lossless>>>>;

/// A relay that started. Its end is the end of `ended`, or the drop of all three.
pub struct RunningRelay {
    pub call: RelayCall,
    pub stop: Box<dyn Fn()>,
    /// The work of the relay: nothing runs, also no call, while nobody waits for it.
    pub ended: LocalFuture<()>,
}

/// The tasks of the relay have their own `LocalSet`: its end ends them, and a panic in one of them does not end the engine.
pub fn start_relay(config: RelayConfig) -> LocalFuture<io::Result<RunningRelay>> {
    Box::pin(async move {
        let set = Rc::new(LocalSet::new());
        let relay = catch_panic(set.run_until(Relay::start(config))).await;
        let relay = Rc::new(relay.unwrap_or_else(|| Err(io::Error::other("The start of the relay failed.")))?);
        let (own_set, own) = (set.clone(), relay.clone());
        let ended = Box::pin(async move { catch_panic(own_set.run_until(own.run())).await.unwrap_or(()) });
        let (own_set, own) = (set.clone(), relay.clone());
        let stop = Box::new(move || {
            let _set = own_set.enter();
            let _ = caught(|| own.stop());
        });
        let call: RelayCall = Box::new(move |path, body| {
            let relay = relay.clone();
            let task = set.spawn_local(async move {
                #[cfg(all(test, target_os = "linux"))]
                tests::panic_when_planted(body.as_ref());
                relay.call(path, body.as_ref()).await
            });
            Box::pin(async { task.await? })
        });
        Ok(RunningRelay { call, stop, ended })
    })
}

/// The calls to the engine run as tasks of the engine, not of the relay: the end of the relay must not cut a message on its way to a member, and other
/// parts of the engine can wait for the same work.
pub(super) fn as_engine_task(engine: EngineCall) -> EngineCall {
    let (sender, mut calls) = unbounded_channel::<LocalFuture<()>>();
    spawn_local(async move {
        while let Some(call) = calls.recv().await {
            spawn_local(call);
        }
    });
    Rc::new(move |path, body| {
        let (engine, (answer, reply)) = (engine.clone(), oneshot::channel());
        let _ = sender.send(Box::pin(async move {
            let result = catch_panic(async { engine(path, body).await }).await;
            let _ = answer.send(result.unwrap_or(Err(ForwardError::Other)));
        }));
        Box::pin(async { reply.await.unwrap_or(Err(ForwardError::Other)) })
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;

    use asb_core::js;
    use asb_core::platform::Runtime;
    use asb_core::program;
    use serde_json::json;
    use tokio::sync::Notify;

    use super::*;
    use crate::HttpError;
    use crate::group::{GroupTls, NetworkClient, PollerState};
    use crate::relay::{BindRequest, RelayGroup, RelayOptions, RelaySupervisor, TargetBinder};
    use crate::targets::Binding;

    const MACHINE: &str = "aaaaaaaaaaaaaaaa";
    const SESSION: &str = "11111111-1111-4111-8111-111111111111";

    pub(super) fn panic_when_planted(body: Option<&Lossless>) {
        let is_planted = body.is_some_and(|body| js::stringify_lossless(body).contains("made-up panic"));
        assert!(!is_planted, "planted in a call");
    }

    struct Group;

    impl RelayGroup for Group {
        fn self_id(&self) -> String {
            MACHINE.into()
        }

        fn self_name(&self) -> String {
            "made-up".into()
        }

        fn members(&self) -> Vec<PollerState> {
            Vec::new()
        }

        fn tls(&self) -> LocalFuture<Result<GroupTls, HttpError>> {
            Box::pin(async { Err(HttpError::new(500, "Made up.")) })
        }
    }

    struct Binder;

    impl TargetBinder for Binder {
        fn bind(&self, request: BindRequest) -> LocalFuture<Result<Binding, &'static str>> {
            let binding = Binding {
                registry_home: "/made-up/sessions".into(),
                runtime_session_id: SESSION.into(),
                pid: 5,
                proc_start: "50".into(),
                messaging_socket_path: "/made-up/5.sock".into(),
                msg_id: Some(request.message_id),
                host_session_id: None,
                expires_at_ms: js::now_ms() as f64 + 10_000.0,
            };
            Box::pin(async { Ok(binding) })
        }
    }

    async fn until(what: &str, is_there: impl Fn() -> bool) {
        for _ in 0..1_000 {
            if is_there() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{what}");
    }

    async fn check_panics(home: &str) {
        let (is_planted, starts) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
        let engine: EngineCall = Rc::new(|path, _| {
            let answer = match path {
                "/api/relay/homes" => json!({ "machineId": MACHINE, "machineName": "made-up", "homes": [] }),
                _ => json!({ "peers": [] }),
            };
            Box::pin(async { Ok(answer.into()) })
        });
        let for_answers = Box::new(|| -> LocalFuture<bool> { Box::pin(async { true }) });
        let (client, registry) = (Rc::new(NetworkClient::default()), Arc::default());
        let mut options =
            RelayOptions::new(home, engine, Rc::new(Group), client, Rc::new(Binder), registry, for_answers);
        options.env.insert("XDG_RUNTIME_DIR".into(), home.into());
        let (planted, count) = (is_planted.clone(), starts.clone());
        options.start = Box::new(move |config| {
            count.set(count.get() + 1);
            let (planted, engine) = (planted.clone(), config.engine);
            // Not a task of the engine: this panic is one of the tick.
            let engine: EngineCall = Rc::new(move |path, body| {
                assert!(!planted.get(), "planted in a tick");
                engine(path, body)
            });
            start_relay(RelayConfig { engine, refresh_ms: 20, ..config })
        });
        let relay = RelaySupervisor::new(options);
        relay.start().await;
        assert!(relay.is_running());

        let deliver = async |text: &str| {
            let sender = json!({ "machineId": MACHINE, "sessionId": SESSION, "name": "made-up", "mode": "prompting", "agent": "claude" });
            let target = json!({ "sourceId": "codex", "scopeTag": "c".repeat(32), "type": "codex", "appId": SESSION });
            let body = json!({ "api": 2, "target": target, "sender": sender, "remainingMs": 9000,
                "message": { "msgId": SESSION, "text": text, "hopChain": [] } });
            relay.peer_deliver_exact(body.into(), &MACHINE.repeat(4)).await.body.to_value()["outcome"].clone()
        };
        assert_eq!(deliver("a made-up panic").await, "unknown");
        // The relay goes on: this binding has no home.
        assert_eq!((deliver("made-up").await, relay.is_running()), (json!("not-sent"), true));

        is_planted.set(true);
        until("the end of the relay", || !relay.is_running()).await;
        is_planted.set(false);
        relay.check().await;
        assert_eq!((relay.is_running(), starts.get()), (true, 2));
        assert_eq!(deliver("made-up").await, "not-sent");
        relay.stop().await;
    }

    #[test]
    fn the_end_of_the_relay_does_not_end_its_call_to_the_engine() {
        crate::runtime().unwrap().block_on(LocalSet::new().run_until(async {
            let (started, goes_on) = (Rc::new(Notify::new()), Rc::new(Notify::new()));
            // A call that ends too early drops its sender, so the test never waits for a time.
            let (finish, finished) = oneshot::channel();
            let (start, wait, finish) = (started.clone(), goes_on.clone(), Cell::new(Some(finish)));
            let engine = as_engine_task(Rc::new(move |_, _| {
                let (start, wait, finish) = (start.clone(), wait.clone(), finish.take().unwrap());
                Box::pin(async move {
                    start.notify_one();
                    wait.notified().await;
                    finish.send(()).unwrap();
                    Ok(Lossless::Null)
                })
            }));
            let relay = LocalSet::new();
            relay.spawn_local(engine("/made-up", None));
            relay.run_until(started.notified()).await;
            drop(relay);
            goes_on.notify_one();
            finished.await.expect("the call ended with the relay");
        }));
    }

    /// The hook of `program::start` is for the whole process, so the work is in a program of its own.
    #[test]
    fn a_panic_in_a_call_or_a_tick_does_not_end_the_engine_and_a_later_check_starts_the_relay_again() {
        const HOME: &str = "ASB_TEST_RELAY_PANIC_HOME";
        if let Ok(home) = std::env::var(HOME) {
            program::start(Runtime::Node);
            crate::runtime().unwrap().block_on(LocalSet::new().run_until(check_panics(&home)));
            println!("goes on");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.env_clear().env("PATH", std::env::var_os("PATH").unwrap()).env(HOME, home.path());
        child.args(["a_panic_in_a_call_or_a_tick_does_not_end_the_engine", "--nocapture"]);
        let output = child.output().unwrap();
        let text = |data: &[u8]| String::from_utf8_lossy(data).into_owned();
        let seen = (output.status.code(), text(&output.stderr), text(&output.stdout).contains("goes on"));
        let log = "Error: planted in a call\nError: planted in a tick\n".to_owned();
        assert_eq!(seen, (Some(0), log, true));
    }
}
