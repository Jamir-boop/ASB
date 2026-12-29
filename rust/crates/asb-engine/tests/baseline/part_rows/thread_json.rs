//! Threads from the JSON objects of the baseline tests and of `fixtures/make-board-rows.mjs`: a key of JavaScript, or `@name` for a Symbol.

use asb_core::thread::{Field, IncomingMessage, PendingTool, Thread, ThreadStatus};
use serde_json::Value;

fn text(value: &Value) -> String {
    if value.is_null() { String::new() } else { value.as_str().unwrap_or_else(|| panic!("{value}")).to_owned() }
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(text).collect()
}

/// A number, or `Infinity` and `-Infinity` as a text: JSON has none.
fn number(value: &Value) -> Option<f64> {
    let of_name = || value.as_str()?.parse().ok();
    let number = value.as_f64().or_else(of_name);
    assert!(number.is_some() || value.is_null(), "{value}");
    number
}

fn ms(value: &Value) -> f64 {
    number(value).unwrap_or_default()
}

fn flag(value: &Value) -> bool {
    *value == Value::Bool(true)
}

fn count(value: &Value) -> u32 {
    ms(value) as u32
}

/// The states and reasons that the readers give.
fn status(value: &Value) -> Option<ThreadStatus> {
    let states = ["working", "waiting", "idle", "unknown"];
    let state = states.into_iter().find(|state| value["state"] == *state)?;
    Some(ThreadStatus { state, reason: text(&value["reason"]) })
}

fn pending_tool(value: &Value) -> PendingTool {
    PendingTool {
        id: text(&value["id"]),
        tool: text(&value["tool"]),
        title: text(&value["title"]),
        signal_at_ms: ms(&value["signalAtMs"]),
        question: value["question"].as_str().map(str::to_owned),
    }
}

fn set(thread: &mut Thread, key: &str, value: &Value) {
    match key {
        "id" => thread.id = text(value),
        "externalId" => thread.external_id = text(value),
        "provider" => thread.provider = text(value),
        "source" => thread.source = text(value),
        "surface" => thread.surface = text(value),
        "providerLabel" => thread.provider_label = text(value),
        "title" => thread.title = text(value),
        "cwd" => thread.cwd = text(value),
        "projectName" => thread.project_name = text(value),
        "archived" => thread.archived = flag(value),
        "createdAtMs" => thread.created_at_ms = ms(value),
        "updatedAtMs" => thread.updated_at_ms = ms(value),
        "model" => thread.model = text(value),
        "reasoningEffort" => thread.reasoning_effort = text(value),
        "canOpen" => thread.can_open = flag(value),
        "appDeepLink" => thread.app_deep_link = text(value),
        "lifecycleRunning" => (thread.lifecycle_running, thread.is_lifecycle_null) = (value.as_bool(), value.is_null()),
        "agentRunning" => thread.agent_running = flag(value),
        "agentStartedAtMs" => thread.agent_started_at_ms = ms(value),
        "agentActivityAtMs" => thread.agent_activity_at_ms = number(value),
        "latestLifecycleKind" => thread.latest_lifecycle_kind = text(value),
        "latestLifecycleAtMs" => thread.latest_lifecycle_at_ms = ms(value),
        "latestTaskStartedAtMs" => thread.latest_task_started_at_ms = ms(value),
        "latestTaskEndedAtMs" => thread.latest_task_ended_at_ms = ms(value),
        "latestTaskEndKind" => thread.latest_task_end_kind = text(value),
        "latestUserMessageAtMs" => thread.latest_user_message_at_ms = ms(value),
        "latestAgentFinalAtMs" => thread.latest_agent_final_at_ms = ms(value),
        "transcriptActivityAtMs" => thread.transcript_activity_at_ms = ms(value),
        "awaitingPermission" => thread.awaiting_permission = flag(value),
        "pendingToolCount" => thread.pending_tool_count = count(value) as usize,
        "pendingToolAtMs" => thread.pending_tool_at_ms = ms(value),
        "permissionAtMs" => thread.permission_at_ms = ms(value),
        "awaitingUserInput" => thread.awaiting_user_input = flag(value),
        "latestUserQuestionAtMs" => thread.latest_user_question_at_ms = ms(value),
        "questionNonBlocking" => thread.question_non_blocking = flag(value),
        "userQuestionBlocking" => thread.user_question_blocking = flag(value),
        "latestBlockingQuestionAtMs" => thread.latest_blocking_question_at_ms = ms(value),
        "liveWaitingFor" => thread.live_waiting_for = text(value),
        "approvalCheckAtMs" => thread.approval_check_at_ms = ms(value),
        "questionUnavailable" => thread.question_unavailable = value.as_str().map(str::to_owned),
        "cliProcessEnded" => thread.cli_process_ended = flag(value),
        "cliProcessCheckAtMs" => thread.cli_process_check_at_ms = ms(value),
        "cliNoTranscript" => thread.cli_no_transcript = flag(value),
        "live" => thread.live = flag(value),
        "canFocus" => thread.can_focus = flag(value),
        "backgroundCommands" => thread.background_commands = count(value),
        "backgroundAgents" => thread.background_agents = count(value),
        "backgroundCheckAtMs" => thread.background_check_at_ms = ms(value),
        "isSubagent" => thread.is_subagent = flag(value),
        "parentThreadId" => thread.parent_thread_id = text(value),
        "subagentDepth" => thread.subagent_depth = value.as_f64(),
        "agentNickname" => thread.agent_nickname = text(value),
        "agentRole" => thread.agent_role = text(value),
        "embeddedSubagentCount" => thread.embedded_subagent_count = count(value),
        "embeddedSubagentUpdatedAtMs" => thread.embedded_subagent_updated_at_ms = ms(value),
        "childWorkUnknown" => thread.child_work_unknown = flag(value),
        "childEndGraceAtMs" => thread.child_end_grace_at_ms = ms(value),
        "childWaitAtMs" => thread.child_wait_at_ms = ms(value),
        "limitResetsAtMs" => thread.limit_resets_at_ms = ms(value),
        "limitStopped" => thread.limit_stopped = flag(value),
        "limitStoppedAtMs" => thread.limit_stopped_at_ms = ms(value),
        "nativeUnread" => thread.native_unread = value.as_bool(),
        "readStatus" => thread.read_status = text(value),
        "sideChat" => thread.side_chat = flag(value),
        "cliSessionId" => thread.cli_session_id = text(value),
        "priorCliSessionIds" => thread.prior_cli_session_ids = texts(value),
        "bridgeSessionIds" => thread.bridge_session_ids = texts(value),
        "permissionMode" => thread.permission_mode = text(value),
        "completedTurns" => thread.completed_turns = ms(value),
        "gitBranch" => thread.git_branch = text(value),
        "remoteWorkerStatus" => thread.remote_worker_status = text(value),
        "remoteSessionStatus" => thread.remote_session_status = text(value),
        "remoteConnectionStatus" => thread.remote_connection_status = text(value),
        "remoteEnvironmentKind" => thread.remote_environment_kind = text(value),
        "remoteObservedAtMs" => thread.remote_observed_at_ms = ms(value),
        "tokensUsed" => thread.tokens_used = ms(value),
        "threadSource" => thread.thread_source = text(value),
        "originator" => thread.originator = text(value),
        "creatorAccountId" => thread.creator_account_id = text(value),
        "creatorUserId" => thread.creator_user_id = text(value),
        "rolloutPath" => thread.rollout_path = text(value),
        "activeGoal" => thread.active_goal = flag(value),
        "@agyTranscript" => thread.agy_transcript_path = value.as_str().map(str::to_owned),
        "@piSessionFile" => thread.pi_session_file = value.as_str().map(str::to_owned),
        "@mcodeHistory" => thread.mcode_history_file = value.as_str().map(str::to_owned),
        "parentThreadTitle" => thread.parent_thread_title = text(value),
        "parentThreadProjectName" => thread.parent_thread_project_name = text(value),
        "parentThreadProviderLabel" => thread.parent_thread_provider_label = text(value),
        "childThreadIds" => thread.child_thread_ids = texts(value),
        "descendantThreadIds" => thread.descendant_thread_ids = texts(value),
        "subagentCount" => thread.subagent_count = count(value),
        "hostThreadId" => thread.host_thread_id = text(value),
        "groupUpdatedAtMs" => thread.group_updated_at_ms = ms(value),
        "groupChildWaiting" => thread.group_child_waiting = flag(value),
        "groupStatusActivityAtMs" => thread.group_status_activity_at_ms = ms(value),
        "groupTaskEndedAtMs" => thread.group_task_ended_at_ms = number(value),
        "groupTaskEndKind" => thread.group_task_end_kind = value.as_str().map(str::to_owned),
        "groupCompletionAtMs" => thread.group_completion_at_ms = number(value),
        "sourceId" => thread.source_id = text(value),
        "sourceLabel" => thread.source_label = text(value),
        "sourceName" => thread.source_name = text(value),
        "sourceNumber" => thread.source_number = count(value),
        "sourceCount" => thread.source_count = count(value),
        "sourceColor" => thread.source_color = value.as_str().map(str::to_owned),
        "sourceShowMarker" => thread.source_show_marker = flag(value),
        "sourceCanOpen" => thread.source_can_open = value.as_bool(),
        "sourceDataDir" => thread.source_data_dir = text(value),
        "cliSharedSource" => thread.cli_shared_source = flag(value),
        "inTerminal" => thread.in_terminal = flag(value),
        "inRune" => thread.in_rune = flag(value),
        "remote" => thread.remote = flag(value),
        "remoteCache" => thread.remote_cache = flag(value),
        "pendingTools" => thread.pending_tools = value.as_array().unwrap().iter().map(pending_tool).collect(),
        "incomingMessages" => {
            let message = |value: &Value| IncomingMessage { from: text(&value["from"]), at_ms: ms(&value["atMs"]) };
            thread.incoming_messages = value.as_array().unwrap().iter().map(message).collect();
        }
        "agyStatus" => thread.agy_status = status(value),
        "piStatus" => thread.pi_status = status(value),
        "mcodeStatus" => thread.mcode_status = status(value),
        "terminalPid" => thread.terminal_pid = value.as_u64().map_or(Field::Null, |pid| Field::Value(pid as u32)),
        "@permission" => thread.waits.permission = flag(value),
        "@openCodeApproval" => thread.waits.opencode_approval = flag(value),
        "@openCodeQuestion" => thread.waits.opencode_question = flag(value),
        // Fields that no row has.
        "pinned" | "goalCreatedAtMs" | "account" | "launcher" => {}
        _ => panic!("no field {key}"),
    }
}

pub fn thread(fields: &Value) -> Thread {
    let mut thread = Thread::default();
    for (key, value) in fields.as_object().unwrap() {
        set(&mut thread, key, value);
    }
    thread
}
