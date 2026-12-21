import test from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createSwitchboardServer } from '../src/switchboard.mjs';
import { exportLocalSessions } from '../src/machine-peers.mjs';
import { CLI_SESSION_IDS } from '../src/session-targets.mjs';
import { createPhoneGateway } from '../src/phone-gateway.mjs';
import { listen, close, freePort, tlsTest } from './helpers.mjs';

const claude = 'claude-desktop-code';
const route = '/api/agent/open-session';
function row(provider, surface = 'cli', externalId = randomUUID()) {
  return { provider, surface, sourceId: provider, id: externalId, externalId, chat: true, state: 'idle', cwd: '/private', title: 'Secret' };
}
async function fixture(t, threads, records = [], options = {}) {
  const procDir = await temporaryHome(t);
  const homes = [];
  const calls = [];
  const sources = [claude, 'codex', 'opencode', 'antigravity', 'mcode'].map((provider) => ({ id: provider, provider, enabled: true,
    label: provider, builtin: true, projectsDir: `/config/${provider}/projects`, dataDir: `/profile/${provider}` }));
  const server = createSwitchboardServer({ sourceToken: 'token', pendingStatePath: false, palettePath: false,
    machineIdentity: () => ({ machineId: '1234567890abcdef', machineName: 'test' }), referenceScopes: () => () => 'ab'.repeat(16),
    sourceRegistry: { read: async () => sources }, loadDashboard: async () => ({ providers: [], threads }),
    readClaudeRegistryFolder: async () => records,
    openThread: async (target, options) => { calls.push([target.id, options.activationToken]); return { opened: true }; },
    sessionResume: { platform: 'linux', procDir, stat: async () => ({ isDirectory: () => true }), findExecutable: (name) => `/fake/${name}`,
      spawn: (binary, args, { env }) => {
        homes.push([env.CLAUDE_CONFIG_DIR, env.CODEX_HOME]);
        calls.push([binary, ...args]);
        const child = new EventEmitter();
        child.unref = () => {};
        queueMicrotask(() => child.emit('spawn'));
        return child;
      }, ...options },
  });
  const base = `http://127.0.0.1:${await listen(server)}`;
  t.after(() => close(server));
  const request = (body, token = 'token') => fetch(base + route, { method: 'POST', headers: { origin: base, 'x-asb-source-token': token }, body: JSON.stringify(body) });
  const open = async (target) => {
    const response = await request({ reference: `${target.provider}/${target.externalId}` });
    assert.equal(response.status, 200);
    assert.equal(response.headers.get('cache-control'), 'no-store');
    const value = await response.json();
    assert.doesNotMatch(JSON.stringify(value), /Secret|private|profile/);
    return value;
  };
  const board = async (target, status = 200) => {
    const response = await fetch(`${base}/api/threads/${target.id}/open`, { method: 'POST', headers: { origin: base }, body: JSON.stringify({ via: 'resume' }) });
    const value = await response.json();
    assert.equal(response.status, status, JSON.stringify(value));
    return value;
  };
  return { calls, homes, request, open, board, base, procDir };
}

test('agent route requires a token, strict fields and an 8 KiB body', async (t) => {
  const { request } = await fixture(t, []);
  assert.equal((await request({ reference: 'x' }, '')).status, 403);
  assert.equal((await request({ reference: 'x', sourceId: 'codex' })).status, 400);
  assert.equal((await request({ reference: 'x'.repeat(8192) })).status, 413);
  assert.equal((await (await request({ reference: 'codex/missing' })).json()).result, 'refused');
});

test('app and OpenCode use the normal opener, with both Desktop notes at ten inboxes', async (t) => {
  const targets = [row(claude, 'app', `local_${randomUUID()}`), row('codex', 'app'), row('opencode', 'app', 'ses_abc')];
  const { open, calls } = await fixture(t, targets, Array.from({ length: 10 }, () => ({ entrypoint: 'claude-desktop',
    hostSessionId: `local_${randomUUID()}`, messagingSocketPath: '/socket' })));
  for (const target of targets) {
    const value = await open(target);
    assert.equal(value.result, 'opened', JSON.stringify(value));
    if (target.provider === claude) assert.deepEqual(value.notes, ['Claude Desktop starts it when you select it.',
      'Claude Desktop has 10 live sessions. This open can close an idle one.']);
  }
  assert.equal((await open(targets[0])).code, 'busy');
  assert.deepEqual(calls, targets.map(({ id }) => [id, undefined]));
});

test('CLI resumes use kitty, except Desktop-owned IDs and live sessions even without phone messaging', async (t) => {
  const targets = [row(claude), row('codex'), row('antigravity')];
  const owned = row(claude);
  const app = row(claude, 'app', `local_${randomUUID()}`);
  app[CLI_SESSION_IDS] = [randomUUID(), owned.id];
  const live = [row('antigravity'), { ...row('codex'), state: 'working' }, app];
  const { open, calls, homes } = await fixture(t, [...targets, owned, ...live], [
    { entrypoint: 'agy-asb-bridge', sessionId: live[0].id, messagingSocketPath: '/socket' },
    { entrypoint: 'claude-desktop', hostSessionId: app.id, messagingSocketPath: '/socket' },
  ]);
  assert.equal((await open(owned)).result, 'refused');
  for (const target of live) assert.equal((await open(target)).result, 'live');
  assert.deepEqual(calls, []);
  for (const target of targets) assert.equal((await open(target)).result, 'opened');
  assert.equal(homes[0][0], `/config/${claude}`);
  assert.equal(homes[1][1], '/profile/codex');
  assert.deepEqual(calls.map((args) => args.at(-1)), targets.map(({ id }) => id));
});

async function temporaryHome(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'open-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  return home;
}

tlsTest('phone gateway rejects the agent route before forwarding', async (t) => {
  const home = await temporaryHome(t);
  const gateway = createPhoneGateway({ localPort: await freePort(), settingsPath: path.join(home, 'phone.json'), tlsDir: path.join(home, 'tls'),
    listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }] });
  t.after(() => gateway.stop());
  await gateway.start();
  const port = await freePort();
  const status = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port });
  assert.ok(status.running, status.error);
  const post = async (url, body, token = '') => {
    const request = https.request({ host: '127.0.0.1', port, path: url, method: 'POST', agent: false, rejectUnauthorized: false,
      headers: { authorization: `Bearer ${token}` } });
    request.end(JSON.stringify(body));
    const [response] = await once(request, 'response');
    let text = '';
    for await (const chunk of response) text += chunk;
    return { status: response.statusCode, ...JSON.parse(text) };
  };
  const code = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  const { token } = await post('/phone/v1/pair', { code, deviceName: 'test' });
  assert.ok(token);
  for (const url of ['/phone/v1/agent/open-session', route, '/api/threads/x/open']) {
    assert.equal((await post(url, { via: 'resume' }, token)).status, 404);
  }
  // The phone open route forwards a resume to the engine, which checks the row (no engine runs here).
  assert.equal((await post('/phone/v1/threads/x/open', { via: 'resume' }, token)).status, 502);
});

test('CLI last lines, exit codes, wait validation, and first Send name from a fake runtime', async (t) => {
  const home = await temporaryHome(t);
  const reference = 'codex/example';
  let reply;
  let polls = 0;
  const server = http.createServer(async (request, response) => {
    response.setHeader('content-type', 'application/json');
    const send = (value) => response.end(JSON.stringify({ apiVersion: 1, ok: true, ...value }));
    if (request.url === '/api/agent/status') return send({ pid: process.pid, mode: 'service', appVersion: '1', rootDir: home,
      sourcesPath: home, sourcesRevision: 'a'.repeat(64), backendRevision: null, ui: { clients: [] } });
    let text = '';
    for await (const chunk of request) text += chunk;
    assert.deepEqual(JSON.parse(text), { reference, configDir: home });
    if (request.url === route) return send({ command: 'open-session', ...reply });
    assert.equal(request.url, '/api/agent/resolve-session');
    polls++;
    send({ sendName: 'test-name' });
  });
  const port = await listen(server);
  t.after(() => close(server));
  await mkdir(path.join(home, 'asb'), { mode: 0o700 });
  await writeFile(path.join(home, 'asb/service.json'), JSON.stringify({ schema: 1, pid: process.pid, port, sourceToken: 'a'.repeat(64) }), { mode: 0o600 });
  const run = async (value, code, ...args) => {
    reply = value;
    const child = spawn(process.execPath, ['scripts/asb-agent.mjs', 'open-session', reference, ...args],
      { env: { HOME: home, XDG_RUNTIME_DIR: home, CLAUDE_CONFIG_DIR: home } });
    let output = '', error = '';
    child.stdout.on('data', (chunk) => { output += chunk; });
    child.stderr.on('data', (chunk) => { error += chunk; });
    assert.equal((await once(child, 'close'))[0], code, error || output);
    return output.trim().split('\n').at(-1);
  };
  assert.equal(await run({ result: 'live' }, 0), 'live: no Send name (its name is not unique)');
  assert.equal(await run({ result: 'live', sendName: 'sample' }, 0), 'live: sample');
  assert.equal(await run({ result: 'opened' }, 3), 'opened, not live: it is not live yet');
  assert.equal(await run({ result: 'opened', notes: ['Select it.'] }, 3, '--wait', '0'), 'opened, not live: Select it.');
  assert.equal(await run({ result: 'refused', message: 'busy' }, 4), 'refused: busy');
  for (const seconds of ['-1', '1.5', '61']) await run({}, 2, '--wait', seconds);
  assert.equal(polls, 0);
  const final = JSON.parse(await run({ result: 'opened' }, 0, '--wait', '60', '--json'));
  assert.equal(final.result, 'live');
  assert.equal(final.sendName, 'test-name');
  assert.equal(polls, 1);
});

test('board resume shares live checks, ownership rules and open limits with the agent', async (t) => {
  const agy = { ...row('antigravity'), cliProcessCheckAtMs: Date.now() + 30_000 };
  const live = row('codex');
  const owned = row(claude);
  const desktop = row(claude, 'app', `local_${randomUUID()}`);
  desktop[CLI_SESSION_IDS] = [owned.id];
  const { board, open, procDir, calls } = await fixture(t, [agy, live, owned, desktop]);
  await mkdir(path.join(procDir, '42'));
  await writeFile(path.join(procDir, '42', 'cmdline'), ['/bin/codex', 'resume', live.id].join('\0'));
  assert.equal((await board(live, 500)).detail, 'This session is live in another window.');
  assert.equal((await open(live)).result, 'live');
  assert.equal((await board(owned, 500)).detail, 'ASB cannot open this session.');
  assert.equal(calls.length, 0);
  assert.equal((await board(agy)).method, 'cli-resume');
  assert.equal((await open(agy)).result, 'opened');
  assert.equal((await board(agy)).opened, true);
  assert.equal((await board(agy, 500)).detail, 'busy');
  assert.equal(calls.length, 3);
});

test('only eligible local Linux rows have canResume, also on the phone, never member rows', async (t) => {
  const rows = [row('codex'), row(claude), row('antigravity'), { ...row(claude), chat: false }, { ...row('codex'), archived: true },
    { ...row('antigravity'), isSubagent: true }, { ...row('antigravity'), canFocus: true }, { ...row('codex'), remoteCache: true }];
  const lookups = [];
  const { base } = await fixture(t, rows, [], { findExecutable: (name) => { lookups.push(name); return `/bin/${name}`; } });
  const dashboard = async (query = '', headers = {}) => (await fetch(`${base}/api/dashboard${query}`, { headers })).json();
  const local = await dashboard();
  assert.deepEqual(local.threads.filter((item) => item.canResume).map((item) => item.id).sort(), rows.slice(0, 3).map((item) => item.id).sort());
  assert.ok(exportLocalSessions(local, {}).rows.every((item) => !('canResume' in item)));
  for (const query of ['', '?text=1']) {
    const phone = (await dashboard(query, { 'x-asb-phone-device-id': 'test' })).threads;
    assert.deepEqual(phone.filter((item) => item.canResume).map((item) => item.id).sort(), rows.slice(0, 3).map((item) => item.id).sort());
  }
  await dashboard('?force=1');
  assert.deepEqual(lookups.sort(), ['agy', 'claude', 'codex', 'kitty']);
  for (const options of [{ platform: 'win32' }, { findExecutable: () => '' }]) {
    const other = await fixture(t, [row('codex')], [], options);
    assert.ok(!('canResume' in (await (await fetch(`${other.base}/api/dashboard`)).json()).threads[0]));
  }
});

test('an mcode session open in a live mcode is live for resume and has no canResume', async (t) => {
  const mcode = (n) => row('mcode', 'cli', `mvs_${String(n).padStart(32, '0')}`);
  const [argv, record, dead, otherTicks, older, newer] = [1, 2, 3, 4, 5, 6].map(mcode);
  const hookRecords = () => [
    { conversationId: record.id, agyPid: 5151, agyStartTicks: '777', stateAtMs: 1 },
    { conversationId: dead.id, agyPid: 6060, agyStartTicks: '777', stateAtMs: 1 },
    { conversationId: otherTicks.id, agyPid: 5151, agyStartTicks: '778', stateAtMs: 1 },
    { conversationId: older.id, agyPid: 7070, agyStartTicks: '9', stateAtMs: 10 },
    { conversationId: newer.id, agyPid: 7070, agyStartTicks: '9', stateAtMs: 20 }];
  const processStart = (pid) => ({ 5151: '777', 7070: '9' })[pid] ?? null;
  const { open, base, procDir, calls } = await fixture(t, [argv, record, dead, otherTicks, older, newer], [], { hookRecords, processStart });
  await mkdir(path.join(procDir, '42'));
  await writeFile(path.join(procDir, '42', 'cmdline'), ['/usr/bin/mcode', '--session', argv.id].join('\0'));
  const dashboard = await (await fetch(`${base}/api/dashboard`)).json();
  assert.deepEqual(dashboard.threads.filter((item) => item.canResume).map((item) => item.id), [dead.id, otherTicks.id, older.id]);
  for (const target of [argv, record, newer]) assert.equal((await open(target)).result, 'live', target.id);
  assert.deepEqual(calls, []);
  for (const target of [dead, otherTicks, older]) assert.equal((await open(target)).result, 'opened', target.id);
  assert.deepEqual(calls.map((args) => args.at(-1)), [dead.id, otherTicks.id, older.id]);
});

test('a Working CLI row with no live process found has no canResume, as its resume is refused', async (t) => {
  // A live mcode sets its argv to `minimax-code`, so without a hook record only the Working state shows that it is open.
  const working = [{ ...row('mcode', 'cli', `mvs_${'1'.repeat(32)}`), state: 'working' }, { ...row('codex'), state: 'working' }];
  const idle = row('mcode', 'cli', `mvs_${'2'.repeat(32)}`);
  const { open, base, calls } = await fixture(t, [...working, idle]);
  const dashboard = await (await fetch(`${base}/api/dashboard`)).json();
  assert.deepEqual(dashboard.threads.filter((item) => item.canResume).map((item) => item.id), [idle.id]);
  for (const target of working) assert.equal((await open(target)).result, 'live', target.id);
  assert.deepEqual(calls, []);
});
