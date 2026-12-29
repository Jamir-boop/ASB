// Makes claude.json: the results of the Claude reader of the baseline for fixed and random input (always the same input).
// Use: ASB_BASELINE=<baseline folder> node make-claude.mjs [<random cases of each table>] > claude.json
// A larger count or another SEED gives a longer check: `ASB_CLAUDE_VALUES=<file> cargo test -p asb-core --test baseline part_claude::oracle`.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const claude = await load('claude-data.mjs');
const { processStart, readLiveClaudeRegistry } = await load('claude-registry.mjs');
const { reuseCheck } = await load('dashboard-snapshot.mjs');
const count = Number(process.argv[2] ?? 40);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const list = (length, make) => Array.from({ length }, (_, index) => make(index));

const NOW = Date.parse('2026-05-09T04:00:00.000Z');
const iso = (offset) => new Date(NOW + offset).toISOString();
const lines = (records) => records.map((record) => `${typeof record === 'string' ? record : JSON.stringify(record)}\n`).join('');
const event = (type, offset, extra = {}) => ({ type, timestamp: iso(offset), ...extra });

// The values that both sides compare. A default value is left out, so the file stays small.
const plain = (value) => typeof value === 'string' ? value.toWellFormed() : typeof value === 'number' && !Number.isFinite(value) ? String(value) : value;
const clean = (object) => Object.fromEntries(Object.entries(object).map(([key, value]) => [key, plain(value)])
  .filter(([, value]) => !(value === undefined || value === null || value === 0 || value === '' || value === false || (Array.isArray(value) && !value.length))));
const running = (value) => value === true ? 'yes' : value === false ? 'no' : '';
const well = (value) => JSON.parse(JSON.stringify(value, (key, item) => typeof item === 'string' ? item.toWellFormed() : item));
const tools = (items) => items.map((tool) => [tool.id, tool.tool, tool.title, tool.signalAtMs, tool.question ?? null]);
const lifecycleView = (life) => clean({ running: running(life.running), startedAtMs: life.startedAtMs, promptStartedAtMs: life.promptStartedAtMs,
  activityAtMs: life.activityAtMs, eventAtMs: life.eventAtMs, kind: life.kind, finalAtMs: life.finalAtMs, endedAtMs: life.endedAtMs, endKind: life.endKind,
  limitResetsAtMs: life.limitResetsAtMs,
  agents: [...life.agents].map(([id, a]) => [id, a.launchedAtMs, a.startedAtMs, a.requestStartedAtMs, a.endedAtMs, a.kind, a.runId ?? null, a.stoppedAtMs]),
  agentTools: [...life.agentTools].map(([id, a]) => [id, a.startedAtMs, a.requestStartedAtMs, a.workflow]), wrapUps: [...life.wrapUps],
  shells: [...life.shells].map(([id, s]) => [id, s.startedAtMs, s.deadlineMs]), shellEnds: [...life.shellEnds], messages: life.messages.map((m) => [m.from, m.atMs]) });
const signalsView = (s) => well(clean({ sessionId: s.sessionId, cwd: s.cwd, entrypoint: s.entrypoint, version: s.version, model: s.model, gitBranch: s.gitBranch,
  customTitle: s.customTitle, agentName: s.agentName, latestUserMessageAtMs: s.latestUserMessageAtMs, latestAgentFinalAtMs: s.latestAgentFinalAtMs,
  oldestEventAtMs: s.oldestEventAtMs, latestEventAtMs: s.latestEventAtMs, pendingToolAtMs: s.pendingToolAtMs, pendingTools: tools(s.pendingTools),
  lifecycle: lifecycleView(s.lifecycle) }));
const shown = (value) => typeof value === 'string' ? value : '';
const threadView = (t) => well(clean({ id: t.id, externalId: t.externalId, provider: t.provider, providerLabel: t.providerLabel, source: t.source, title: t.title,
  cwd: t.cwd, projectName: t.projectName, model: shown(t.model), reasoningEffort: shown(t.reasoningEffort), permissionMode: String(t.permissionMode || ''),
  awaitingPermission: t.awaitingPermission, pendingTools: tools(t.pendingTools), pendingToolCount: t.pendingToolCount, pendingToolAtMs: t.pendingToolAtMs,
  awaitingUserInput: t.awaitingUserInput, latestUserQuestionAtMs: t.latestUserQuestionAtMs, questionNonBlocking: t.questionNonBlocking, archived: t.archived,
  createdAtMs: t.createdAtMs, updatedAtMs: t.updatedAtMs, latestAgentFinalAtMs: t.latestAgentFinalAtMs, latestUserMessageAtMs: t.latestUserMessageAtMs,
  lifecycleRunning: running(t.lifecycleRunning), agentRunning: t.agentRunning, agentStartedAtMs: t.agentStartedAtMs, agentActivityAtMs: t.agentActivityAtMs,
  latestLifecycleAtMs: t.latestLifecycleAtMs, latestLifecycleKind: t.latestLifecycleKind, latestTaskStartedAtMs: t.latestTaskStartedAtMs,
  latestTaskEndedAtMs: t.latestTaskEndedAtMs, latestTaskEndKind: t.latestTaskEndKind, groupTaskEndedAtMs: t.groupTaskEndedAtMs, groupTaskEndKind: t.groupTaskEndKind,
  childWorkUnknown: t.childWorkUnknown, childEndGraceAtMs: t.childEndGraceAtMs, childWaitAtMs: t.childWaitAtMs, gitBranch: t.gitBranch, appDeepLink: t.appDeepLink,
  canOpen: t.canOpen, sideChat: t.sideChat, cliSessionId: t.cliSessionId, priorCliSessionIds: t.priorCliSessionIds,
  incomingMessages: t.incomingMessages.map((m) => [m.from, m.atMs]), limitResetsAtMs: t.limitResetsAtMs, bridgeSessionIds: t.bridgeSessionIds,
  completedTurns: t.completedTurns, transcriptActivityAtMs: t.transcriptActivityAtMs, embeddedSubagentCount: t.embeddedSubagentCount,
  embeddedSubagentUpdatedAtMs: t.embeddedSubagentUpdatedAtMs, cliProcessEnded: t.cliProcessEnded, cliProcessCheckAtMs: t.cliProcessCheckAtMs,
  backgroundCommands: t.backgroundCommands, backgroundAgents: t.backgroundAgents, backgroundCheckAtMs: t.backgroundCheckAtMs, approvalCheckAtMs: t.approvalCheckAtMs,
  liveWaitingFor: t.liveWaitingFor, permissionAtMs: t.permissionAtMs, permissionWait: t[claude.PERMISSION_WAIT] }));

// Random records. The IDs come from small lists, so that a result, a stop, or a notification often meets its call.
const strange = [null, 0, 7, -1, 1e400, true, false, '', ' ', 'text', [], {}, ['a'], [null], { a: 1 }, '😀', '\u0085', [{ type: 'text' }]];
const ids = ['t1', 't2', 't3', 'kid', 'kid2', 'run1', 'sh1', 'sh2', 'wrap'];
const statuses = ['completed', 'failed', 'cancelled', 'aborted', 'stopped', 'killed', 'running', ''];
const noticeText = (id = pick(ids), status = pick(statuses), more = '') =>
  `<task-notification>\n<task-id>${id}</task-id>\n${status ? `<status>${status}</status>\n` : ''}${more}</task-notification>`;
const uuid = '00000000-0000-4000-8000-000000000001';
const envelopeText = (attributes, body = 'Hello.') => `<cross-session-message${attributes}>${body}</cross-session-message>`;
const senders = [` from-session="local_${uuid}"`, ` from-session="${uuid}" from-name="Phone"`, ' from="bridge:cse_A1" name="x"', ' from="other"',
  ` from="local_${uuid}" from-name=""  name=" user-2 "`, '', ' from-session=bad', ` from-session="x" from="local_${uuid}"`];
const phoneAnswer = "[Sent from the owner's phone (Synthetic) through ASB. It answers your question: \"x\"]\nGo on";
const promptTexts = ['Do it.', '', ' ', '<command-name>x</command-name>', ' <local-command-caveat>', '<local-command-stdout>', '<local-command-stderr>', '<bash-input>ls',
  '[Request interrupted by user]', '[Request interrupted by user for tool use]', ' [Request interrupted by user] ', '[Request interrupted by user]x', 'a <b', '\ufeff\n'];
const toolNames = ['AskUserQuestion', 'askuserquestion', 'ExitPlanMode', 'Bash', 'Agent', 'Task', 'SendMessage', 'Workflow', 'mcp__ccd_session__start_session', 'mcp__ccd_turn__wrap_up',
  'mcp__x__request_cowork_directory', 'allow_cowork_file_delete', 'mcp__a__approval_b', 'mcp__request\nfolder', 'request a folder', 'ask the user', 'Permission', '', null, 7];
const toolInputs = [undefined, {}, { questions: [{ question: 'First question?' }] }, { question: ' One? ' }, { questions: [] }, { questions: [{ question: `${'word '.repeat(70)}end` }] },
  { initiation: 'offer', title: 'Side task' }, { initiation: 'own_initiative', title: 'x' }, { initiation: 'offer' }, { ask: 'Go?' }, { ask: ' ' }, { ask: 'Stop?', blocked: true },
  { ask: 'Pick', blocked: 'true', actions: [{ label: ' A ' }, { label: 'A' }, { label: 'B', action: null }, { label: 'x'.repeat(201) }, null, 'x', { label: 7 }] }, 'text', null];
const text = () => pick([() => pick(promptTexts), () => noticeText(), () => noticeText(pick(ids), '', '<event>[Monitor expired after 5m]</event>\n'),
  () => pick(['', 'Another session sent a message.\n', 'x'.repeat(199), 'x'.repeat(200), '<b>', '😀'.repeat(99)]) + envelopeText(pick(senders), pick(['Hello.', phoneAnswer]))])();
const shellText = () => pick([() => `Command running in background with ID: ${pick(ids)}. Output is x.`, () => `Monitor started (task ${pick(ids)}, expires in ${pick(['5m', '2m 30s', '45s', '0s', 'soon', '1m30s'])} unless`,
  () => `Monitor started (task ${pick(ids)})`, () => JSON.stringify({ message: `Successfully stopped task: x`, task_id: pick(ids), task_type: pick(['local_bash', 'local_agent']) }),
  () => '{Successfully stopped task', () => 'ok', () => `x Command running in background with ID: ${pick(ids)}.`])();
const stops = ['end_turn', 'tool_use', 'refusal', 'max_tokens', 'stop_sequence', 'END_TURN', 'pause_turn', '', null];
const toolUse = () => ({ type: 'tool_use', id: pick([...ids, ...ids, null, 5, '']), name: pick(toolNames), input: pick(toolInputs) });
const toolResult = () => ({ type: 'tool_result', [pick(['tool_use_id', 'tool_use_id', 'tool_use_id', 'toolUseId'])]: pick([...ids, ...ids, 5]),
  content: pick([() => shellText(), () => [{ type: 'text', text: shellText() }], () => [], () => 'ok'])() });
const contents = () => pick([text, text, () => list(1 + int(3), () => pick([toolUse, toolResult, toolResult, () => ({ type: 'text', text: text() }), () => ({ type: 'image' }), () => ({ type: 'thinking' }),
  () => pick(strange), () => ({ type: 'x', content: 'Text.' }), text])()), () => pick(strange)])();
const results = () => pick([() => undefined, () => ({ isAsync: true, status: 'async_launched', agentId: pick([...ids, 5, 'a.b', null]) }), () => ({ success: true, resumedAgentId: pick([...ids, 'a/b', 7]) }),
  () => ({ status: 'async_launched', taskId: pick(ids), runId: pick(['run1', 'run2', 'a.b', 3]) }), () => ({ message: 'Successfully stopped task: x', task_id: pick(ids), task_type: pick(['local_bash', 'local_agent', 'local_workflow', 'x']) }),
  () => ({ backgroundTaskId: pick([...ids, 'a b', 'x'.repeat(128), 'x'.repeat(129), 4]) }), () => ({ taskId: pick(ids), persistent: pick([false, true, 'x']), timeoutMs: pick([5, '5', null]) }), () => pick(strange)])();
const origins = [undefined, undefined, undefined, { kind: 'human' }, { kind: 'peer', name: 'assistant', body: 'Hi' }, { kind: 'peer', name: 'Phone', body: phoneAnswer }, { kind: 'peer', name: 'user', body: 'Hi' },
  { kind: 'task-notification' }, { kind: null }, {}, 'peer', { kind: 'peer' }];
const maybe = (chance, value) => random() < chance ? value() : undefined;
let lastOffset = 0;
const time = () => { lastOffset += pick([0, 100, 1000, 1000, 5000, -2000]); return pick([...Array(12).fill(iso(lastOffset)), NOW + lastOffset, Math.floor((NOW + lastOffset) / 1000), String(NOW + lastOffset), 'bad', null, undefined, '', 0]); };
const record = () => {
  const at = time();
  const base = { timestamp: at, sessionId: maybe(0.3, () => pick(['s1', 's2', '', 7])), cwd: maybe(0.2, () => pick(['/tmp/a', '', '/tmp/b'])), gitBranch: maybe(0.1, () => 'main'),
    version: maybe(0.1, () => '2.1.0'), entrypoint: maybe(0.1, () => pick(['cli', 'claude-desktop'])) };
  return pick([
    ...Array(4).fill(() => ({ type: 'user', ...base, isMeta: maybe(0.25, () => pick([true, true, 1, false])), isSidechain: maybe(0.2, () => true), isCompactSummary: maybe(0.05, () => true),
      queueTranscriptOnly: maybe(0.05, () => true), origin: pick(origins), message: { role: 'user', content: contents() }, toolUseResult: results() })),
    ...Array(4).fill(() => ({ type: 'assistant', ...base, message: { role: 'assistant', model: maybe(0.4, () => pick(['claude-a', 'claude-b', '', 5])), stop_reason: maybe(0.5, () => pick(stops)),
      stopReason: maybe(0.1, () => pick(stops)), content: contents() }, stop_reason: maybe(0.1, () => pick(stops)), isApiErrorMessage: maybe(0.1, () => true), error: maybe(0.3, () => 'rate_limit'),
      quotaLimits: maybe(0.3, () => pick([{ resetsAt: 1778300000 }, { resetsAt: '5' }, null, {}])) })),
    () => ({ type: 'system', ...base, subtype: pick(['init', 'stop_hook_summary', 'turn_aborted', 'compact_boundary', 'task_started', 'task_complete', 'interrupted', null]), model: 'claude-init', claude_code_version: '9' }),
    () => ({ type: 'result', ...base, is_error: maybe(0.3, () => pick([true, 1, false])), terminal_reason: maybe(0.4, () => pick(['interrupted', 'completed', 'cancelled'])) }),
    () => ({ type: 'attachment', ...base, attachment: pick([{ type: 'queued_command', prompt: text() }, { type: 'queued_command', prompt: ['x'] }, { type: 'x', prompt: noticeText() }, null]) }),
    () => ({ type: 'queue-operation', ...base, operation: pick(['enqueue', 'enqueue', 'remove']), content: pick([noticeText(), ` ${noticeText()}`, `x${noticeText()}`, 5]) }),
    () => ({ type: pick(['custom-title', 'agent-name']), customTitle: pick(['Title', 5, '']), agentName: pick(['Name', null]) }),
    () => ({ type: pick(['task_started', 'progress', 'turn_aborted', 'cancelled', 5, null]), _audit_timestamp: at, session_id: 'audit', message: pick(strange), client_platform: 'desktop', git_branch: 'dev' }),
    () => pick(['', 'null', '7', '{', '"x"', '[]', '{"type":"user","message":{"content":"\\ud800 half"},"cwd":"\\udc00","timestamp":5}', '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"\\ud83d","name":"AskUserQuestion"}]},"timestamp":"2026-05-09T04:00:01Z"}',
      '{"type":"user","sessionId":{"toString":1}}', '{"type":"assistant","type":"user","timestamp":"2026-05-09T04:00:02.000Z","message":{"content":"Twice."}}']),
  ])();
};
// Most logs start with a normal turn, so that the later records meet an open one.
const randomLines = (max) => list(1 + int(max), () => { const line = record(); return typeof line === 'string' ? (line.includes('toString') && random() < 0.8 ? '' : line) : JSON.stringify(line); });

const parseView = (jsonl, on = false) => {
  claude.useClaudeQuestionText(on);
  try { return signalsView(claude.parseClaudeJsonlSignals(jsonl)); } catch { return 'throws'; } finally { claude.useClaudeQuestionText(false); }
};
const prompt = (offset) => event('user', offset, { message: { content: 'Do it.' } });
const end = (offset, extra = {}) => event('assistant', offset, { message: { stop_reason: 'end_turn', content: 'Done.' }, ...extra });
const call = (offset, id, name, input = {}) => event('assistant', offset, { message: { stop_reason: 'tool_use', content: [{ type: 'tool_use', id, name, input }] } });
const done = (offset, id, toolUseResult, extra = {}) => event('user', offset, { message: { content: [{ type: 'tool_result', tool_use_id: id }] }, toolUseResult, ...extra });
const launch = (offset, agentId) => [call(offset, `call-${agentId}`, 'Agent'), done(offset + 100, `call-${agentId}`, { isAsync: true, status: 'async_launched', agentId })];
const wrapUp = (offset, id, input) => [call(offset, id, 'mcp__ccd_turn__wrap_up', input), done(offset + 100, id)];
const ask = (offset, id, input) => call(offset, id, 'AskUserQuestion', input);
const words = (length, unit = 'word ') => unit.repeat(Math.ceil(length / unit.length)).slice(0, length);

const texts = [
  '', '\n\n', lines([prompt(0), end(1000)]), lines([prompt(0), end(1000)]).trimEnd(), lines([prompt(0)]).replace('\n', '\r\n'),
  ...['2026-05-09', 1778299200, 1_000_000_000_000, 1_000_000_000_001, -5, '1e3', 'May 9 2026 GMT', [1778299200], { a: 1 }, true].map((timestamp) => lines([{ type: 'user', timestamp, message: { content: 'x' } }])),
  ...toolNames.map((name) => lines([prompt(0), { ...call(100, 'a', name), type: 'assistant' }])),
  ...toolNames.map((tool) => lines([event('assistant', 0, { message: { content: [{ type: 'tool_use', id: 'a', tool }] } })])),
  ...[299, 300, 301, 302].flatMap((length) => [' '.padStart(3), ''].map((start) => lines([ask(0, 'q', { question: start + words(length) + 'x' })]))),
  ...[299, 300, 301].map((length) => lines([ask(0, 'q', { question: words(length, 'abc') })])), lines([ask(0, 'q', { question: '😀 '.repeat(200) })]),
  lines([ask(0, 'q', { question: `x ${'y'.repeat(400)}` })]), lines([ask(0, 'q', { question: ` ${'y'.repeat(400)}` })]),
  ...[[], [{ question: 5 }], [null], [{ question: 'A?' }, { question: 'B?' }], 'x'].map((questions) => lines([ask(0, 'q', { questions, question: 'Other?' })])),
  ...toolInputs.map((input) => lines([prompt(0), ...wrapUp(1000, 'w', input)])), lines([prompt(0), ...wrapUp(1000, 'w', { ask: 'A?' }), ...wrapUp(2000, 'v', { ask: 'B?', blocked: true })]),
  lines([prompt(0), ...launch(1000, 'kid'), end(2000), event('user', 3000, { message: { content: noticeText('kid', 'completed') } })]),
  lines(list(22, (index) => event('user', index * 1000, { isMeta: true, message: { content: envelopeText(` from-session="local_00000000-0000-4000-8000-0000000000${10 + index}"`) } }))),
  ...['a', 'é', '語', '😀'].map((char) => lines([prompt(0), { ...prompt(5), cwd: char.repeat(100), gitBranch: char }])),
  // An interrupt text with a tool result whose ID has no text; `isMeta` keeps the record away from the pending tools.
  ...[{}, { isMeta: true }].map((extra) => lines([prompt(0), event('user', 1000, { ...extra, message: { content: [{ type: 'text', text: '[Request interrupted by user]' }, { type: 'tool_result', tool_use_id: { toString: 1 } }] } })])),
  // Infinite IDs of a call and of its result.
  ...[['1e999', '1e999'], ['-1e999', '-1e999'], ['1e999', '-1e999'], ['1e999', '"Infinity"'], ['5', '5.0'], ['[]', '[]']].map(([id, result]) =>
    lines([prompt(0), call(1000, 'CALL', 'Agent'), done(1100, 'RESULT', { isAsync: true, status: 'async_launched', agentId: 'kid' }), end(2000)]).replace('"CALL"', id).replace('"RESULT"', result)),
  // IDs with an empty text.
  ...[[], [''], [null], [[]], '', null, 0].flatMap((id) => [[], ['']].map((open) => lines([prompt(0), ask(1000, open, { question: 'One?' }), done(2000, id)]))),
  ...list(count * 3, () => { lastOffset = 0; return randomLines(14).join('\n'); }),
];
const signals = texts.flatMap((jsonl) => {
  const off = parseView(jsonl), on = parseView(jsonl, true);
  return [[jsonl, false, off], ...(JSON.stringify(off) === JSON.stringify(on) ? [] : [[jsonl, true, on]])];
});

const envelope = (value) => value && [value.sender, value.name, value.body].map((part) => part.toWellFormed());
const envelopes = [['', 199], ['x', 199], [envelopeText(''), 0], ...senders.flatMap((attributes) => [[envelopeText(attributes), 0], [` ${envelopeText(attributes)}`, 0], [`x${envelopeText(attributes)}`, 199]]),
  ...[198, 199, 200].flatMap((length) => [['x'.repeat(length) + envelopeText(senders[0]), 199], ['😀'.repeat(length / 2) + envelopeText(senders[0]), 199]]),
  [`a < b ${envelopeText(senders[0])}`, 199], [`<cross-session-message-x>${envelopeText(senders[0])}`, 199], ['<cross-session-message from="a"', 199], ['<cross-session-message>', 199], ['<cross-session-message>a</cross-session-message>b</cross-session-message> c', 199],
  ['</cross-session-message>', 199], ['<cross-session-message></cross-session-message', 199], [`<cross-session-message\u00a0from-name="A"\n name="B" >x</cross-session-message>`, 199], ['<cross-session-message\u0085from-name="A">x</cross-session-message>', 199],
  ['<cross-session-message from-name="A" from-name="B">x</cross-session-message>', 199], ['<cross-session-message from-name=" \u3000Name\ufeff ">\n x \n</cross-session-message>', 199], ['<cross-session-message é="A">x</cross-session-message>', 199],
  ...[119, 120, 121].flatMap((length) => [[envelopeText(` from-name="${'n'.repeat(length)}"`), 199], [envelopeText(` from-name="${'n'.repeat(length - 1)}😀"`), 199], [envelopeText(` from-name=" ${'n'.repeat(length)} z"`), 199]]),
  ...[4095, 4096, 4097].map((length) => { const tag = '<cross-session-message name="">'; return [`<cross-session-message name="${'n'.repeat(length - tag.length)}">x</cross-session-message>`, 199]; }),
  ...[`bridge:session_${'a'.repeat(128)}`, `bridge:session_${'a'.repeat(129)}`, 'bridge:cse_', 'bridge:cse_a-b', 'bridge:x_a', `LOCAL_${uuid}`, `local_${uuid.toUpperCase()}`, 'local_x', `local_${uuid}0`].map((from) => [envelopeText(` from="${from}"`), 199]),
].map(([value, max]) => [value, max, envelope(claude.parseCrossSessionEnvelope(value, max))]);
const peers = ['Phone', 'user', 'user-1', 'Phone-12', 'phone', 'User', 'user-', 'user-a', 'user1', ' user', 'user ', 'user-1\n', 'user-٣', 'xuser', ''].map((name) => [name, claude.isPhonePeer(name)]);

const links = [['', ''], [uuid, ''], [uuid, `local_${uuid}`], [uuid, `LOCAL_${uuid}`], ['x', `local_${uuid}`], [uuid, 'local_x'], ['x', 'local_x'], [uuid.toUpperCase(), `local_${uuid}x`], ['', `local_${uuid.toUpperCase()}`],
  [`${uuid} `, ''], [uuid, `lócal_${uuid}`], [uuid, 'loc'], [uuid, `local_${'-'.repeat(36)}`]].map(([cli, local]) => [cli, local, claude.claudeDesktopCodeDeepLink(cli, local)]);

const sessionValues = { sessionId: ['local_a', '', 5, null, {}], id: ['id-b', 0], cliSessionId: [uuid, 'cli', 9, []], originCwd: ['/tmp/one', '', '/', 5, ['']], cwd: ['/tmp/two/', '/tmp/two/three'],
  lastActivityAt: [NOW, NOW / 1000, iso(5), 'bad', 0, -1, [NOW], null, true], createdAt: [NOW - 5000, '', iso(-9000), {}], title: ['Title', '', null, ' a\n b ', 5, false, 'x'.repeat(141), ['a', 'b'], '   ', '\u0085'], name: ['Name', ''],
  displayName: ['Display'], conversationTitle: ['Conversation'], metadata: [{ title: 'Meta', other: 1 }, { name: 'Meta name' }, 'x', [], { title: '' }], model: ['m1', '', 5, {}], effort: ['high', 3, null], isArchived: [true, 1, 'false', 0],
  priorCliSessionIds: [['a', 5, 'a b', '', 'x'.repeat(128), 'x'.repeat(129), 'é'], 'x', {}], bridgeSessionIds: [['cse_a', 'session_b-c', 'x_a', 'cse_', `cse_${'a'.repeat(128)}`, `cse_${'a'.repeat(129)}`, 4], null],
  permissionMode: ['plan', 'bypassPermissions', 5, null, ['a']], completedTurns: [3, '4', 'x', null, -1, 1.5], spawnedFrom: [{ btw: true, other: 2 }, { btw: 1 }, null, []], unknownField: [1] };
const stopText = lines([prompt(-20_000), ask(-10_000, 'q'), end(-5000, { cwd: '/tmp/from-log', gitBranch: 'topic' }), event('assistant', -4000, { message: { model: 'log-model', content: 'x' } })]);
const throwing = { toString: 1 };
const sessions = [{}, [], 5, 'x', true, null, ...Object.entries(sessionValues).flatMap(([key, values]) => values.map((value) => ({ [key]: value }))),
  ...['sessionId', 'cliSessionId', 'cwd', 'lastActivityAt', 'createdAt', 'title', 'completedTurns', 'isArchived', 'model'].map((key) => ({ sessionId: 'local_a', [key]: throwing })),
  ...list(count, () => Object.fromEntries(Object.entries(sessionValues).filter(() => random() < 0.5).map(([key, values]) => [key, pick(values)])))]
  .flatMap((session) => [[session, '', 0], [session, stopText, 0], ...(random() < 0.3 ? [[session, '', NOW - 77]] : [])])
  .map(([session, jsonl, mtimeMs]) => {
    let thread;
    try { thread = threadView(claude.normalizeClaudeDesktopCodeSession(session, { signals: claude.parseClaudeJsonlSignals(jsonl), stat: { mtimeMs } }, NOW + 1)); } catch { thread = 'throws'; }
    return [session, jsonl, mtimeMs, thread, ...(jsonl || mtimeMs ? [] : [claude.pickClaudeSession(session)])];
  });

const homes = [['linux', '/home/test'], ['darwin', '/Users/test'], ['win32', 'C:\\Users\\Test']];
const appFolders = homes.flatMap(([platform, home]) => [{}, { XDG_CONFIG_HOME: '/config', APPDATA: 'D:\\Roaming', LOCALAPPDATA: 'D:\\Local' }, { XDG_CONFIG_HOME: '', APPDATA: '', LOCALAPPDATA: '' }, { XDG_CONFIG_HOME: 'relative/..' }].flatMap((env) =>
  [[[], []], [['Claude_b', 'Claude_a', 'Other', 'claude_c'], ['Claude_a', 'Claude_b']], [['Claude_b', 'Claude_a'], ['Claude_b']], [['Claude_b'], ['Claude_b', 'roaming']], [null, []]].map(([names, present]) => {
    const exists = (folder) => present.some((name) => name === 'roaming' ? /Roaming\\Claude$/.test(folder) && !folder.includes('Packages') : folder.includes(`\\${name}\\`));
    const listNames = () => { if (!names) throw new Error('no folder'); return names; };
    return [platform, home, env, names, present, claude.defaultClaudeAppDir(platform, home, env, { exists, list: listNames })];
  })));

const nameFolder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-claude-names-'));
const names = [];
for (const name of ['"fix"', '"fix \\ud83d"', '"\\ude00fix"', '"\\ud83d\\ude00"', '"\\ud83d\\ud83d\\ude00"', '"fix \u{1f600}"', '"fix \ufffd"', '"\ufffd \\ud83d"', '"\ufdd0d83d"', '"\\ufdd0\\ud83d"', '""', '5', 'null']) {
  const text = `{"pid":101,"sessionId":"s","procStart":"1","name":"first","name":${name}}`;
  fs.writeFileSync(path.join(nameFolder, '101.json'), text);
  const [record] = await readLiveClaudeRegistry([nameFolder], { windows: true, isAlive: () => true, listPipes: async () => [] });
  names.push([text, record ? JSON.stringify(record.name) : null]);
}
fs.rmSync(nameFolder, { recursive: true });

const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-claude-oracle-'));
process.on('exit', () => fs.rmSync(scratch, { recursive: true, force: true }));

const tails = [];
for (const text of ['', 'a', 'a\n', 'a\nb', 'one\ntwo\nthree', '\n\n', `${'x'.repeat(100)}\n${'y'.repeat(70)}`, '好好\n好', 'a\r\nb\r\n']) {
  const file = path.join(scratch, 'tail'), bytes = Buffer.from(text);
  for (const cut of new Set([bytes, bytes.subarray(1), bytes.subarray(0, -1)])) {
    fs.writeFileSync(file, cut);
    for (const max of new Set([0, 1, 2, 5, cut.length - 1, cut.length, cut.length + 1].filter((max) => max >= 0))) {
      const tail = await claude.readTailText(file, max);
      tails.push([cut.toString('base64'), max, tail.text, tail.offset, tail.guard.toString('base64')]);
    }
  }
}

// The scenarios: steps in one folder, and what each load gives, as the change since the load before it. `$PID`, `$START`, `$LOCAL<ms>$`, and
// `$X<count>$` in a text are the process that runs the steps, its start, a local time, and a row of `x`. Each written file gets the next second
// as its time, unless the step gives another one. Each folder above a new or removed entry gets a new time too: two steps can be in one clock tick
// of the file system, and a changed folder is seen only by its time.
const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const delta = (from, to) => {
  if (JSON.stringify(from) === JSON.stringify(to)) return undefined;
  if (isObject(from) && isObject(to)) return Object.fromEntries([...Object.keys(from).filter((key) => !(key in to)).map((key) => [key, '$gone']),
    ...Object.keys(to).map((key) => [key, key in from ? delta(from[key], to[key]) : to[key]]).filter(([, value]) => value !== undefined)]);
  if (Array.isArray(from) && Array.isArray(to) && from.length === to.length) return { $at: Object.fromEntries(to.map((value, index) => [index, delta(from[index], value)]).filter(([, value]) => value !== undefined)) };
  return to;
};
const localTime = (ms) => { const d = new Date(ms), pad = (value) => String(value).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`; };
const start = await processStart(process.pid);
const fill = (text) => text.replaceAll('$PID', String(process.pid)).replaceAll('$START', start).replace(/\$LOCAL(\d+)\$/g, (_, ms) => localTime(Number(ms))).replace(/\$X(\d+)\$/g, (_, length) => 'x'.repeat(Number(length)));
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex').slice(0, 32);
const setAt = (object, keys, value) => { let at = object; for (const key of keys.slice(0, -1)) at = at[key]; if (value === undefined) delete at[keys.at(-1)]; else at[keys.at(-1)] = value; };

let folders = 0;
async function run({ steps, positions = false, platform = 'linux', maxBytes, maxCount, strict = false }) {
  const dir = path.join(scratch, String(folders++)), appDir = path.join(dir, 'Claude'), projectsDir = path.join(dir, 'projects');
  fs.mkdirSync(dir);
  const source = { cacheScope: dir, appDir, projectsDir };
  claude.retainClaudeDataSources([source]);
  let saved = { claude: new Map(), tail: new Map() }, loaderCache = new Map(), clock = NOW - 10_000_000, folderClock = NOW - 20_000_000, last = null;
  const use = (name) => ({ take: (file) => { const record = saved[name].get(file) ?? null; saved[name].delete(file); return record; }, digest });
  const relative = (file) => path.relative(dir, file).split(path.sep).join('/');
  const records = () => ({ claude: claude.claudePositionRecords(), tail: claude.claudeTailRecords() });
  const touchFolders = (file) => {
    folderClock += 1000;
    for (let folder = path.dirname(file); folder.startsWith(dir + path.sep); folder = path.dirname(folder)) if (fs.existsSync(folder)) fs.utimesSync(folder, folderClock / 1000, folderClock / 1000);
  };
  const wanted = [];
  for (const step of steps) {
    const file = step.file === undefined ? '' : path.join(dir, fill(step.file));
    switch (step.op) {
      case 'write': case 'append': {
        fs.mkdirSync(path.dirname(file), { recursive: true });
        const isNew = !fs.existsSync(file);
        const bytes = step.base64 === undefined ? Buffer.from(fill(step.text)) : Buffer.from(step.base64, 'base64');
        if (step.op === 'write') fs.writeFileSync(file, bytes); else fs.appendFileSync(file, bytes);
        clock += 1000;
        const ms = step.ms ?? clock;
        fs.utimesSync(file, ms / 1000, ms / 1000);
        if (isNew) touchFolders(file);
        break;
      }
      case 'utimes': fs.utimesSync(file, step.ms / 1000, step.ms / 1000); break;
      case 'mkdir': fs.mkdirSync(file, { recursive: true }); touchFolders(file); break;
      case 'remove': fs.rmSync(file, { recursive: true }); touchFolders(file); break;
      case 'rename': fs.renameSync(file, path.join(dir, step.to)); touchFolders(file); break;
      case 'invalidate': claude.invalidateClaudeData(step.file === undefined ? {} : { filePath: file, index: step.index }); break;
      case 'questionText': claude.useClaudeQuestionText(step.on); break;
      case 'restart': {
        const now = records();
        saved = { claude: new Map(), tail: new Map() };
        for (const name of ['claude', 'tail']) for (const [filePath, entry] of now[name]) {
          if (!filePath.startsWith(dir + path.sep) || step.drop === name) continue;
          const record = JSON.parse(JSON.stringify({ k: 'x', ...entry, guard: digest(entry.guard) }));
          for (const [target, keys, value] of step.change ?? []) if (target === name) setAt(record, keys, value);
          saved[name].set(filePath, record);
        }
        claude.retainClaudeDataSources([]);
        claude.retainClaudeDataSources([source]);
        claude.invalidateClaudeData();
        loaderCache = new Map();
        break;
      }
      case 'load': {
        claude.useClaudePositions(positions ? use('claude') : null);
        claude.useClaudeTailPositions(positions ? use('tail') : null);
        const statusFiles = new Map(), nowMs = step.now ?? NOW;
        const changes = (step.changes ?? []).map((change) => ({ filePath: path.join(dir, change.file), index: change.index }));
        const canReuse = step.trusted ? reuseCheck({ platform: 'linux', changed: changes.map((change) => change.filePath), directories: [], recursive: [dir] }) : () => false;
        const inside = (file, root) => file === root || file.startsWith(root + path.sep);
        const fileScan = { canReuse, statusFiles, loaderCache, ...(step.trusted ? { unchanged: (root, ignore) => canReuse(root)
          && !changes.some((change) => inside(change.filePath, root) && !ignore?.(change.filePath, change.index)) } : {}) };
        const before = structuredClone(claude.getClaudeCacheStats());
        let result, view;
        try {
          result = await claude.loadClaudeDesktopCodeThreads({ appDir, projectsDir, nowMs, platform, cacheScope: dir, fileScan, registryReads: new Map(), strictMetadataRead: strict,
            ...(maxBytes ? { maxBytes } : {}), ...(maxCount ? { maxCount } : {}) });
        } catch (error) { view = { error: error.code ?? error.message }; }
        const after = claude.getClaudeCacheStats();
        view ??= { threads: result.threads.map(threadView), provider: [result.provider.status, result.provider.message, result.provider.installed, result.provider.metadataReadErrors, result.provider.threadCount],
          
          // As a JSON text, which has the lone surrogates.
          nextStep: result.threads.map((thread) => claude.nextStepQuestion(thread)).filter(Boolean).map((question) => JSON.stringify(question)) };
        view.stats = [after.projectIndex.hits - before.projectIndex.hits, after.jsonlSignals.hits - before.jsonlSignals.hits, after.jsonlSignals.misses - before.jsonlSignals.misses,
          after.jsonlSignals.bytesRead - before.jsonlSignals.bytesRead];
        view.files = [...statusFiles.keys()].map(relative).sort();
        view.kept = Boolean(last && result === last);
        if (result) last = result;
        if (positions) {
          const now = records();
          view.records = Object.fromEntries(['claude', 'tail'].map((name) => [name, now[name].filter(([file]) => file.startsWith(dir + path.sep))
            .map(([file, { dev, ino, atMs, ctimeMs, guard, ...entry }]) => [relative(file), well(entry), guard.toString('base64')]).sort(([a], [b]) => a < b ? -1 : 1)]));
        }
        for (const key of ['nextStep']) if (view[key] && !view[key].length) delete view[key];
        wanted.push(well(view));
        break;
      }
      default: throw new Error(step.op);
    }
  }
  claude.useClaudeQuestionText(false);
  claude.useClaudePositions(null);
  claude.useClaudeTailPositions(null);
  claude.retainClaudeDataSources([]);
  return wanted;
}

const metadataFile = (id) => `Claude/claude-code-sessions/account/local_${id}.json`;
const metadata = (id, extra = {}) => ({ op: 'write', file: metadataFile(id), text: JSON.stringify({ sessionId: `local_${id}`, cliSessionId: id, lastActivityAt: NOW - 100_000, ...extra }) });
const root = 'projects/project/root.jsonl';
const childFile = (id, session = 'root', project = 'project') => `projects/${project}/${session}/subagents/agent-${id}.jsonl`;
const runLog = (id, name = 'journal', session = 'root') => `projects/project/${session}/subagents/workflows/${id}/${name}.jsonl`;
const write = (file, records, extra = {}) => ({ op: 'write', file, text: typeof records === 'string' ? records : lines(records), ...extra });
const append = (file, records, extra = {}) => ({ op: 'append', file, text: typeof records === 'string' ? records : lines(records), ...extra });
const loads = (extra = {}) => ({ op: 'load', ...extra });
const registry = (fields, pid = '$PID') => write(`sessions/${pid}.json`, JSON.stringify({ pid: 'PID', procStart: '$START', sessionId: 'root', hostSessionId: 'local_root', name: 'synthetic', status: 'idle',
  statusUpdatedAt: NOW - 40_000, startedAt: NOW - 60_000, ...fields }).replace('"PID"', pid));
const log = (...entries) => entries.map(([offset, text]) => `$LOCAL${NOW + offset}$ [info] ${text}\n`).join('');
const request = '11111111-2222-4333-8444-555555555555', session = `local_${uuid}`;
const emitted = (offset, tool = 'browser:left_click', id = request, target = session) => [offset, `Emitted tool permission request ${id} for ${tool} in session ${target}`];
const received = (offset, id = request) => [offset, `Received permission response for ${id}: once (tool: x)`];
const mainLog = 'Claude/logs/main.log';
const pad = (offset, size = 4096) => event('progress', offset, { data: size > 1000 ? `$X${size}$` : 'x'.repeat(size) });

const scenarios = [
  { steps: [loads()] }, { strict: true, steps: [loads(), { op: 'mkdir', file: 'Claude/claude-code-sessions' }, loads()] },
  // The files of the app folder.
  { strict: true, steps: [metadata('a'), metadata('b', { sessionId: '' }), write(metadataFile('bad'), '{'), write(metadataFile('null'), 'null'), write(metadataFile('num'), '5'), write(metadataFile('list'), '[]'),
    write('Claude/claude-code-sessions/account/waiting-input/local_a.json', '{"sessionId":"local_w"}'), write('Claude/claude-code-sessions/account/other.json', '{"sessionId":"local_o"}'),
    write('Claude/claude-code-sessions/local_deep.json.bak', '{}'), write('Claude/claude-code-sessions/x/y/local_deep.json', '{"id":"deep","title":"Deep"}'), loads(), loads(), { op: 'remove', file: metadataFile('bad') }, loads(),
    write(metadataFile('null'), '{"sessionId":"now"}'), loads(), write(metadataFile('throw'), '{"sessionId":{"toString":1}}'), loads(), write(metadataFile('throw'), '{"sessionId":"t","title":{"toString":1}}'), loads()] },
  { steps: [write(metadataFile('bad'), '{'), loads()] }, { strict: true, steps: [write(metadataFile('bad'), Buffer.from([0x22, 0xff, 0x22]).toString('latin1')), loads()] },
  ...[1, 2, 3].map((maxCount) => ({ maxCount, steps: [metadata('a'), metadata('b'), metadata('c'), loads(), { op: 'utimes', file: metadataFile('a'), ms: NOW }, loads()] })),
  { steps: [metadata('a', { cliSessionId: 'same', lastActivityAt: 5000 }), metadata('b', { cliSessionId: 'same', lastActivityAt: 6000 }), metadata('c', { cliSessionId: '', lastActivityAt: 6000 }), metadata('d', { sessionId: 'local_c', cliSessionId: '', lastActivityAt: 5000 }), loads()] },
  // The tail, an append, a partial line, a truncation, and a replacement, for each side of the tail limit.
  ...[1, 200, 8 * 1024 * 1024].flatMap((maxBytes) => [true, false].map((positions) => ({ maxBytes, positions, steps: [metadata('root'), write(root, [prompt(-50_000), pad(-49_500, 300), ask(-49_000, 'q')]), loads(), loads(),
    append(root, JSON.stringify(done(-48_000, 'q'))), loads(), append(root, '  '), loads(), append(root, '\n'), loads(), append(root, '{"type":"user","message":{"content":"\u597d'), loads(), append(root, `"},"timestamp":"${iso(-47_000)}"}\n`), loads(),
    { op: 'invalidate', file: root, index: false }, loads(), { op: 'invalidate' }, loads(), { op: 'invalidate', file: 'projects/project', index: true }, loads(), write(root, [prompt(-40_000)]), loads(),
    append(root, [end(-39_000)]), loads(), write('projects/project/next.jsonl', [prompt(-50_000), pad(-49_500, 300), prompt(-30_000)]), { op: 'rename', file: 'projects/project/next.jsonl', to: root }, loads(), { op: 'remove', file: root }, loads()] }))),
  // A changed byte in the guard, and one before it.
  ...[1, 500].flatMap((maxBytes) => [-10, -200].map((at) => { const text = lines([prompt(-50_000), pad(-49_500, 300)]), changed = `${text.slice(0, at)}y${text.slice(at + 1)}`;
    return { maxBytes, positions: true, steps: [metadata('root'), write(root, text), loads(), write(root, changed + lines([end(-5000)])), loads()] }; })),
  // The two line rules: only LF in the tail, and each line end of readline in a scan.
  ...['\r', '\r\n', '\u2028', '\u2029', '\n\r', '\r\r\n', '\u0085', '\v'].flatMap((lineEnd) => [1, 8 * 1024 * 1024].map((maxBytes) => ({ maxBytes, positions: true, steps: [metadata('root'),
    write(root, [prompt(-50_000), ask(-49_000, 'q')].map((record) => JSON.stringify(record)).join(lineEnd)), loads(), append(root, lineEnd + JSON.stringify(end(-48_000)) + lineEnd), loads(), append(root, JSON.stringify(prompt(-47_000)) + lineEnd), loads()] }))),
  ...[65_535, 65_536, 65_537, 131_072].flatMap((size) => ['\r\n', '\u2028', '😀'].map((mark) => { const first = JSON.stringify(prompt(-50_000));
    return { maxBytes: 100, positions: true, steps: [metadata('root'), write(root, `${first}\n"$X${size - first.length - 3}$"${mark}${JSON.stringify(end(-48_000))}\n`), loads()] }; })),
  { maxBytes: 100, positions: true, steps: [metadata('root'), { op: 'write', file: root, base64: Buffer.concat([Buffer.from(lines([prompt(-50_000)])), Buffer.from([0xff, 0xe2, 0x80, 0x0a, 0xe2]), Buffer.from(lines([end(-40_000)])), Buffer.from([0xe2, 0x80])]).toString('base64') }, loads(),
    { op: 'append', file: root, base64: Buffer.from([0xa8, 0x0a]).toString('base64') }, loads()] },
  // A last line with no line end and the start of a character after it; some of these bytes can never become one.
  ...[[0xc3], [0xc0], [0xc1], [0xe2, 0x82], [0xe0, 0x80], [0xed, 0xa0], [0xf0, 0x9f, 0x98], [0xf0, 0x80], [0xf4, 0x90], [0xf5], [0xf7, 0xbf, 0xbf], [0xf8], [0xff], [0x80], [0xe0, 0x80, 0x80], [0xf5, 0x80, 0x80, 0x80], [0xc0, 0x20], [0xc0, 0x0d]]
    .flatMap((bytes) => [100, 8 * 1024 * 1024].map((maxBytes) => ({ maxBytes, positions: true, steps: [metadata('root'), { op: 'write', file: root,
      base64: Buffer.concat([Buffer.from(lines([prompt(-50_000), pad(-49_500, 300)]) + JSON.stringify(end(-40_000))), Buffer.from(bytes)]).toString('base64') }, loads(),
      append(root, `\n${JSON.stringify(prompt(-30_000))}`), loads()] }))),
  // The same IDs as above, where only the lifecycle of the whole file is read.
  { maxBytes: 100, positions: true, steps: [metadata('root'), write(root, [prompt(-50_000), event('user', -45_000, { message: { content: [{ type: 'text', text: '[Request interrupted by user]' }, { type: 'tool_result', tool_use_id: { toString: 1 } }] } }), pad(-40_000, 300)]), loads()] },
  { maxBytes: 100, positions: true, steps: [metadata('root'), write(root, `${lines([prompt(-50_000), call(-49_000, 'ID', 'Agent'), done(-48_000, 'ID', { isAsync: true, status: 'async_launched', agentId: 'kid' }), end(-47_000)]).replaceAll('"ID"', '1e999')}${lines([pad(-40_000, 300)])}`), loads(), { op: 'restart' }, loads()] },
  // A restart with the saved records, with a changed file, and with a changed record.
  ...[150, 8 * 1024 * 1024].flatMap((maxBytes) => { const first = [metadata('root'), write(root, [prompt(-50_000), pad(-49_500, 300), ask(-49_000, 'q', { question: 'One?' }), ...launch(-48_000, 'kid')]), write(childFile('kid'), [prompt(-47_000), ask(-46_000, 'k')]), loads()];
    const later = [append(root, [done(-45_000, 'q')]), loads(), loads()];
    return [[{ op: 'restart' }, loads(), ...later], [{ op: 'restart' }, ...later, { op: 'restart' }, loads()], [{ op: 'restart', drop: 'tail' }, loads(), ...later], [{ op: 'restart', drop: 'claude' }, loads(), ...later], [{ op: 'restart', drop: 'tail' }, ...later],
      [append(root, '{"type":"us'), loads(), { op: 'restart' }, loads(), append(root, `er","timestamp":"${iso(-1000)}","message":{"content":"x"}}\n`), loads()], [{ op: 'restart' }, { op: 'questionText', on: true }, loads(), { op: 'questionText', on: false }, loads()],
      [{ op: 'restart' }, loads(), { op: 'questionText', on: true }, loads(), { op: 'questionText', on: false }, loads()],
      [{ op: 'restart' }, write(root, [prompt(-20_000)]), loads()], [{ op: 'restart' }, write(root, lines([prompt(-50_000), pad(-49_500, 300), ask(-49_000, 'q', { question: 'One?' }), ...launch(-48_000, 'kid')]).replace('call-kid', 'cbll-kid'), { ms: NOW }), loads()],
      ...[['tail', ['guard'], 'x'], ['claude', ['guard'], 'x'], ['tail', ['maxBytes'], 77], ['tail', ['size'], 5], ['claude', ['offset'], 0], ['tail', ['state', 'fields', 'cwd'], 'a\u200b'], ['claude', ['lifecycle', 'running'], 1], ['claude', ['extra'], 1], ['claude', ['ino'], 1], ['tail', ['signals'], 'other']]
        .map((change) => [{ op: 'restart', change: [change, ...(change[0] === 'claude' ? [['tail', ['k']]] : [])] }, loads(), ...later])]
      .map((steps) => ({ maxBytes, positions: true, steps: [...first, ...steps] })); }),
  { maxBytes: 150, positions: true, steps: [metadata('root'), write(root, [prompt(-50_000), { ...call(-49_000, 'q', 'mcp__a b__approval') }]), loads(), { op: 'restart' }, loads(), append(root, [event('assistant', -48_000, { message: { content: [{ type: 'tool_use', id: 'z', tool: 'permission' }] } })]), loads(), { op: 'restart' }, loads()] },
  // The question texts.
  { steps: [{ op: 'questionText', on: true }, metadata('root'), write(root, [prompt(-50_000), ...wrapUp(-49_000, 'w', { ask: ` ${'é'.repeat(2001)}`, actions: list(20, (index) => ({ label: `L${index % 11}`, ...(index % 2 ? { action: 'x' } : {}) })) })]), loads(), { op: 'questionText', on: false }, loads(), { op: 'questionText', on: true }, loads(),
    append(root, [event('user', -48_000, { origin: { kind: 'peer', name: 'x' }, message: { content: 'x' } })]), loads(), append(root, [prompt(-47_000)]), loads()] },
  // The ask keeps a lone surrogate, and a label has U+FFFD in its place, before the labels are compared and counted.
  { steps: [{ op: 'questionText', on: true }, metadata('root'), write(root, [prompt(-50_000), ...wrapUp(-49_000, 'w', { ask: 'Go \ud83d', actions: ['a\ud83d', 'a\ud83e', 'a\ufffd', ' \ude00 ', 'b\u{1f600}',
    ...list(9, (index) => `L${index}`), '\ud83d'.repeat(200), '\ud83d'.repeat(201)].flatMap((label) => [{ label }, { label: `x${label}`, action: 'x' }]) })]), loads()] },
  ...[[{ blocked: true }], [{}]].map(([extra]) => ({ steps: [metadata('root'), write(root, [prompt(-50_000), ...launch(-49_000, 'kid'), ...wrapUp(-48_000, 'w', { ask: 'A?', ...extra })]), write(childFile('kid'), [prompt(-48_900)]), loads(), append(root, [ask(-47_000, 'q')]), loads(), append(root, [call(-46_500, 'p', 'ExitPlanMode')]), loads()] })),
  // The grace after the end of a child, and the six hours of activity.
  { steps: [metadata('root'), write(root, [prompt(-50_000), ...launch(-49_000, 'kid'), end(-48_000)]), write(childFile('kid'), [prompt(-48_900), end(-20_000)]), ...[-10_001, -10_000, -9999, -20_000, 6 * 3_600_000 - 10_000].map((offset) => loads({ now: NOW + offset })),
    append(childFile('kid'), [prompt(-5000)]), ...[-1, 0, 1].map((offset) => loads({ now: NOW - 5000 + 6 * 3_600_000 + offset }))] },
  { steps: [metadata('root'), write(root, [prompt(-50_000), ...launch(-49_000, 'kid'), end(-48_000)]), loads(), write(childFile('kid'), ''), loads(), write(childFile('kid'), [prompt(-49_500)]), loads(), write(childFile('kid'), [prompt(-49_000)]), loads(),
    write(childFile('kid'), 'x'), { op: 'remove', file: childFile('kid') }, write(childFile('kid', 'old'), [prompt(-40_000)]), loads(), write(childFile('kid', 'older'), [prompt(-40_000), end(-39_000)], { ms: NOW }), loads(), { op: 'utimes', file: childFile('kid', 'old'), ms: NOW + 1 }, loads(),
    write(childFile('kid', 'far', 'other'), [prompt(-1000)], { ms: NOW + 9 }), loads()] },
  { steps: [metadata('root'), write(root, [prompt(-50_000), call(-49_000, 'f', 'Workflow'), done(-48_900, 'f', { status: 'async_launched', taskId: 'task1', runId: 'run1' }), end(-48_000)]), loads(), write(runLog('run1'), [prompt(-40_000)], { ms: NOW - 49_001 }), loads(),
    ...[-49_000, -48_999].flatMap((offset) => [{ op: 'utimes', file: runLog('run1'), ms: NOW + offset }, loads()]), write(runLog('run1', 'journal', 'old'), [prompt(-1)], { ms: NOW }), loads(), { op: 'remove', file: 'projects/project/root/subagents' }, loads()] },
  // The copies of a moved session.
  { steps: [metadata('root'), write('projects/a/root.jsonl', [prompt(-9000)], { ms: NOW }), write('projects/b/root.jsonl', [prompt(-8000), end(-7000)], { ms: NOW + 1 }), loads(), { op: 'utimes', file: 'projects/a/root.jsonl', ms: NOW + 2 }, loads(), { op: 'utimes', file: 'projects/b/root.jsonl', ms: NOW + 2 }, loads(),
    write('projects/c/root.jsonl', [prompt(-6000), end(-5000)], { ms: NOW + 2 }), loads(), { op: 'remove', file: 'projects/b/root.jsonl' }, loads(), write('projects/deep/er/root.jsonl', [prompt(-1)], { ms: NOW + 3 }), loads()] },
  { steps: [metadata('root'), write('projects/a/root.jsonl', [prompt(-9000)], { ms: NOW }), write('projects/a-b/root.jsonl', [prompt(-8000)], { ms: NOW }), loads()] },
  // Two files of one session, of which none is directly in a project folder: the deeper one counts, whatever its folder name is. With one in a project
  // folder, 1.26.0 takes the file whose folder it reads last, and the port always takes that one (D-83 of the allowed differences): no row here.
  ...[['projects/project/copy/root.jsonl', ['project/copy/2026-old', 'project/copy/0', 'project/old/x', 'project/ROOT/x', 'project/root/subagents/x', '+backup/project/x', 'a/b/c', 'zz/b/c'].map((name) => `projects/${name}/root.jsonl`)],
    ['projects/root.jsonl', ['projects/+project/root.jsonl', 'projects/project/root.jsonl', 'projects/zz/root.jsonl']]].flatMap(([upper, deeper]) => deeper.map((file) => (
    { steps: [metadata('root'), write(upper, [prompt(-9000)]), write(file, [prompt(-8000), end(-7000)]), loads(), append(file, [prompt(-6000)]), loads()] }))),
  // Session files with the same transcript and the same time, and two sessions with the same wrap-up (a fork), of which one goes on.
  { steps: [metadata('a', { cliSessionId: 'same' }), metadata('b', { cliSessionId: 'same' }), metadata('c', { cliSessionId: 'same' }), loads()] },
  { steps: [{ op: 'questionText', on: true }, metadata('root'), metadata('fork'), ...[root, 'projects/project/fork.jsonl'].map((file) => write(file, [prompt(-50_000), ...wrapUp(-49_000, 'w', { ask: 'A?' })])), loads(), append(root, [prompt(-40_000)]), loads()] },
  // The live process: its records, its approvals, and its background work.
  ...['linux', 'win32', 'darwin'].flatMap((platform) => { const proc = platform === 'win32' ? { procStart: '133000000000000000' } : {}; return [
    { platform, steps: [metadata('root'), write(root, [prompt(-50_000), call(-49_000, 'b', 'Bash')]), loads(), registry(proc), loads(), ...[{ status: 'waiting' }, { status: 'waiting', waitingFor: 'permission prompt' }, { status: 'waiting', waitingFor: 'input needed' }, { status: 'waiting', waitingFor: 'x'.repeat(65) }, { status: 'waiting', waitingFor: 'x'.repeat(64) }]
      .flatMap((fields) => [[-9999], [-10_000], [-10_001], [0, 0]].map(([offset, at]) => [registry({ ...proc, ...fields, statusUpdatedAt: at ?? NOW + offset }), loads()]).flat()),
      registry({ ...proc, hostSessionId: 'other', sessionId: 'x' }), ...[-39_001, -39_000, -38_999].map((offset) => loads({ now: NOW + offset })), registry({ ...proc, hostSessionId: 'other' }), loads(), registry({ ...proc, procStart: '5' }), loads(), registry({ ...proc, pid: 5 }), loads(), registry({ ...proc, name: 5 }), loads(),
      registry({ ...proc, statusUpdatedAt: 'x', startedAt: null, status: 5 }), loads(), { op: 'remove', file: 'sessions/$PID.json' }, registry({}, '4194305'), loads()] },
    { platform, steps: [metadata('root', { sessionId: session }), write(root, [prompt(-50_000), call(-49_000, 'b', 'mcp__x__open')]), registry({ ...proc, hostSessionId: session, status: 'busy' }), write(mainLog, log(emitted(0))), ...[0, 9999, 10_000, 30_000].map((offset) => loads({ now: NOW + offset })),
      ...[999, 1000].flatMap((offset) => [registry({ ...proc, hostSessionId: session, startedAt: NOW + offset }), loads({ now: NOW + 20_000 })]), registry({ ...proc, hostSessionId: session }), append(root, [end(1000)]), loads({ now: NOW + 20_000 }), append(root, [prompt(1999)]), loads({ now: NOW + 20_000 }), append(root, [prompt(2000)]), loads({ now: NOW + 20_000 }),
      append(mainLog, log(emitted(5000, 'ExitPlanMode', request.replace('1', '2')))), loads({ now: NOW + 20_000 }), append(mainLog, log(received(6000, request.replace('1', '2')), emitted(7000, 'x'.repeat(128)))), loads({ now: NOW + 20_000 }), write(mainLog, log(received(1), received(2), received(3))), loads(), { op: 'remove', file: metadataFile('root') }, loads()] }]; }),
  { steps: [metadata('root'), registry({}), write(root, [prompt(-50_000), done(-49_000, 'x', { backgroundTaskId: 'sh1' }), done(-60_001, 'x', { backgroundTaskId: 'sh0' }), done(-60_000, 'x', { backgroundTaskId: 'sh2' }), ...launch(-48_000, 'kid'), ...launch(-47_000, 'kid2'), call(-46_000, 'f', 'Workflow'),
      done(-45_900, 'f', { status: 'async_launched', taskId: 'task1', runId: 'run1' }), end(-45_000)]), write(childFile('kid'), [prompt(-47_900), event('user', -47_000, { message: { content: [{ type: 'tool_result', content: 'Monitor started (task m1, expires in 2m)' }] } }), event('user', -46_000, { message: { content: [{ type: 'tool_result', content: 'Command running in background with ID: sh1.' }] } })]),
    write(runLog('run1', 'agent-a'), [event('user', -44_000, { message: { content: [{ type: 'tool_result', content: 'Command running in background with ID: r1.' }] } })], { ms: NOW - 30_000 }), loads(), loads({ now: NOW + 73_000 }), loads({ now: NOW + 72_999 }),
    append(root, [event('user', -30_000, { message: { content: noticeText('kid', 'completed') } }), done(-29_000, 'x', { message: 'Successfully stopped task: x', task_id: 'task1', task_type: 'local_workflow' })]), loads(), registry({ startedAt: NOW - 29_500 }), loads(), registry({ startedAt: NOW - 30_000 }), loads(),
    append(root, [done(-28_000, 'x', { message: 'Successfully stopped task: x', task_id: 'kid', task_type: 'local_agent' }), { type: 'queue-operation', operation: 'enqueue', timestamp: iso(-27_000), content: noticeText('r1', 'killed') }]), registry({}), loads()] },
  // The lifecycle record of a large log goes with its tail record: the full read after a switch change starts at 0.
  { maxBytes: 300, positions: true, steps: [metadata('root'), write(root, [prompt(-50_000), pad(-49_500, 500), ask(-49_000, 'q', { question: 'One?' })]), loads(), { op: 'restart' }, loads(), { op: 'questionText', on: true }, loads()] },
  // A stopped agent that goes on: only the shells of its new run count.
  { steps: [metadata('root'), registry({}), write(root, [prompt(-50_000), ...launch(-49_000, 'kid'), done(-40_000, 'x', { message: 'Successfully stopped task: x', task_id: 'kid', task_type: 'local_agent' }), end(-39_000), done(-30_000, 'x', { success: true, resumedAgentId: 'kid' }), end(-29_000)]),
    write(childFile('kid'), [prompt(-48_900), ...[['s1', -47_000], ['s2', -28_000]].map(([id, offset]) => event('user', offset, { message: { content: [{ type: 'tool_result', content: `Command running in background with ID: ${id}.` }] } }))]), loads()] },
  // The trusted scans: a change that no watcher saw keeps the old values, and a kept load stops at the first time that changes a row.
  { steps: [metadata('root'), write(root, [prompt(-50_000), ...launch(-49_000, 'kid'), end(-48_000)]), write(childFile('kid'), [prompt(-48_900), end(-5000)]), loads(), loads({ trusted: true }), loads({ trusted: true, now: NOW + 5000 }), loads({ trusted: true, now: NOW + 5001 }), loads({ trusted: true, now: NOW + 5002 }), loads({ trusted: true, now: NOW }),
    append(root, [prompt(-1000)]), loads({ trusted: true, now: NOW + 6000 }), { op: 'invalidate', file: root, index: false }, loads({ trusted: true, now: NOW + 6000, changes: [{ file: root, index: false }] }), loads({ trusted: true, now: NOW + 6001 }), metadata('new'), loads({ trusted: true, now: NOW + 6002 }),
    { op: 'invalidate', file: metadataFile('new'), index: true }, loads({ trusted: true, now: NOW + 6003, changes: [{ file: metadataFile('new'), index: true }] }), write(mainLog, 'x\n'), loads({ trusted: true, now: NOW + 6004, changes: [{ file: mainLog, index: true }] }), registry({}), loads({ trusted: true, now: NOW + 6005 }),
    loads({ trusted: true, now: NOW + 6005, changes: [{ file: 'sessions', index: true }] }), loads({ now: NOW + 6006 }), loads({ trusted: true, now: NOW + 6 * 3_600_000 - 1000 }), loads({ trusted: true, now: NOW + 6 * 3_600_000 + 1 }), loads({ trusted: true, now: NOW + 6 * 3_600_000 + 2 })] },
  { steps: [metadata('root'), write(root, list(3, (index) => event('user', index * 1000, { isMeta: true, message: { content: envelopeText(senders[0]) } }))), ...[-5001, -5000, -4999, -4998, 120_000, 120_001, 120_002, 122_001].flatMap((offset) => [loads({ trusted: true, now: NOW + offset })])] },
  // A damaged reset time at both sides of the largest number: the milliseconds of the lifecycle become infinite, and the row then has no limit.
  ...['176722e303', '-176722e303', '1.7976931348623157e305', '1.7976931348623159e305'].flatMap((resetsAt) => [100, 700, 8 * 1024 * 1024].map((maxBytes) => ({ maxBytes, positions: true, steps: [metadata('root'),
    write(root, lines([prompt(-50_000), pad(-49_500, 300), event('assistant', -49_000, { isApiErrorMessage: true, error: 'rate_limit', quotaLimits: { resetsAt: 1767222303 } })]).replace('1767222303', resetsAt)), loads(), { op: 'restart' }, loads()] }))),
  // Session files with the same time keep the order of the last full list, whatever the order of the folder is.
  ...[['a', 'b'], ['b', 'a']].flatMap(([older, newer]) => [1, 5].map((maxCount) => { const at = (id, offset) => ({ op: 'utimes', file: metadataFile(id), ms: NOW + offset });
    return { maxCount, steps: [metadata(older), metadata(newer), loads(), at(older, -1000), at(newer, -1000), loads(), at(newer, -3000), loads(), at(newer, -1000), loads()] }; })),
  // Random appends, new files, restarts, and time steps.
  ...list(Math.ceil(count * 1.5), (index) => { lastOffset = -200_000; const part = () => `${randomLines(4).join(pick(['\n', '\n', '\n', '\r\n']))}${pick(['\n', '\n', '\n', ''])}`;
    const files = [root, root, root, childFile('kid'), childFile('kid2', 'old'), childFile('t1'), runLog('run1', 'agent-a'), runLog('run2')];
    const change = () => pick([() => append(root, part()), () => append(pick(files), part()), () => write(pick(files), part()), () => registry(pick([{}, { status: 'waiting' }, { startedAt: NOW - 190_000 }, { startedAt: NOW - 210_000 }])), () => ({ op: 'questionText', on: random() < 0.5 }), () => ({ op: 'restart' })])();
    return { maxBytes: pick([100, 700, 8 * 1024 * 1024]), positions: index % 2 === 0, steps: [metadata('root'), write(root, [prompt(-200_000), ...launch(-199_000, 'kid')]), write(childFile('kid'), [prompt(-198_900)]), registry({}), loads({ now: NOW - 150_000 }),
      ...list(5, () => [...list(1 + int(2), change), loads({ now: NOW + pick([-190_000, -150_000, -100_000, 0]) })]).flat()] }; }),
];
const scenarioRows = [];
for (const scenario of scenarios) scenarioRows.push([scenario, (await run(scenario)).map((view, index, views) => delta(views[index - 1] ?? {}, view) ?? {})]);

// The checks of a saved record. A change is a path in the record and its new value, or no value for a missing key.
const life = { running: false, startedAtMs: 1, promptStartedAtMs: 1, activityAtMs: 1, eventAtMs: 1, kind: 'task_complete', finalAtMs: 1, endedAtMs: 1, endKind: '', limitResetsAtMs: 0, agents: [['kid', 1, 1, 1, 2, 'failed', null, 3]],
  agentTools: [['t', 1, 1, 0]], wrapUps: [['w', 2]], shells: [['s', 1, 0]], shellEnds: [['e', 2]], messages: [['m', 1]] };
const place = { atMs: 1, ctimeMs: 1.5, dev: 1, guard: 'x', guardBytes: 64, ino: 1, k: 'x', mtimeMs: 1, offset: 64, size: 64 };
const tailPart = { fields: Object.fromEntries(['agentName', 'customTitle', 'cwd', 'entrypoint', 'gitBranch', 'model', 'sessionId', 'version'].map((name) => [name, 'x'])),
  times: { latestAgentFinalAtMs: null, latestEventAtMs: 1, latestUserMessageAtMs: 1, oldestEventAtMs: 1 }, lifecycle: life, pending: [['p', 'Tool', 1]], pendingToolAtMs: 1 };
const bases = { claude: { ...place, lifecycle: life }, tail: { ...place, maxBytes: 5, state: tailPart, signals: 'state' } };
const badValues = [undefined, null, 'x', '', 1, 0, -1, 1.5, true, [], {}, 'task_started', 'state', 2, 3, 'a b'];
const paths = (value, at = []) => [at, ...(value && typeof value === 'object' ? Object.keys(value).flatMap((key) => paths(value[key], [...at, Array.isArray(value) ? Number(key) : key])) : [])];
const validRow = (name, base, keys, value) => { const record = structuredClone(base); if (keys.length) setAt(record, keys, value); return [name, keys, value === undefined ? [] : [value], Boolean((name === 'claude' ? claude.validClaudeRecord : claude.validClaudeTailRecord)(record))]; };
const validity = Object.entries(bases).flatMap(([name, base]) => [...paths(base).flatMap((keys) => (keys.length === 0 ? [undefined] : badValues.slice(typeof keys.at(-1) === 'number' ? 1 : 0)).map((value) => validRow(name, base, keys, value))),
  validRow(name, base, ['extra'], 1), validRow(name, base, ['guardBytes'], 63), validRow(name, base, ['guardBytes'], 65), validRow(name, base, ['offset'], 65), validRow(name, base, ['size'], 63), validRow(name, base, ['size'], 65), validRow(name, base, ['size'], 1e300),
  ...[['agents', ['a'.repeat(160), 1, 1, 1, 0, '', 'r', 0]], ['agents', ['a'.repeat(161), 1, 1, 1, 0, '', null, 0]], ['shells', ['s', 5, 5]], ['wrapUps', ['a:b_c-D9', 0]], ['shellEnds', ['e', 9]]].map(([key, row]) => validRow(name, base, [...(name === 'claude' ? [] : ['state']), 'lifecycle', key, 1], row)),
  ...[19, 20, 21].map((length) => validRow(name, base, [...(name === 'claude' ? [] : ['state']), 'lifecycle', 'messages'], list(length, () => ['m', 1])))]);
for (const [key, values] of Object.entries({ cwd: ['x'.repeat(1024), 'x'.repeat(1025), '😀'.repeat(512), '😀'.repeat(513), 'a\u0085', 'a\u00ad', 'a\u2028', 'a\u200b', '\ue000', 'é', 'a\tb'], customTitle: ['x'.repeat(1024), 'x'.repeat(1025)], model: ['x'.repeat(200), 'x'.repeat(201)] }))
  for (const value of values) validity.push(validRow('tail', bases.tail, ['state', 'fields', key], value));
for (const pending of [[['p', 'a.b:c-d_e', 1]], [['p', 'a b', 1]], [['p', 'x'.repeat(200), 1]], [['p', 'x'.repeat(201), 1]], [['p', 'T', 1], ['p', 'T', 2]], [['wrap-up:q', 'T', 1]], [['p q', 'T', 1]], list(5000, (index) => [`p${index}`, 'T', 1]), list(5001, (index) => [`p${index}`, 'T', 1])]) {
  if (pending.length > 100) validity.push(['tail', ['state', 'pending'], pending.length, claude.validClaudeTailRecord({ ...bases.tail, state: { ...tailPart, pending } })]);
  else validity.push(validRow('tail', bases.tail, ['state', 'pending'], pending));
}
for (const keys of paths(tailPart).filter((keys) => keys.length === 1)) validity.push(validRow('tail', { ...bases.tail, signals: tailPart }, ['signals', ...keys], 5));

const tables = { signals, envelopes, peers, names, links, sessions, appFolders, tails, scenarios: scenarioRows, validity };
process.stdout.write(`{"bases":${JSON.stringify(bases)},"tailPart":${JSON.stringify(tailPart)},\n${Object.entries(tables).map(([name, rows]) =>
  `${JSON.stringify(name)}:[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}}\n`);
