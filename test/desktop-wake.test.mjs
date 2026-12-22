// The wake of a closed Claude Desktop Code session (src/desktop-wake.mjs) with a made-up `claude` binary under a temp home.
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { WAKES_PER_HOUR_ALL, createDesktopWake, readWakeConfig, wakeBinary } from '../src/desktop-wake.mjs';
import { boardSummary } from '../scripts/asb-connector.mjs';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import { exportLocalSessions, mergePeerRows } from '../src/machine-peers.mjs';
import { createRelaySupervisor } from '../src/machine-relay.mjs';
import { parseReference } from '../src/session-references.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer } from '../src/switchboard.mjs';
import { loadSwitchboardClaudeThreads } from '../src/claude-remote-data.mjs';
import { processStart } from '../src/claude-registry.mjs';
import { listen, close } from './helpers.mjs';

const linux = { skip: process.platform !== 'linux' && 'The wake runs only on Linux.' };
// A .txt file, so node --test does not run it as a test file; setup copies it as fake.mjs.
const FAKE = fileURLToPath(new URL('./fixtures/fake-wake-claude.mjs.txt', import.meta.url));
const claude = 'claude-desktop-code';
const MODEL = 'claude-made-up-5';

async function folder(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-wake-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  return home;
}

// A temp home with ASB's wake files, a Claude profile, the app folder with a made-up pinned binary, and the session folder.
async function setup(t, { baseUrl = 'http://127.0.0.1:9', configDir } = {}) {
  const home = await folder(t);
  const marker = `asb-wake-marker-${randomUUID()}`;
  const asbDir = path.join(home, 'config', 'asb');
  const profile = path.join(home, 'profile');
  const appDir = path.join(home, 'app');
  const cwd = path.join(home, 'work');
  await mkdir(asbDir, { recursive: true });
  await mkdir(path.join(profile, 'sessions'), { recursive: true, mode: 0o700 });
  await chmod(path.join(profile, 'sessions'), 0o700);
  await mkdir(path.join(profile, 'projects'), { recursive: true });
  await mkdir(cwd);
  await writeFile(path.join(asbDir, 'wake.json'), JSON.stringify({ baseUrl, configDir: configDir ?? profile }), { mode: 0o600 });
  await writeFile(path.join(asbDir, 'wake-key'), `${marker}\n`, { mode: 0o600 });
  const binaryDir = path.join(appDir, 'claude-code', '2.1.10', 'abc123');
  await mkdir(binaryDir, { recursive: true });
  await writeFile(path.join(home, 'fake.mjs'), await readFile(FAKE));
  await writeFile(path.join(binaryDir, 'claude'), `#!/bin/sh\nexec "${process.execPath}" "${path.join(home, 'fake.mjs')}" "${home}" "$@"\n`, { mode: 0o755 });
  const procDir = path.join(home, 'proc');
  await mkdir(procDir);
  const runs = async () => (await readFile(path.join(home, 'runs.jsonl'), 'utf8').catch(() => '')).trim().split('\n').filter(Boolean).map(JSON.parse);
  const ended = async () => (await readFile(path.join(home, 'ends.jsonl'), 'utf8').catch(() => '')).trim().split('\n').filter(Boolean).length;
  return { home, marker, asbDir, profile, appDir, cwd, procDir, runs, ended };
}

const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
async function until(check, ms = 10_000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return true;
    await delay(25);
  }
  return false;
}
const sendTo = (record) => new Promise((resolve, reject) => {
  const connection = net.connect(record.messagingSocketPath, () => connection.end('made-up message'));
  connection.on('error', reject);
  connection.on('close', resolve);
});
const registryRecord = async (profile, pid) => JSON.parse(await readFile(path.join(profile, 'sessions', `${pid}.json`), 'utf8'));

function wakeFor(fixture, logs, options = {}) {
  const env = { PATH: process.env.PATH, HOME: fixture.home, XDG_CONFIG_HOME: path.join(fixture.home, 'config'), LANG: 'C.UTF-8',
    // The engine can run inside a Claude session: none of these go to the child.
    CLAUDE_CODE_ENTRYPOINT: 'claude-desktop-3p', CLAUDE_CODE_HOST_PORT: '1', ANTHROPIC_API_KEY: 'made-up', NODE_OPTIONS: '' };
  return createDesktopWake({ platform: 'linux', env, homeDir: fixture.home, dir: fixture.asbDir, procDir: fixture.procDir,
    pollMs: 25, graceMs: 300, idleMs: 1500, log: (line) => logs.push(line), ...options });
}

const desktopRow = (fixture, overrides = {}) => ({ externalId: `local_${randomUUID()}`, cwd: fixture.cwd, cliSessionIds: [randomUUID()],
  permissionMode: 'acceptEdits', model: MODEL, ...overrides });

test('the wake config is a private file of this user with a safe base URL and one Claude profile', linux, async (t) => {
  const dir = await folder(t);
  const file = path.join(dir, 'wake.json');
  assert.equal(await readWakeConfig({ dir }), null);
  const write = (value, mode = 0o600) => writeFile(file, typeof value === 'string' ? value : JSON.stringify(value), { mode }).then(() => chmod(file, mode));
  for (const baseUrl of ['http://127.0.0.1:8317', 'http://localhost:1', 'http://[::1]:2', 'https://proxy.example']) {
    await write({ baseUrl, configDir: '/made/up/../profile' });
    assert.deepEqual(await readWakeConfig({ dir }), { baseUrl, configDir: '/made/profile' });
  }
  await write({ baseUrl: 'http://127.0.0.1:1', configDir: '/p' }, 0o644);
  assert.ok(await readWakeConfig({ dir }));
  for (const [value, mode] of [[{ baseUrl: 'http://127.0.0.1:1', configDir: '/p' }, 0o620], [{ baseUrl: 'http://127.0.0.1:1', configDir: '/p' }, 0o602],
    [{ baseUrl: 'http://192.168.1.2:1', configDir: '/p' }], [{ baseUrl: 'http://proxy.example', configDir: '/p' }],
    [{ baseUrl: 'ftp://127.0.0.1', configDir: '/p' }], [{ baseUrl: 'https://user:pass@proxy.example', configDir: '/p' }],
    [{ baseUrl: 'http://127.0.0.1:1' }], [{ baseUrl: 'http://127.0.0.1:1', configDir: 'relative' }],
    [{ baseUrl: 'http://127.0.0.1:1', configDir: '/p', token: 'x' }], ['not json'], [[]]]) {
    await write(value, mode);
    await assert.rejects(readWakeConfig({ dir }), (error) => error.code === 'wake-config', JSON.stringify(value));
  }
  await rm(file);
  await writeFile(path.join(dir, 'real.json'), JSON.stringify({ baseUrl: 'http://127.0.0.1:1', configDir: '/p' }), { mode: 0o600 });
  await symlink(path.join(dir, 'real.json'), file);
  await assert.rejects(readWakeConfig({ dir }), /not a symlink/);
});

test('the binary is the newest pinned app binary inside its folder, never another one', linux, async (t) => {
  const appDir = await folder(t);
  assert.equal(await wakeBinary(appDir), null);
  const put = async (version, hash, mode = 0o755) => {
    await mkdir(path.join(appDir, 'claude-code', version, hash), { recursive: true });
    const file = path.join(appDir, 'claude-code', version, hash, 'claude');
    await writeFile(file, '#!/bin/sh\n', { mode });
    return file;
  };
  const older = await put('2.1.9', 'aa');
  assert.equal(await wakeBinary(appDir), older);
  const newer = await put('2.1.10', 'bb');
  await put('2.1.11', 'cc', 0o644);
  await put('not-a-version', 'dd');
  assert.equal(await wakeBinary(appDir), newer);
  // A link out of the folder is not used.
  const outside = path.join(await folder(t), 'claude');
  await writeFile(outside, '#!/bin/sh\n', { mode: 0o755 });
  await mkdir(path.join(appDir, 'claude-code', '2.1.12', 'ee'), { recursive: true });
  await symlink(outside, path.join(appDir, 'claude-code', '2.1.12', 'ee', 'claude'));
  assert.equal(await wakeBinary(appDir), newer);
});

test('a wake starts the pinned binary with a clean env and the row flags, and ends after its turn', linux, async (t) => {
  const fixture = await setup(t);
  const logs = [];
  const wake = wakeFor(fixture, logs);
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const row = desktopRow(fixture);
  // The automatic machine update waits while this is true.
  assert.equal(wake.running(), false);
  const reply = await wake.wake(row, { appDir: fixture.appDir, configDir: fixture.profile, config });
  assert.equal(reply.result, 'opened', JSON.stringify(reply));
  assert.equal(wake.running(), true);
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [run] = await fixture.runs();
  assert.deepEqual(run.args, ['--resume', row.cliSessionIds[0], '-p', '--input-format', 'stream-json', '--output-format', 'stream-json',
    '--verbose', '--permission-prompts', 'none', '--permission-mode', 'acceptEdits', '--model', MODEL]);
  assert.equal(run.cwd, fixture.cwd);
  assert.equal(run.configDir, fixture.profile);
  assert.equal(run.baseUrl, 'http://127.0.0.1:9');
  assert.equal(run.keyHash, (await import('node:crypto')).createHash('sha256').update(fixture.marker).digest('hex'));
  assert.deepEqual(run.envNames.filter((name) => /^(CLAUDE|ANTHROPIC|NODE)/.test(name)), ['ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'CLAUDE_CONFIG_DIR']);
  // The key is in no argv.
  assert.doesNotMatch((await readFile(`/proc/${run.pid}/cmdline`, 'utf8')), new RegExp(fixture.marker));
  assert.ok(await until(async () => (await registryRecord(fixture.profile, run.pid).catch(() => null))?.messagingSocketPath));
  // A second open while it runs starts nothing: the session is live.
  assert.equal((await wake.wake(row, { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'live');
  assert.equal((await fixture.runs()).length, 1);
  await sendTo(await registryRecord(fixture.profile, run.pid));
  assert.ok(await until(() => !alive(run.pid), 5000), 'the process ends after the turn and the grace');
  assert.equal(await fixture.ended(), 1);
  assert.ok(await until(() => !wake.running()));
  // Its registry record is gone, so a new wake starts again.
  assert.equal((await wake.wake(row, { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'opened');
  assert.ok(await until(async () => (await fixture.runs()).length === 2));
  assert.ok(await until(async () => await fixture.ended() === 2, 5000), 'no message: it ends after idleMs');
  assert.ok(logs.some((line) => /no message came/.test(line)), logs.join('\n'));
  assert.doesNotMatch(JSON.stringify([reply, logs, await fixture.runs()]), new RegExp(fixture.marker));
});

test('a wake refuses another profile, a live process, a gone folder, an unknown mode, and the seventh wake in an hour', linux, async (t) => {
  const fixture = await setup(t);
  const logs = [];
  let offset = 0;
  const wake = wakeFor(fixture, logs, { idleMs: 100, now: () => Date.now() + offset });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const args = { appDir: fixture.appDir, configDir: fixture.profile, config };
  const message = async (row, options = args) => { const reply = await wake.wake(row, options); return reply.result === 'refused' ? reply.message : reply.result; };
  assert.equal(await message(desktopRow(fixture), { ...args, configDir: path.join(fixture.home, 'other') }), 'The wake config is for another Claude profile.');
  assert.equal(await message(desktopRow(fixture, { cwd: path.join(fixture.home, 'gone') })), 'The session folder is gone.');
  assert.equal(await message(desktopRow(fixture, { permissionMode: 'yolo' })), 'ASB does not know the permission mode of this session.');
  assert.equal(await message(desktopRow(fixture, { model: '' })), 'ASB does not know the model of this session.');
  assert.equal(await message(desktopRow(fixture, { cliSessionIds: [] })), 'ASB cannot wake this session.');
  assert.equal(await message(desktopRow(fixture), { ...args, appDir: path.join(fixture.home, 'no-app') }),
    'The Claude app has no Claude Code binary to wake this session.');
  // Any live process of the session: the app's (by its host ID), or a claude argv with one of its IDs.
  const holder = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  t.after(() => holder.kill());
  await once(holder, 'spawn');
  const appRow = desktopRow(fixture);
  await writeFile(path.join(fixture.profile, 'sessions', `${holder.pid}.json`), JSON.stringify({ pid: holder.pid, procStart: await processStart(holder.pid),
    sessionId: randomUUID(), hostSessionId: appRow.externalId, name: 'app', entrypoint: 'claude-desktop-3p' }));
  assert.equal(await message(appRow), 'live');
  const argvRow = desktopRow(fixture);
  await mkdir(path.join(fixture.procDir, '42'));
  await writeFile(path.join(fixture.procDir, '42', 'cmdline'), ['/opt/claude', '--resume', argvRow.cliSessionIds[0].toUpperCase()].join('\0'));
  assert.equal(await message(argvRow), 'live');
  assert.equal((await fixture.runs()).length, 0);
  // A bad key file is refused and its text is never shown.
  await chmod(path.join(fixture.asbDir, 'wake-key'), 0o644);
  assert.equal(await message(desktopRow(fixture)), 'wake-key must have mode 0600.');
  await chmod(path.join(fixture.asbDir, 'wake-key'), 0o600);
  const row = desktopRow(fixture);
  for (let index = 0; index < 6; index++) {
    assert.equal(await message(row), 'opened');
    assert.ok(await until(async () => await fixture.ended() === index + 1, 5000));
    const { pid } = (await fixture.runs()).at(-1);
    assert.ok(await until(() => !alive(pid)));
    await delay(50);
  }
  assert.equal(await message(row), 'ASB woke this session 6 times in the last hour.');
  offset += 3_600_000;
  assert.equal(await message(row), 'opened');
  assert.doesNotMatch(JSON.stringify(logs), new RegExp(fixture.marker));
});

test('another process of the session ends the hidden one as soon as its turn ends', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ turnMs: 800 }));
  const wake = wakeFor(fixture, [], { graceMs: 4000, idleMs: 60_000 });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const row = desktopRow(fixture);
  assert.equal((await wake.wake(row, { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'opened');
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [{ pid }] = await fixture.runs();
  assert.ok(await until(async () => (await registryRecord(fixture.profile, pid).catch(() => null))?.messagingSocketPath));
  await sendTo(await registryRecord(fixture.profile, pid));
  // The app starts a second process on the same session during the turn.
  const holder = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  t.after(() => holder.kill());
  await once(holder, 'spawn');
  await writeFile(path.join(fixture.profile, 'sessions', `${holder.pid}.json`), JSON.stringify({ pid: holder.pid, procStart: await processStart(holder.pid),
    sessionId: row.cliSessionIds[0], hostSessionId: row.externalId, name: 'app', entrypoint: 'claude-desktop-3p' }));
  const start = Date.now();
  assert.ok(await until(() => !alive(pid), 3000), 'ends at the turn result, not after the 4 s grace');
  assert.ok(Date.now() - start < 3000);
});

test('a message that shows only in the registry status at first keeps the process past the idle time', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ quietMs: 3000 }));
  const logs = [];
  const wake = wakeFor(fixture, logs, { idleMs: 1500 });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  assert.equal((await wake.wake(desktopRow(fixture), { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'opened');
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [{ pid }] = await fixture.runs();
  assert.ok(await until(async () => (await registryRecord(fixture.profile, pid).catch(() => null))?.messagingSocketPath));
  await sendTo(await registryRecord(fixture.profile, pid));
  assert.ok(await until(() => !alive(pid), 8000));
  assert.deepEqual(logs.map((line) => line.replace(/^session \S+ /, '')).slice(1), ['ends: the turn ended.']);
});

test('a stopping hidden process is never live: a wake waits for its exit, then starts a new one', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ exitDelayMs: 1000 }));
  const logs = [];
  const wake = wakeFor(fixture, logs, { idleMs: 20_000 });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const args = { appDir: fixture.appDir, configDir: fixture.profile, config };
  const row = desktopRow(fixture);
  assert.equal((await wake.wake(row, args)).result, 'opened');
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [{ pid }] = await fixture.runs();
  assert.ok(await until(async () => (await registryRecord(fixture.profile, pid).catch(() => null))?.messagingSocketPath));
  // In the grace after the turn it still takes messages.
  await sendTo(await registryRecord(fixture.profile, pid));
  assert.equal((await wake.wake(row, args)).result, 'live');
  assert.ok(await until(() => logs.some((line) => /ends: the turn ended/.test(line)), 5000));
  // Its stdin is closed, but it runs and keeps its registry record: no live answer, no second process.
  assert.ok(alive(pid));
  assert.ok(await registryRecord(fixture.profile, pid));
  assert.deepEqual(await wake.wake(row, args), { result: 'refused', message: 'It is stopping. Try again in a moment.', code: 'busy' });
  assert.ok(await until(() => !alive(pid), 5000));
  assert.ok(await until(async () => (await wake.wake(row, args)).result === 'opened', 3000));
  assert.ok(await until(async () => (await fixture.runs()).length === 2));
  assert.equal((await fixture.runs()).length, 2);
});

test('the hidden process ends when the engine process ends', linux, async (t) => {
  const fixture = await setup(t);
  const script = `
    import { createDesktopWake, readWakeConfig } from ${JSON.stringify(new URL('../src/desktop-wake.mjs', import.meta.url).href)};
    const wake = createDesktopWake({ platform: 'linux', env: { PATH: process.env.PATH, HOME: ${JSON.stringify(fixture.home)} },
      homeDir: ${JSON.stringify(fixture.home)}, dir: ${JSON.stringify(fixture.asbDir)}, procDir: ${JSON.stringify(fixture.procDir)}, idleMs: 600_000, log: () => {} });
    const config = await readWakeConfig({ dir: ${JSON.stringify(fixture.asbDir)} });
    const reply = await wake.wake({ externalId: 'local_${randomUUID()}', cwd: ${JSON.stringify(fixture.cwd)}, cliSessionIds: ['${randomUUID()}'],
      permissionMode: 'default', model: '${MODEL}' }, { appDir: ${JSON.stringify(fixture.appDir)}, configDir: ${JSON.stringify(fixture.profile)}, config });
    process.stdout.write(reply.result + '\\n');
    setInterval(() => {}, 1000);`;
  const engine = spawn(process.execPath, ['--input-type=module', '-e', script], { stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => engine.kill('SIGKILL'));
  let output = '';
  engine.stdout.on('data', (chunk) => { output += chunk; });
  engine.stderr.on('data', (chunk) => { output += chunk; });
  assert.ok(await until(() => output.includes('opened')), output);
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [{ pid }] = await fixture.runs();
  assert.ok(alive(pid));
  engine.kill('SIGKILL');
  assert.ok(await until(() => !alive(pid), 5000), 'the stdin pipe closes with the engine');
  assert.doesNotMatch(output, new RegExp(fixture.marker));
});

// The engine routes: the agent open, the board resume, canWake, the scope rules, and the key in no output of any of them.
async function engine(t, fixture, { wake, threads, sourceOverrides = {}, serverOptions = {} } = {}) {
  const sources = [{ id: claude, provider: claude, enabled: true, label: 'Claude', builtin: true, dataDir: fixture.appDir,
    projectsDir: path.join(fixture.profile, 'projects'), ...sourceOverrides }];
  const opened = [];
  const server = createSwitchboardServer({ sourceToken: 'token', pendingStatePath: false, palettePath: false,
    machineIdentity: () => ({ machineId: '1234567890abcdef', machineName: 'test' }), referenceScopes: () => () => 'ab'.repeat(16),
    sourceRegistry: { read: async () => sources }, desktopWake: wake,
    loadDashboard: async ({ machine, workingStarts, rowCache }) => buildSwitchboardDashboard(threads, [], Date.now(), machine, workingStarts, rowCache),
    openThread: async (target) => { opened.push(target.id); return { opened: true }; },
    sessionResume: { platform: 'linux', procDir: fixture.procDir, findExecutable: (name) => `/fake/${name}` }, ...serverOptions });
  const base = `http://127.0.0.1:${await listen(server)}`;
  t.after(() => close(server));
  const texts = [];
  const post = async (route, body, headers = {}) => {
    const response = await fetch(base + route, { method: 'POST', headers: { origin: base, 'x-asb-source-token': 'token', ...headers }, body: JSON.stringify(body) });
    const text = await response.text();
    texts.push(text);
    return { status: response.status, body: JSON.parse(text) };
  };
  const dashboard = async () => {
    const text = await (await fetch(`${base}/api/dashboard?force=1`)).text();
    texts.push(text);
    return JSON.parse(text);
  };
  return { base, post, dashboard, opened, texts, server };
}

const thread = (fixture, overrides = {}) => {
  const externalId = `local_${randomUUID()}`;
  return { id: `${claude}:${externalId}`, externalId, provider: claude, source: claude, sourceId: claude, title: 'Made-up wake task',
    cwd: fixture.cwd, cliSessionId: randomUUID(), priorCliSessionIds: [], permissionMode: 'plan', model: MODEL,
    updatedAtMs: Date.now() - 60_000, ...overrides };
};

test('asb agent open-session wakes a closed local Desktop row, waits for its inbox, and prints its live send name', linux, async (t) => {
  const fixture = await setup(t);
  const logs = [];
  const wake = wakeFor(fixture, logs, { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const { post, dashboard, opened, texts, base, server } = await engine(t, fixture, { wake, threads: [target] });
  const rows = (await dashboard()).threads;
  assert.deepEqual([rows[0].canWake, rows[0].canResume, rows[0].canOpen], [true, undefined, true]);
  assert.equal(server.hasRunningWake(), false);
  assert.ok(!('canWake' in exportLocalSessions({ threads: rows }, {}).rows[0]));
  const openCli = await agentCli(t, base, fixture.profile, texts);
  const cli = (...args) => openCli(`${claude}/${target.externalId}`, ...args);
  assert.deepEqual(await cli('--wait', '10'), { code: 0, output: 'live: wake-fake' });
  assert.equal(server.hasRunningWake(), true);
  assert.deepEqual(opened, [], 'the app was not opened');
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  assert.deepEqual(runs[0].args.slice(-4), ['--permission-mode', 'plan', '--model', MODEL]);
  // While it lives, an open answers live with the same name and starts nothing.
  assert.deepEqual(await cli(), { code: 0, output: 'live: wake-fake' });
  const again = await post('/api/agent/open-session', { reference: `${claude}/${target.externalId}` });
  assert.equal(again.body.result, 'live');
  assert.equal((await fixture.runs()).length, 1);
  // The board's own Open keeps opening the app; only a resume open wakes.
  await sendTo(await registryRecord(fixture.profile, runs[0].pid));
  assert.ok(await until(() => !alive(runs[0].pid), 5000));
  const board = await post(`/api/threads/${encodeURIComponent(target.id)}/open`, { via: 'resume' });
  assert.deepEqual([board.status, board.body.method], [200, 'wake']);
  assert.ok(await until(async () => (await fixture.runs()).length === 2));
  await post(`/api/threads/${encodeURIComponent(target.id)}/open`, {});
  assert.deepEqual(opened, [target.id]);
  wake.close();
  const group = JSON.stringify(exportLocalSessions(await dashboard(), {}));
  assert.doesNotMatch(JSON.stringify([texts, logs, group]), new RegExp(fixture.marker));
});

test('without the wake config, for another profile, or off Linux, a Desktop row opens in the app as before', linux, async (t) => {
  for (const variant of ['no-config', 'other-profile', 'win32']) {
    const fixture = await setup(t, variant === 'other-profile' ? { configDir: path.join(os.tmpdir(), 'asb-other-profile') } : {});
    if (variant === 'no-config') await rm(path.join(fixture.asbDir, 'wake.json'));
    const wake = wakeFor(fixture, [], variant === 'win32' ? { platform: 'win32' } : {});
    const target = thread(fixture);
    const { post, dashboard, opened } = await engine(t, fixture, { wake, threads: [target] });
    assert.equal((await dashboard()).threads[0].canWake, undefined, variant);
    const reply = await post('/api/agent/open-session', { reference: `${claude}/${target.externalId}` });
    assert.equal(reply.body.result, 'opened', variant);
    assert.deepEqual(opened, [target.id], variant);
    assert.equal((await post(`/api/threads/${encodeURIComponent(target.id)}/open`, { via: 'resume' })).status, 500, variant);
    assert.equal((await fixture.runs()).length, 0, variant);
  }
});

test('a woken Desktop session stays one Working row: its hidden process adds no CLI row', linux, async (t) => {
  const fixture = await setup(t);
  const nowMs = Date.now();
  const localId = `local_${randomUUID()}`;
  const cliSessionId = randomUUID();
  await mkdir(path.join(fixture.appDir, 'claude-code-sessions'), { recursive: true });
  await writeFile(path.join(fixture.appDir, 'claude-code-sessions', `${localId}.json`), JSON.stringify({ sessionId: localId, cliSessionId,
    title: 'Made-up desktop task', cwd: fixture.cwd, model: MODEL, permissionMode: 'acceptEdits', createdAt: nowMs - 120_000, lastActivityAt: nowMs - 2000 }));
  await mkdir(path.join(fixture.profile, 'projects', 'work'), { recursive: true });
  await writeFile(path.join(fixture.profile, 'projects', 'work', `${cliSessionId}.jsonl`), `${JSON.stringify({ type: 'user', timestamp: new Date(nowMs - 2000).toISOString(),
    sessionId: cliSessionId, cwd: fixture.cwd, entrypoint: 'claude-desktop', message: { role: 'user', content: 'Made-up prompt' } })}\n`);
  const holder = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  t.after(() => holder.kill());
  await once(holder, 'spawn');
  await writeFile(path.join(fixture.profile, 'sessions', `${holder.pid}.json`), JSON.stringify({ pid: holder.pid, procStart: await processStart(holder.pid),
    sessionId: cliSessionId, name: 'wake-fake', cwd: fixture.cwd, entrypoint: 'sdk-cli', kind: 'print', startedAt: nowMs - 3000, status: 'busy',
    peerProtocol: 1, messagingSocketPath: path.join(fixture.profile, 'sessions', 'x.sock') }));
  const { threads } = await loadSwitchboardClaudeThreads({ appDir: fixture.appDir, projectsDir: path.join(fixture.profile, 'projects'), nowMs, platform: 'linux' });
  assert.deepEqual(threads.map((item) => item.externalId), [localId]);
  const board = buildSwitchboardDashboard(threads, [], nowMs);
  assert.deepEqual(board.threads.map((row) => [row.surface, row.state]), [['app', 'working']]);
});

test('ownedProcess names only a running child that ASB started: not a stopping, an exited, or an unknown one', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ exitDelayMs: 1000 }));
  const logs = [];
  const wake = wakeFor(fixture, logs, { idleMs: 20_000 });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const row = desktopRow(fixture);
  const [id] = row.cliSessionIds;
  assert.equal(wake.ownedProcess(randomUUID()), null, 'unknown ID');
  assert.equal(wake.hold(randomUUID()), false);
  assert.equal((await wake.wake(row, { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'opened');
  assert.ok(await until(async () => (await fixture.runs()).length === 1));
  const [{ pid }] = await fixture.runs();
  assert.deepEqual(wake.ownedProcess(id), { pid });
  assert.deepEqual(wake.ownedProcess(id.toUpperCase()), { pid });
  assert.ok(await until(async () => (await registryRecord(fixture.profile, pid).catch(() => null))?.messagingSocketPath));
  await sendTo(await registryRecord(fixture.profile, pid));
  assert.ok(await until(() => logs.some((line) => /ends: the turn ended/.test(line)), 5000));
  // Stopping: it still runs with its registry record, but it is not owned now.
  assert.ok(alive(pid));
  assert.ok(await registryRecord(fixture.profile, pid));
  assert.equal(wake.ownedProcess(id), null, 'stopping child');
  assert.equal(wake.hold(id), false);
  assert.ok(await until(() => !alive(pid), 5000));
  assert.equal(wake.ownedProcess(id), null, 'exited child');
});

test('the 21st wake in an hour over different sessions is refused', linux, async (t) => {
  const fixture = await setup(t);
  let offset = 0;
  // A small stand-in process for each start: it ends when its stdin closes. No claude binary runs.
  const wake = wakeFor(fixture, [], { idleMs: 100, now: () => Date.now() + offset,
    spawn: (_file, _args, options) => spawn('cat', [], { ...options, stdio: ['pipe', 'pipe', 'ignore'] }) });
  t.after(() => wake.close());
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const args = { appDir: fixture.appDir, configDir: fixture.profile, config };
  for (let index = 0; index < WAKES_PER_HOUR_ALL; index++) assert.equal((await wake.wake(desktopRow(fixture), args)).result, 'opened', `wake ${index + 1}`);
  const refused = await wake.wake(desktopRow(fixture), args);
  assert.deepEqual(refused, { result: 'refused', code: 'limit',
    message: 'ASB woke 20 sessions in the last hour. Open the session in the app, or try again later.' });
  offset += 3_600_000;
  assert.equal((await wake.wake(desktopRow(fixture), args)).result, 'opened');
});

// A board with phone messages on and a stand-in relay: each bound write goes to the bound socket, as the relay writes to the session.
// `asb agent open-session` against a stand-in instance that passes the agent routes on to the engine at `base`.
async function agentCli(t, base, configDir, texts) {
  const home = await folder(t);
  const proxy = http.createServer(async (request, response) => {
    response.setHeader('content-type', 'application/json');
    if (request.url === '/api/agent/status') return response.end(JSON.stringify({ apiVersion: 1, ok: true, pid: process.pid, mode: 'service', appVersion: '1',
      rootDir: home, sourcesPath: home, sourcesRevision: 'a'.repeat(64), backendRevision: null, ui: { clients: [] } }));
    let text = '';
    for await (const chunk of request) text += chunk;
    const reply = await fetch(base + request.url, { method: 'POST', headers: { origin: base, 'x-asb-source-token': 'token' }, body: text });
    const body = await reply.text();
    texts.push(body);
    response.end(body);
  });
  const port = await listen(proxy);
  t.after(() => close(proxy));
  await mkdir(path.join(home, 'asb'), { mode: 0o700 });
  await writeFile(path.join(home, 'asb/service.json'), JSON.stringify({ schema: 1, pid: process.pid, port, sourceToken: 'a'.repeat(64) }), { mode: 0o600 });
  return async (reference, ...args) => {
    const child = spawn(process.execPath, ['scripts/asb-agent.mjs', 'open-session', reference, ...args],
      { env: { HOME: home, XDG_RUNTIME_DIR: home, CLAUDE_CONFIG_DIR: configDir } });
    let output = '';
    child.stdout.on('data', (chunk) => { output += chunk; });
    child.stderr.on('data', (chunk) => { output += chunk; });
    const [code] = await once(child, 'close');
    texts.push(output);
    return { code, output: output.trim() };
  };
}

async function messaging(t, fixture, { wake, threads, wakeWaitMs } = {}) {
  const writes = [];
  const machineRelay = { running: () => true, deliverBoundPhone: async (binding, _sender, message) => {
    writes.push(binding);
    await new Promise((resolve, reject) => {
      const connection = net.connect(binding.messagingSocketPath, () => connection.end(message.text));
      connection.on('error', reject);
      connection.on('close', resolve);
    });
    return { outcome: 'submitted' };
  } };
  const board = await engine(t, fixture, { wake, threads, serverOptions: { messageReady: () => true, machineRelay, ...(wakeWaitMs ? { wakeWaitMs } : {}) } });
  const send = async (target, text) => {
    const startedAtMs = Date.now();
    const reply = await board.post(`/api/threads/${encodeURIComponent(target.id)}/message`, { messageId: randomBytes(16).toString('hex'), text });
    return { ...reply, elapsedMs: Date.now() - startedAtMs };
  };
  return { ...board, send, writes };
}
const messages = async (fixture) => (await readFile(path.join(fixture.home, 'messages.jsonl'), 'utf8').catch(() => ''))
  .trim().split('\n').filter(Boolean).map(JSON.parse);

test('a board send to a closed Desktop row wakes it once and sends, and a bind in the grace holds the process', linux, async (t) => {
  const fixture = await setup(t);
  const logs = [];
  const wake = wakeFor(fixture, logs, { graceMs: 1500, idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const [row] = (await board.dashboard()).threads;
  assert.deepEqual([row.canWake, row.canMessage, row.messageReason, row.canAttach], [true, true, undefined, true]);
  // The connector summary: no app-not-started for a row that ASB can wake.
  const [summary] = boardSummary(await board.dashboard()).sessions;
  assert.deepEqual([summary.can_message, summary.message_reason], [true, undefined]);
  const reply = await board.send(target, 'Made-up relay fourteen');
  assert.deepEqual([reply.status, reply.body], [200, { sent: true }]);
  t.diagnostic(`board send to sent with the fake binary: ${reply.elapsedMs} ms`);
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  const sent = await messages(fixture);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].pid, runs[0].pid);
  assert.match(sent[0].text, /Made-up relay fourteen/);
  // The binding names the hidden process and has no host ID: the relay checks that key against the record.
  assert.equal(board.writes[0].pid, runs[0].pid);
  assert.equal(Object.hasOwn(board.writes[0], 'hostSessionId'), false);
  // C1: a bind in the grace after the turn holds the process past that grace, so a later delivery starts a turn.
  // The turn result comes about 50 ms after the message; the grace runs from then.
  await delay(700);
  const bound = await board.server.bindMemberTarget({ reference: row.reference, msgId: randomUUID(), remainingMs: 10_000 });
  assert.equal(bound.ok, true, JSON.stringify(bound));
  await delay(1300);
  assert.deepEqual(wake.ownedProcess(target.cliSessionId), { pid: runs[0].pid }, 'still owned after the first grace');
  await sendTo(bound.binding);
  assert.ok(await until(async () => (await messages(fixture)).length === 2));
  assert.equal((await registryRecord(fixture.profile, runs[0].pid)).status, 'busy');
  assert.ok(await until(() => logs.some((line) => /ends: the turn ended/.test(line)), 5000));
  assert.equal((await fixture.runs()).length, 1);
  assert.doesNotMatch(JSON.stringify([board.texts, logs]), new RegExp(fixture.marker));
});

test('a Bridge resolve-bound for a closed Desktop row wakes it and binds the hidden process', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await engine(t, fixture, { wake, threads: [target] });
  const [row] = (await board.dashboard()).threads;
  // The sending Codex task: one live Bridge receiver record in the same Claude profile.
  const holder = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' });
  t.after(() => holder.kill());
  await once(holder, 'spawn');
  const caller = randomUUID();
  await writeFile(path.join(fixture.profile, 'sessions', `${holder.pid}.json`), JSON.stringify({ pid: holder.pid, procStart: await processStart(holder.pid),
    sessionId: caller, name: 'made-up-codex', entrypoint: 'codex-asb-bridge', messagingSocketPath: path.join(fixture.profile, 'sessions', 'codex.sock') }));
  const msgId = randomUUID();
  const reply = await board.post('/api/agent/resolve-bound', { caller: { runtimeSessionId: caller, configDir: fixture.profile }, msgId,
    reference: row.reference, remainingMs: 10_000, hostCheck: true });
  assert.equal(reply.body.ok, true, JSON.stringify(reply.body));
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  const record = await registryRecord(fixture.profile, runs[0].pid);
  assert.deepEqual([reply.body.binding.pid, reply.body.binding.messagingSocketPath, reply.body.binding.runtimeSessionId, reply.body.binding.msgId],
    [runs[0].pid, record.messagingSocketPath, target.cliSessionId, msgId]);
  assert.equal(Object.hasOwn(reply.body.binding, 'hostSessionId'), false);
});

test('a member send (/peer/v1/message) to a closed Desktop row wakes it and sends', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  await board.dashboard();
  const reply = await board.server.messageMember(target.id, { messageId: randomBytes(16).toString('hex'), text: 'Made-up member text' },
    { id: 'phone-1', name: 'Pixel 9' }, null, true);
  assert.deepEqual(reply, { status: 200, body: { sent: true } });
  assert.equal((await fixture.runs()).length, 1);
  assert.deepEqual((await messages(fixture)).map((item) => /Made-up member text/.test(item.text)), [true]);
});

test('a second send during the wake starts no second process', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ listenDelayMs: 400 }));
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  await board.dashboard();
  const replies = await Promise.all([board.send(target, 'Made-up first'), board.send(target, 'Made-up second')]);
  assert.deepEqual(replies.map((reply) => [reply.status, reply.body]), [[200, { sent: true }], [200, { sent: true }]]);
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  assert.deepEqual((await messages(fixture)).map((item) => item.pid), [runs[0].pid, runs[0].pid]);
});

test('a send waits while the hidden process stops, then wakes it again inside the budget', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ exitDelayMs: 1500 }));
  const logs = [];
  const wake = wakeFor(fixture, logs, { graceMs: 200, idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  await board.dashboard();
  assert.equal((await board.send(target, 'Made-up first')).status, 200);
  assert.ok(await until(() => logs.some((line) => /ends: the turn ended/.test(line)), 5000));
  const [first] = await fixture.runs();
  assert.ok(alive(first.pid), 'stopping, not ended');
  const reply = await board.send(target, 'Made-up second');
  assert.deepEqual([reply.status, reply.body], [200, { sent: true }]);
  assert.ok(reply.elapsedMs >= 500, `${reply.elapsedMs} ms: it waited for the exit`);
  const runs = await fixture.runs();
  assert.equal(runs.length, 2);
  assert.deepEqual((await messages(fixture)).map((item) => item.pid), [first.pid, runs[1].pid]);
});

test('a send refuses with one clear text when the budget ends, and when the process stops before it takes the message', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ listenDelayMs: 4000 }));
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target], wakeWaitMs: 1500 });
  await board.dashboard();
  const late = await board.send(target, 'Made-up late');
  assert.deepEqual([late.status, late.body], [409, { error: 'ASB could not start this session in time. Try again in a moment.' }]);
  assert.ok(late.elapsedMs >= 1250 && late.elapsedMs < 4000, `${late.elapsedMs} ms`);
  assert.equal((await fixture.runs()).length, 1);
  assert.deepEqual(await messages(fixture), []);
  // A process that ends before its socket comes (here a crash after 300 ms) is not started again by the same send.
  const quick = await setup(t);
  await writeFile(path.join(quick.home, 'mode.json'), JSON.stringify({ listenDelayMs: 4000, crashMs: 300 }));
  const quickWake = wakeFor(quick, [], { idleMs: 20_000 });
  t.after(() => quickWake.close());
  const quickTarget = thread(quick);
  const quickBoard = await messaging(t, quick, { wake: quickWake, threads: [quickTarget] });
  await quickBoard.dashboard();
  const stopped = await quickBoard.send(quickTarget, 'Made-up stopped');
  assert.deepEqual([stopped.status, stopped.body], [409, { error: 'The session stopped before it took the message. Try again in a moment.' }]);
  assert.equal((await quick.runs()).length, 1);
});

test('at the wake limit a send gets the limit text at once and starts nothing', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 100 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  await board.dashboard();
  const config = await readWakeConfig({ dir: fixture.asbDir });
  const sameRow = { externalId: target.externalId, cwd: target.cwd, cliSessionIds: [target.cliSessionId], permissionMode: 'plan', model: MODEL };
  for (let index = 0; index < 6; index++) {
    assert.equal((await wake.wake(sameRow, { appDir: fixture.appDir, configDir: fixture.profile, config })).result, 'opened');
    assert.ok(await until(async () => await fixture.ended() === index + 1, 5000));
    const { pid } = (await fixture.runs()).at(-1);
    assert.ok(await until(() => !alive(pid)));
    await delay(50);
  }
  const capped = await board.send(target, 'Made-up capped');
  assert.deepEqual([capped.status, capped.body], [409, { error: 'ASB woke this session 6 times in the last hour.' }]);
  assert.ok(capped.elapsedMs < 1000, `${capped.elapsedMs} ms`);
  assert.equal((await fixture.runs()).length, 6);
  assert.deepEqual(await messages(fixture), []);
});

test('without the wake config a Desktop row keeps the not-live reason, text, and connector reason', linux, async (t) => {
  const fixture = await setup(t);
  await rm(path.join(fixture.asbDir, 'wake.json'));
  const wake = wakeFor(fixture, []);
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const [row] = (await board.dashboard()).threads;
  assert.deepEqual([row.canWake, row.canMessage, row.messageReason, row.canAttach], [undefined, false, 'not-live', undefined]);
  const [summary] = boardSummary(await board.dashboard()).sessions;
  assert.deepEqual([summary.can_message, summary.message_reason], [false, 'app-not-started']);
  const reply = await board.send(target, 'Made-up text');
  assert.deepEqual([reply.status, reply.body], [409, { error: 'Open the session on the PC to send a message.' }]);
  assert.equal((await fixture.runs()).length, 0);
});

// The member side of an exact send from another machine (src/machine-relay.mjs, /peer/v2/resolve-session and /peer/v2/deliver), with
// the engine's own binder and a stand-in relay process: its bound write goes to the bound socket, as relay.js writes to the session.
const OTHER_MACHINE = 'fedcba9876543210';
// A relay supervisor of machine `self` in a group with `other`, with a stand-in relay process: its bound write goes to the bound socket.
async function standInRelay(t, { self, other, request = async () => { throw new Error('offline'); }, bindTarget }) {
  const dir = await folder(t);
  await mkdir(path.join(dir, 'bridge', 'dist'), { recursive: true });
  await mkdir(path.join(dir, 'bin'));
  await writeFile(path.join(dir, 'bridge', 'dist', 'relay.js'), '');
  for (const name of ['bun', 'cat']) await writeFile(path.join(dir, 'bin', name), '#!/bin/sh\n', { mode: 0o755 });
  const writes = [];
  const relayServer = http.createServer(async (request, response) => {
    let text = '';
    for await (const chunk of request) text += chunk;
    response.setHeader('content-type', 'application/json');
    if (request.method !== 'POST' || request.url !== '/deliver-bound') return response.end(JSON.stringify({ peers: [] }));
    const { binding, message } = JSON.parse(text);
    writes.push(binding);
    await new Promise((resolve, reject) => {
      const connection = net.connect(binding.messagingSocketPath, () => connection.end(message.text));
      connection.on('error', reject);
      connection.on('close', resolve);
    });
    response.end(JSON.stringify({ outcome: 'submitted' }));
  });
  const port = await listen(relayServer);
  t.after(() => close(relayServer));
  const states = [{ online: true, member: { ...other, certFingerprint: other.machineId + 'f'.repeat(48),
    addresses: [{ kind: 'lan', address: '10.0.0.2' }], port: 4630 } }];
  const group = { states, self: () => self, selfName: () => self.name, peerStates: () => states, tls: async () => ({}) };
  const relay = createRelaySupervisor({ group, port: 4659, sourceToken: 'token', root: dir, platform: 'linux', log: () => {}, firstLineMs: 2000, stopMs: 50,
    env: { PATH: path.join(dir, 'bin'), XDG_RUNTIME_DIR: path.join(dir, 'run') }, request, ...(bindTarget ? { bindTarget } : {}),
    spawn: () => {
      const child = new EventEmitter();
      Object.assign(child, { stdin: new PassThrough(), stdout: new PassThrough(), exitCode: null, signalCode: null });
      child.kill = () => { setImmediate(() => { child.exitCode = 0; child.stdout.end(); child.emit('exit', 0, null); }); return true; };
      setImmediate(() => child.stdout.write(`${JSON.stringify({ port, token: 'e'.repeat(64) })}\n`));
      return child;
    } });
  t.after(() => relay.stop());
  await relay.start();
  assert.equal(relay.running(), true);
  return { relay, writes };
}

async function memberRelay(t, board) {
  const { relay, writes } = await standInRelay(t, { self: { machineId: '1234567890abcdef', name: 'test' }, other: { machineId: OTHER_MACHINE, name: 'other' },
    bindTarget: (request) => board.server.bindMemberTarget(request) });
  const caller = OTHER_MACHINE + 'f'.repeat(48);
  const targetOf = (row) => { const { sourceId, scopeTag, type, appId } = parseReference(row.reference); return { sourceId, scopeTag, type, appId }; };
  const resolve = (row) => relay.peerResolveExact({ api: 2, target: targetOf(row) }, caller);
  const deliver = async (row, text, remainingMs = 9_000) => {
    const msgId = randomUUID();
    const startedAtMs = Date.now();
    const reply = await relay.peerDeliverExact({ api: 2, target: targetOf(row), message: { msgId, text, hopChain: [] }, remainingMs,
      sender: { machineId: OTHER_MACHINE, sessionId: randomUUID(), name: 'made-up-codex', mode: 'prompting', agent: 'codex' } }, caller);
    return { ...reply, msgId, elapsedMs: Date.now() - startedAtMs };
  };
  return { resolve, deliver, writes, relay };
}

test('another machine resolves a closed Desktop row that ASB can wake as ready, and its deliver wakes it once', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const dashboard = await board.dashboard();
  const [row] = dashboard.threads;
  // The group export (src/machine-group.mjs) copies these two row fields for other machines: the row can take a message.
  assert.deepEqual([row.canMessage, row.messageReason], [true, undefined]);
  assert.equal('canWake' in exportLocalSessions(dashboard, {}).rows[0], false);
  const peer = await memberRelay(t, board);
  // The read-only resolve: ready, and no process starts.
  assert.deepEqual(await peer.resolve(row), { status: 200, body: { api: 2, outcome: 'ready' } });
  await delay(300);
  assert.deepEqual(await fixture.runs(), []);
  assert.equal(wake.ownedProcess(target.cliSessionId), null);
  const reply = await peer.deliver(row, 'Made-up member relay');
  assert.deepEqual(reply.body, { api: 2, msgId: reply.msgId, outcome: 'submitted' });
  t.diagnostic(`member deliver to submitted with the fake binary: ${reply.elapsedMs} ms`);
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  assert.deepEqual((await messages(fixture)).map((item) => [item.pid, /Made-up member relay/.test(item.text)]), [[runs[0].pid, true]]);
  assert.equal(Object.hasOwn(peer.writes[0], 'hostSessionId'), false);
  // While it runs, the resolve is ready through its live record.
  assert.deepEqual(await peer.resolve(row), { status: 200, body: { api: 2, outcome: 'ready' } });
});

test('a member deliver with too little time for the wake is not-sent binding-expired, never unknown', linux, async (t) => {
  const fixture = await setup(t);
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ listenDelayMs: 3000 }));
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const [row] = (await board.dashboard()).threads;
  const peer = await memberRelay(t, board);
  // 6.1 s: 100 ms before the 5.5 s relay write margin. No process starts.
  const short = await peer.deliver(row, 'Made-up short', 6_100);
  assert.deepEqual(short.body, { api: 2, msgId: short.msgId, outcome: 'not-sent', reason: 'binding-expired' });
  assert.deepEqual(await fixture.runs(), []);
  // 7 s: about 1 s to wake, and this process takes 3 s to listen. One process starts; nothing is sent.
  const late = await peer.deliver(row, 'Made-up late', 7_000);
  assert.deepEqual(late.body, { api: 2, msgId: late.msgId, outcome: 'not-sent', reason: 'binding-expired' });
  assert.ok(late.elapsedMs < 2_000, `${late.elapsedMs} ms`);
  assert.equal((await fixture.runs()).length, 1);
  assert.deepEqual(await messages(fixture), []);
  assert.deepEqual(peer.writes, []);
});

test('without the wake config another machine gets not-live from the resolve and the deliver', linux, async (t) => {
  const fixture = await setup(t);
  await rm(path.join(fixture.asbDir, 'wake.json'));
  const wake = wakeFor(fixture, []);
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const dashboard = await board.dashboard();
  const [row] = dashboard.threads;
  assert.deepEqual([row.canMessage, row.messageReason], [false, 'not-live']);
  const peer = await memberRelay(t, board);
  assert.deepEqual(await peer.resolve(row), { status: 200, body: { api: 2, outcome: 'unavailable', reason: 'not-live' } });
  const reply = await peer.deliver(row, 'Made-up text');
  assert.deepEqual(reply.body, { api: 2, msgId: reply.msgId, outcome: 'not-sent', reason: 'not-live' });
  assert.deepEqual(await fixture.runs(), []);
});

// The sending machine (OTHER_MACHINE) of `asb agent open-session` for a session of this test's engine (machine `test`): its engine
// merges the rows of `board` as a member row, and its relay supervisor calls the member routes of `targetRelay` directly. With
// `old`, the target has no v2 routes (an older ASB answers 404).
const TARGET_MACHINE = '1234567890abcdef';
async function senderEngine(t, board, targetRelay, { old = false } = {}) {
  const caller = OTHER_MACHINE + 'f'.repeat(48);
  const requests = [];
  const { relay } = await standInRelay(t, { self: { machineId: OTHER_MACHINE, name: 'other' }, other: { machineId: TARGET_MACHINE, name: 'test' },
    request: async (options) => {
      requests.push(options.path);
      if (options.path === '/peer/v1/peers') return { status: 200, body: { peers: [] } };
      const route = old ? undefined : { '/peer/v2/resolve-session': 'peerResolveExact', '/peer/v2/deliver': 'peerDeliverExact' }[options.path];
      return route ? targetRelay[route](options.body, caller) : { status: 404, body: { error: 'Not found.' } };
    } });
  const member = { machineId: TARGET_MACHINE, name: 'test' };
  const exported = exportLocalSessions(await board.server.dashboardForRequest({ force: true }), member);
  // The group reply adds the scope tag of each row (src/machine-group.mjs); this test engine tags every source with 'ab' * 16.
  const sessions = { ...exported, rows: exported.rows.map((row) => ({ ...row, referenceScope: 'ab'.repeat(16) })) };
  const server = createSwitchboardServer({ sourceToken: 'token', pendingStatePath: false, palettePath: false, dashboardWatchPaths: [],
    machineIdentity: () => ({ machineId: OTHER_MACHINE, machineName: 'other' }), referenceScopes: () => () => 'cd'.repeat(16),
    sourceRegistry: { read: async () => [] }, machineRelay: relay, readClaudeRegistryFolder: async () => [],
    machineGroup: { status: async () => ({ members: [{ ...member, online: true }] }), memberIds: () => [TARGET_MACHINE],
      merge: (dashboard) => mergePeerRows(dashboard, [{ member, sessions, online: true, lastOkAtMs: Date.now() }], { machineId: OTHER_MACHINE, name: 'other' }) },
    loadDashboard: async () => ({ providers: [], threads: [] }) });
  const base = `http://127.0.0.1:${await listen(server)}`;
  t.after(() => close(server));
  // The sending task's Claude profile, where bridge/dist/relay.js writes the proxy rows.
  const configDir = await folder(t);
  await mkdir(path.join(configDir, 'sessions'), { mode: 0o700 });
  const texts = [];
  const cli = await agentCli(t, base, configDir, texts);
  const [row] = (await server.dashboardForRequest({ force: true })).threads;
  // What relay.js does for each row of GET /api/relay/remote-peers: a registry record of a live process, with the proxyName name.
  const writeProxy = async (sessionId, name) => writeFile(path.join(configDir, 'sessions', `${process.pid}.json`),
    JSON.stringify({ pid: process.pid, procStart: await processStart(process.pid), sessionId, entrypoint: 'asb-relay', name }));
  return { relay, row, cli, writeProxy, requests, texts };
}

test('open-session on another machine gives a wake-ready Desktop row one proxy row with no start, and a send to it wakes it once', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const member = await memberRelay(t, board);
  const sender = await senderEngine(t, board, member.relay);
  assert.equal(sender.row.remote, true);
  assert.deepEqual(sender.relay.remotePeers().peers, []);
  const opening = sender.cli(sender.row.reference, '--wait', '10');
  // relay.js reads the new row at its next tick and writes the proxy record.
  assert.ok(await until(() => sender.relay.remotePeers().peers.length === 1));
  const [proxy] = sender.relay.remotePeers().peers;
  assert.deepEqual(proxy, { machineId: TARGET_MACHINE, machineName: 'test', online: true, sessionId: target.cliSessionId, name: 'Made-up wake task',
    agent: 'claude', status: 'idle', remoteControl: false });
  await sender.writeProxy(proxy.sessionId, 'test-made-up-wake-task');
  const { code, output } = await opening;
  assert.deepEqual([code, output.split('\n')], [0, ['live: test-made-up-wake-task',
    'If the session is closed on test, ASB there starts it with no window for one turn when it gets a message.']]);
  // Only the read-only resolve went to the member: nothing started there.
  assert.deepEqual(sender.requests.filter((item) => item !== '/peer/v1/peers'), ['/peer/v2/resolve-session']);
  await delay(300);
  assert.deepEqual(await fixture.runs(), []);
  assert.equal(wake.ownedProcess(target.cliSessionId), null);

  // A native send to the proxy row: relay.js posts it to /api/relay/send; it goes on the exact path and the member's deliver wakes it.
  const reply = await sender.relay.send({ machineId: TARGET_MACHINE, targetSessionId: proxy.sessionId,
    sender: { machineId: OTHER_MACHINE, sessionId: randomUUID(), name: 'made-up-claude', mode: 'prompting', agent: 'claude' },
    message: { msgId: randomUUID(), text: 'Made-up on-demand text', hopChain: [] } });
  assert.deepEqual(reply, { status: 200, body: { ok: true, outcome: 'socket-written' } });
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  assert.deepEqual((await messages(fixture)).map((item) => [item.pid, /Made-up on-demand text/.test(item.text)]), [[runs[0].pid, true]]);
  assert.equal(member.writes.length, 1);
  assert.doesNotMatch(sender.texts.join('\n'), new RegExp(fixture.marker));
});

test('open-session on another machine keeps "Open it on" for a row that cannot wake and for an older member', linux, async (t) => {
  const fixture = await setup(t);
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const member = await memberRelay(t, board);
  // An older member: no ready answer.
  const old = await senderEngine(t, board, member.relay, { old: true });
  assert.deepEqual(await old.cli(old.row.reference, '--wait', '2'), { code: 4, output: 'refused: Open it on test.' });
  assert.deepEqual(old.relay.remotePeers().peers, []);
  // No wake config: the member answers not-live.
  await rm(path.join(fixture.asbDir, 'wake.json'));
  const closed = await senderEngine(t, board, member.relay);
  assert.deepEqual(await closed.cli(closed.row.reference, '--wait', '2'), { code: 4, output: 'refused: Open it on test.' });
  assert.deepEqual(closed.requests.filter((item) => item !== '/peer/v1/peers'), ['/peer/v2/resolve-session']);
  assert.deepEqual(closed.relay.remotePeers().peers, []);
  assert.deepEqual(await fixture.runs(), []);
});

test('a send to an on-demand row whose wake is too slow for the first write tries once more and the text arrives once', linux, async (t) => {
  const fixture = await setup(t);
  // The process listens 3 s after its start: later than the 2.5 s wake time of the first deliver.
  await writeFile(path.join(fixture.home, 'mode.json'), JSON.stringify({ listenDelayMs: 3000 }));
  const wake = wakeFor(fixture, [], { idleMs: 20_000 });
  t.after(() => wake.close());
  const target = thread(fixture);
  const board = await messaging(t, fixture, { wake, threads: [target] });
  const member = await memberRelay(t, board);
  const sender = await senderEngine(t, board, member.relay);
  // What `asb agent open-session` of the member reference asks the relay (the first test runs it through the CLI).
  assert.equal(await sender.relay.openOnDemand({ identity: { ...parseReference(sender.row.reference), reference: sender.row.reference },
    sessionIds: [target.cliSessionId], name: sender.row.title }), true);
  const reply = await sender.relay.send({ machineId: TARGET_MACHINE, targetSessionId: target.cliSessionId,
    sender: { machineId: OTHER_MACHINE, sessionId: randomUUID(), name: 'made-up-claude', mode: 'prompting', agent: 'claude' },
    message: { msgId: randomUUID(), text: 'Made-up slow wake text', hopChain: [] } });
  assert.deepEqual(reply, { status: 200, body: { ok: true, outcome: 'socket-written' } });
  // The open's resolve, then the first try (binding-expired) and the one retry.
  assert.deepEqual(sender.requests.filter((item) => item !== '/peer/v1/peers'),
    ['/peer/v2/resolve-session', '/peer/v2/resolve-session', '/peer/v2/deliver', '/peer/v2/resolve-session', '/peer/v2/deliver']);
  const runs = await fixture.runs();
  assert.equal(runs.length, 1);
  assert.deepEqual((await messages(fixture)).map((item) => [item.pid, /Made-up slow wake text/.test(item.text)]), [[runs[0].pid, true]]);
  assert.equal(member.writes.length, 1);
});
