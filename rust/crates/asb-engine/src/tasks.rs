//! Small helpers for the tasks of the engine.

use asb_core::program::{caught, for_thread, is_caught, with_mark};
use std::cell::RefCell;
use std::future::{Future, poll_fn};
use std::panic::resume_unwind;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::{Context, Poll, Wake, Waker};

use tokio::task::{JoinHandle, spawn_local, yield_now};

use crate::usage::LocalFuture;

/// `tokio::task::spawn_blocking` for work that can be a part of a scan or an open: a panic there is caught where one of the caller is.
pub(crate) fn spawn_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    tokio::task::spawn_blocking(for_thread(work))
}

/// Runs the work to its end, also when the caller goes away. It starts at the call, and a panic is caught where one of the caller is.
pub(crate) fn run_to_end<T: 'static>(work: impl Future<Output = T> + 'static) -> LocalFuture<T> {
    let (is_caught, mut work) = (is_caught(), Box::pin(work));
    let task = spawn_local(poll_fn(move |context| with_mark(is_caught, || work.as_mut().poll(context))));
    Box::pin(async { task.await.unwrap_or_else(|error| resume_unwind(error.into_panic())) })
}

/// As `run_to_end`, but the work runs at the call up to its first wait, as an async function of JavaScript does: it sees the state of that moment, also
/// when the caller changes it directly after the call.
pub(crate) fn run_from_now<T: 'static>(work: impl Future<Output = T> + 'static) -> LocalFuture<T> {
    let mut work = Box::pin(work);
    match work.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Box::pin(std::future::ready(value)),
        Poll::Pending => run_to_end(work),
    }
}

/// The tasks that gave way in one turn, in their order.
#[derive(Default)]
struct Turn(Mutex<Vec<Waker>>);

impl Wake for Turn {
    fn wake(self: Arc<Self>) {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_iter().for_each(Waker::wake);
    }
}

/// As `tokio::task::yield_now`, but the tasks that give way in one turn go on in the order in which they did it, as Node.js handles its sockets. tokio
/// wakes its own list from the end, so it gets one waker for all of them.
pub(crate) async fn next_turn() {
    thread_local!(static TURN: RefCell<Weak<Turn>> = const { RefCell::new(Weak::new()) });
    let mut has_waited = false;
    poll_fn(|context| {
        if std::mem::replace(&mut has_waited, true) {
            return Poll::Ready(());
        }
        // Only tokio holds the turn, and gives it up when it wakes it.
        let running = TURN.with_borrow(Weak::upgrade);
        let turn = running.clone().unwrap_or_default();
        turn.0.lock().unwrap_or_else(PoisonError::into_inner).push(context.waker().clone());
        if running.is_none() {
            TURN.set(Arc::downgrade(&turn));
            let _ = pin!(yield_now()).poll(&mut Context::from_waker(&turn.into()));
        }
        Poll::Pending
    })
    .await;
}

/// Runs file work on a blocking thread.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    spawn_blocking(work).await.unwrap_or_else(|error| resume_unwind(error.into_panic()))
}

/// The value of `work`; `None` when it panicked. For a state that its owner must bring back after any error, as 1.26.0 does.
pub(crate) async fn catch_panic<T>(work: impl Future<Output = T>) -> Option<T> {
    let mut work = pin!(work);
    poll_fn(move |context| {
        let poll = || work.as_mut().poll(context).map(Some);
        caught(poll).unwrap_or(Poll::Ready(None))
    })
    .await
}

/// Runs file work of a scan on a blocking thread, also outside `catch_panic`: a panic is only the `JoinError`.
pub(crate) fn scan_work<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    tokio::task::spawn_blocking(move || caught(work).unwrap_or_else(|panic| resume_unwind(panic)))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Barrier;

    use asb_core::concurrency::map_with_concurrency;
    use asb_core::platform::Runtime;
    use asb_core::program;
    use asb_core::row::Row;

    use super::*;
    use crate::snapshot::Opens;

    #[tokio::test]
    async fn a_panic_after_an_await_gives_no_value() {
        let fail = async {
            tokio::task::yield_now().await;
            panic!("planted");
        };
        assert_eq!(catch_panic::<()>(fail).await, None);
        assert_eq!(catch_panic(async { 1 }).await, Some(1));
    }

    /// Runs `work` in a `LocalSet`, as the engine does.
    fn run_local(work: impl Future<Output = ()>) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(tokio::task::LocalSet::new().run_until(work));
    }

    #[test]
    fn tasks_that_give_way_go_on_in_their_order_and_the_next_time_is_the_next_group() {
        run_local(async {
            let log = Rc::<RefCell<Vec<(u32, u32)>>>::default();
            let tasks = [1, 2, 3, 4, 5, 6].map(|number| {
                let log = log.clone();
                spawn_local(async move {
                    for round in 1..=3 {
                        next_turn().await;
                        log.borrow_mut().push((round, number));
                    }
                })
            });
            for task in tasks {
                task.await.unwrap();
            }
            let wanted: Vec<_> = (1..=3).flat_map(|round| (1..=6).map(move |number| (round, number))).collect();
            assert_eq!(*log.borrow(), wanted);
        });
    }

    /// The socket has data before the tasks give way, so its reader goes on first.
    #[cfg(unix)]
    #[test]
    fn a_task_that_goes_away_while_it_waits_neither_holds_the_others_nor_wakes_them_before_the_look_at_the_sockets() {
        use std::io::Write as _;
        use std::os::unix::net::UnixStream;
        for gone in [&[][..], &[0], &[2], &[0, 2], &[4], &[0, 1, 2, 3, 4]] {
            run_local(async {
                let log = Rc::<RefCell<Vec<&str>>>::default();
                let (mut sender, receiver) = UnixStream::pair().unwrap();
                receiver.set_nonblocking(true).unwrap();
                let receiver = tokio::net::UnixStream::from_std(receiver).unwrap();
                let read = log.clone();
                let reader = spawn_local(async move {
                    receiver.readable().await.unwrap();
                    read.borrow_mut().push("socket");
                });
                yield_now().await;
                let tasks = ["0", "1", "2", "3", "4"].map(|name| {
                    let log = log.clone();
                    spawn_local(async move {
                        next_turn().await;
                        log.borrow_mut().push(name);
                    })
                });
                let handles = gone.iter().map(|index| tasks[*index].abort_handle()).collect::<Vec<_>>();
                spawn_local(async move {
                    sender.write_all(b"x").unwrap();
                    handles.iter().for_each(tokio::task::AbortHandle::abort);
                });
                reader.await.unwrap();
                for (index, task) in tasks.into_iter().enumerate() {
                    assert_eq!(task.await.is_err(), gone.contains(&index));
                }
                let left = ["0", "1", "2", "3", "4"].into_iter().enumerate();
                let left = left.filter(|(index, _)| !gone.contains(index)).map(|(_, name)| name);
                assert_eq!(*log.borrow(), ["socket"].into_iter().chain(left).collect::<Vec<_>>(), "{gone:?}");
            });
        }
    }

    #[test]
    fn work_from_now_sees_the_state_of_the_call_and_goes_on_when_its_caller_goes_away() {
        run_local(async {
            let state = Rc::new(Cell::new(1));
            let seen = Rc::<RefCell<Vec<i32>>>::default();
            let work = |waits: bool| {
                let (state, seen) = (state.clone(), seen.clone());
                run_from_now(async move {
                    let at_call = state.get();
                    if waits {
                        yield_now().await;
                    }
                    seen.borrow_mut().push(at_call);
                    at_call
                })
            };
            let (waiting, ready, dropped) = (work(true), work(false), work(true));
            state.set(2);
            drop(dropped);
            assert_eq!((waiting.await, ready.await), (1, 1));
            assert_eq!(*seen.borrow(), [1, 1, 1]);
        });
    }

    /// Panics on a helper thread of `map_with_concurrency`.
    fn panic_on_a_helper() {
        let (own, both) = (std::thread::current().id(), Barrier::new(2));
        map_with_concurrency(&[(); 2], 2, |(), _| {
            both.wait();
            assert!(std::thread::current().id() == own, "planted");
        });
    }

    /// The hook of `program::start` is for the whole process, so each case is a program of its own.
    #[test]
    fn a_panic_ends_the_program_only_outside_of_a_scan_and_an_open() {
        const CASE: &str = "ASB_TEST_PANIC_CASE";
        if let Ok(case) = std::env::var(CASE) {
            program::start(Runtime::Node);
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            runtime.block_on(tokio::task::LocalSet::new().run_until(async {
                match &*case {
                    "scan: engine thread" => assert_eq!(catch_panic::<()>(async { panic!("planted") }).await, None),
                    "scan: scan_work" => assert!(scan_work(|| panic!("planted")).await.is_err()),
                    "scan: spawn_blocking" => {
                        let work = async { spawn_blocking(|| panic!("planted")).await.is_err() };
                        assert_eq!(catch_panic(work).await, Some(true));
                    }
                    "scan: blocking" => assert_eq!(catch_panic(blocking(|| panic!("planted"))).await, None::<()>),
                    "scan: helper thread" => assert!(scan_work(panic_on_a_helper).await.is_err()),
                    "scan: helper thread of the engine thread" => {
                        assert_eq!(catch_panic(async { panic_on_a_helper() }).await, None);
                    }
                    "scan: run_to_end" => {
                        // The task has the mark at its first poll and after a wait.
                        let work = async {
                            run_to_end(async {
                                tokio::task::yield_now().await;
                                blocking(|| panic!("planted")).await
                            })
                            .await
                        };
                        assert_eq!(catch_panic::<()>(work).await, None);
                    }
                    "open: default" | "open: resume" => {
                        let (opens, row) = (Opens::<u8>::default(), Row::default());
                        let via = case.ends_with("resume").then_some("resume");
                        assert_eq!(opens.open_once(&row, via, async { panic!("planted") }).await, None);
                        assert_eq!(opens.open_once(&row, via, async { 7 }).await, Some(7));
                    }
                    "other: engine thread" => drop(tokio::task::spawn_local(async { panic!("planted") }).await),
                    "other: blocking thread" => drop(spawn_blocking(|| panic!("planted")).await),
                    "other: helper thread" => panic_on_a_helper(),
                    "other: run_to_end" => run_to_end(async { panic!("planted") }).await,
                    other => unreachable!("{other}"),
                }
                // The next scan, and its threads take no old mark.
                assert_eq!(catch_panic(async { scan_work(|| 42).await.unwrap() }).await, Some(42));
                assert_eq!((is_caught(), spawn_blocking(is_caught).await.unwrap()), (false, false));
                println!("goes on");
            }));
            return;
        }
        let home = tempfile::tempdir().unwrap();
        for case in [
            "scan: engine thread",
            "scan: scan_work",
            "scan: spawn_blocking",
            "scan: blocking",
            "scan: helper thread",
            "scan: helper thread of the engine thread",
            "scan: run_to_end",
            "open: default",
            "open: resume",
            "other: engine thread",
            "other: blocking thread",
            "other: helper thread",
            "other: run_to_end",
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.env_clear().env("HOME", home.path()).env(CASE, case);
            child.args(["a_panic_ends_the_program_only_outside_of_a_scan_and_an_open", "--nocapture"]);
            let output = child.output().unwrap();
            let text = |data: &[u8]| String::from_utf8_lossy(data).into_owned();
            let is_fatal = case.starts_with("other");
            let seen = (output.status.code(), text(&output.stderr), text(&output.stdout).contains("goes on"));
            assert_eq!(seen, (Some(i32::from(is_fatal)), "Error: planted\n".to_owned(), !is_fatal), "{case}");
        }
    }
}
