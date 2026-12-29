//! A pipe or a socket on stdout or stderr: the text that a full one does not take waits, and the program goes on, as in Node.js and with
//! `process.stdout.write` of Bun. Not on Windows, where both wait for the reader.

use std::collections::VecDeque;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;

use super::Stream;

type OnError = Box<dyn FnOnce(io::Error) + Send>;

struct Text {
    bytes: Vec<u8>,
    written: usize,
    on_error: OnError,
}

struct Pipe {
    waiting: VecDeque<Text>,
    writer: Option<JoinHandle<()>>,
}

type Pipes = [Pipe; 2];

/// One lock for both, because they can be the same pipe. Nothing waits for a reader with this lock.
static PIPES: Mutex<Pipes> = Mutex::new([const { Pipe { waiting: VecDeque::new(), writer: None } }; 2]);

fn lock() -> MutexGuard<'static, Pipes> {
    PIPES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `on_error` can run now, or later in another thread.
pub(super) fn write(stream: Stream, text: &str, on_error: OnError) {
    lock()[stream as usize].waiting.push_back(Text { bytes: text.into(), written: 0, on_error });
    if send(stream) {
        return;
    }
    let pipe = &mut lock()[stream as usize];
    if pipe.writer.is_none() {
        // When the system gives no thread, the next write or the end of the program sends the rest.
        pipe.writer = Builder::new().spawn(move || run_writer(stream)).ok();
    }
}

/// The text of a crash, before any that waits. What the pipe does not take is lost.
pub(super) fn write_at_once(stream: Stream, text: &str) -> io::Result<()> {
    let _pipes = lock();
    write_until_full(stream, text.as_bytes()).map(drop)
}

/// The lock keeps the writer from an end with a changed pipe.
pub(super) fn exit(code: i32) -> ! {
    let _pipes = lock();
    std::process::exit(code)
}

/// Waits until the reader took all text.
pub(super) fn finish(stream: Stream) {
    let writer = lock()[stream as usize].writer.take();
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    send_all(stream);
}

fn run_writer(stream: Stream) {
    loop {
        send_all(stream);
        let pipe = &mut lock()[stream as usize];
        if pipe.waiting.is_empty() {
            pipe.writer = None;
            return;
        }
    }
}

fn send_all(stream: Stream) {
    while !send(stream) {
        // An error of the pipe itself comes at the next write.
        let _ = with_output(stream, |output| poll(&mut [PollFd::new(&output, PollFlags::OUT)], None));
    }
}

/// Writes the waiting text until the pipe is full. False: some is left.
fn send(stream: Stream) -> bool {
    loop {
        let mut pipes = lock();
        let waiting = &mut pipes[stream as usize].waiting;
        let Some(text) = waiting.front_mut() else { return true };
        let result = write_until_full(stream, &text.bytes[text.written..]);
        if let Ok(size) = result {
            text.written += size;
            if text.written < text.bytes.len() {
                return false;
            }
        }
        let text = waiting.pop_front();
        // The handler can end the program, which needs the lock.
        drop(pipes);
        if let (Err(error), Some(text)) = (result, text) {
            (text.on_error)(error);
        }
    }
}

/// Only with the lock. The runtimes make a pipe nonblocking, and Node.js gives it its old state when it ends.
fn write_until_full(stream: Stream, bytes: &[u8]) -> io::Result<usize> {
    with_output(stream, |output| {
        let old = fcntl_getfl(output)?;
        let is_blocking = !old.contains(OFlags::NONBLOCK);
        if is_blocking {
            fcntl_setfl(output, old | OFlags::NONBLOCK)?;
        }
        let mut written = 0;
        let result = loop {
            if written == bytes.len() {
                break Ok(written);
            }
            match rustix::io::write(output, &bytes[written..]) {
                Ok(size) => written += size,
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => break Ok(written),
                Err(error) => break Err(error.into()),
            }
        };
        if is_blocking {
            let _ = fcntl_setfl(output, old);
        }
        result
    })
}

/// Not through the lock of std: another thread can hold it and wait for a terminal.
pub(super) fn with_output<T>(stream: Stream, work: impl FnOnce(std::os::fd::BorrowedFd<'_>) -> T) -> T {
    use std::os::fd::AsFd;
    match stream {
        Stream::Stdout => work(io::stdout().as_fd()),
        Stream::Stderr => work(io::stderr().as_fd()),
    }
}
