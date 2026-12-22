import test from 'node:test';
import assert from 'node:assert/strict';
import { chmod, mkdir, mkdtemp, readdir, rm, symlink, utimes, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { AGY_NO_FORM, agyRecordsDir, agyScreenInterrupted, agyThread, agyWindowsProcess, agyWorkingChildCounts, answerAgyInKitty, approveAgyInKitty, loadAntigravityDashboard, matchAgyApprovalScreen, watchAgyApproval, windowsProcessStart } from '../src/antigravity-data.mjs';
import { AppSourceRegistry, defaultAppSources } from '../src/app-sources.mjs';
import { buildSwitchboardDashboard, isSwitchboardRoot, loadSwitchboardDashboard, PendingTracker, switchboardWatchPaths } from '../src/switchboard.mjs';

const now = Date.parse('2026-11-22T12:00:00Z');
const minute = 60_000;
const day = 24 * 60 * minute;
const id = (n) => `${String(n).padStart(8, '0')}-a221-41ba-96c9-1c571ac0565b`;
const LIVE = { 400: '4377321' };
const startOf = async (pid) => LIVE[pid] ?? null;

async function fixture(t) {
  const homeDir = await mkdtemp(path.join(os.tmpdir(), 'asb-agy-data-'));
  t.after(() => rm(homeDir, { recursive: true, force: true }));
  const dataDir = path.join(homeDir, 'state', 'asb', 'agy');
  await mkdir(dataDir, { recursive: true });
  const put = async (n, fields = {}) => {
    const record = { conversationId: id(n), workspace: path.join(homeDir, 'ws'), state: 'working', stateAtMs: now - minute, createdAtMs: now - 5 * minute,
      agyPid: 400, agyStartTicks: '4377321', kittyWindowId: '1', ...fields };
    for (const key of Object.keys(record)) if (record[key] === undefined) delete record[key];
    await writeFile(path.join(dataDir, `${id(n)}.json`), JSON.stringify(record), { mode: 0o600 });
  };
  const load = (options = {}) => loadAntigravityDashboard({ dataDir, nowMs: now, homeDir, startOf, ...options });
  const rows = async (options) => buildSwitchboardDashboard((await load(options)).threads, [], options?.nowMs ?? now).threads;
  return { homeDir, dataDir, put, load, rows };
}

test('Windows stores agy records in LOCALAPPDATA, as the engine source does', () => {
  const env = { LOCALAPPDATA: 'D:\\Local', XDG_STATE_HOME: '/ignored' };
  const homeDir = 'C:\\Users\\test';
  const dir = 'D:\\Local\\asb\\state\\agy';
  assert.equal(agyRecordsDir(env, homeDir, 'win32'), dir);
  assert.equal(defaultAppSources({ env, homeDir, platform: 'win32' }).find(({ id }) => id === 'antigravity').dataDir, dir);
});

test('Windows agy process lookup validates the PID and the one CIM reply', async () => {
  let calls = 0;
  const run = async (exe, args, options) => {
    calls++;
    assert.equal(exe, 'powershell.exe');
    assert.deepEqual(args.slice(0, 3), ['-NoProfile', '-NonInteractive', '-EncodedCommand']);
    assert.deepEqual(options, { windowsHide: true, timeout: 2000, maxBuffer: 4096 });
    const script = Buffer.from(args[3], 'base64').toString('utf16le');
    assert.match(script, /^\$ProgressPreference='SilentlyContinue';\$p = 500\n/);
    assert.match(script, /Get-CimInstance Win32_Process -Filter "ProcessId=\$p"/);
    assert.match(script, /\$i -lt 4/);
    assert.match(script, /-ieq 'agy\.exe'/);
    assert.match(script, /CreationDate\.ToFileTimeUtc\(\)/);
    return { stdout: '400 134085888000000001\r\n', stderr: 'progress' };
  };
  assert.deepEqual(await agyWindowsProcess(500, run), { agyPid: 400, agyStartTicks: '134085888000000001' });
  for (const pid of [1, -5, 5.1, '500; bad caller text', Infinity]) assert.equal(await agyWindowsProcess(pid, run), null);
  assert.equal(calls, 1);
  for (const stdout of ['', 'garbage', '400 1340\nextra', '1 1340', ' 400 1340']) {
    assert.equal(await agyWindowsProcess(500, async () => ({ stdout })), null);
  }
  assert.equal(await agyWindowsProcess(500, async () => { throw new Error('timeout'); }), null);
});

test('Windows start time checks liveness on each call and shares the 60 s cache and pending query', async () => {
  const pid = 601;
  const at = 1000;
  let calls = 0;
  let live = false;
  let finish;
  const kill = (value, signal) => {
    assert.equal(value, pid);
    assert.equal(signal, 0);
    if (!live) throw new Error('process ended');
  };
  const run = async (exe, args, options) => {
    calls++;
    assert.equal(exe, 'powershell.exe');
    assert.deepEqual(args.slice(0, 3), ['-NoProfile', '-NonInteractive', '-EncodedCommand']);
    assert.deepEqual(options, { windowsHide: true, timeout: 2000, maxBuffer: 4096 });
    assert.match(Buffer.from(args[3], 'base64').toString('utf16le'), /Get-CimInstance Win32_Process -Filter "ProcessId=601"/);
    return new Promise((resolve) => { finish = resolve; });
  };
  const start = (nowMs) => windowsProcessStart(pid, { kill, run, nowMs });
  assert.equal(await start(at), null);
  assert.equal(calls, 0);
  live = true;
  const first = start(at);
  const second = start(at);
  assert.equal(calls, 1);
  finish({ stdout: '134085888000000001\r\n' });
  assert.deepEqual(await Promise.all([first, second]), ['134085888000000001', '134085888000000001']);
  assert.equal(await start(at + 59_999), '134085888000000001');
  assert.equal(calls, 1);
  const next = start(at + 60_000);
  assert.equal(calls, 2);
  finish({ stdout: '134085888000000002\r\n' });
  assert.equal(await next, '134085888000000002');
  const failed = start(at + 120_000);
  assert.equal(calls, 3);
  finish({ stdout: '' });
  assert.equal(await failed, null);
  const again = start(at + 120_001);
  assert.equal(calls, 4);
  finish({ stdout: '134085888000000002\r\n' });
  assert.equal(await again, '134085888000000002');
  live = false;
  assert.equal(await start(at + 120_002), null);
  assert.equal(calls, 4);
});

test('Windows rows without a PID show hook state until quiet and are removed after seven days', async (t) => {
  const { dataDir, put, load } = await fixture(t);
  await put(1, { agyPid: undefined, agyStartTicks: undefined });
  await writeFile(path.join(dataDir, `${id(1)}.title`), 'Windows title', { mode: 0o644 });
  const windows = { platform: 'win32', startOf: async () => assert.fail('no PID to check') };
  if (process.getuid) t.mock.method(process, 'getuid', () => { throw new Error('Windows has no getuid'); });
  const [working] = (await load(windows)).threads;
  assert.equal(working.title, 'Windows title');
  assert.equal(working.lifecycleRunning, true);
  assert.equal(working.agyStatus, undefined);
  assert.equal((await load({ ...windows, nowMs: now + 11 * minute })).threads[0].agyStatus.state, 'unknown');
  assert.deepEqual((await load({ ...windows, nowMs: now + 7 * day })).threads, []);
  assert.deepEqual(await readdir(dataDir), []);
});

test('each live state gives its row status', async (t) => {
  const { homeDir, put, rows } = await fixture(t);
  await put(1, { state: 'idle' });
  await put(2, { state: 'working' });
  await put(3, { state: 'question' });
  await put(4, { state: 'done' });
  await put(5, { state: 'failed' });
  const byId = new Map((await rows()).map((row) => [row.externalId, row]));
  const row = byId.get(id(2));
  assert.deepEqual([row.id, row.provider, row.providerLabel, row.surface, row.title, row.cwd, row.canOpen, row.appDeepLink],
    [`agy:${id(2)}`, 'antigravity', 'Antigravity CLI', 'cli', 'ws · 00000002', path.join(homeDir, 'ws'), false, '']);
  assert.deepEqual([byId.get(id(1)).state, byId.get(id(1)).reason], ['idle', 'The CLI session has no task yet.']);
  assert.equal(row.state, 'working');
  const question = byId.get(id(3));
  assert.deepEqual([question.state, question.questionPending, Boolean(question.actionRequired)], ['waiting', true, false]);
  const done = byId.get(id(4));
  assert.deepEqual([done.state, done.lastOutcome, done.completionAtMs], ['idle', '', now - minute]);
  const failed = byId.get(id(5));
  assert.deepEqual([failed.state, failed.lastOutcome, failed.failedAtMs, failed.completionAtMs], ['idle', 'failed', now - minute, 0]);
});

test('an agy subagent counts on its parent without changing the parent state or getting a card', async (t) => {
  const { put, load, rows } = await fixture(t);
  await put(1, { state: 'idle' });
  await put(2, { parentConversationId: id(1), agentName: 'research' });
  await put(3, { parentConversationId: id(4) });
  const [, child, orphan] = (await load()).threads;
  assert.deepEqual([child.isSubagent, child.parentThreadId, child.agentNickname, child.title],
    [true, `agy:${id(1)}`, 'research', 'research']);
  assert.deepEqual([orphan.isSubagent, orphan.parentThreadId, orphan.agentNickname, orphan.title],
    [true, `agy:${id(4)}`, '', 'ws · 00000003']);
  assert.equal(isSwitchboardRoot(child), false);
  assert.equal(isSwitchboardRoot(orphan), false);
  for (const state of ['working', 'failed']) {
    await put(2, { parentConversationId: id(1), agentName: 'research', state });
    assert.deepEqual((await rows()).map((row) => [row.externalId, row.subagentCount, row.state, row.lastOutcome]),
      [[id(1), 1, 'idle', '']], state);
  }
});

test('a root counts its working subagents in backgroundAgents', async (t) => {
  const { put, load, rows } = await fixture(t);
  await put(1, { state: 'idle' });
  await put(2, { state: 'idle' });
  const count = async (n) => (await load()).threads.find((thread) => thread.externalId === id(n))?.backgroundAgents;
  assert.equal(await count(1), undefined, 'no child');
  assert.equal('backgroundAgents' in (await rows()).find((row) => row.externalId === id(1)), false, 'absent at 0');
  await put(10, { state: 'working', parentConversationId: id(1) });
  assert.equal(await count(1), 1);
  await put(11, { state: 'question', parentConversationId: id(1) });
  assert.equal(await count(1), 2);
  assert.equal(await count(2), undefined, 'a child of another root does not count');
  await put(11, { state: 'done', parentConversationId: id(1) });
  assert.equal(await count(1), 1, 'a done child does not count');
  await put(11, { state: 'working', agyPid: 401, parentConversationId: id(1) });
  assert.equal(await count(1), 1, 'a child that is not live does not count');
  await put(12, { state: 'working', parentConversationId: id(1) });
  assert.equal(await count(1), 2);
  // An interrupted child has an idle status; a child that ended during a question has an unknown status. Neither counts.
  const child = (n, state, options) => agyThread({ conversationId: id(n), workspace: '/w', state, stateAtMs: now,
    createdAtMs: now - minute, parentConversationId: id(1) }, { live: true, nowMs: now, ...options });
  const counts = agyWorkingChildCounts([child(12, 'working', { interrupted: true }), child(13, 'working', { live: false }),
    child(14, 'question', {})]);
  assert.deepEqual([child(12, 'working', { interrupted: true }).agyStatus.state, [...counts]],
    ['idle', [[`agy:${id(1)}`, 1]]]);
  const board = await rows();
  assert.deepEqual([board.find((row) => row.externalId === id(1)).backgroundAgents,
    'backgroundAgents' in board.find((row) => row.externalId === id(2))], [2, false]);
  // A row that is not a card gets no count.
  assert.equal('backgroundAgents' in (await load()).threads.find((thread) => thread.externalId === id(10)), false);
});

test('a record whose agy ended, or whose PID was reused, is not live', async (t) => {
  const { put, rows, load } = await fixture(t);
  await put(1, { state: 'working', agyPid: 401, agyStartTicks: '1' });
  await put(2, { state: 'question', agyStartTicks: '999' });
  await put(3, { state: 'idle', agyPid: undefined, agyStartTicks: undefined });
  await put(4, { state: 'done', agyPid: 401, agyStartTicks: '1' });
  await put(5, { state: 'failed', agyPid: 401, agyStartTicks: '1' });
  const byId = new Map((await rows()).map((row) => [row.externalId, row]));
  for (const n of [1, 2]) {
    assert.deepEqual([byId.get(id(n)).state, byId.get(id(n)).reason, byId.get(id(n)).processEnded, byId.get(id(n)).failedAtMs],
      ['unknown', 'The agy process ended during a task.', undefined, 0]);
  }
  for (const n of [3, 4, 5]) assert.deepEqual([byId.get(id(n)).state, byId.get(id(n)).reason], ['idle', 'The agy process ended.']);
  assert.deepEqual([byId.get(id(4)).completionAtMs, byId.get(id(5)).lastOutcome], [now - minute, 'failed']);
  // A quit during a turn (Esc then /exit gives no event) is not a failure for the tracker.
  for (const state of ['working', 'question']) {
    await put(6, { state, agyPid: 400, agyStartTicks: '4377321' });
    const tracker = new PendingTracker(false);
    const scan = async () => tracker.observe(buildSwitchboardDashboard((await load()).threads, [], now));
    assert.notEqual((await scan()).threads.find((row) => row.externalId === id(6)).state, 'unknown');
    await put(6, { state, agyPid: 401, agyStartTicks: '1' });
    const ended = (await scan()).threads.find((row) => row.externalId === id(6));
    assert.deepEqual([ended.state, ended.processEnded, ended.failedAtMs, ended.lastOutcome, Boolean(ended.failedAttention), tracker.records[ended.id]?.pendingKind || ''],
      ['unknown', undefined, 0, '', false, ''], state);
  }
});

test('an agy turn with no newer signal becomes Unknown after ten minutes', async (t) => {
  const { homeDir, put, rows, load } = await fixture(t);
  const transcript = path.join(homeDir, '.gemini', 'antigravity-cli', 'brain', id(2), 'transcript.jsonl');
  await mkdir(path.dirname(transcript), { recursive: true });
  await writeFile(transcript, '');
  await utimes(transcript, (now - 20_000) / 1000, (now - 20_000) / 1000);
  // Off the 30 s grid, so the quiet deadline is the next check.
  const old = now - 10 * minute - 3_000;
  await put(1, { event: 'PreInvocation', stateAtMs: old });
  await put(2, { stateAtMs: old, transcriptMtimePath: transcript });
  await put(3, { stateAtMs: old, background: true });
  await put(4, { state: 'question', stateAtMs: now - 11 * minute });
  const byId = new Map((await rows()).map((row) => [row.externalId, row]));
  const quiet = byId.get(id(1));
  assert.deepEqual([quiet.state, quiet.reason, quiet.completionAtMs, quiet.failedAtMs],
    ['unknown', 'No news from the agy session for 10 minutes.', 0, 0]);
  assert.equal(byId.get(id(4)).state, 'waiting');
  assert.equal(byId.get(id(4)).questionPending, true);
  assert.equal((await rows({ nowMs: now + 7 * 60 * minute })).find((row) => row.externalId === id(4)).state, 'waiting');
  assert.equal(byId.get(id(2)).state, 'working');
  assert.equal(byId.get(id(3)).state, 'working');
  const early = now - 8_000;
  const threads = (await load({ nowMs: early })).threads;
  assert.deepEqual(threads.map((thread) => [thread.externalId, thread.cliProcessCheckAtMs]),
    [[id(1), old + 10 * minute], [id(2), now], [id(3), now], [id(4), now]]);
  assert.equal(buildSwitchboardDashboard(threads, [], early).nextStatusCheckAtMs, old + 10 * minute + 1);
  assert.equal((await rows({ nowMs: old + 10 * minute })).find((row) => row.externalId === id(1)).state, 'working');
  assert.equal((await rows({ nowMs: old + 10 * minute + 1 })).find((row) => row.externalId === id(1)).state, 'unknown');
  assert.equal((await rows({ nowMs: now + 20 * minute })).find((row) => row.externalId === id(3)).state, 'working');
  await utimes(transcript, (now + 2 * minute) / 1000, (now + 2 * minute) / 1000);
  assert.equal((await rows({ nowMs: now + 2 * minute })).find((row) => row.externalId === id(2)).state, 'working');
  const tracker = new PendingTracker(false);
  const observe = async (atMs) => (await tracker.observe(buildSwitchboardDashboard((await load({ nowMs: atMs })).threads, [], atMs)))
    .threads.find((row) => row.externalId === id(1));
  assert.equal((await observe(early)).state, 'working');
  const silent = await observe(now);
  assert.deepEqual([silent.state, silent.completionAttention, silent.failedAttention], ['unknown', false, false]);
  await put(1, { state: 'done', event: 'Stop', stateAtMs: now + minute });
  const done = await observe(now + minute);
  assert.deepEqual([done.state, done.completionAtMs, done.completionAttention], ['idle', now + minute, true]);
});

const interruptedLine = '  ⎿  Interrupted · What should Antigravity CLI do instead?';
const prompt = '\n\n──────────────────────────────\n> \n──────────────────────────────\n  ? for shortcuts';
const workingLine = '  ⎿  Running command...';
const questionForm = 'Question 1/2: Pick a made-up fruit\n\n> 1. Kiwi\n  2. Plum\n  3. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip';

test('the kitty screen proves an interrupt only above its current empty prompt', () => {
  const cases = [
    [`● Tool\n${interruptedLine}${prompt}`, true],
    [`● Tool\n  ⎿  User declined the tool call\n${interruptedLine}${prompt}`, true],
    [`● Tool\n${workingLine}${prompt}`, false],
    [`${interruptedLine}\n> Please continue\n● Shell\n${workingLine}${prompt}`, false],
    [`${interruptedLine}${prompt}\n> Please continue\n● Shell`, false],
    [`${interruptedLine}\n> My draft`, false],
    [`${interruptedLine}${prompt.replace('> ', '> \n draft')}`, false],
    [interruptedLine, false],
  ];
  for (const [screen, interrupted] of cases) assert.equal(agyScreenInterrupted(screen), interrupted, screen);
});

test('a quiet foreground agy row reads its verified kitty screen at most once per 30 seconds', async (t) => {
  const { homeDir, put, rows } = await fixture(t);
  const procDir = path.join(homeDir, 'proc');
  for (const [pid, comm, ppid] of [[400, 'agy', 300], [300, 'kitty', 1]]) {
    const dir = path.join(procDir, String(pid));
    await mkdir(dir, { recursive: true });
    await writeFile(path.join(dir, 'stat'), `${pid} (${comm}) S ${ppid}\n`);
  }
  const putKitty = (n, fields) => put(n, { stateAtMs: now - 30_000, kittyWindowId: String(n), kittyPid: '300',
    kittyListenOn: 'unix:@kitty-300', ...fields });
  await putKitty(1);
  await putKitty(2);
  await putKitty(3, { agyStartTicks: '999' });
  await putKitty(4, { background: true });
  await put(5, { stateAtMs: now - 30_000 });
  await putKitty(6);
  await putKitty(7, { stateAtMs: now - 30_000, state: 'question' });
  await putKitty(8, { stateAtMs: now - 30_000, kittyPid: '400' });
  const calls = [];
  const exec = async (args) => {
    calls.push(args);
    const window = args[5];
    assert.deepEqual(args, ['@', '--to', 'unix:@kitty-300', 'get-text', '--match', window, '--extent', 'screen']);
    if (window === 'id:6') throw new Error('kitty is unavailable');
    if (window === 'id:7') return `● Synthetic private text\n${questionForm}`;
    return `● Synthetic private text\n${window === 'id:1' ? interruptedLine : workingLine}${prompt}`;
  };
  const scan = async (nowMs) => new Map((await rows({ procDir, exec, nowMs })).map((row) => [row.externalId, row]));
  const tracker = new PendingTracker(false);
  const before = await scan(now - 1);
  assert.deepEqual(calls, []);
  assert.equal(before.get(id(1)).state, 'working');
  await tracker.observe({ generatedAtMs: now - 1, threads: [...before.values()], providers: [] });
  const [first, concurrent] = await Promise.all([scan(now), scan(now + 1)]);
  assert.deepEqual(calls.map((args) => args[5]).sort(), ['id:1', 'id:2', 'id:6', 'id:7']);
  for (const data of [first, concurrent]) {
    assert.deepEqual([1, 2, 3, 4, 5, 6, 7, 8].map((n) => data.get(id(n)).state),
      ['idle', 'working', 'unknown', 'working', 'working', 'working', 'waiting', 'working']);
    assert.equal(JSON.stringify([...data.values()]).includes('Synthetic private text'), false);
  }
  const observed = await tracker.observe({ generatedAtMs: now, threads: [...first.values()], providers: [] });
  const stopped = observed.threads.find((row) => row.externalId === id(1));
  assert.deepEqual([stopped.reason, stopped.lastOutcome, stopped.completionAtMs, stopped.failedAtMs, stopped.pending],
    ['The agy turn was interrupted.', 'stopped', 0, 0, false]);
  assert.equal((await scan(now + 29_999)).get(id(1)).state, 'idle');
  assert.equal(calls.length, 4);
  // New activity invalidates the cached interruption but does not bypass the screen rate limit.
  await putKitty(1, { stateAtMs: now + 1 });
  assert.equal((await scan(now + 29_999)).get(id(1)).state, 'working');
  assert.equal(calls.length, 4);
  const long = await scan(now + 3 * minute);
  assert.equal(long.get(id(2)).state, 'working');
  assert.deepEqual(calls.slice(4).map((args) => args[5]).sort(), ['id:1', 'id:2', 'id:6', 'id:7']);
  assert.equal((await scan(now + 10 * minute)).get(id(5)).state, 'unknown');
});

test('a foreground agy question reads its screen for the answer form and says no form only after two reads', async (t) => {
  const { homeDir, put, load } = await fixture(t);
  const procDir = path.join(homeDir, 'proc');
  for (const [pid, comm, ppid] of [[400, 'agy', 300], [300, 'kitty', 1]]) {
    const dir = path.join(procDir, String(pid));
    await mkdir(dir, { recursive: true });
    await writeFile(path.join(dir, 'stat'), `${pid} (${comm}) S ${ppid}\n`);
  }
  const form = `● Synthetic private text\n${questionForm}`;
  const plain = `● Synthetic private text\n${workingLine}${prompt}`;
  const stopped = `● Synthetic private text\n${interruptedLine}${prompt}`;
  const failed = new Error('kitty is unavailable');
  // 1 form, 2 no form twice, 3 form on the second read, 4 interrupt, 5 read error, 6 second read error, 7 interrupt on the second read.
  const screens = { 1: [form], 2: [plain, plain], 3: [plain, form], 4: [stopped], 5: [failed], 6: [plain, failed], 7: [plain, stopped] };
  for (const n of Object.keys(screens)) await put(Number(n), { state: 'question', stateAtMs: now - 30_000, kittyWindowId: n, kittyPid: '300',
    kittyListenOn: 'unix:@kitty-300' });
  const calls = [];
  const waits = [];
  const exec = async (args) => {
    const window = args[5].slice(3);
    calls.push(window);
    const next = screens[window].shift();
    if (next instanceof Error) throw next;
    return next;
  };
  const scan = async (nowMs) => {
    const threads = (await load({ procDir, exec, wait: async (ms) => { waits.push(ms); }, nowMs })).threads;
    const rows = buildSwitchboardDashboard(threads, [], nowMs).threads;
    return Object.fromEntries([1, 2, 3, 4, 5, 6, 7].map((n) => [n, { thread: threads.find((item) => item.externalId === id(n)),
      row: rows.find((item) => item.externalId === id(n)) }]));
  };
  const check = (data) => {
    const asking = (n) => {
      const { thread, row } = data[n];
      assert.deepEqual([row.state, row.questionPending, thread.userQuestionBlocking, thread.awaitingUserInput], ['waiting', true, true, true], `row ${n}`);
    };
    // T1, T3, T5, and a failed second read: Waiting, with the usual reason and no questionUnavailable.
    for (const n of [1, 3, 5, 6]) {
      asking(n);
      assert.equal(data[n].thread.questionUnavailable, undefined, `row ${n}`);
      assert.equal(data[n].row.questionUnavailable, undefined, `row ${n}`);
      assert.deepEqual(data[n].thread.agyStatus, { state: 'waiting', reason: 'The current tool is waiting for an answer.' }, `row ${n}`);
    }
    // T2: no form on both reads keeps the question and says why the phone cannot answer.
    asking(2);
    assert.equal(data[2].thread.questionUnavailable, AGY_NO_FORM);
    assert.deepEqual(data[2].thread.agyStatus, { state: 'waiting', reason: AGY_NO_FORM });
    assert.deepEqual([data[2].row.questionUnavailable, data[2].row.reason], [AGY_NO_FORM, AGY_NO_FORM]);
    // T4: an interrupt (on the first or the second read) ends the question: idle, turn_aborted, and no question flags.
    for (const n of [4, 7]) {
      const { thread, row } = data[n];
      assert.deepEqual([row.state, row.lastOutcome, row.questionPending, thread.latestLifecycleKind, thread.lifecycleRunning],
        ['idle', 'stopped', false, 'turn_aborted', false], `row ${n}`);
      assert.deepEqual(thread.agyStatus, { state: 'idle', reason: 'The agy turn was interrupted.' });
      for (const key of ['userQuestionBlocking', 'latestBlockingQuestionAtMs', 'awaitingUserInput', 'latestUserQuestionAtMs', 'questionUnavailable']) {
        assert.equal(Object.hasOwn(thread, key), false, `row ${n} ${key}`);
      }
    }
    assert.equal(JSON.stringify(data).includes('Synthetic private text'), false);
  };
  check(await scan(now));
  assert.deepEqual(calls.sort(), ['1', '2', '2', '3', '3', '4', '5', '6', '6', '7', '7']);
  assert.deepEqual(waits, [1000, 1000, 1000, 1000]);
  // The cache keeps the result (booleans only) until the next check time: no new read.
  check(await scan(now + 29_999));
  assert.equal(calls.length, 11);
});

test('bad files are skipped, at most 500 files are read, and old records that are not live are removed', async (t) => {
  const { homeDir, dataDir, put, load } = await fixture(t);
  await put(1);
  await writeFile(path.join(dataDir, `${id(2)}.json`), 'not json');
  await put(3, { extra: 'x' });
  await put(4, { conversationId: id(5) });
  await put(6, { workspace: 'relative' });
  await put(7, { state: 'asleep' });
  await put(8, { kittyListenOn: 'tcp:localhost:1' });
  await put(9, { transcriptMtimePath: '/etc/passwd' });
  await writeFile(path.join(dataDir, `${id(10)}.json`), JSON.stringify({ conversationId: id(10), pad: 'x'.repeat(20_000) }));
  await symlink(path.join(dataDir, `${id(1)}.json`), path.join(dataDir, `${id(11)}.json`));
  await writeFile(path.join(dataDir, 'notes.json'), '{}');
  await put(15, { parentConversationId: '../bad-id' });
  await put(16, { parentConversationId: id(16).toUpperCase() });
  await put(17, { agentName: 'orphan name' });
  await put(18, { parentConversationId: id(1), agentName: 'bad\x7fname' });
  assert.deepEqual((await load()).threads.map((thread) => thread.externalId), [id(1)]);
  await put(12, { agyPid: 401, stateAtMs: now - 8 * day });
  await put(13, { stateAtMs: now - 8 * day });
  await put(14, { agyPid: 401, stateAtMs: now - 6 * day });
  const kept = (await load()).threads.map((thread) => thread.externalId);
  assert.deepEqual(kept, [id(1), id(13), id(14)]);
  assert.equal((await readdir(dataDir)).includes(`${id(12)}.json`), false);
  await rm(dataDir, { recursive: true });
  await mkdir(dataDir);
  for (let n = 1; n <= 501; n += 1) await put(n);
  assert.equal((await load()).threads.length, 500);
  assert.deepEqual((await loadAntigravityDashboard({ dataDir: path.join(homeDir, 'none'), nowMs: now })).provider, { installed: false, status: 'missing', message: '' });
});

test('Antigravity CLI is a default source with fixed folder, no launcher, outside the profile limit, and a watch path', async (t) => {
  const { homeDir, put } = await fixture(t);
  const env = { XDG_STATE_HOME: path.join(homeDir, 'state') };
  const configPath = path.join(homeDir, 'config', 'sources.json');
  const registry = new AppSourceRegistry({ homeDir, env, platform: 'linux', configPath, discoverPersonal: false });
  const sources = await registry.read();
  const agy = sources.find((item) => item.id === 'antigravity');
  assert.equal(agy.color, '#ae9c78');
  assert.notEqual(agy.color, sources.find((item) => item.id === 'codex').color);
  assert.deepEqual([agy.provider, agy.label, agy.dataDir, agy.launcher, agy.enabled, agy.builtin],
    ['antigravity', 'Antigravity CLI', path.join(homeDir, 'state', 'asb', 'agy'), '', true, true]);
  await assert.rejects(registry.update({ ...agy, dataDir: path.join(homeDir, 'other') }), { message: 'The Antigravity CLI data folder cannot change.' });
  await assert.rejects(registry.update({ ...agy, launcher: '/usr/bin/codex' }), { message: 'The Antigravity CLI profile takes no launcher.' });
  const { id: _id, builtin: _builtin, ...copy } = agy;
  await assert.rejects(registry.update({ ...copy, dataDir: path.join(homeDir, 'copy') }), { message: 'Only the default Antigravity CLI profile is supported.' });
  await assert.rejects(registry.remove('antigravity'), { statusCode: 400 });
  // A file from before the support gains the source in memory, also a file with eight sources (fixed sources do not count).
  await mkdir(path.dirname(configPath), { recursive: true });
  const stored = sources.filter((item) => item.id !== 'antigravity').map(({ builtin: _b, ...item }) => item);
  await writeFile(configPath, JSON.stringify({ version: 1, sources: stored }));
  const old = new AppSourceRegistry({ homeDir, env, platform: 'linux', configPath, discoverPersonal: false });
  assert.equal((await old.read()).at(-1).id, 'antigravity');
  const full = [...stored, ...[1, 2, 3].map((n) => ({ id: `claude-extra-${n}`, provider: 'claude-desktop-code', label: `Extra ${n}`,
    dataDir: path.join(homeDir, `extra-${n}`), projectsDir: path.join(homeDir, `extra-${n}`, 'projects'), launcher: '/usr/bin/claude', enabled: false }))];
  await writeFile(configPath, JSON.stringify({ version: 1, sources: full }));
  const eight = new AppSourceRegistry({ homeDir, env, platform: 'linux', configPath, discoverPersonal: false });
  assert.equal((await eight.read()).some((item) => item.provider === 'antigravity'), true);
  // The loader runs for the source, and the engine watches its folder.
  await put(1);
  const board = await loadSwitchboardDashboard({ sources, nowMs: now, loadCodex: async () => ({ threads: [] }),
    loadClaude: async () => ({ threads: [] }), loadOpenCode: async () => ({ threads: [] }) });
  assert.equal(board.providers.find((item) => item.id === 'antigravity').status, 'ready');
  const row = board.threads.find((item) => item.provider === 'antigravity');
  assert.deepEqual([row.sourceId, row.providerLabel, row.canOpen], ['antigravity', 'Antigravity CLI', false]);
  const spec = switchboardWatchPaths({ homeDir, agyDir: agy.dataDir }).find((item) => item.source === 'antigravity');
  assert.deepEqual([spec.path, spec.optional], [agy.dataDir, true]);
  assert.deepEqual([`${id(1)}.json`, `${id(1)}.title`, `${id(1)}.json.${id(2)}.tmp`, `${id(1)}.title.${id(2)}.tmp`, 'notes.json', ''].map((name) => spec.acceptEvent(name)), [true, true, false, false, false, true]);
});

test('loader uses valid .title, falls back on bad mode/symlink/size/content, ignores orphan .title, and removes .title with old records', async (t) => {
  const { dataDir, put, load } = await fixture(t);
  await put(1);
  await writeFile(path.join(dataDir, `${id(1)}.title`), 'asb-agy-w', { mode: 0o600 });
  await put(2);
  await writeFile(path.join(dataDir, `${id(2)}.title`), 'wrong-mode', { mode: 0o644 });
  await chmod(path.join(dataDir, `${id(2)}.title`), 0o644);
  await put(3);
  await symlink(path.join(dataDir, `${id(1)}.title`), path.join(dataDir, `${id(3)}.title`));
  await put(4);
  await writeFile(path.join(dataDir, `${id(4)}.title`), 'x'.repeat(1025), { mode: 0o600 });
  await put(5);
  await writeFile(path.join(dataDir, `${id(5)}.title`), 'bad\u0007title', { mode: 0o600 });
  // Orphan .title with no record
  await writeFile(path.join(dataDir, `${id(6)}.title`), 'orphan-title', { mode: 0o600 });
  // Old non-live record with .title -> both removed
  await put(7, { agyPid: 401, stateAtMs: now - 8 * day });
  await writeFile(path.join(dataDir, `${id(7)}.title`), 'old-title', { mode: 0o600 });

  const threads = (await load()).threads;
  const byId = new Map(threads.map((thread) => [thread.externalId, thread.title]));
  assert.equal(byId.get(id(1)), 'asb-agy-w');
  assert.equal(byId.get(id(2)), 'ws · 00000002');
  assert.equal(byId.get(id(3)), 'ws · 00000003');
  assert.equal(byId.get(id(4)), 'ws · 00000004');
  assert.equal(byId.get(id(5)), 'ws · 00000005');
  assert.equal(byId.has(id(6)), false);
  assert.equal(byId.has(id(7)), false);
  const files = await readdir(dataDir);
  assert.equal(files.includes(`${id(7)}.json`), false);
  assert.equal(files.includes(`${id(7)}.title`), false);
});

test('answerAgyInKitty verifies screens and types single, multi-question, write-in, multi-select, and refuses mismatch/gone/newline', async (t) => {
  const { homeDir, dataDir, put } = await fixture(t);
  const procDir = path.join(homeDir, 'proc');
  const writeProc = async (pid, comm, ppid) => {
    const pdir = path.join(procDir, String(pid));
    await mkdir(pdir, { recursive: true });
    await writeFile(path.join(pdir, 'stat'), `${pid} (${comm}) S ${ppid} ${Array(17).fill('0').join(' ')} 1 0 0\n`);
  };
  await writeProc(300, 'kitty', 1);
  await writeProc(400, 'agy', 300);
  await put(1, { state: 'question', kittyPid: '300', kittyWindowId: '2', kittyListenOn: 'unix:@kitty-300' });

  const qFruit = { question: 'ASB probe: pick a fruit', options: [{ label: 'Kiwi' }, { label: 'Plum' }], multiSelect: false };
  const qSize = { question: 'ASB probe: pick a size', options: [{ label: 'Small' }, { label: 'Large' }], multiSelect: false };
  const qToppings = { question: 'ASB probe: pick toppings', options: [{ label: 'Salt' }, { label: 'Pepper' }, { label: 'Lime' }], multiSelect: true };

  const formSingle = (k, n, q) => `Question ${k}/${n}: ${q.question}\n\n> 1. ${q.options[0].label}\n  2. ${q.options[1].label}\n  3. Write-in...\n\n  ↑/↓ Navigate · enter Select · esc Skip`;
  const formMulti = (checked = new Set()) => `Question 1/1: ${qToppings.question}\n\n${
    qToppings.options.map((o, i) => `${i === 0 ? '> ' : '  '}${i + 1}. [${checked.has(i + 1) ? 'x' : ' '}] ${o.label}`).join('\n')
  }\n  4. Write-in...\n\n  ↑/↓ Navigate · space Toggle · enter Submit`;

  const runAnswer = (questions, items, handler) => {
    const calls = [];
    return answerAgyInKitty({
      dataDir, id: id(1), questions, items, procDir, startOf, homeDir,
      wait: async () => {},
      exec: async (args) => { calls.push(args); return handler(args); },
    }).then((result) => ({ result, calls }));
  };

  // 1. Single digit
  {
    const { result, calls } = await runAnswer([qFruit], [{ selected: ['Plum'] }], () => formSingle(1, 1, qFruit));
    assert.equal(result, true);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text', 'send-text']);
    assert.deepEqual(calls[1].slice(-2), ['--', '2']);
  }

  // 2. Two questions
  {
    let step = 1;
    const { result, calls } = await runAnswer([qFruit, qSize], [{ selected: ['Kiwi'] }, { selected: ['Large'] }], (args) => {
      if (args[3] === 'send-text') step += 1;
      return step === 1 ? formSingle(1, 2, qFruit) : formSingle(2, 2, qSize);
    });
    assert.equal(result, true);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text', 'send-text', 'get-text', 'send-text']);
    assert.deepEqual([calls[1].at(-1), calls[3].at(-1)], ['1', '2']);
  }

  // 3. Single select Write-in
  {
    let screen = formSingle(1, 1, qFruit);
    const { result, calls } = await runAnswer([qFruit], [{ selected: [], other: 'Teal, with a comma' }], (args) => {
      if (args[3] === 'send-text' && args.at(-1) === '3') screen = 'Your answer:\n';
      else if (args[3] === 'send-text' && args.includes('--bracketed-paste=enable')) screen = `Your answer:\n${args.at(-1)}`;
      return screen;
    });
    assert.equal(result, true);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-key']);
    assert.deepEqual(calls[3].slice(-3), ['--bracketed-paste=enable', '--', 'Teal, with a comma']);
    assert.deepEqual(calls[5].slice(-1), ['enter']);
  }

  // 3b. A Write-in that agy folds into a paste marker: Enter only when the count fits the text.
  {
    const other = 'Teal with a synthetic comma, '.repeat(6).trim();
    for (const [marker, sent] of [[`[Pasted text #1 ${other.length} chars]`, true], [`[Pasted text #1 ${other.length - 40} chars]`, false],
      ['[Pasted text #1 +13 lines]', false]]) {
      let screen = formSingle(1, 1, qFruit);
      const { result, calls } = await runAnswer([qFruit], [{ selected: [], other }], (args) => {
        if (args[3] === 'send-text' && args.at(-1) === '3') screen = 'Your answer:\n';
        else if (args[3] === 'send-text' && args.includes('--bracketed-paste=enable')) screen = `Your answer:\n> ${marker}\n`;
        return screen;
      });
      assert.equal(result, sent, marker);
      assert.equal(calls.some((c) => c[3] === 'send-key'), sent, marker);
    }
  }

  // 4. Multi-select without Write-in
  {
    const checked = new Set();
    const { result, calls } = await runAnswer([qToppings], [{ selected: ['Salt', 'Lime'] }], (args) => {
      if (args[3] === 'send-text') checked.add(Number(args.at(-1)));
      return formMulti(checked);
    });
    assert.equal(result, true);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-key']);
    assert.deepEqual([calls[1].at(-1), calls[3].at(-1), calls[5].at(-1)], ['1', '3', 'enter']);
  }

  // 5. Multi-select with Write-in
  {
    const checked = new Set();
    let mode = 'form';
    let pasted = '';
    const { result, calls } = await runAnswer([qToppings], [{ selected: ['Salt', 'Lime'], other: 'Chili' }], (args) => {
      if (args[3] === 'send-text') {
        const last = args.at(-1);
        if (last === '4') mode = 'writein';
        else if (args.includes('--bracketed-paste=enable')) { mode = 'pasted'; pasted = last; }
        else checked.add(Number(last));
      }
      return mode === 'form' ? formMulti(checked) : mode === 'writein' ? 'Your answer:\n' : `Your answer:\n${pasted}`;
    });
    assert.equal(result, true);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-text', 'get-text', 'send-key']);
    assert.deepEqual(calls[7].slice(-3), ['--bracketed-paste=enable', '--', 'Chili']);
  }

  // 6. Mismatched screen types nothing
  {
    const wrong = formSingle(1, 1, qSize).replace('Question 1/1: ASB probe: pick a size', 'Question 1/1: ASB probe: pick a fruit');
    const { result, calls } = await runAnswer([qFruit], [{ selected: ['Kiwi'] }], () => wrong);
    assert.equal(result, false);
    assert.deepEqual(calls.map((c) => c[3]), ['get-text']);
  }

  // 7. No form (no first Question header on screen) gives 'no-form'; a record that is no longer a question gives null
  {
    const { result, calls } = await runAnswer([qFruit], [{ selected: ['Kiwi'] }], () => 'normal prompt\n> ');
    assert.equal(result, 'no-form');
    assert.deepEqual(calls.map((c) => c[3]), ['get-text']);
    await put(1, { state: 'working', kittyPid: '300', kittyWindowId: '2', kittyListenOn: 'unix:@kitty-300' });
    const after = await runAnswer([qFruit], [{ selected: ['Kiwi'] }], () => formSingle(1, 1, qFruit));
    assert.equal(after.result, null);
    assert.equal(after.calls.length, 0);
    await put(1, { state: 'question', kittyPid: '300', kittyWindowId: '2', kittyListenOn: 'unix:@kitty-300' });
  }

  // 8. Newline in other: refused before typing anything
  {
    const { result, calls } = await runAnswer([qFruit], [{ selected: [], other: 'line1\nline2' }], () => formSingle(1, 1, qFruit));
    assert.equal(result, false);
    assert.equal(calls.length, 0);
  }
});

test('matchAgyApprovalScreen matches command, new file, edit, and rewritten commands, with always-allow only on the command screen', () => {
  const cmdApproval = (text) => ({ kind: 'tool', title: 'Allow a shell command?', display: [{ label: 'Command', text, mono: true }], note: false });
  const writeApproval = (file) => ({ kind: 'tool', title: 'Allow a new file?', display: [{ label: 'File', text: file, mono: true }, { label: 'Size', text: '2 characters', mono: false }], note: false });
  const editApproval = (file) => ({ kind: 'tool', title: 'Allow a file edit?', display: [{ label: 'File', text: file, mono: true }], note: false });
  const cmdScreen = (shown) => `Requesting permission for:\n   ${shown}\nRun this command?\n> 1. Yes, run command\n  2. Yes, and always allow in this conversation for commands that start with 'touch'\n  3. Yes, and always allow for commands that start with 'touch' (Persist to settings.json)\n  4. No, cancel\n  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command`;
  const writeScreen = `/home/.../ws/probe2.txt  +1\n  1  +  hi\nAllow creation of this file?\n> 1. Yes, allow creation\n  2. No, deny creation\n  ↑/↓ Navigate · f full diff`;
  const editScreen = `/home/.../ws/probe2.txt  +1 -1\n  1  -  hi\n  1  +  hello\n  shift+tab to auto-approve file edits\nAccept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change\n  ↑/↓ Navigate · f full diff`;

  assert.equal(matchAgyApprovalScreen(cmdScreen('touch asb-probe-ok.txt'), cmdApproval('touch asb-probe-ok.txt')), '4');
  assert.equal(matchAgyApprovalScreen(cmdScreen('touch asb-probe-ok.txt'), cmdApproval('touch asb-probe-ok.txt'), true), '2');
  assert.equal(matchAgyApprovalScreen(cmdScreen('rtk ls -l'), cmdApproval('ls -l')), '4');
  assert.equal(matchAgyApprovalScreen(cmdScreen('rm -rf /tmp/x'), cmdApproval('touch asb-probe-ok.txt')), null);
  assert.equal(matchAgyApprovalScreen(cmdScreen('touch asb-probe-ok.txt').replace('  4. No, cancel\n', ''), cmdApproval('touch asb-probe-ok.txt')), null);
  assert.equal(matchAgyApprovalScreen(writeScreen, writeApproval('/home/user/ws/probe2.txt')), '2');
  assert.equal(matchAgyApprovalScreen(writeScreen, writeApproval('/home/user/ws/other.txt')), null);
  assert.equal(matchAgyApprovalScreen(writeScreen, writeApproval('/home/user/ws/probe2.txt'), true), null);
  assert.equal(matchAgyApprovalScreen(editScreen, editApproval('/home/user/ws/probe2.txt')), '2');
  assert.equal(matchAgyApprovalScreen(editScreen, editApproval('/home/user/ws/probe2.txt'), true), null);
  assert.equal(matchAgyApprovalScreen(editScreen.replace('  2. No, reject this change\n', ''), editApproval('/home/user/ws/probe2.txt')), null);
});

test('watchAgyApproval and approveAgyInKitty watch, type 1 or deny digit, and handle gone and stuck dialogs', async (t) => {
  const { homeDir, dataDir, put } = await fixture(t);
  const procDir = path.join(homeDir, 'proc');
  const writeProc = async (pid, comm, ppid) => {
    const pdir = path.join(procDir, String(pid));
    await mkdir(pdir, { recursive: true });
    await writeFile(path.join(pdir, 'stat'), `${pid} (${comm}) S ${ppid} ${Array(17).fill('0').join(' ')} 1 0 0\n`);
  };
  await writeProc(300, 'kitty', 1);
  await writeProc(400, 'agy', 300);
  await put(1, { state: 'working', kittyPid: '300', kittyWindowId: '2', kittyListenOn: 'unix:@kitty-300' });

  const cmdApproval = { kind: 'tool', title: 'Allow a shell command?', display: [{ label: 'Command', text: 'touch a.txt', mono: true }], note: false };
  const cmdScreen = `Requesting permission for:\n   touch a.txt\nRun this command?\n> 1. Yes, run command\n  2. Yes, and always allow\n  3. Yes, persist\n  4. No, cancel\n  ↑/↓ Navigate`;
  const editApproval = { kind: 'tool', title: 'Allow a file edit?', display: [{ label: 'File', text: '/home/u/ws/p.txt', mono: true }], note: false };
  const editScreen = `/home/.../ws/p.txt  +1 -1\nAccept this file edit?\n> 1. Yes, accept this change\n  2. No, reject this change`;

  // watchAgyApproval: matches then goes away
  {
    let screen = cmdScreen;
    let matched = 0, gone = 0;
    const stop = watchAgyApproval({
      dataDir, id: id(1), approval: cmdApproval, procDir, startOf, homeDir, intervalMs: 15, timeoutMs: 500,
      exec: async () => screen,
      onMatch: () => { matched += 1; screen = 'normal prompt\n> '; },
      onGone: () => { gone += 1; },
    });
    t.after(stop);
    for (let i = 0; i < 40 && gone === 0; i += 1) await new Promise((r) => setTimeout(r, 10));
    assert.deepEqual([matched, gone], [1, 1]);
  }
  // watchAgyApproval: never matches -> closes after timeoutMs
  {
    let clock = 1000, matched = 0, gone = 0;
    const stop = watchAgyApproval({
      dataDir, id: id(1), approval: cmdApproval, procDir, startOf, homeDir, intervalMs: 10, timeoutMs: 10_000,
      now: () => clock,
      exec: async () => { clock += 6000; return 'working...'; },
      onMatch: () => { matched += 1; },
      onGone: () => { gone += 1; },
    });
    t.after(stop);
    for (let i = 0; i < 40 && gone === 0; i += 1) await new Promise((r) => setTimeout(r, 10));
    assert.deepEqual([matched, gone], [0, 1]);
  }
  // approveAgyInKitty: allow-once -> '1', allow-always -> '2', deny command -> '4', deny file -> '2', gone -> null, stuck -> false
  const runApprove = async (approval, decision, handler) => {
    const calls = [];
    const result = await approveAgyInKitty({
      dataDir, id: id(1), approval, decision, procDir, startOf, homeDir,
      wait: async () => {}, pollMs: 500, timeoutMs: 1500,
      exec: async (args) => { calls.push(args); return handler(args); },
    });
    return { result, calls };
  };
  {
    let open = true;
    const { result, calls } = await runApprove(cmdApproval, 'allow', (args) => { if (args[3] === 'send-text') open = false; return open ? cmdScreen : 'done'; });
    assert.equal(result, true);
    assert.equal(calls.find((c) => c[3] === 'send-text').at(-1), '1');
  }
  {
    let open = true;
    const { result, calls } = await runApprove(cmdApproval, 'allow_always', (args) => { if (args[3] === 'send-text') open = false; return open ? cmdScreen : 'done'; });
    assert.equal(result, true);
    assert.equal(calls.find((c) => c[3] === 'send-text').at(-1), '2');
  }
  {
    let open = true;
    const { result, calls } = await runApprove(cmdApproval, 'deny', (args) => { if (args[3] === 'send-text') open = false; return open ? cmdScreen : 'User declined'; });
    assert.equal(result, true);
    assert.equal(calls.find((c) => c[3] === 'send-text').at(-1), '4');
  }
  {
    let open = true;
    const { result, calls } = await runApprove(editApproval, 'deny', (args) => { if (args[3] === 'send-text') open = false; return open ? editScreen : 'User declined'; });
    assert.equal(result, true);
    assert.equal(calls.find((c) => c[3] === 'send-text').at(-1), '2');
  }
  {
    const { result, calls } = await runApprove(cmdApproval, 'allow', () => 'normal prompt');
    assert.equal(result, null);
    assert.equal(calls.some((c) => c[3] === 'send-text'), false);
  }
  {
    const { result } = await runApprove(cmdApproval, 'allow', () => cmdScreen);
    assert.equal(result, false);
  }
});
