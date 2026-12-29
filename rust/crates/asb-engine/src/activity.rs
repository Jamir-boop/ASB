//! The Messages window (`createActivityMessages` of `src/activity-messages.mjs`): the reports, threads, and member replies, with their caches. The reads of
//! files and databases and the merge run on a blocking thread. A read goes on when its request goes away.

use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use asb_core::activity::ActivitySource;
use asb_core::activity::messages::{
    Activity, ActivityRecord, LocalMessages, Machine, MemberActivity, MessageBoard, ThreadFilter,
};
use asb_core::js;
use asb_core::reader::LoadError;
use asb_core::usage::buckets::{Period, PeriodBuckets, period_buckets};
use serde_json::{Value, json};

const DAY_MS: f64 = 86_400_000.0;
const KEEP_MS: f64 = 30.0 * DAY_MS;
/// The time in which each request takes the last records, also while a session works.
const BUSY_REUSE_MS: i64 = 10_000;
/// The same with no change since the read and no session at work.
const IDLE_REUSE_MS: i64 = 5 * 60_000;

/// What another service of the engine gives.
pub type Loading<T> = Pin<Box<dyn Future<Output = Result<T, LoadError>>>>;

/// A reply that depends on the period.
pub type LoadingPeriod<T> = Box<dyn Fn(Period) -> Loading<T>>;

/// The services that the messages need. `new` has none of the optional ones.
pub struct ActivityServices {
    /// The bridge databases and transcripts of this machine.
    pub local: Arc<LocalMessages>,
    pub sources: Box<dyn Fn() -> Loading<Vec<ActivitySource>>>,
    pub dashboard: Box<dyn Fn() -> Loading<MessageBoard>>,
    pub machine: Box<dyn Fn() -> Machine>,
    /// The checked activity replies of the group members, in name order. An error counts as no members.
    pub group: Option<LoadingPeriod<Vec<MemberActivity>>>,
    /// The hourly usage of this machine as the member reply has it: `usage`, `sessions`, and `scan`.
    pub local_hourly: Option<LoadingPeriod<Value>>,
    pub now: Box<dyn Fn() -> i64>,
    /// A session works now.
    pub busy: Box<dyn Fn() -> bool>,
    /// The number of the changes that the file watchers saw. Without it, each request reads again.
    pub changes: Option<Box<dyn Fn() -> u64>>,
}

impl ActivityServices {
    pub fn new(
        local: Arc<LocalMessages>,
        sources: Box<dyn Fn() -> Loading<Vec<ActivitySource>>>,
        dashboard: Box<dyn Fn() -> Loading<MessageBoard>>,
        machine: Box<dyn Fn() -> Machine>,
    ) -> Self {
        Self {
            local,
            sources,
            dashboard,
            machine,
            group: None,
            local_hourly: None,
            now: Box::new(js::now_ms),
            busy: Box::new(|| false),
            changes: None,
        }
    }
}

/// The result of a read, and what tells if a later request can take it.
struct Kept<T> {
    at_ms: i64,
    since_ms: f64,
    changes: Option<u64>,
    values: Arc<Vec<T>>,
}

/// The messages of the sessions of this machine and its group.
pub struct ActivityMessages {
    services: ActivityServices,
    records: RefCell<Option<Kept<ActivityRecord>>>,
    /// The records of the member replies with their texts.
    replies: RefCell<HashMap<Period, Kept<Value>>>,
}

/// Runs `work` on a blocking thread, also when nothing waits for it any more.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, LoadError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| LoadError::new(error.to_string()))
}

impl ActivityMessages {
    pub fn new(services: ActivityServices) -> Self {
        Self { services, records: RefCell::default(), replies: RefCell::default() }
    }

    fn changes(&self) -> Option<u64> {
        self.services.changes.as_ref().map(|changes| changes())
    }

    fn reusable<T>(&self, kept: Option<&Kept<T>>, since_ms: f64) -> Option<Arc<Vec<T>>> {
        let changes = self.changes()?;
        let kept = kept.filter(|kept| kept.since_ms <= since_ms)?;
        let age_ms = (self.services.now)() - kept.at_ms;
        let is_new = age_ms < BUSY_REUSE_MS
            || (!(self.services.busy)() && kept.changes == Some(changes) && age_ms < IDLE_REUSE_MS);
        is_new.then(|| kept.values.clone())
    }

    /// This machine's records since `since_ms`. Older ones can be with them.
    async fn local_messages(&self, since_ms: f64) -> Result<Arc<Vec<ActivityRecord>>, LoadError> {
        if let Some(records) = self.reusable(self.records.borrow().as_ref(), since_ms) {
            return Ok(records);
        }
        let (at_ms, changes) = ((self.services.now)(), self.changes());
        let sources = (self.services.sources)().await?;
        let local = self.services.local.clone();
        let now_ms = (self.services.now)() as f64;
        let values = Arc::new(blocking(move || local.read(&sources, since_ms, now_ms)).await?);
        if changes.is_some() {
            self.records.replace(Some(Kept { at_ms, since_ms, changes, values: values.clone() }));
        }
        Ok(values)
    }

    /// The records of this machine as a group member gets them, oldest first: the newest 200 with their text.
    pub async fn local_records(&self, period: Period) -> Result<Vec<Value>, LoadError> {
        if period == Period::All {
            return Ok(Vec::new());
        }
        let span = period.days().map_or(DAY_MS, |days| days as f64 * DAY_MS).min(KEEP_MS);
        let since_ms = (self.services.now)() as f64 - span;
        let kept = self.reusable(self.replies.borrow().get(&period), since_ms);
        if let Some(records) = kept {
            let is_in_period = |record: &&Value| js::number_of(&record["atMs"]) >= since_ms;
            return Ok(records.iter().filter(is_in_period).cloned().collect());
        }
        let (at_ms, changes) = ((self.services.now)(), self.changes());
        let records = self.local_messages(since_ms).await?;
        let local = self.services.local.clone();
        let values = blocking(move || {
            let records = records.iter().filter(|record| record.at_ms >= since_ms).cloned().collect();
            local.records_with_texts(records)
        });
        let values = Arc::new(values.await?);
        if changes.is_some() {
            self.replies.borrow_mut().insert(period, Kept { at_ms, since_ms, changes, values: values.clone() });
        }
        Ok(Arc::unwrap_or_clone(values))
    }

    /// Gives `answer` all records of the period over the group.
    async fn merged<T: Send + 'static>(
        &self,
        period: Period,
        answer: impl FnOnce(&Activity, &LocalMessages) -> T + Send + 'static,
    ) -> Result<T, LoadError> {
        let now_ms = (self.services.now)();
        let buckets: PeriodBuckets = period_buckets(period, now_ms, None, None);
        let start_ms = buckets.starts_ms.first().copied().unwrap_or_default();
        let machine = (self.services.machine)();
        let members = async {
            match &self.services.group {
                Some(group) => group(period).await.unwrap_or_default(),
                None => Vec::new(),
            }
        };
        let (board, records, members) =
            tokio::join!((self.services.dashboard)(), self.local_messages(start_ms), members);
        let (board, records, local) = (board?, records?, self.services.local.clone());
        blocking(move || {
            answer(&Activity { period, now_ms, buckets, machine, board, local: &records, members }, &local)
        })
        .await
    }

    /// The Messages window. Without `with_labels` (the phone gateway), no message has labels.
    pub async fn report(&self, period: Period, with_labels: bool) -> Result<Value, LoadError> {
        self.merged(period, move |activity, _| activity.report(with_labels)).await
    }

    /// The newest `limit` messages of a thread with their texts. `None` when the span of the filter is not inside the period.
    pub async fn thread(&self, period: Period, filter: ThreadFilter, limit: usize) -> Result<Option<Value>, LoadError> {
        self.merged(period, move |activity, local| activity.thread(local, &filter, limit)).await
    }

    /// GET /peer/v1/activity: local records, and the local hourly usage when the usage service is there.
    pub async fn member_reply(&self, period: Period) -> Result<Value, LoadError> {
        let hourly = async {
            match &self.services.local_hourly {
                Some(local_hourly) => local_hourly(period).await,
                None => Ok(Value::Null),
            }
        };
        let (messages, hourly) = tokio::join!(self.local_records(period), hourly);
        let (messages, mut hourly) = (messages?, hourly?);
        let mut list = |key: &str| Some(hourly[key].take()).filter(Value::is_array);
        let (usage, sessions) = (list("usage"), list("sessions"));
        let mut reply = json!({ "messages": messages, "usage": usage.unwrap_or_else(|| json!([])) });
        if let Some(sessions) = sessions {
            reply["sessions"] = sessions;
        }
        let scan = hourly["scan"].take();
        let is_scan = js::truthy(&scan);
        reply["scan"] = if is_scan { scan } else { json!({ "complete": true, "files": 0, "scannedFiles": 0 }) };
        Ok(reply)
    }
}
