//! The settings of Preferences and `asb`: phone access, the machine group, ASB Bridge, the app sources, and Persistent unread. Also the routes of the
//! message relay.

use std::collections::HashSet;
use std::rc::Rc;

use asb_core::hook_install::HookResult;
use asb_core::js::{Lossless, Units};
use asb_core::machine_group::{has_fields, object, text, text_of};
use asb_core::sources::SourceError;
use serde_json::json;
use tokio::task::spawn_blocking;

use crate::HttpError;
use crate::group::GroupError;
use crate::http::JsonError;
use crate::snapshot::{Invalidation, SharedBoard};

use super::routes::{Answer, Exchange, GroupAction, Route, status_of};
use super::{HookStatus, Inner, Outcome, PhoneActions};

const INVALID_PHONE_ACTION: &str = "Invalid phone action.";
const INVALID_GROUP_ACTION: &str = "Invalid machine group action.";

/// `exactKeys`: exactly the required keys, and only these optional ones.
pub(super) fn has_keys(value: &Lossless, required: &[&str], optional: &[&str]) -> bool {
    let Lossless::Object(entries) = value else { return false };
    let is_known = |key: &Units| required.iter().chain(optional).any(|name| Units::from(*name) == *key);
    required.iter().all(|name| value.get(name).is_some()) && entries.keys().all(is_known)
}

pub(super) fn bool_of(value: Option<&Lossless>) -> Option<bool> {
    if let Some(Lossless::Bool(value)) = value { Some(*value) } else { None }
}

pub(super) fn is_true(value: Option<&Lossless>) -> bool {
    bool_of(value) == Some(true)
}

fn is_bool(value: &Lossless) -> bool {
    matches!(value, Lossless::Bool(_))
}

fn error_of(error: &HttpError, general: &str) -> Answer {
    Answer::error(error.status_code, if error.status_code == 400 { &error.message } else { general })
}

/// An error of the group; the ones with a text for the user have a status of their own.
fn group_error(error: &GroupError) -> Answer {
    if !matches!(error.status_code, 400 | 409 | 502) {
        let status = if error.status_code == 413 { 413 } else { 500 };
        return Answer::error(status, "Cannot update the ASB machine group.");
    }
    let suggestion = error.suggestion.as_deref().filter(|name| !name.is_empty());
    let suggestion = suggestion.map(|name| ("suggestion", text(name)));
    let error_text = [("error", error.message.clone().into())];
    Answer::lossless(error.status_code, &object(error_text.into_iter().chain(suggestion)))
}

/// The state of a hook in each profile. A failed read shows none.
async fn hook_list(status: &HookStatus) -> Lossless {
    let results: Vec<HookResult> = status().await.unwrap_or_default();
    let entry = |result: &HookResult| object([("dir", text(&result.dir)), ("state", text(result.state))]);
    Lossless::Array(results.iter().map(entry).collect())
}

/// Different addresses, at most eight, and a port of the user that is not the one of ASB.
fn are_good_phone_settings(body: &Lossless, own_port: u16) -> bool {
    let Some(Lossless::Array(addresses)) = body.get("bindAddresses") else { return false };
    let texts: HashSet<&[u16]> = addresses
        .iter()
        .filter_map(|address| if let Lossless::String(text) = address { Some(text.as_slice()) } else { None })
        .collect();
    let is_port = |port: f64| port.fract() == 0.0 && (1024.0..=65535.0).contains(&port) && port != f64::from(own_port);
    bool_of(body.get("enabled")).is_some()
        && addresses.len() <= 8
        && texts.len() == addresses.len()
        && matches!(body.get("port"), Some(Lossless::Number(port)) if is_port(*port))
}

impl Inner {
    pub(super) async fn phone_settings(&self, exchange: &mut Exchange, route: &Route) -> Answer {
        const GENERAL: &str = "Cannot update ASB phone access.";
        let Some(phone) = &self.options.phone else { return Answer::no_route() };
        if !self.is_token_allowed(&exchange.request) {
            return Answer::error(403, "Use phone access settings from the ASB window.");
        }
        let result = match route {
            Route::Service => Ok(json!({ "service": self.is_service, "pid": std::process::id() }).into()),
            Route::Phone => self.phone_status(&**phone).await,
            Route::PhoneFiles => file_status(&**phone, false).await,
            _ => {
                let body = match exchange.body().await {
                    Ok(body) => body,
                    Err(error) => {
                        let status = status_of(&error);
                        return Answer::error(status, if status == 400 { INVALID_PHONE_ACTION } else { GENERAL });
                    }
                };
                match self.change_phone(&**phone, route, body).await {
                    Ok(result) => result,
                    Err(refusal) => return refusal,
                }
            }
        };
        match result {
            Ok(result) => Answer::lossless(200, &result),
            Err(error) => error_of(&error, GENERAL),
        }
    }

    /// The status of the gateway and of the two hooks. The gateway never forwards this Preferences route.
    async fn phone_status(&self, phone: &dyn PhoneActions) -> Result<Lossless, HttpError> {
        let mut status = phone.status().await?;
        let hooks = [("claudeHook", &self.options.claude_hook_status), ("codexHook", &self.options.codex_hook_status)];
        for (name, hook) in hooks {
            if let (Lossless::Object(status), Some(hook)) = (&mut status, hook) {
                status.insert(name.into(), hook_list(hook).await);
            }
        }
        Ok(status)
    }

    /// `Err`: the body is not good for this route.
    async fn change_phone(
        &self,
        phone: &dyn PhoneActions,
        route: &Route,
        body: Lossless,
    ) -> Result<Result<Lossless, HttpError>, Answer> {
        // The switches are optional: without them the saved values stay.
        const SWITCHES: [&str; 4] = ["answer", "approve", "message", "sendText"];
        let is_valid = match route {
            Route::PhoneSettings => {
                has_keys(&body, &["bindAddresses", "enabled", "port"], &SWITCHES)
                    && SWITCHES.iter().all(|name| body.get(name).is_none_or(is_bool))
            }
            Route::PhonePermissions(_) => {
                const RIGHTS: [&str; 3] = ["answer", "approve", "message"];
                has_keys(&body, &RIGHTS, &[]) && RIGHTS.iter().all(|name| body.get(name).is_some_and(is_bool))
            }
            _ => has_fields(&body, &[]),
        };
        if !is_valid {
            return Err(Answer::error(400, INVALID_PHONE_ACTION));
        }
        Ok(match route {
            Route::PhoneSettings => {
                if !are_good_phone_settings(&body, self.port()) {
                    return Err(Answer::error(
                        400,
                        "Invalid phone settings. Choose up to eight different addresses and a port from 1024 to 65535 that is different from the ASB port.",
                    ));
                }
                phone.update_settings(body).await
            }
            Route::PhonePermissions(id) => phone.update_device_permissions(id.clone(), body).await,
            Route::PhoneRevoke(id) => phone.revoke_device(id.clone()).await,
            Route::PhoneFilesDelete => file_status(phone, true).await,
            _ => phone.create_pairing().await,
        })
    }

    /// The machine group. `None` is `GET /api/group`.
    pub(super) async fn group(&self, exchange: &mut Exchange, action: Option<GroupAction>) -> Answer {
        let Some(group) = &self.options.group else { return Answer::no_route() };
        if !self.is_token_allowed(&exchange.request) {
            return Answer::error(403, "Use machine group actions from ASB.");
        }
        let Some(action) = action else {
            let status = match group.status().await {
                Ok(status) => status,
                Err(error) => return group_error(&error),
            };
            let mut json = status.json;
            // Only a group with another machine runs the relay.
            let has_other = status.members.iter().any(|member| !member.is_self);
            if let (Some(relay), true, Lossless::Object(json)) = (&self.options.relay, has_other, &mut json) {
                json.insert("relay".into(), relay.status());
            }
            return Answer::lossless(200, &json);
        };
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => {
                return match status_of(&error) {
                    400 => Answer::error(400, INVALID_GROUP_ACTION),
                    status => Answer::error(status, "Cannot update the ASB machine group."),
                };
            }
        };
        // The baseline compares the joined names of the keys, so a key can have a comma in it.
        let field = |name: &str| text_of(body.get(name));
        let work = match action {
            GroupAction::Invite if has_fields(&body, &[]) => Some(group.invite()),
            GroupAction::Leave if has_fields(&body, &[]) => Some(group.leave()),
            GroupAction::Join if has_fields(&body, &["link", "name"]) => {
                field("link").zip(field("name")).map(|(link, name)| group.join(link, name))
            }
            GroupAction::Remove if has_fields(&body, &["machineId"]) => field("machineId").map(|id| group.remove(id)),
            GroupAction::Update if has_fields(&body, &["machineId"]) => field("machineId").map(|id| group.update(id)),
            GroupAction::Settings => settings_of(&body).map(|change| group.set_settings(change)),
            _ => None,
        };
        let Some(work) = work else { return Answer::error(400, INVALID_GROUP_ACTION) };
        match work.await {
            Ok(result) => {
                self.snapshot.invalidate("asb-group", Invalidation::SOFT);
                Answer::lossless(200, &result)
            }
            Err(error) => group_error(&error),
        }
    }

    /// Only the relay process of the engine has the token.
    pub(super) async fn relay(self: &Rc<Self>, exchange: &mut Exchange, route: &Route) -> Answer {
        const INVALID: &str = "Invalid relay request.";
        const GENERAL: &str = "Cannot answer the relay request.";
        let Some(relay) = &self.options.relay else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the relay routes from the ASB message relay.");
        }
        let limit = match route {
            Route::RelayHomes => {
                let Ok(sources) = (self.options.read_sources)().await else { return Answer::error(500, GENERAL) };
                return match relay.homes(sources).await {
                    Ok(homes) => Answer::lossless(200, &homes),
                    Err(error) if error.status_code == 400 => Answer::error(400, INVALID),
                    Err(_) => Answer::error(500, GENERAL),
                };
            }
            Route::RelayPeers => return Answer::lossless(200, &relay.remote_peers()),
            Route::RelayReceipt => 64 * 1024,
            _ => 2 * 1024 * 1024,
        };
        let body = match exchange.body_of(limit).await {
            Ok(body) => body,
            Err(error) => {
                let status = status_of(&error);
                return Answer::error(status, if status == 400 { INVALID } else { GENERAL });
            }
        };
        if *route == Route::RelaySend {
            return relay.send(body).await.into();
        }
        let server = Rc::downgrade(self);
        let on_phone_drop = Box::new(move |message_id: &str, reason: &Units| {
            if let Some(server) = server.upgrade() {
                server.message_dropped(message_id, reason);
            }
        });
        relay.send_receipt(body, on_phone_drop).await.into()
    }

    pub(super) async fn bridge(&self, exchange: &mut Exchange) -> Answer {
        let Some(bridge) = &self.options.bridge else { return Answer::no_route() };
        match bridge.status(exchange.url.get("refresh") == Some("1")).await {
            Ok(status) => Answer::lossless(200, &status),
            Err(_) => Answer::error(500, "ASB cannot check ASB Bridge."),
        }
    }

    pub(super) async fn bridge_install(&self, exchange: &mut Exchange) -> Answer {
        let Some(bridge) = &self.options.bridge else { return Answer::no_route() };
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to install ASB Bridge.");
        }
        let body = match exchange.body_of(4 * 1024).await {
            Ok(body) => body,
            Err(error) => return Answer::error(limit_status(&error), "Invalid install request."),
        };
        match bridge.install(body).await {
            Ok(reply) => reply.into(),
            Err(_) => Answer::error(500, "ASB cannot install ASB Bridge."),
        }
    }

    /// The report of the app sources; after a change `saved` is its new revision, and the scan is a new one.
    pub(super) async fn sources(&self, saved: Option<String>) -> Answer {
        const GENERAL: &str = "Cannot update the ASB profiles.";
        let Some(sources) = &self.options.sources else { return Answer::no_route() };
        let board = match self.snapshot.load(saved.is_some()).await {
            Ok(board) => board,
            Err(_) => return Answer::error(500, GENERAL),
        };
        let list = match sources.list(board).await {
            Ok(list) => list,
            Err(error) => {
                let is_known = matches!(error.status_code, 400 | 409);
                return Answer::error(error.status_code, if is_known { &error.message } else { GENERAL });
            }
        };
        let Some(revision) = saved else { return Answer::lossless(200, &list) };
        let mut reply = object([("changed", Lossless::Bool(true)), ("savedRevision", text(&revision))]);
        if let (Lossless::Object(reply), Lossless::Object(list)) = (&mut reply, list) {
            reply.extend(list);
        }
        Answer::lossless(200, &reply)
    }

    /// Local programs can forge Host and Origin; only the ASB window holds the launcher's token. `removed` is the ID of a source to remove.
    pub(super) async fn change_source(&self, exchange: &mut Exchange, removed: Option<String>) -> Answer {
        const INVALID: &str = "Invalid app source action.";
        const GENERAL: &str = "Cannot update the ASB profiles.";
        let Some(sources) = &self.options.sources else { return Answer::no_route() };
        if !self.is_token_allowed(&exchange.request) {
            return Answer::error(403, "Use app source actions from the ASB window.");
        }
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => {
                let status = status_of(&error);
                return Answer::error(status, if status == 400 { INVALID } else { GENERAL });
            }
        };
        let names: &[&str] = if removed.is_some() { &[] } else { &["source"] };
        if !has_fields(&body, names) {
            return Answer::error(400, INVALID);
        }
        let revision = match exchange.request.header("if-match") {
            None => None,
            Some(header) => {
                let quoted = header.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
                let Some(revision) = quoted.filter(|revision| is_revision(revision)) else {
                    return Answer::error(400, "If-Match must contain one quoted app source revision.");
                };
                Some(revision.to_owned())
            }
        };
        let saved = match removed {
            Some(id) => sources.remove(id, revision).await,
            None => {
                let source = body.get("source").cloned().unwrap_or(Lossless::Null);
                sources.update(source, revision).await
            }
        };
        match saved {
            Ok(saved) => {
                self.snapshot.invalidate("asb-sources", Invalidation::HARD);
                self.sources(Some(saved)).await
            }
            Err(error @ (SourceError::Invalid(_) | SourceError::Changed)) => {
                Answer::error(error.status_code().unwrap_or(500), &error.to_string())
            }
            Err(SourceError::Io(_)) => Answer::error(500, GENERAL),
        }
    }

    pub(super) async fn unread_setting(&self, exchange: &mut Exchange) -> Answer {
        const GENERAL: &str = "Cannot update the ASB unread setting.";
        let body = match exchange.body().await {
            Ok(body) => body,
            Err(error) => return Answer::error(status_of(&error), GENERAL),
        };
        let is_on = bool_of(body.get("persistentUnread")).filter(|_| has_fields(&body, &["persistentUnread"]));
        let Some(is_on) = is_on else { return Answer::error(400, "Invalid ASB unread setting.") };
        let board: SharedBoard = match self.snapshot.cached() {
            Some(board) => board,
            None => match self.snapshot.load(false).await {
                Ok(board) => board,
                Err(_) => return Answer::error(500, GENERAL),
            },
        };
        let Some(rows) = &self.options.rows else { return Answer::error(500, GENERAL) };
        if let Err(error) = rows.set_persistent_unread(is_on, board.clone()).await {
            return Answer::error(error.status_code, GENERAL);
        }
        self.snapshot.invalidate("asb-unread-settings", Invalidation::HARD);
        let board = board.borrow().to_json();
        Answer::json_text(200, format!("{{\"changed\":true,\"persistentUnread\":{is_on},\"dashboard\":{board}}}"))
    }

    pub(super) async fn engine_stop(&self, exchange: &mut Exchange) -> Answer {
        const INVALID: &str = "Invalid stop request.";
        if !self.has_token(&exchange.request) {
            return Answer::error(403, "Use the current ASB source token to stop ASB.");
        }
        match exchange.body().await {
            Err(error) => Answer::error(status_of(&error), INVALID),
            Ok(body) if !has_keys(&body, &[], &[]) => Answer::error(400, INVALID),
            // `serve` stops the engine after this reply.
            Ok(_) => Answer::json(200, &json!({ "stopping": true })),
        }
    }
}

/// `sendJson(response, error.statusCode === 413 ? 413 : 400, ...)`
pub(super) fn limit_status(error: &JsonError) -> u16 {
    if status_of(error) == 413 { 413 } else { 400 }
}

/// `/^[a-f0-9]{64}$/`
pub(super) fn is_revision(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

/// `boardSync`, `autoUpdate`, or both.
fn settings_of(body: &Lossless) -> Option<Vec<(String, bool)>> {
    let is_known = has_fields(body, &["boardSync"])
        || has_fields(body, &["autoUpdate"])
        || has_fields(body, &["autoUpdate", "boardSync"]);
    let Lossless::Object(entries) = body else { return None };
    let entries = entries.iter().map(|(key, value)| Some((key.to_string_lossy(), bool_of(Some(value))?)));
    entries.collect::<Option<Vec<_>>>().filter(|_| is_known)
}

/// The count and the size of the phone files, after their delete with `is_delete`.
fn file_status(phone: &dyn PhoneActions, is_delete: bool) -> Outcome<Lossless> {
    let files = phone.files();
    Box::pin(async move {
        let failed = |error: String| HttpError::new(500, error);
        let files = files.ok_or_else(|| failed(String::new()))?;
        let work = spawn_blocking(move || if is_delete { files.delete_all() } else { files.status() });
        let status = work.await.map_err(|error| failed(error.to_string()))?;
        let status = status.map_err(|error| failed(error.to_string()))?;
        Ok(object([("count", Lossless::Number(status.count as f64)), ("bytes", Lossless::Number(status.bytes))]))
    })
}
