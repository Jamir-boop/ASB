// Makes board-rows.json: the results of the board, the app sources, the session references, and the loader of the baseline for random input (always the
// same input).
// Use: ASB_BASELINE=<baseline folder> node make-board-rows.mjs [<random cases>] > board-rows.json
// A larger count or another SEED gives a longer check: `ASB_BOARD_VALUES=<file> cargo test -p asb-engine --test baseline part_rows::oracle`.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { pathToFileURL } from 'node:url';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-board-rows-'));
process.on('exit', () => fs.rmSync(root, { recursive: true, force: true }));
// The readers of the baseline take some folders from the environment.
for (const name of Object.keys(process.env)) if (/^(?:XDG_|CODEX|CLAUDE|MINIMAX|MAVIS|PI_|OPENCODE)/.test(name)) delete process.env[name];
process.env.HOME = root;
const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const board = await load('switchboard.mjs');
const { AppSourceRegistry, appSourcesRevision } = await load('app-sources.mjs');
const targets = await load('session-targets.mjs');
const references = await load('session-references.mjs');
const claude = await load('claude-data.mjs');
const opencode = await load('opencode-data.mjs');
const { AGY_TRANSCRIPT_PATH } = await load('antigravity-data.mjs');
const { PI_SESSION_FILE } = await load('pi-data.mjs');
const { MCODE_HISTORY_FILE } = await load('mcode-data.mjs');
const { mcodeBridgeId } = await load('mcode-live.mjs');
const { rowKeyLookup } = await load('machine-peers.mjs');
const { reuseCheck } = await load('dashboard-snapshot.mjs');
const { invalidateClaudeRemoteData } = await load('claude-remote-data.mjs');
const count = Number(process.argv[2] ?? 40);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261223);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const chance = (part) => random() < part;
const list = (length, make) => Array.from({ length }, (_, index) => make(index));

const NOW = 1_791_381_600_000;
const HOUR = 3_600_000, WINDOW = 6 * HOUR, WEEK = 7 * 24 * HOUR;
const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

// 1. The board.

const symbols = { '@permission': claude.PERMISSION_WAIT, '@openCodeApproval': opencode.OPENCODE_APPROVAL_WAIT,
  '@openCodeQuestion': opencode.OPENCODE_QUESTION_WAIT, '@agyTranscript': AGY_TRANSCRIPT_PATH, '@piSessionFile': PI_SESSION_FILE,
  '@mcodeHistory': MCODE_HISTORY_FILE };
for (const [name, symbol] of Object.entries(symbols)) if (typeof symbol !== 'symbol') throw new Error(name);
const threadOf = (fields) => Object.fromEntries(Object.entries(fields).map(([key, value]) => [symbols[key] ?? key, value]));

// The wrap-up questions of this transcript, for the next-step cards.
const wrapUps = [['w1', { recap: 'r', ask: 'Go on?', actions: [{ label: 'Yes' }, { label: 'No' }] }], ['w2', { recap: 'r', ask: 'Half \ud83d emoji?' }]];
const transcript = [{ type: 'user', timestamp: new Date(NOW - 9000).toISOString(), message: { role: 'user', content: 'Task' } },
  ...wrapUps.flatMap(([id, input], index) => [
    { type: 'assistant', timestamp: new Date(NOW - 8000 + index).toISOString(), message: { role: 'assistant', content: [{ type: 'tool_use', id, name: 'mcp__ccd_turn__wrap_up', input }] } },
    { type: 'user', timestamp: new Date(NOW - 7000 + index).toISOString(), message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content: 'ok' }] } },
  ])].map((record) => `${JSON.stringify(record)}\n`).join('');
claude.useClaudeQuestionText(true);
claude.parseClaudeJsonlSignals(transcript);

const near = [0, 0, -1, 1, -1000, -5000, 5000, -60_000, -HOUR, 0.5];
// A damaged database can have a time that is not finite (`9e999`).
let hasOddTimes = false;
const time = () => hasOddTimes && chance(0.1) ? pick([Infinity, -Infinity]) : pick([
  () => 0, () => undefined, () => NOW + pick(near), () => NOW - int(3 * HOUR), () => NOW - int(10_000), () => NOW - WINDOW + pick([-1, 0, 1, 0.5, 5000]),
  () => NOW - int(8 * HOUR), () => NOW + int(HOUR), () => NOW - WEEK + pick([-2, -1, 0, 1]), () => int(3),
])();
const flags = [undefined, true, false];
const endKinds = ['', 'task_started', 'task_complete', 'turn_aborted', 'turn_cancelled', 'task_cancelled', 'cancelled', 'failed', 'turn_started'];
const titles = ['', 'Task', 'x'.repeat(299), 'x'.repeat(300), 'x'.repeat(301), '😀'.repeat(150), '😀'.repeat(300), `${'😀'.repeat(300)}x`, 'e\u0301 日本 \n line'];
const folders = ['', '/', '/work/app', '/work/app/', 'relative/dir', '/work/日本', '/work/a b'];
const models = ['', 'model-x', 'm'.repeat(64), 'm'.repeat(65), '😀'.repeat(64), 'a\u0007b', '\u0007', 'x\u0085y'];
const efforts = ['', 'high', 'xhigh', 'High', '1x', 'a-1', 'a'.repeat(16), 'a'.repeat(17), 'é'];
const apps = {
  codex: { provider: 'codex', source: ['vscode', 'cli', 'EXEC', 'Terminal', 'tui', '', 'claude-remote-cache'], id: (n) => uuid(n) },
  'codex-cli': { provider: 'codex-cli', source: ['cli', 'vscode'], id: (n) => uuid(n) },
  claude: { provider: 'claude-desktop-code', source: ['claude-desktop-code', 'claude-desktop'], id: (n) => `local_${uuid(n)}` },
  cli: { provider: 'claude-desktop-code', source: ['claude-cli'], id: (n) => uuid(n), surface: 'cli' },
  remote: { provider: 'claude-desktop-code', source: ['claude-remote-cache'], id: (n) => `${pick(['cse', 'session'])}_remote${n}` },
  opencode: { provider: 'opencode', source: ['opencode-db'], id: (n) => `ses_open${n}` },
  agy: { provider: 'antigravity', source: ['agy-cli'], id: (n) => uuid(n), surface: 'cli' },
  pi: { provider: 'pi', source: ['pi'], id: (n) => uuid(n), surface: 'cli' },
  mcode: { provider: 'mcode', source: ['mcode'], id: (n) => `mvs_${String(n).padStart(32, '0')}`, surface: 'cli' },
};
const status = () => ({ state: pick(['working', 'waiting', 'idle', 'unknown']), reason: pick(['', 'Reason.']) });
const tool = () => ({ id: pick(['t1', 'wrap-up:w1', 'wrap-up:w2', 'wrap-up:w9']), tool: pick(['AskUserQuestion', 'Bash', 'ExitPlanMode', 'askuserquestion', 'mcp__a__approval_b']),
  title: 'T', signalAtMs: time() ?? 0, ...(chance(0.4) ? { question: pick(['', 'Text?', 'Other?']) } : {}) });
const idText = (n) => pick([uuid(n), `local_${uuid(n)}`, `ses_open${n}`, `cli-${n}`, 'nobody', '', `bridge:cse_a${n}`, `bridge:session_remote${n}`]);
// Each field with its random value. The threads of one list share the small numbers of the IDs.
const fields = {
  title: () => pick(titles), cwd: () => pick(folders), projectName: () => pick(['', 'Project']), archived: () => pick([undefined, false, false, true]),
  createdAtMs: time, updatedAtMs: time, model: () => pick(models), reasoningEffort: () => pick(efforts),
  lifecycleRunning: () => pick([true, true, true, false, false, null, undefined]), agentRunning: () => pick(flags), agentStartedAtMs: time, agentActivityAtMs: time,
  latestLifecycleKind: () => pick(endKinds), latestLifecycleAtMs: time, latestTaskStartedAtMs: time, latestTaskEndedAtMs: time,
  latestTaskEndKind: () => pick(endKinds), latestUserMessageAtMs: time, latestAgentFinalAtMs: time, transcriptActivityAtMs: time,
  awaitingPermission: () => pick(flags), pendingTools: () => list(int(4), tool), pendingToolCount: () => int(3), pendingToolAtMs: time, permissionAtMs: time,
  awaitingUserInput: () => pick(flags), latestUserQuestionAtMs: time, questionNonBlocking: () => pick(flags), userQuestionBlocking: () => pick(flags),
  latestBlockingQuestionAtMs: time, liveWaitingFor: () => pick(['', 'input needed', 'permission prompt']), approvalCheckAtMs: time,
  questionUnavailable: () => pick([undefined, '', 'Answer on the PC.']), cliProcessEnded: () => pick(flags), cliProcessCheckAtMs: time,
  cliNoTranscript: () => pick([undefined, undefined, true]), live: () => pick(flags), canFocus: () => pick(flags), backgroundCommands: () => pick([0, 1, 7]),
  backgroundAgents: () => pick([0, 2]), backgroundCheckAtMs: time, agyStatus: status, piStatus: status, mcodeStatus: status,
  isSubagent: () => chance(0.5), parentThreadId: (n) => pick(['', 'gone', ...list(4, uuid)]), agentNickname: () => 'Helper', agentRole: () => 'role',
  embeddedSubagentCount: () => int(3), embeddedSubagentUpdatedAtMs: time, childWorkUnknown: () => pick(flags), childEndGraceAtMs: time, childWaitAtMs: time,
  incomingMessages: () => list(int(4), () => ({ from: idText(int(5)), atMs: pick([NOW - 60_000, NOW - 59_999, NOW + 5000, NOW + 5001, NOW - 300_000, NOW - int(700_000)]) })),
  limitResetsAtMs: time, limitStopped: () => pick(flags), limitStoppedAtMs: time, nativeUnread: () => pick([null, undefined, true, false]),
  readStatus: () => pick(['', 'read', 'unread', 'unknown']), sideChat: () => chance(0.1), cliSessionId: (n) => pick(['', `cli-${n}`]),
  priorCliSessionIds: (n) => pick([[], ['', `cli-${n + 1}`, `prior-${n}`]]), bridgeSessionIds: (n) => pick([[], [`cse_a${n}`, 'bad', `session_a${n + 1}`]]),
  permissionMode: () => pick(['', 'bypassPermissions']), completedTurns: () => int(4), gitBranch: () => 'main',
  remoteWorkerStatus: () => pick(['', 'running', 'idle', 'requires_action', 'other']), remoteSessionStatus: () => pick(['', 'active', 'idle', 'archived']),
  remoteConnectionStatus: () => pick(['', 'connected', 'disconnected']), remoteEnvironmentKind: () => pick(['', 'bridge', 'cloud']), remoteObservedAtMs: time,
  threadSource: () => pick(['', '', 'user', 'subagent', 'guardian_review']), rolloutPath: () => pick(['', '/logs/rollout.jsonl']), activeGoal: () => chance(0.5),
  '@agyTranscript': () => pick(['', '/logs/agy.jsonl']), '@piSessionFile': () => pick(['', '/logs/pi.jsonl']), '@mcodeHistory': () => pick(['', '/logs/mcode.jsonl']),
  '@permission': () => chance(0.5), '@openCodeApproval': () => chance(0.5), '@openCodeQuestion': () => chance(0.5),
  source: () => undefined, cliSharedSource: () => pick([undefined, true]), inTerminal: () => pick([undefined, true]), inRune: () => pick([undefined, true]),
  terminalPid: () => pick([undefined, null, 4321]), remote: () => pick([undefined, undefined, undefined, true]), remoteCache: () => pick([undefined, undefined, true]),
  surface: () => pick(['', 'cli', 'app']), externalId: (n) => pick(['', idText(n), 'ses_\u0001', 'x'.repeat(257)]), sourceCanOpen: () => pick([undefined, true, false]),
};
const names = Object.keys(fields).filter((name) => name !== 'source');
const usual = ['title', 'cwd', 'updatedAtMs', 'lifecycleRunning', 'agentActivityAtMs', 'latestLifecycleKind', 'latestLifecycleAtMs', 'transcriptActivityAtMs', 'agentStartedAtMs'];
const ownStatus = { agyStatus: 'antigravity', piStatus: 'pi', mcodeStatus: 'mcode' };
const setField = (thread, name, n) => {
  if (ownStatus[name] && ownStatus[name] !== thread.provider) return;
  const value = fields[name](n);
  if (value === undefined) delete thread[name]; else thread[name] = value;
  // The readers of Claude always set this one, and the other readers never set it to false.
  const isClaude = thread.provider === 'claude-desktop-code';
  if (isClaude) thread.awaitingPermission = thread.awaitingPermission === true;
  else if (!thread.awaitingPermission) delete thread.awaitingPermission;
  // The readers set these two together.
  if (thread.lifecycleRunning === false) thread.latestLifecycleKind ??= '';
};
const newThread = (n) => {
  const app = apps[pick(Object.keys(apps))];
  const id = app.id(n);
  const thread = { id, externalId: id, provider: app.provider, source: pick(app.source), ...(app.surface ? { surface: app.surface } : {}) };
  if (app.provider === 'claude-desktop-code') thread.awaitingPermission = false;
  for (const name of usual) if (chance(0.8)) setField(thread, name, n);
  const extra = pick([2, 6, 15, names.length]);
  for (const name of list(extra, () => pick(names))) setField(thread, name, n);
  if (chance(0.2)) Object.assign(thread, { sourceId: 'work', sourceLabel: 'Work', sourceName: 'work', sourceNumber: 1, sourceCount: 2, sourceColor: '#8296b4', sourceShowMarker: chance(0.5), sourceDataDir: '/data/work' });
  return thread;
};
// A Codex root with children, for the rules of the group.
const newGroup = () => {
  const make = (n) => {
    const { awaitingPermission, ...thread } = newThread(n);
    return { ...thread, id: uuid(n), externalId: uuid(n), provider: 'codex', source: 'vscode', ...(awaitingPermission ? { awaitingPermission } : {}) };
  };
  const parent = make(0);
  for (const name of ['isSubagent', 'parentThreadId', 'threadSource', 'sideChat']) delete parent[name];
  return [parent, ...list(1 + int(3), (index) => Object.assign(make(index + 1), { isSubagent: true, parentThreadId: uuid(pick([0, 0, index])) }))];
};
// The status objects stay the same ones, as in a kept load: the row cache compares them by identity.
const copyThreads = (threads) => threads.map((thread) => ({ ...thread }));

const described = (symbol) => symbol.description;
const jsonable = (value) => value === undefined ? null : value;
const hiddenOf = (row) => Object.fromEntries(Object.getOwnPropertySymbols(row).map((symbol) => [described(symbol), jsonable(row[symbol])])
  .sort(([a], [b]) => a < b ? -1 : 1));
const keysOf = (result) => {
  const { keysByRow, ambiguous, unresolved } = board.sessionMessageKeys(result);
  return { keysByRow: [...keysByRow], ambiguous, unresolved };
};
// JSON has no infinity, so the fixture has its name.
const encoded = (threads) => JSON.parse(JSON.stringify(threads, (key, value) => value === Infinity || value === -Infinity ? String(value) : value));
const boardCase = () => {
  let threads = chance(0.4) ? newGroup() : list(1 + int(4), newThread);
  // Two files of the Claude app with one session ID.
  if (hasOddTimes && chance(0.5)) threads.push({ ...newThread(9), id: threads[0].id, externalId: threads[0].externalId });
  const machine = pick([{ machineId: '', machineName: 'This PC' }, { machineId: '0123456789abcdef', machineName: 'desk' }]);
  // An engine looks up the programs only once.
  const programs = chance(0.5);
  let rune = pick([null, null, 'opencode', 'opencode-rune']);
  const starts = new Map(), rows = new Map();
  let now = NOW;
  const scans = list(4 + int(3), (index) => {
    if (index) {
      threads = copyThreads(threads);
      for (const thread of threads) for (const name of list(pick([0, 0, 0, 1, 2]), () => pick(names))) setField(thread, name, int(4));
      if (chance(0.1)) threads.pop();
      if (chance(0.1)) threads.push(newThread(4 + index));
      if (chance(0.1)) rune = pick([null, 'opencode', 'opencode-rune']);
      now += pick([0, 1, 1, 1000, 5000, 60_000, HOUR, WINDOW, -1]);
    }
    const result = board.buildSwitchboardDashboard(threads.map(threadOf), [], now, machine, starts, rows,
      programs ? { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' } : null, rune);
    const titleOf = board.usageSessionTitles(result);
    const lookup = [...rowKeyLookup(result)];
    return { now, threads: encoded(threads), programs, rune, board: JSON.stringify(result), hidden: result.threads.map((row) => JSON.stringify(hiddenOf(row))),
      nextCheck: Number.isFinite(result.nextStatusCheckAtMs) ? result.nextStatusCheckAtMs : null, keys: keysOf(result), lookup,
      titles: lookup.flatMap(([key]) => ['codex', 'claude', 'opencode', 'antigravity', 'pi', 'mcode'].map((app) => [app, key, titleOf(app, key)]))
        .filter(([, , title]) => title) };
  });
  return { machine, scans };
};

// 2. The app sources.

const launcherNames = ['chatgpt', 'codex-two', 'claude.sh', 'Claude', 'firefox', 'gone-codex', 'codex-folder', 'codex-link', 'claude-link-bad', 'codex-plain'];
const makeHome = (home) => {
  for (const name of ['bin', 'stores/a', 'stores/b', 'stores/c', 'stores/\ufffd', 'data']) fs.mkdirSync(path.join(home, name), { recursive: true });
  for (const name of ['chatgpt', 'codex-two', 'claude.sh', 'Claude', 'firefox', 'codex-plain']) {
    fs.writeFileSync(path.join(home, 'bin', name), '#!/bin/sh\n', { mode: name === 'codex-plain' ? 0o644 : 0o755 });
  }
  fs.mkdirSync(path.join(home, 'bin', 'codex-folder'));
  fs.symlinkSync('codex-two', path.join(home, 'bin', 'codex-link'));
  fs.symlinkSync('firefox', path.join(home, 'bin', 'claude-link-bad'));
  fs.writeFileSync(path.join(home, 'stores', 'a', 'state_5.sqlite'), 'made-up');
  fs.symlinkSync(path.join(home, 'stores', 'a', 'state_5.sqlite'), path.join(home, 'stores', 'b', 'state_5.sqlite'));
  fs.symlinkSync('c', path.join(home, 'stores', 'link-c'));
};
const labels = ['Work', ' Work ', 'Second Codex', 'Codex', 'OpenCode', '', '   ', 'x'.repeat(80), 'x'.repeat(81), '😀 Emoji', 'A\u0007B', 'Ü--Name!', '\ud83d half', 7, null, 'work'];
const colors = ['#8296b4', '#ABCDEF', '#12345', 'red', '#1234567', 7, null];
const sourceFolders = ['<home>/stores/a', '<home>/stores/b', '<home>/stores/c', '<home>/stores/link-c', '<home>/stores/none', '<home>/stores/../stores/c/', 'relative', '', '/a\u0000b',
  `/${'x'.repeat(4095)}`, `/${'x'.repeat(4096)}`, 7];
const newSource = () => {
  const provider = pick(['codex', 'codex', 'codex', 'claude-desktop-code', 'claude-desktop-code', 'claude-desktop-code', 'opencode', 'antigravity', 'pi', 'mcode', 'other', null]);
  const good = chance(0.8);
  return { provider, label: good ? pick(['Work', 'Second', 'Third one', 'Ü Name']) : pick(labels),
    dataDir: good ? pick(sourceFolders.slice(0, 5)) : pick(sourceFolders), launcher: good ? `<home>/bin/${pick(['chatgpt', 'codex-two', 'Claude', 'codex-link'])}`
      : pick(['', 7, 'codex', ...launcherNames.map((name) => `<home>/bin/${name}`)]), enabled: good ? true : pick([true, false, 'yes']),
    // The default color of a new profile comes from its random ID.
    color: good ? pick(colors.slice(0, 2)) : pick(colors), ...(chance(0.2) ? { showMarker: pick([true, false, 'no']) } : {}),
    ...(chance(0.3) ? { projectsDir: pick(['<home>/data/projects', 'relative', '<home>/data/../data']) } : {}),
    ...(chance(0.2) ? { remoteClaude: pick(['auto', 'bridge', 'native', 'bad']) } : {}), ...(chance(0.05) ? { extra: 1 } : {}), ...(chance(0.05) ? { builtin: true } : {}) };
};
const editSource = (sources) => {
  const { builtin, sourceNumber, sourceCount, ...source } = structuredClone(pick(sources));
  for (const name of list(1 + int(2), () => pick(['label', 'dataDir', 'launcher', 'enabled', 'projectsDir', 'remoteClaude', 'color', 'showMarker', 'provider', 'id']))) {
    if (chance(0.3) && name !== 'id') delete source[name];
    else source[name] = { label: () => pick(labels), dataDir: () => pick(sourceFolders), launcher: () => pick(['', '<home>/bin/chatgpt', '<home>/bin/gone-codex', '<home>/bin/firefox']),
      enabled: () => chance(0.5), projectsDir: () => pick(['<home>/data/projects', 'relative']), remoteClaude: () => pick(['auto', 'native', 'bad']), color: () => pick(colors),
      showMarker: () => chance(0.5), provider: () => pick(['codex', 'claude-desktop-code', 'pi']), id: () => pick(['gone', 'Bad ID', 'codex', '', 7]) }[name]();
  }
  return source;
};
const handEdits = [
  (value) => { value.version = 2; }, (value) => { value.extra = 1; }, (value) => { value.sources = {}; }, (value) => { value.sources.pop(); },
  (value) => { value.sources.shift(); }, (value) => { value.sources.reverse(); }, (value) => { value.sources[int(value.sources.length)].label = pick(['Changed', '', 7, '\ud83d']); },
  // The default color of an added profile comes from its random ID.
  (value) => { delete pick(value.sources.filter((source) => !source.id.includes('NEW'))).color; }, (value) => { delete value.sources[int(value.sources.length)].showMarker; },
  (value) => { value.sources[int(value.sources.length)].color = pick(['#ABCDEF', 'bad']); }, (value) => { value.sources[int(value.sources.length)].id = pick(['new-id', 'BAD', 'codex']); },
  (value) => { value.sources[int(value.sources.length)].dataDir = pick(['<home>/stores/a', 'relative', '<home>/other']); },
  (value) => { value.sources.push({ ...value.sources[0], id: `more-${int(9)}`, dataDir: `/many/${int(99)}` }); },
  (value) => { value.sources = value.sources.filter((source) => !['pi', 'mcode'].includes(source.id)); }, () => {},
  (value) => { value.sources.push(...list(8, (index) => ({ ...value.sources[0], id: `many-${index}`, dataDir: `/many/${index}` }))); },
];
// Lone surrogates in the paths. Two texts with different ones are two stores, except when a folder has the name of both on the disk.
const surrogateSteps = (() => {
  const codex = (label, dataDir) => ({ provider: 'codex', label, dataDir, launcher: '<home>/bin/chatgpt', enabled: true, color: '#8296b4' });
  const claudeApp = (label, dataDir, projectsDir) => ({ ...codex(label, dataDir), provider: 'claude-desktop-code', projectsDir });
  const update = (source) => () => ({ kind: 'update', source });
  const byHand = (change) => (sources) => { change(sources); return { kind: 'write', text: JSON.stringify({ version: 1, sources }) }; };
  return [
    // The first and the last real character of the range of the stand-ins, U+100000 to U+1007FF, and their neighbors.
    [update(codex('One', '/p/\ud83d')), update(codex('Two', '/p/\ud83e')), update(codex('Three', '/p/x/../\ud83d')), update(codex('Four', '/p/\ufffd')),
      update(claudeApp('Five', '/p/\ud83d\u{100000}', '/p/\ud83d/../\u{10003d}/')), update(claudeApp('Six', '/p/\udfff\u{1007ff}\u{100800}\u{fffff}\ud800', '/p/\u{1007ff}/./\udc00\ud800/')),
      update(claudeApp('Seven', '/p/./\ud83d\u{100000}/', '/p')), update(claudeApp('Seven', '/p/\ud83d\ud800', '/p')),
      (sources) => { const { builtin, ...source } = sources.at(-1); return { kind: 'update', source: { ...source, enabled: false, launcher: '/p/\ud83d\u{10003d}/../\u{1007ff}\udfff/codex' } }; }],
    [byHand((sources) => sources.push(...['\ud83d', '\ud83e', '\ufffd', '\ud83d\u{100000}', '\ud83d\ud800'].map((name, index) => ({ ...sources[0], id: `more-${index}`, label: `More ${index}`, dataDir: `/p/${name}` })))),
      update(codex('Next', '/p/\u{10003d}')), byHand((sources) => { sources.at(-1).dataDir = '/p/\ud83e'; })],
    [update(codex('Real', '<home>/stores/\ud83d')), update(codex('Same', '<home>/stores/\ufffd')),
      byHand((sources) => sources.push({ ...sources.at(-1), id: 'same', label: 'Same', dataDir: '<home>/stores/\ud83e' }))],
  ];
})();
const registryCase = async (index, script = null) => {
  const home = path.join(root, `r${index}`), configPath = path.join(home, 'config', 'asb', 'sources.json');
  makeHome(home);
  // The ID of a new profile is random: `NEW0` is the first one of this case.
  const newIds = [];
  const place = (text) => newIds.reduce((result, id, number) => result.replaceAll(`NEW${number}`, id), text.replaceAll('<home>', home));
  const real = (value) => JSON.parse(place(JSON.stringify(value)));
  const made = (text) => {
    for (const [id] of text.matchAll(/(?<=\b(?:codex|claude)-)[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f-]{21}\b/g)) if (!newIds.includes(id)) newIds.push(id);
    return newIds.reduce((result, id, number) => result.replaceAll(id, `NEW${number}`), text.replaceAll(home, '<home>'));
  };
  const personal = !script && chance(0.3);
  if (personal) {
    fs.mkdirSync(path.join(home, '.codex-personal'), { recursive: true });
    fs.mkdirSync(path.join(home, '.local', 'bin'), { recursive: true });
    fs.writeFileSync(path.join(home, '.codex-personal', 'state_5.sqlite'), 'made-up');
    fs.writeFileSync(path.join(home, '.local', 'bin', 'chatgpt-personal'), '', { mode: 0o755 });
  }
  const env = { XDG_CONFIG_HOME: path.join(home, 'config') };
  const registry = new AppSourceRegistry({ homeDir: home, env, platform: 'linux', configPath, discoverPersonal: true });
  let revision;
  const steps = [];
  const run = async (step) => {
    try {
      if (step.kind === 'update') return { ok: await registry.update(real(step.source), step.revision === 'last' ? revision : step.revision) };
      if (step.kind === 'remove') return { ok: await registry.remove(real(step.id), step.revision === 'last' ? revision : step.revision) };
      if (step.kind === 'write') { fs.mkdirSync(path.dirname(configPath), { recursive: true }); fs.writeFileSync(configPath, place(step.text)); fs.utimesSync(configPath, NOW / 1000 + steps.length, NOW / 1000 + steps.length); }
      if (step.kind === 'delete') fs.rmSync(configPath, { force: true });
      return { ok: null };
    } catch (error) { return { error: error.message, status: error.statusCode ?? null }; }
  };
  for (let number = 0; number < (script?.length ?? 6 + int(8)); number += 1) {
    const sources = JSON.parse(made(JSON.stringify(await registry.read())));
    const step = script ? script[number](sources) : pick([
      ...list(5, () => () => ({ kind: 'update', source: newSource() })), ...list(3, () => () => ({ kind: 'update', source: editSource(sources) })),
      () => ({ kind: 'update', source: pick([null, [], 'text', 7, {}]) }), () => ({ kind: 'remove', id: pick([...sources.map((source) => source.id), 'gone']) }),
      () => { const value = { version: 1, sources }; pick(handEdits)(value); return { kind: 'write', text: JSON.stringify(value) }; },
      () => ({ kind: 'write', text: pick(['', '{', 'null', '[]', '{"version":1}', `{"version":1,"sources":[]}${' '.repeat(256 * 1024)}`]) }), () => ({ kind: 'delete' }),
    ])();
    if (!script && ['update', 'remove'].includes(step.kind) && chance(0.2)) step.revision = pick(['last', 'last', 'bad']);
    const reply = await run(step);
    const after = await registry.read();
    revision = appSourcesRevision(after);
    // The settings folder is part of the reply, so the hash of the list is not comparable between two homes: compare that it is the one of the list.
    if (reply.ok) reply.ok = reply.ok === revision;
    const files = Object.fromEntries(fs.existsSync(path.dirname(configPath)) ? fs.readdirSync(path.dirname(configPath)).sort()
      .map((name) => [name, made(fs.readFileSync(path.join(path.dirname(configPath), name), 'utf8'))]) : []);
    const report = await registry.report({ providers: [{ id: 'codex', status: 'ready', message: 'Made up.' }, { id: 'pi', status: 'warning', message: '' }],
      threads: [{ provider: 'codex' }, { sourceId: 'codex', provider: 'pi' }, { sourceId: 'pi', provider: 'pi' }] });
    report.revision = report.revision === revision;
    // A large file is only its size.
    for (const [name, text] of Object.entries(files)) if (text.length > 100_000) files[name] = text.length;
    // The source as a JSON text keeps half an emoji.
    steps.push({ step: 'source' in step ? { ...step, source: JSON.stringify(step.source) } : step, reply: JSON.parse(made(JSON.stringify(reply))), warning: registry.warning, report: made(JSON.stringify(report)), files });
  }
  return { personal, steps };
};

// 3. The session references.

const SELF = '0123456789abcdef', MEMBER = 'fedcba9876543210', OLD = 'aaaaaaaaaaaaaaaa';
const SCOPES = ['a', 'b', 'c'].map((letter) => letter.repeat(32));
const CALLER = { configDir: '/homes/one', runtimeSessionId: uuid(900) };
const kinds = {
  codex: { provider: 'codex', surface: 'app', id: uuid, entry: 'codex-asb-bridge', label: 'Codex' },
  'claude-cli': { provider: 'claude-desktop-code', surface: 'cli', id: uuid, entry: 'cli', label: 'Claude Code CLI' },
  'claude-local': { provider: 'claude-desktop-code', surface: 'app', id: (n) => `local_${uuid(n)}`, entry: 'claude-desktop', label: 'Claude Desktop Code' },
  'claude-remote': { provider: 'claude-desktop-code', surface: 'app', id: (n) => `cse_${n}`, entry: 'cli', label: 'Claude Desktop Code', remoteCache: true },
  opencode: { provider: 'opencode', surface: 'app', id: (n) => `ses_open${n}`, entry: 'opencode-asb-bridge', label: 'OpenCode' },
  agy: { provider: 'antigravity', surface: 'cli', id: uuid, entry: 'agy-asb-bridge', label: 'Antigravity CLI' },
  pi: { provider: 'pi', surface: 'cli', id: uuid, entry: 'pi-asb-bridge', label: 'Pi' },
  mcode: { provider: 'mcode', surface: 'cli', id: (n) => `mvs_${String(n).padStart(32, '0')}`, entry: 'mcode-asb-bridge', label: 'MiniMax Code' },
};
const receiverId = (kind, id) => kind === 'opencode' ? opencode.opencodeBridgeId(id) : kind === 'mcode' ? mcodeBridgeId(id) : id;
const referenceCase = async () => {
  const kindOf = () => pick(Object.keys(kinds));
  const sources = [['codex', 'codex'], ['work', 'codex'], ['claude', 'claude-desktop-code'], ['opencode', 'opencode'], ['agy', 'antigravity'], ['pi', 'pi'], ['mcode', 'mcode']]
    .filter(() => chance(0.95)).map(([id, provider]) => ({ id, provider, label: pick([id, `${id} Label`, '!!']), enabled: chance(0.9) }));
  const tags = new Map(sources.map((source) => [source.id, SCOPES[source.id === 'work' ? 1 : 0]]));
  const machine = { machineId: chance(0.05) ? '' : SELF, machineName: 'desk' };
  const members = [{ machineId: SELF, name: 'desk', online: true, isSelf: true }, { machineId: MEMBER, name: 'laptop', online: chance(0.7), isSelf: false },
    { machineId: OLD, name: 'old', online: true, isSelf: false }].filter(() => chance(0.95));
  const made = [];
  const threads = list(1 + int(6), (index) => {
    const type = kindOf(), kind = kinds[type], n = int(3), externalId = kind.id(n);
    const isRemote = chance(0.25), machineId = isRemote ? pick([MEMBER, MEMBER, OLD]) : SELF;
    const sourceId = pick(sources.filter((source) => source.provider === kind.provider).map((source) => source.id).concat(chance(0.1) ? 'gone' : []).concat(sources.length ? [] : 'gone')) ?? 'gone';
    const scopeTag = isRemote ? SCOPES[2] : SCOPES[sourceId === 'work' ? 1 : 0];
    const row = { id: `row-${index}`, remote: isRemote, ...(isRemote ? { machineId } : {}), provider: kind.provider, providerLabel: kind.label, surface: kind.surface, externalId,
      ...(kind.remoteCache ? { remoteCache: true } : {}), ...(chance(0.8) ? { sourceId } : {}), ...(chance(0.6) ? { sourceName: `${sourceId}-name` } : { sourceLabel: `${sourceId} Name` }) };
    const reference = references.formatReference({ machineId, sourceId, scopeTag, type, appId: externalId });
    if (reference && chance(0.85)) {
      Object.assign(row, { reference, compactReference: references.formatCompactReference(reference) });
      made.push({ reference, type, externalId, compact: row.compactReference });
    } else row.referenceUnavailable = pick(['old-peer', 'unknown-source']);
    if (!isRemote) { const short = references.shortReference(row); if (short) { row.sessionReference = short; made.push({ reference: short, type, externalId }); } }
    return row;
  });
  const cliIds = threads.map((row) => row.provider === 'claude-desktop-code' && !row.remoteCache && !row.remote ? pick([[], [uuid(50)], [uuid(50), uuid(51)]]) : null);
  threads.forEach((row, index) => { if (cliIds[index]) Object.defineProperty(row, targets.CLI_SESSION_IDS, { value: cliIds[index] }); });
  let pid = 100;
  const senders = ['', 'Sender', 'a\u0007b\n', 'x'.repeat(130), `${'x'.repeat(127)}😀`, '\ud83d', 'a\\nb\u0085"\t'];
  const record = (sessionId, entrypoint, extra = {}) => ({ pid: ++pid, procStart: String(pid * 10), sessionId, entrypoint, name: pick(senders), ...(chance(0.95) ? { messagingSocketPath: `/s/${pid}.sock` } : {}), ...extra });
  const recordsOf = () => threads.filter(() => chance(0.8)).flatMap((row) => {
    const [type, kind] = Object.entries(kinds).find(([, kind]) => kind.provider === row.provider && kind.surface === row.surface && Boolean(kind.remoteCache) === Boolean(row.remoteCache));
    const make = () => type === 'claude-local' ? pick([() => record(pick([uuid(50), uuid(51), uuid(52)]), pick(['claude-desktop', 'claude-desktop-3p', 'cli']), { hostSessionId: row.externalId }),
      () => record(uuid(50), 'sdk-cli'), () => record(uuid(50), 'claude-desktop')])()
      : record(receiverId(type, row.externalId), chance(0.9) ? kind.entry : pick(['cli', 'asb-relay', 'codex-asb-bridge']));
    return chance(0.1) ? [make(), make()] : [make()];
  });
  const caller = () => chance(0.95) ? [record(CALLER.runtimeSessionId, chance(0.95) ? pick(['codex-asb-bridge', 'opencode-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge']) : 'cli')] : [];
  const homes = [['/homes/one', '/homes/one/sessions', [...caller(), ...recordsOf(), ...(chance(0.05) ? caller() : [])]],
    ...(chance(0.4) ? [['/homes/two', pick(['/homes/one/sessions', '/homes/two/sessions']), recordsOf()]] : [])];
  if (homes[1]?.[1] === homes[0][1]) homes[1][2] = homes[0][2];
  const all = homes.flatMap(([, , records]) => records);
  const world = { platform: pick(['linux', 'linux', 'linux', 'linux', 'win32', 'win32', 'win32', 'darwin']), claudeRoot: pick(['/homes/one/sessions', '/homes/one/sessions', '/homes/two/sessions', null]),
    targetHomes: pick([['/homes/one'], ['/homes/one', '/homes/two'], ['/homes/one', '/homes/none'], []]),
    claims: all.filter((item) => item.entrypoint === 'codex-asb-bridge' && chance(0.9)).map((item) => [item.sessionId, chance(0.9) ? { pid: item.pid, proc_start: chance(0.5) ? item.procStart : Number(item.procStart) } : { pid: 1, proc_start: '1' }]),
    owned: all.filter((item) => item.entrypoint === 'sdk-cli' && chance(0.8)).map((item) => [item.sessionId, item.pid]) };
  let calls = [];
  const io = { platform: world.platform, pid: 999, now: () => 1000.5,
    registry: async (home) => { calls.push(`registry ${home}`); const found = homes.find(([name]) => name === home); return found ? { root: found[1], records: found[2] } : null; },
    claudeRoot: async (source) => { calls.push(`claudeRoot ${source.id}`); return world.claudeRoot; },
    receiverClaim: async (source, id) => { calls.push(`receiverClaim ${source.id} ${id}`); return world.claims.findLast(([key]) => key === id)?.[1] ?? null; },
    targetHomes: async (type, source) => { calls.push(`targetHomes ${type} ${source?.id}`); return world.targetHomes; },
    ownedWake: (id) => { const found = world.owned.findLast(([key]) => key === id); return found ? { pid: found[1] } : null; },
    holdWake: (id) => { calls.push(`holdWake ${id}`); } };
  const context = { threads, sources, tags, machine, members };
  const result = async (work) => { calls = []; const reply = await work(); return { reply: JSON.stringify(reply), calls }; };
  const asked = [...made.flatMap(({ reference, compact }) => compact ? [reference, compact] : [reference]), 'asb:1/x', 'asb:2/a/b', 'codex/x', '', 'asb:codex/abc',
    references.formatReference({ machineId: 'b'.repeat(16), sourceId: 'codex', scopeTag: SCOPES[0], type: 'codex', appId: uuid(0) }),
    references.formatReference({ machineId: SELF, sourceId: 'codex', scopeTag: SCOPES[0], type: 'codex', appId: uuid(9) }),
    references.formatReference({ machineId: MEMBER, sourceId: 'codex', scopeTag: SCOPES[2], type: 'codex', appId: uuid(9) })];
  const checks = [];
  for (const reference of [...new Set(asked)]) {
    const sourceId = pick([undefined, undefined, 'codex', 'work', 'claude']);
    const [pipeProof, hostCheck, remainingMs] = [chance(0.7), chance(0.8), pick([0, 5000, 10_000, 10_001, 20_000])];
    checks.push({ reference, sourceId: sourceId ?? null, pipeProof, hostCheck, remainingMs,
      resolve: JSON.stringify(targets.resolveSessionReference({ reference, sourceId }, context)),
      local: await result(() => targets.bindLocalTarget({ reference, caller: CALLER, msgId: 'm1', remainingMs, pipeProof, hostCheck }, context, io)),
      member: await result(() => targets.memberTarget({ reference, caller: CALLER }, context, io)),
      // The relay and the engine give only full references here.
      fromMember: reference.startsWith('asb:') ? await result(() => targets.bindMemberTarget({ reference, msgId: 'm1', remainingMs }, context, io)) : null });
  }
  const listed = threads.filter((row) => row.remote).flatMap((row) => chance(0.3) ? [row, row] : [row]).map((row) => ({ machineId: row.machineId, sessionId: row.externalId })).concat({ machineId: MEMBER, sessionId: 'none' });
  const skills = { pipeProof: chance(0.7), hostCheck: chance(0.8), compact: chance(0.5) };
  return { sources, tags: Object.fromEntries(tags), machine, members, threads: threads.map((row, index) => ({ row, cliIds: cliIds[index] })),
    // The name as a JSON text keeps half an emoji.
    homes: homes.map(([home, folder, records]) => [home, folder, records.map((item) => ({ ...item, name: JSON.stringify(item.name) }))]), world, checks, listed, skills,
    list: await result(() => targets.referencesForList({ caller: CALLER, ...skills }, context, io, listed)) };
};

// 4. The loader with made-up stores of all apps.

const iso = (offset) => new Date(NOW + offset).toISOString();
const lines = (records) => records.map((record) => `${JSON.stringify(record)}\n`).join('');
const quoted = (value) => value === null ? 'null' : typeof value === 'number' ? String(value) : `'${String(value).replaceAll("'", "''")}'`;
const insert = (table, row) => `insert into ${table} (${Object.keys(row).join(', ')}) values (${Object.values(row).map(quoted).join(', ')});`;
const ago = () => -pick([1000, 30_000, 60_000, HOUR, 5 * HOUR, WINDOW - 1, WINDOW + 1, 7 * HOUR]);
const codexSchema = `create table threads (id text primary key, rollout_path text, cwd text, title text, source text, created_at_ms integer, updated_at_ms integer, archived integer,
  model text, reasoning_effort text, thread_source text, agent_nickname text);`;
const codexStore = (folder, first) => {
  const files = [], sql = [codexSchema];
  for (const n of list(1 + int(4), (index) => first + index)) {
    const rollout = `${folder}/sessions/rollout-${n}.jsonl`, at = ago();
    const event = (offset, payload) => ({ timestamp: iso(offset), type: 'event_msg', payload });
    files.push([rollout, lines([event(at - 5000, { type: 'user_message', message: 'Made up' }), event(at - 4000, { type: 'task_started' }),
      ...pick([[], [event(at, { type: 'task_complete' })], [event(at, { type: 'turn_aborted' })], [event(at, { type: 'agent_message', message: 'x', phase: 'final_answer' })],
        [event(at, { type: 'function_call', name: 'request_user_input', call_id: 'c1', arguments: JSON.stringify({ questions: [{ id: 'one', question: 'Q?' }] }) })]])]), at]);
    sql.push(insert('threads', { id: uuid(n), rollout_path: rollout, cwd: '/work/app', title: pick(['', `Codex ${n}`]), source: pick(['vscode', 'cli', '{"subagent":{"thread_spawn":{"parent_thread_id":"' + uuid(first) + '","depth":1}}}']),
      created_at_ms: NOW + at - HOUR, updated_at_ms: NOW + at, archived: int(5) ? 0 : 1, model: 'model-x', reasoning_effort: 'high', thread_source: null, agent_nickname: null }));
  }
  return { files, databases: [[`${folder}/state_5.sqlite`, sql.join('\n')]] };
};
const claudeStore = (app, projects, first) => {
  const files = [];
  for (const n of list(1 + int(4), (index) => first + index)) {
    const at = ago(), isDesktop = chance(0.6), session = uuid(500 + n);
    const record = (offset, type, extra) => ({ type, timestamp: iso(offset), sessionId: session, cwd: '/work/claude', entrypoint: isDesktop ? 'claude-desktop' : 'cli', ...extra });
    files.push([`${projects}/-work-claude/${session}.jsonl`, lines([record(at - 5000, 'user', { message: { role: 'user', content: 'Made up' } }),
      ...pick([[], [record(at, 'assistant', { message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'text', text: 'Done.' }] } })],
        [record(at, 'assistant', { message: { role: 'assistant', content: [{ type: 'tool_use', id: 'q', name: 'AskUserQuestion', input: { questions: [{ question: 'Q?' }] } }] } })],
        [record(at, 'result', { is_error: true, terminal_reason: 'failed' })]])]), at]);
    if (isDesktop) files.push([`${app}/claude-code-sessions/a/b/local_${uuid(n)}.json`, JSON.stringify({ sessionId: `local_${uuid(n)}`, cliSessionId: session, title: `Claude ${n}`, cwd: '/work/claude',
      model: 'claude-x', createdAt: NOW + at - HOUR, lastActivityAt: NOW + at, isArchived: chance(0.2), permissionMode: 'acceptEdits' }), at]);
  }
  return { files, databases: [] };
};
const openCodeStore = (folder) => {
  const sql = [`create table session_v2 (id text, project_id text, parent_id text, slug text, directory text, title text, time_created integer, time_updated integer, time_archived integer,
    time_suspended integer, time_idle integer, time_viewed integer, idle_outcome text);`,
  'create table session_message (id text, session_id text, type text, seq integer, time_created integer, time_updated integer, data text);'];
  for (const n of list(1 + int(4), (index) => index)) {
    const at = NOW + ago();
    sql.push(insert('session_v2', { id: `ses_open${n}`, parent_id: n && chance(0.3) ? 'ses_open0' : null, slug: 'quiet-moth', directory: '/work/open', title: pick(['', 'Open task']), time_created: at - HOUR,
      time_updated: at, time_archived: chance(0.2) ? at : null, time_suspended: pick([null, at - 5000]), time_idle: pick([null, at]),
      idle_outcome: pick([null, 'succeeded', 'failed', 'interrupted']), time_viewed: pick([null, at + 1, at - 1]) }));
  }
  return { files: [], databases: [[`${folder}/opencode.db`, sql.join('\n')]] };
};
const agyStore = (folder) => ({ databases: [], files: list(1 + int(3), (n) => {
  const at = ago();
  return [`${folder}/${uuid(700 + n)}.json`, JSON.stringify({ conversationId: uuid(700 + n), workspace: '/work/agy', state: pick(['working', 'done', 'failed', 'waiting']), stateAtMs: NOW + at, createdAtMs: NOW + at - HOUR,
    ...(n && chance(0.4) ? { parentConversationId: uuid(700), agentName: 'Helper' } : {}) }), at];
}) });
const piStore = (folder) => ({ databases: [], files: list(1 + int(3), (n) => {
  const at = ago(), id = uuid(800 + n);
  const message = (offset, value) => ({ type: 'message', id: `a${offset}`, parentId: null, timestamp: iso(offset), message: value });
  return [`${folder}/--work-pi--/2026_${id}.jsonl`, lines([{ type: 'session', version: 3, id, timestamp: iso(at - HOUR), cwd: '/work/pi' }, message(at - 1000, { role: 'user', content: [{ type: 'text', text: 'Made up' }] }),
    ...pick([[], [message(at, { role: 'assistant', content: [{ type: 'text', text: 'Done.' }], provider: 'p', model: 'm', stopReason: pick(['stop', 'error', 'aborted']) })]])]), at];
}) });
const mcodeStore = (folder) => {
  const sql = [`create table local_runtime_sessions (session_id text primary key, workspace_dir text, title text, status text, archived integer, visibility text, session_kind text, session_type text,
    parent_session_id text, created_at_ms integer, updated_at_ms integer, extra_data_json text, history_relative_dir text, columnar_version integer, record_json text);`,
  'create table local_runtime_session_locks (session_id text primary key, owner_id text, owner_kind text, acquired_at_ms integer, expires_at_ms integer);',
  'create table questionnaire_requests (request_id text primary key, session_id text, status text, created_at integer, request_json text);'];
  for (const n of list(1 + int(3), (index) => index)) {
    const at = NOW + ago();
    sql.push(insert('local_runtime_sessions', { session_id: `mvs_${String(n).padStart(32, '0')}`, workspace_dir: '/work/mcode', title: `Mcode ${n}`, status: pick(['idle', 'running', 'failed', 'completed']), archived: 0,
      visibility: 'visible', session_kind: 'conversation', session_type: 'main', parent_session_id: null, created_at_ms: at - HOUR, updated_at_ms: at, extra_data_json: '{}', history_relative_dir: `x/${n}` }));
  }
  return { files: [], databases: [[`${folder}/v2/sqlite/runtime-state.sqlite`, sql.join('\n')]] };
};
const loaderCase = async (index) => {
  const home = path.join(root, `l${index}`);
  const make = (id, provider, folder, extra = {}) => ({ id, provider, label: `${id} Label`, enabled: chance(0.93), builtin: true, launcher: '', dataDir: `<home>/${folder}`, ...extra });
  const added = (extra = {}) => ({ builtin: false, launcher: chance(0.9) ? '/usr/bin/codex' : '', ...extra });
  const sources = [make('codex', 'codex', 'codex'), make('claude-desktop-code', 'claude-desktop-code', 'app', { projectsDir: '<home>/profile/projects' }), make('opencode', 'opencode', 'opencode'),
    make('antigravity', 'antigravity', 'agy'), make('pi', 'pi', 'pi'), make('mcode', 'mcode', 'mcode'), make('codex-two', 'codex', 'codex-two', added()),
    make('claude-two', 'claude-desktop-code', 'app-two', added({ projectsDir: pick(['<home>/profile/projects', '<home>/profile-two/projects']) }))];
  // The same session store makes the same IDs, so the added sources need their scope.
  const all = [codexStore('<home>/codex', 1), claudeStore('<home>/app', '<home>/profile/projects', 1), openCodeStore('<home>/opencode'), agyStore('<home>/agy'), piStore('<home>/pi'),
    mcodeStore('<home>/mcode'), codexStore('<home>/codex-two', 2), claudeStore('<home>/app-two', '<home>/profile-two/projects', 2)].filter(() => chance(0.9));
  const files = all.flatMap((store) => store.files), databases = all.flatMap((store) => store.databases);
  // A folder that a file replaces is an error of that source.
  if (chance(0.2)) files.push([`<home>/${pick(['codex', 'opencode', 'agy', 'pi', 'mcode'])}-file`, 'text', -1000]);
  if (chance(0.1)) sources[2 + int(4)].dataDir = files.find(([name]) => name.endsWith('-file'))?.[0] ?? '<home>/nowhere';
  const real = (text) => text.replaceAll('<home>', home);
  fs.mkdirSync(home, { recursive: true });
  process.env.HOME = home;
  for (const [name, sql] of databases) {
    fs.mkdirSync(path.dirname(real(name)), { recursive: true });
    const database = new DatabaseSync(real(name));
    database.exec(real(sql));
    database.close();
  }
  for (const [name, text, offset] of files) {
    fs.mkdirSync(path.dirname(real(name)), { recursive: true });
    fs.writeFileSync(real(name), real(text), { mode: 0o600 });
    fs.utimesSync(real(name), (NOW + offset) / 1000, (NOW + offset) / 1000);
  }
  const waits = { codex: chance(0.5) ? [[uuid(1), NOW - 500]] : [], agy: chance(0.5) ? [[uuid(700), NOW - 700]] : [] };
  const waitMap = (pairs) => new Map(pairs.map(([id, createdAtMs]) => [id, { createdAtMs }]));
  const rune = pick([null, 'opencode']), programs = chance(0.5);
  const rows = new Map(), starts = new Map(), loaderCache = new Map();
  const scan = async (offset) => {
    const result = await board.loadSwitchboardDashboard({ nowMs: NOW + offset, sources: JSON.parse(real(JSON.stringify(sources))), machine: { machineId: SELF, machineName: 'desk' }, workingStarts: starts, rowCache: rows,
      loaderCache, codexWaits: () => waitMap(waits.codex), agyWaits: () => waitMap(waits.agy), findPrograms: async () => programs ? { kitty: 'k', opencode: 'o' } : null, findRune: async () => rune,
      platform: 'linux', env: {}, homeDir: home, procDir: path.join(home, 'no-proc'), exec: async () => { throw new Error('no kitty'); } });
    const text = (value) => JSON.stringify(value).replaceAll(home, '<home>');
    return { offset, board: text(result), hidden: result.threads.map((row) => text(hiddenOf(row))), nextCheck: Number.isFinite(result.nextStatusCheckAtMs) ? result.nextStatusCheckAtMs : null, keys: keysOf(result) };
  };
  const scans = [];
  for (const offset of [0, 1000, 2 * HOUR]) scans.push(await scan(offset));
  await board.loadSwitchboardDashboard({ sources: [], findPrograms: async () => null });
  process.env.HOME = root;
  return { sources, files, databases, waits, rune, programs, scans };
};

// 5. Scans of two Claude profiles that trust the watchers, with the source check after each scan.

const trustedCase = () => {
  const make = (id, app, projects) => ({ id, provider: 'claude-desktop-code', label: id, enabled: true, builtin: true, launcher: '', dataDir: `<home>/${app}`, projectsDir: `<home>/${projects}` });
  const other = pick(['two/projects', 'two/projects', 'one/projects']);
  const sources = [make('one', 'app-one', 'one/projects'), make('two', 'app-two', other)];
  const files = [...claudeStore('<home>/app-one', '<home>/one/projects', 1).files, ...claudeStore('<home>/app-two', `<home>/${other}`, 21).files];
  const transcripts = files.map(([name]) => name).filter((name) => name.endsWith('.jsonl'));
  let offset = 0;
  const steps = list(4 + int(5), () => {
    offset += pick([1000, 3000, 30_000]);
    const record = (session, type, extra) => ({ type, timestamp: iso(offset), sessionId: session, cwd: '/work/claude', entrypoint: 'cli', ...extra });
    const lineOf = (file) => record(path.basename(file, '.jsonl'), ...pick([...list(3, () => ['user', { message: { role: 'user', content: 'More' } }]),
      ['assistant', { message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'text', text: 'Done.' }] } }]]));
    const changes = list(pick([0, 0, 1, 1, 2]), () => {
      const isNew = chance(0.15);
      const file = isNew ? pick(transcripts).replace(/[^/]+$/, `${uuid(900 + transcripts.length)}.jsonl`) : pick(transcripts);
      if (isNew) transcripts.push(file);
      return { file, text: lines([lineOf(file)]), index: isNew, isReported: isNew || chance(0.85) };
    });
    // The engine gives what the source check found to the next scan.
    return { offset, changes, usesHints: chance(0.4) };
  });
  return { sources, files, steps };
};
// Every read in a folder with this name takes longer: one profile is then slower than the other.
let slowProfile = null;
for (const name of ['stat', 'lstat', 'open', 'readFile', 'readdir', 'realpath']) {
  const original = fs.promises[name];
  fs.promises[name] = async (target, ...args) => {
    if (slowProfile?.test(String(target))) await new Promise((resolve) => setTimeout(resolve, 2));
    return original.call(fs.promises, target, ...args);
  };
}
let trustedRuns = 0;
const runTrusted = async ({ sources, files, steps }) => {
  const home = path.join(root, `t${trustedRuns += 1}`);
  const real = (text) => text.replaceAll('<home>', home), made = (text) => text.replaceAll(home, '<home>');
  process.env.HOME = home;
  const put = (name, text, offset) => {
    fs.mkdirSync(path.dirname(real(name)), { recursive: true });
    fs.appendFileSync(real(name), text, { mode: 0o600 });
    fs.utimesSync(real(name), (NOW + offset) / 1000, (NOW + offset) / 1000);
  };
  for (const [name, text, offset] of files) put(name, text, offset);
  const folders = ['app-one', 'app-two', 'one/projects', 'two/projects', 'one/sessions', 'two/sessions'].map((name) => path.join(home, name));
  const rowCache = new Map(), workingStarts = new Map(), loaderCache = new Map();
  let hints = [];
  const scans = [];
  for (const { offset, changes, usesHints } of [{ offset: 0, changes: [] }, ...steps]) {
    for (const { file, text } of changes) put(file, text, offset);
    const reported = new Map(changes.filter((change) => change.isReported).map(({ file, index }) => [real(file), index]));
    if (usesHints) for (const { filePath, index } of hints) reported.set(filePath, reported.get(filePath) || index);
    for (const [filePath, index] of reported) { claude.invalidateClaudeData({ filePath, index }); invalidateClaudeRemoteData({ filePath, index }); }
    const canReuse = reuseCheck({ platform: 'linux', changed: [...reported.keys()], directories: folders, recursive: folders });
    const unchanged = (folder, ignore = () => false) => canReuse(folder) && ![...reported].some(([file, index]) => (file === folder || file.startsWith(`${folder}/`)) && !ignore(file, index));
    const result = await board.loadSwitchboardDashboard({ nowMs: NOW + offset, sources: JSON.parse(real(JSON.stringify(sources))), machine: { machineId: SELF, machineName: 'desk' },
      workingStarts, rowCache, loaderCache, sourceScans: offset ? { claude: { canReuse, unchanged } } : {}, findPrograms: async () => null, findRune: async () => null, platform: 'linux', env: {}, homeDir: home });
    hints = await result.checkSourceStatus();
    scans.push({ board: made(JSON.stringify(result)), hidden: result.threads.map((row) => made(JSON.stringify(hiddenOf(row)))),
      nextCheck: Number.isFinite(result.nextStatusCheckAtMs) ? result.nextStatusCheckAtMs : null, keys: keysOf(result),
      hints: hints.map(({ source, filePath, index }) => `${source} ${made(filePath)} ${index}`).sort() });
  }
  await board.loadSwitchboardDashboard({ sources: [], findPrograms: async () => null });
  process.env.HOME = root;
  return scans;
};

// 6. The watched folders. The wrapper of `sourceWatchPaths` is a closure of the server, so this is a copy of it.

const eventNames = ['', 'state_5.sqlite', 'state_12.sqlite-wal', 'state_5.sqlite-shm', 'state_.sqlite', 'state_x.sqlite', 'session_index.jsonl', '.codex-global-state.json', 'sessions', 'auth.json',
  'config.toml', '2026/10/07/rollout-a.jsonl', 'rollout-a.jsonl.zst', 'rollout-\n.jsonl', 'rollout-.jsonl', 'x.jsonl', '2026/10', 'a.b', '.hidden', 'x.sqlite', 'x.sqlite-wal', 'x.sqlite-shm', 'local_a.json',
  'a/b/local_.json', 'local_a.json.tmp', 'main.log', 'main1.log', 'index', 'a1b2c3d4e5f60718_0', 'a1b2c3d4e5f60718_1', 'the-real-index', '123.json', '0.json', '0123.json', '123.json.tmp', '123.key', 'tmp',
  'opencode.db', 'opencode.db-wal', 'opencode.db-shm', 'opencode-dev.db', `${uuid(1)}.json`, `${uuid(1)}.title`, `${uuid(1)}.JSON`, `${uuid(1)}.tmp`, `${uuid(1).toUpperCase()}.json`, `${'-'.repeat(36)}.json`, 'notes.json',
  'a.json', `${'a'.repeat(128)}.json`, `${'a'.repeat(129)}.json`, 'a b.json', 'runtime-state.sqlite', 'runtime-state.sqlite-wal', 'runtime-state.sqlite-journal', 'sources.json', 'sources.json.bad', 'é.jsonl', 'dir.', '..', 'a/'];
const watchCase = () => {
  const own = { codex: 'codexDir', opencode: 'openCodeDir', antigravity: 'agyDir', pi: 'piDir', mcode: 'mcodeDir' };
  const providers = ['codex', 'claude-desktop-code', 'opencode', 'antigravity', 'pi', 'mcode'];
  const sources = list(1 + int(6), (index) => ({ id: `s${index}`, provider: pick(providers), dataDir: pick(['/data/one', '/data/two/', 'relative', '/']), enabled: chance(0.9), ...(chance(0.5) ? { projectsDir: '/p/projects' } : {}) }));
  const configPath = pick(['/config/asb/sources.json', '']);
  const specs = [...(configPath ? [{ path: path.dirname(configPath), optional: true, acceptEvent: (filename) => !filename || filename === path.basename(configPath) }] : []),
    ...sources.filter((source) => source.enabled).flatMap((source) => board.switchboardWatchPaths(own[source.provider] ? { [own[source.provider]]: source.dataDir } : { appDir: source.dataDir, projectsDir: source.projectsDir })
      .filter((spec) => spec.source === (own[source.provider] ? source.provider : 'claude')))];
  return { sources, configPath, specs: specs.map((spec) => ({ path: spec.path.replaceAll(root, '<home>'), source: spec.source ?? null, recursive: spec.recursive === true, optional: spec.optional === true,
    accepts: eventNames.map((name) => ['change', 'rename'].map((event) => spec.acceptEvent(name, event) ? 1 : 0).join('')).join(' ') })) };
};

const cases = { transcript, boards: list(count, boardCase), eventNames, watches: list(Math.max(6, Math.ceil(count / 4)), watchCase), registries: [], references: [], loads: [] };
for (let index = 0; index < count; index += 1) cases.references.push(await referenceCase());
for (let index = 0; index < Math.ceil(count / 2); index += 1) cases.registries.push(await registryCase(index));
for (let index = 0; index < Math.ceil(count / 4); index += 1) cases.loads.push(await loaderCase(index));
// After all other cases, which so stay the same.
hasOddTimes = true;
cases.boards.push(...list(Math.ceil(count / 4), boardCase));
hasOddTimes = false;
cases.trusted = [];
while (cases.trusted.length < Math.ceil(count / 4)) {
  const made = trustedCase();
  const runs = [];
  for (const slow of [null, null, /\/(?:app-)?one(?:\/|$)/, /\/(?:app-)?two(?:\/|$)/]) {
    slowProfile = slow;
    runs.push(await runTrusted(made));
  }
  slowProfile = null;
  // A kept load also knows the files that the other profile looked at before its end, so some hints depend on the speed of the reads. With a lost
  // change, the rows can depend on it too: the change shows only when the profile has another reason to read. Such a case has no expected value.
  const [first, ...others] = runs.map((scans) => scans.map(({ hints, keys, ...scan }) => JSON.stringify(scan)).join());
  if (others.some((other) => other !== first)) continue;
  const scans = runs[0].map((scan, index) => ({ ...scan, hints: runs.every((run) => String(run[index].hints) === String(scan.hints)) ? scan.hints : null }));
  cases.trusted.push({ ...made, scans });
}
for (const script of surrogateSteps) cases.registries.push(await registryCase(cases.registries.length, script));
process.stdout.write(`${JSON.stringify(cases)}\n`);
