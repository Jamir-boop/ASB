//! Work of other threads and signals in the main loop. These tests need no display.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use asb_board::net::events::EventStream;
use asb_board::net::launcher::{LauncherHooks, LauncherStart};
use asb_board::net::request::{Method, Reply};
use asb_board::ui::callback::{guard, in_thread, to_main_thread};
use asb_board::ui::requests::request_async;
use gtk::glib;

use crate::harness::{wait_until, without_new_threads};

pub fn a_panic_in_a_callback_gives_the_default() {
    assert_eq!(guard(5, || 6), 6);
    println!("The next panic is a part of the test.");
    assert_eq!(guard(5, || panic!("made up")), 5);
}

pub fn a_thread_gives_its_result_to_the_main_loop() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (main, results) = (thread::current().id(), seen.clone());
    let done = move |worker| results.borrow_mut().push((worker, thread::current().id()));
    let worker = in_thread(glib::Priority::DEFAULT, || thread::current().id(), done).unwrap();
    worker.join().unwrap();
    assert!(seen.borrow().is_empty(), "the result waits for the main loop");
    wait_until(|| !seen.borrow().is_empty());
    let (worker, receiver) = seen.borrow()[0];
    assert!(worker != main && receiver == main);

    // A panic in the thread gives no result, and drops `done` in the main thread.
    println!("The next panic is a part of the test.");
    let seen = Rc::new(());
    let weak = Rc::downgrade(&seen);
    let done = move |_: ()| panic!("{seen:?} has no result");
    in_thread(glib::Priority::DEFAULT, || panic!("made up"), done).unwrap().join().unwrap();
    assert!(weak.upgrade().is_some());
    wait_until(|| weak.upgrade().is_none());
}

pub fn a_thread_that_does_not_start_has_the_line_of_python() {
    let hooks = LauncherHooks {
        set_token: Box::new(|_| {}),
        fetch: Box::new(|_, _| Ok(())),
        follow: Box::new(|_, _| Ok(Vec::new())),
        follow_wait: Duration::ZERO,
    };
    let errors = without_new_threads(|| {
        [
            in_thread(glib::Priority::DEFAULT, || (), |()| {}).err(),
            EventStream::start("http://127.0.0.1:1", None, |_| {}).err(),
            LauncherStart::start(std::io::empty(), hooks).err(),
        ]
    });
    for error in errors.into_iter().flatten() {
        assert_eq!(error.unwrap().to_string(), "RuntimeError: can't start new thread");
    }
}

pub fn a_function_for_another_thread_keeps_the_order_and_ends_in_the_main_thread() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (weak, results) = (Rc::downgrade(&seen), seen.clone());
    let send = Arc::new(to_main_thread(glib::Priority::DEFAULT, move |value: i32| results.borrow_mut().push(value)));
    let other = send.clone();
    thread::spawn(move || (0..100).for_each(|value| other(value))).join().unwrap();
    assert!(seen.borrow().is_empty());
    wait_until(|| seen.borrow().len() == 100);
    assert_eq!(*seen.borrow(), (0..100).collect::<Vec<_>>());
    // The last owner is the other thread.
    drop(seen);
    thread::spawn(move || drop(send)).join().unwrap();
    assert!(weak.upgrade().is_some());
    wait_until(|| weak.upgrade().is_none());
}

/// The part of `test_async_read_open_origin_and_errors` that is about the thread. The requests are in `tests/baseline/text/net.rs`.
pub fn a_request_gives_its_reply_and_its_tag_to_the_main_loop() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for reply in ["200 OK\r\nETag: \"new\"", "500 Error"] {
            let (mut stream, _) = listener.accept().unwrap();
            let request: Vec<_> = BufReader::new(stream.try_clone().unwrap())
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            assert_eq!(request[0], "GET /api/dashboard HTTP/1.1");
            let body = r#"{"revision":7}"#;
            write!(stream, "HTTP/1.1 {reply}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let ask = |tag: Option<&str>| {
        let seen = Rc::new(RefCell::new(None));
        let result = seen.clone();
        let done = move |reply, tag| *result.borrow_mut() = Some((reply, tag));
        let route = "/api/dashboard".into();
        let tag = tag.map(String::from);
        request_async(base.clone(), route, Method::GET, None, tag, glib::Priority::DEFAULT_IDLE, done).unwrap();
        wait_until(|| seen.borrow().is_some());
        seen.take().unwrap()
    };
    let (reply, tag) = ask(None);
    let Ok(Reply::Data(row)) = reply else { panic!("{reply:?}") };
    assert_eq!((row["revision"].as_i64(), tag.as_deref()), (Some(7), Some("\"new\"")));
    // The tag stays with an error.
    let (reply, tag) = ask(Some("\"old\""));
    assert!(reply.unwrap_err().text.contains("Cannot"));
    assert_eq!(tag.as_deref(), Some("\"old\""));
    server.join().unwrap();
}

#[cfg(unix)]
pub fn a_signal_runs_its_callback_until_it_breaks() {
    use asb_board::ui::on_unix_signal;

    let seen = Rc::new(RefCell::new(0));
    let (count, weak) = (seen.clone(), Rc::downgrade(&seen));
    on_unix_signal(libc::SIGTERM, move || {
        *count.borrow_mut() += 1;
        if *count.borrow() == 2 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
    });
    for expected in [1, 2] {
        // GLib handles the signal, so it does not end this process.
        #[allow(unsafe_code)]
        let result = unsafe { libc::raise(libc::SIGTERM) };
        assert_eq!(result, 0);
        wait_until(|| *seen.borrow() == expected);
    }
    drop(seen);
    wait_until(|| weak.upgrade().is_none());
}

#[cfg(not(unix))]
pub fn a_signal_runs_its_callback_until_it_breaks() {}
