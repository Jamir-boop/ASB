//! The values of a thread and of the signals of a transcript as `fixtures/make-claude.mjs` gives them: a default value is left out.

use asb_core::claude::lifecycle::Lifecycle;
use asb_core::claude::signals::Signals;
use asb_core::js;
use asb_core::thread::{IncomingMessage, PendingTool, Thread};
use serde_json::{Map, Value, json};

fn number(value: f64) -> Value {
    if value.is_finite() { js::number(value) } else { js::number_text(value).into() }
}

fn clean(fields: Value) -> Value {
    let Value::Object(fields) = fields else { unreachable!() };
    let is_default = |value: &Value| match value {
        Value::Null | Value::Bool(false) => true,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    };
    fields.into_iter().filter(|(_, value)| !is_default(value)).collect::<Map<_, _>>().into()
}

fn running(value: Option<bool>) -> &'static str {
    value.map_or("", |is_running| if is_running { "yes" } else { "no" })
}

fn tools(tools: &[PendingTool]) -> Value {
    tools.iter().map(|tool| json!([tool.id, tool.tool, tool.title, number(tool.signal_at_ms), tool.question])).collect()
}

fn messages(messages: &[IncomingMessage]) -> Value {
    messages.iter().map(|message| json!([message.from, number(message.at_ms)])).collect()
}

fn lifecycle(life: &Lifecycle) -> Value {
    let agents: Value = life
        .agents
        .iter()
        .map(|(id, link)| {
            json!([
                id,
                number(link.launched_at_ms),
                number(link.started_at_ms),
                number(link.request_started_at_ms),
                number(link.ended_at_ms),
                link.kind.name(),
                link.run_id,
                number(link.stopped_at_ms),
            ])
        })
        .collect();
    let agent_tools: Value = life
        .agent_tools
        .iter()
        .map(|(id, tool)| json!([id, number(tool.started_at_ms), number(tool.request_started_at_ms), tool.workflow]))
        .collect();
    let shells: Value = life
        .shells
        .iter()
        .map(|(id, shell)| json!([id, number(shell.started_at_ms), number(shell.deadline_ms)]))
        .collect();
    clean(json!({
        "running": running(life.running),
        "startedAtMs": number(life.started_at_ms),
        "promptStartedAtMs": number(life.prompt_started_at_ms),
        "activityAtMs": number(life.activity_at_ms),
        "eventAtMs": number(life.event_at_ms),
        "kind": life.kind.name(),
        "finalAtMs": number(life.final_at_ms),
        "endedAtMs": number(life.ended_at_ms),
        "endKind": life.end_kind.name(),
        "limitResetsAtMs": number(life.limit_resets_at_ms),
        "agents": agents,
        "agentTools": agent_tools,
        "wrapUps": life.wrap_ups.iter().map(|(id, ask)| json!([id, ask])).collect::<Value>(),
        "shells": shells,
        "shellEnds": life.shell_ends.iter().map(|(id, at_ms)| json!([id, number(*at_ms)])).collect::<Value>(),
        "messages": messages(&life.messages),
    }))
}

pub fn signals(signals: &Signals) -> Value {
    let time = |at_ms: Option<f64>| at_ms.map_or(Value::Null, number);
    clean(json!({
        "sessionId": signals.session_id,
        "cwd": signals.cwd,
        "entrypoint": signals.entrypoint,
        "version": signals.version,
        "model": signals.model,
        "gitBranch": signals.git_branch,
        "customTitle": signals.custom_title,
        "agentName": signals.agent_name,
        "latestUserMessageAtMs": time(signals.latest_user_message_at_ms),
        "latestAgentFinalAtMs": time(signals.latest_agent_final_at_ms),
        "oldestEventAtMs": time(signals.oldest_event_at_ms),
        "latestEventAtMs": time(signals.latest_event_at_ms),
        "pendingToolAtMs": number(signals.pending_tool_at_ms),
        "pendingTools": tools(&signals.pending_tools),
        "lifecycle": lifecycle(&signals.lifecycle),
    }))
}

pub fn thread(thread: &Thread) -> Value {
    // Every key of a Claude thread in the baseline has a field, so a new field with a value must show here too.
    let identity = json!({
        "id": thread.id,
        "externalId": thread.external_id,
        "provider": thread.provider,
        "providerLabel": thread.provider_label,
        "source": thread.source,
        "title": thread.title,
        "cwd": thread.cwd,
        "projectName": thread.project_name,
        "model": thread.model,
        "reasoningEffort": thread.reasoning_effort,
        "permissionMode": thread.permission_mode,
        "archived": thread.archived,
        "createdAtMs": number(thread.created_at_ms),
        "updatedAtMs": number(thread.updated_at_ms),
        "gitBranch": thread.git_branch,
        "appDeepLink": thread.app_deep_link,
        "canOpen": thread.can_open,
        "sideChat": thread.side_chat,
        "cliSessionId": thread.cli_session_id,
        "priorCliSessionIds": thread.prior_cli_session_ids,
        "bridgeSessionIds": thread.bridge_session_ids,
        "completedTurns": number(thread.completed_turns),
    });
    let waits = json!({
        "awaitingPermission": thread.awaiting_permission,
        "pendingTools": tools(&thread.pending_tools),
        "pendingToolCount": thread.pending_tool_count,
        "pendingToolAtMs": number(thread.pending_tool_at_ms),
        "awaitingUserInput": thread.awaiting_user_input,
        "latestUserQuestionAtMs": number(thread.latest_user_question_at_ms),
        "questionNonBlocking": thread.question_non_blocking,
        "approvalCheckAtMs": number(thread.approval_check_at_ms),
        "liveWaitingFor": thread.live_waiting_for,
        "permissionAtMs": number(thread.permission_at_ms),
        "permissionWait": thread.waits.permission,
    });
    let turns = json!({
        "latestAgentFinalAtMs": number(thread.latest_agent_final_at_ms),
        "latestUserMessageAtMs": number(thread.latest_user_message_at_ms),
        "lifecycleRunning": running(thread.lifecycle_running),
        "agentRunning": thread.agent_running,
        "agentStartedAtMs": number(thread.agent_started_at_ms),
        "agentActivityAtMs": thread.agent_activity_at_ms.map_or(Value::Null, number),
        "latestLifecycleAtMs": number(thread.latest_lifecycle_at_ms),
        "latestLifecycleKind": thread.latest_lifecycle_kind,
        "latestTaskStartedAtMs": number(thread.latest_task_started_at_ms),
        "latestTaskEndedAtMs": number(thread.latest_task_ended_at_ms),
        "latestTaskEndKind": thread.latest_task_end_kind,
        "groupTaskEndedAtMs": number(thread.group_task_ended_at_ms.unwrap()),
        "groupTaskEndKind": thread.group_task_end_kind.as_ref().unwrap(),
        "transcriptActivityAtMs": number(thread.transcript_activity_at_ms),
        "incomingMessages": messages(&thread.incoming_messages),
        "limitResetsAtMs": number(thread.limit_resets_at_ms),
    });
    let work = json!({
        "childWorkUnknown": thread.child_work_unknown,
        "childEndGraceAtMs": number(thread.child_end_grace_at_ms),
        "childWaitAtMs": number(thread.child_wait_at_ms),
        "embeddedSubagentCount": thread.embedded_subagent_count,
        "embeddedSubagentUpdatedAtMs": number(thread.embedded_subagent_updated_at_ms),
        "cliProcessEnded": thread.cli_process_ended,
        "cliProcessCheckAtMs": number(thread.cli_process_check_at_ms),
        "backgroundCommands": thread.background_commands,
        "backgroundAgents": thread.background_agents,
        "backgroundCheckAtMs": number(thread.background_check_at_ms),
    });
    let parts = [identity, waits, turns, work];
    clean(parts.iter().flat_map(|part| part.as_object().unwrap().clone()).collect::<Map<_, _>>().into())
}
