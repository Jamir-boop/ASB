//! The unread marks of the Codex app (`src/codex-data.mjs`).

use std::collections::HashSet;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::insights::column_json;
use crate::js::{self, JsonSyntaxError, NoPrimitive};
use crate::references::is_uuid;

/// The local host in the unread lists: `local:` and the SHA-256 of `["local","local",null]`.
const LOCAL_READ_HOST: &str = "local:092af2cb59bdd804c6f7f1cd1d85464b682974e43cd517397d25510024034d1c";

/// The part of `.codex-global-state.json` that ASB reads. The file has about 1 MB, so ASB keeps only this.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalState {
    /// `None` when the state cannot prove what is read. The error is for the first thread that asks, as in the baseline.
    unread: Result<Option<UnreadThreads>, NoPrimitive>,
}

impl Default for GlobalState {
    fn default() -> Self {
        Self { unread: Ok(None) }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct UnreadThreads {
    /// The digest of the one account and user of the state.
    identity: String,
    thread_ids: HashSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeRead {
    pub native_unread: Option<bool>,
    /// `read`, `unread`, or `unknown`.
    pub read_status: &'static str,
}

pub fn parse_codex_global_state(text: &str) -> Result<GlobalState, JsonSyntaxError> {
    let state = js::parse(text)?;
    Ok(GlobalState { unread: state.get("electron-thread-read-state-v1").map_or(Ok(None), unread_threads) })
}

/// One identity, format version 1, and a list with only thread IDs: every other state proves nothing.
fn unread_threads(state: &Value) -> Result<Option<UnreadThreads>, NoPrimitive> {
    let Some((identity, ids)) = local_list(state) else { return Ok(None) };
    for id in ids {
        if !is_uuid(&js::try_string_of(id)?) {
            return Ok(None);
        }
    }
    let thread_ids = ids.iter().filter_map(Value::as_str).map(str::to_owned).collect();
    Ok(Some(UnreadThreads { identity: identity.to_owned(), thread_ids }))
}

/// The one identity of the state, and its list for the local host.
fn local_list(state: &Value) -> Option<(&str, &[Value])> {
    if state.get("version")?.as_f64() != Some(1.0) {
        return None;
    }
    let (identity, hosts) = match state.get("unreadByIdentity")? {
        Value::Object(identities) if identities.len() == 1 => {
            identities.iter().next().map(|(identity, hosts)| (identity.as_str(), hosts))?
        }
        // The key of a list is its index.
        Value::Array(identities) if identities.len() == 1 => ("0", &identities[0]),
        _ => return None,
    };
    let ids = hosts.get(LOCAL_READ_HOST)?.as_array()?;
    (!identity.is_empty()).then_some((identity, ids))
}

/// The mark of a thread of this account and user, which are columns of its row. The thread ID must agree in letter case.
pub fn codex_native_read_status(
    id: &str,
    account_id: &Value,
    user_id: &Value,
    state: &GlobalState,
) -> Result<NativeRead, NoPrimitive> {
    let unknown = NativeRead { native_unread: None, read_status: "unknown" };
    if !js::truthy(account_id) || !js::truthy(user_id) {
        return Ok(unknown);
    }
    let unread = state.unread.as_ref().map_err(|error| *error)?.as_ref();
    Ok(match unread.filter(|unread| unread.identity == creator_identity(account_id, user_id)) {
        Some(unread) if unread.thread_ids.contains(id) => {
            NativeRead { native_unread: Some(true), read_status: "unread" }
        }
        Some(_) => NativeRead { native_unread: Some(false), read_status: "read" },
        None => unknown,
    })
}

fn creator_identity(account_id: &Value, user_id: &Value) -> String {
    let creator = js::stringify(&json!(["chatgpt", column_json(account_id), column_json(user_id)]));
    Sha256::digest(creator).iter().map(|byte| format!("{byte:02x}")).collect()
}
