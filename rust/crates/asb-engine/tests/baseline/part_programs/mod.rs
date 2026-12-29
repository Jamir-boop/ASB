//! Part 2D1: the opens of rows (`open.rs`), the wake of a closed Claude Desktop session (`desktop_wake.rs`), the coverage of ASB Bridge
//! (`bridge_coverage.rs`), and the comparison with 1.26.0 (`oracle.rs`). All data is made up: the homes, the sources, the group, the clock, and each
//! program. No test starts a real app or a real `kitty`.

use std::rc::Rc;
use std::time::Duration;

use asb_core::js::{self, Lossless};
use asb_core::row::{Row, RowHidden};
use asb_core::sources::AppSource;
use asb_engine::usage::LocalFuture;
use serde_json::Value;

mod bridge_coverage;
#[cfg(target_os = "linux")]
pub(crate) mod desktop_wake;
#[cfg(unix)]
mod open;
#[cfg(target_os = "linux")]
mod oracle;

fn run<T>(test: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tokio::task::LocalSet::new().run_until(test))
}

/// Lets the other tasks go on until they wait for a file, a timer, or a program.
async fn settle() {
    for _ in 0..60 {
        tokio::task::yield_now().await;
    }
}

/// Waits for a state that a program or another task changes; fails after 20 s.
async fn until(what: &str, is_there: impl Fn() -> bool) {
    for _ in 0..4_000 {
        settle().await;
        if is_there() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("{what}");
}

fn ready<T: 'static>(value: T) -> LocalFuture<T> {
    Box::pin(async { value })
}

fn text_of(value: &Lossless) -> String {
    js::stringify_lossless(value)
}

fn read_json(text: &str) -> Lossless {
    js::read_lossless(text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

fn row(fields: &Value) -> Row {
    Row { fields: fields.as_object().unwrap().clone(), hidden: RowHidden::default() }
}

fn sources(list: &Value) -> Rc<Vec<AppSource>> {
    Rc::new(list.as_array().unwrap().iter().map(AppSource::from_fields).collect())
}

/// `base` with the fields of `extra`.
fn with(base: &Value, extra: Value) -> Value {
    let (mut base, Value::Object(extra)) = (base.clone(), extra) else { panic!("no object") };
    base.as_object_mut().unwrap().extend(extra);
    base
}
