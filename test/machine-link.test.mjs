import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { cp, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { setTimeout as delay } from 'node:timers/promises';
import { requestInstance } from '../scripts/asb-instance.mjs';
import { createMachineGroup, groupPath } from '../src/machine-group.mjs';
import { createMachineUpdate, PACKAGE_PATH } from '../src/machine-update.mjs';
import { peerRequest } from '../src/machine-peers.mjs';
import { createRelaySupervisor } from '../src/machine-relay.mjs';
import { createPhoneGateway, phoneSettingsPath, phoneTlsDir } from '../src/phone-gateway.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer, DRAWER_DURATIONS_MS, MUTE_DURATIONS_MS } from '../src/switchboard.mjs';
import { freePort, fakeTimers, tlsTest } from './helpers.mjs';

const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const local = (n) => `local_${uuid(n)}`;

async function waitFor(check, what) {
  for (const deadline = Date.now() + 8000; Date.now() < deadline; await delay(10)) if (await check()) return;
  assert.fail(`Timed out waiting for ${what}.`);
}

// The pollers run on these timers; a test fires the sessions poll and waits until the poller schedules the next one.
function linkTimers() {
  const timers = fakeTimers();
  const { pending } = timers;
  return {
    ...timers,
    async fireSessions() {
      const handle = pending.findLast((item) => [2000, 5000, 10_000].includes(item.ms));
      assert.ok(handle, `no sessions timer in ${pending.map((item) => item.ms)}`);
      pending.splice(pending.indexOf(handle), 1);
      const count = pending.length;
      handle.run();
      await waitFor(() => pending.length > count, 'the next sessions poll');
    },
  };
}

async function engine(t, name, address, clock, peer = {}, serverOptions = {}, groupOptions = {}) {
  const home = await mkdtemp(path.join(os.tmpdir(), `asb-link-${name}-`));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config') };
  const timers = linkTimers();
  const sounds = [];
  const logs = [];
  const fixture = { threads: [] };
  const token = randomBytes(32).toString('hex');
  const port = await freePort();
  let server;
  let machineId = '';
  const group = createMachineGroup({ file: groupPath(env), gateway: () => gateway, server: () => server, asbVersion: 'test', now: () => clock.now,
    addressOk: () => true, hostName: name, timers, log: (line) => logs.push(line),
    onChange: () => server.invalidateDashboard('peer-sessions', { hard: false }), ...groupOptions });
  const gateway = createPhoneGateway({ localPort: port, asbVersion: 'test', settingsPath: phoneSettingsPath(env), tlsDir: phoneTlsDir(env),
    listAddresses: () => [{ address, interface: 'lo', kind: 'lan' }], peer: { ...group.peer, ...peer },
    onPhonePaired: group.onPhonePaired, onPhoneRevoked: group.onPhoneRevoked });
  server = createSwitchboardServer({ sourceToken: token, phoneGateway: gateway, machineGroup: group, serviceMode: true,
    playSound: (kind) => sounds.push(kind), pendingStatePath: path.join(home, 'pending.json'), palettePath: false,
    machineIdentity: () => ({ machineId, machineName: group.selfName() }),
    loadDashboard: async ({ machine }) => buildSwitchboardDashboard(fixture.threads, [], clock.now, machine), ...serverOptions });
  await new Promise((resolve) => server.listen(port, '127.0.0.1', resolve));
  await gateway.start();
  const gatewayPort = await freePort();
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: [address], port: gatewayPort })).running, true);
  machineId = await gateway.identity();
  await group.start();
  let stopped = false;
  const stop = async () => {
    if (stopped) return;
    stopped = true;
    await group.stop();
    await gateway.stop();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  };
  t.after(stop);
  const api = async (route, options = {}) => {
    const reply = await requestInstance({ port, sourceToken: token }, route, { timeoutMs: 15_000, maxBytes: 4 * 1024 * 1024, ...options });
    return { status: reply.statusCode, body: reply.body };
  };
  return { name, home, env, port, gatewayPort, server, gateway, group, timers, sounds, logs, fixture, stop, api, machineId };
}

const working = (n, nowMs, extra = {}) => ({ id: `claude-desktop-code:${local(n)}`, externalId: local(n), provider: 'claude-desktop-code',
  source: 'claude-desktop-code', title: `Task ${n}`, cwd: `/work/${n}`, updatedAtMs: nowMs - 1000, lifecycleRunning: true,
  agentStartedAtMs: nowMs - 5000, agentActivityAtMs: nowMs - 1000, latestLifecycleAtMs: nowMs - 1000, ...extra });
const done = (n, nowMs, extra = {}) => ({ ...working(n, nowMs, extra), lifecycleRunning: false, latestLifecycleKind: 'task_complete',
  latestLifecycleAtMs: nowMs - 500, latestTaskEndedAtMs: nowMs - 500, latestAgentFinalAtMs: nowMs - 500, updatedAtMs: nowMs - 500 });

tlsTest('two engines join one group and show each other\'s sessions as remote cards', async (t) => {
  const clock = { now: Date.now() };
  const a = await engine(t, 'engine-a', '127.0.0.2', clock);
  const b = await engine(t, 'engine-b', '127.0.0.3', clock);
  a.fixture.threads = [{ id: `claude-desktop-code:${local(1)}`, externalId: local(1), provider: 'claude-desktop-code', source: 'claude-desktop-code',
    title: 'A task', cwd: '/work/a', updatedAtMs: clock.now - 1000, cliSessionId: uuid(901),
    incomingMessages: [{ from: uuid(950), atMs: clock.now - 10_000 }] }];
  b.fixture.threads = [working(5, clock.now, { cliSessionId: uuid(950) })];

  // Not in a group yet; invite and join through the loopback API.
  const empty = await a.api('/api/group');
  assert.deepEqual(empty.body, { groupId: '', self: { machineId: a.machineId, name: 'engine-a', asbVersion: 'test', asbBuild: '', asbBuildAtMs: 0,
    canUpdate: false, update: { state: 'idle', error: '' } }, networkEnabled: true, boardSync: true, autoUpdate: false, members: [], phones: [] });
  assert.equal((await a.api('/api/group/invite', { method: 'POST', body: { extra: 1 } })).status, 400);
  const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal(invite.status, 200);
  assert.deepEqual(Object.keys(invite.body).sort(), ['expiresAtMs', 'fingerprint', 'link']);
  assert.equal(invite.body.fingerprint.slice(0, 16), a.machineId);
  assert.equal((await b.api('/api/group/join', { method: 'POST', body: { link: 'asb://join?v=1', name: '' } })).status, 400);
  const joined = await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'engine-b' } });
  assert.deepEqual(joined, { status: 200, body: { joined: true, groupId: (await a.api('/api/group')).body.groupId } });
  assert.equal(((await stat(groupPath(b.env))).mode & 0o777), 0o600);
  const again = await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'engine-b' } });
  assert.deepEqual(again, { status: 409, body: { error: 'Leave the current group first.' } });

  // A polls B until B answers as a member.
  await waitFor(() => a.timers.pending.some((item) => [2000, 5000].includes(item.ms)), 'the first poll of B');
  for (let round = 0; round < 3 && !a.group.peerStates()[0].online; round += 1) await a.timers.fireSessions();
  const status = (await a.api('/api/group')).body;
  assert.deepEqual(status.members.map((item) => [item.name, item.online, item.isSelf]), [['engine-a', true, true], ['engine-b', true, false]]);
  assert.deepEqual(status.members[1].addresses, [{ kind: 'lan', address: '127.0.0.3' }]);

  // Board open, so sounds play; the first dashboard is the sound baseline.
  assert.equal((await a.api('/api/agent/ui', { method: 'POST', body: { clientId: '11111111-1111-4111-8111-111111111111', dirty: false,
    profilesRevision: null, profilesVisible: false, sourcesRevision: null } })).status, 200);
  const dashboard = (await a.api('/api/dashboard?force=1')).body;
  const remoteId = `m:${b.machineId}:claude-desktop-code:${local(5)}`;
  const remote = dashboard.threads.find((row) => row.id === remoteId);
  assert.deepEqual([remote.remote, remote.machineName, remote.machineId, remote.canOpen, remote.appDeepLink, remote.state, remote.globalId],
    [true, 'engine-b', b.machineId, false, '', 'working', `${b.machineId}:claude-desktop-code:${local(5)}`]);
  assert.equal(dashboard.threads.find((row) => !row.remote).machineName, 'engine-a');
  assert.deepEqual(dashboard.messages, [{ from: remoteId, to: `claude-desktop-code:${local(1)}`, atMs: clock.now - 10_000 }]);
  assert.equal(dashboard.refreshIntervalMs, 2000);

  // Read and Pin change only A's pending.json; open and discard are refused.
  const encoded = encodeURIComponent(remoteId);
  const pendingB = await readFile(path.join(b.home, 'pending.json'), 'utf8');
  assert.equal((await a.api(`/api/threads/${encoded}/mark-read`, { method: 'POST', body: {} })).status, 200);
  assert.equal((await a.api(`/api/threads/${encoded}/pin`, { method: 'POST', body: {} })).status, 200);
  const pending = JSON.parse(await readFile(path.join(a.home, 'pending.json'), 'utf8'));
  assert.ok(JSON.stringify(pending).includes(remoteId));
  assert.equal(await readFile(path.join(b.home, 'pending.json'), 'utf8'), pendingB);
  assert.equal(pendingB.includes('m:'), false);
  const opened = await a.api(`/api/threads/${encoded}/open`, { method: 'POST', body: {} });
  assert.deepEqual(opened, { status: 500, body: { error: 'Failed to open thread', detail: 'This session cannot open from ASB.' } });
  assert.deepEqual(await a.api(`/api/threads/${encoded}/discard-result`, { method: 'POST', body: {} }),
    { status: 400, body: { error: 'Mark read when done does not work on a session on another machine.' } });

  // B finishes its task: A gets the new rows and plays the Done sound.
  b.fixture.threads = [done(5, clock.now, { cliSessionId: uuid(950) })];
  b.server.invalidateDashboard('test');
  assert.deepEqual(a.sounds, []);
  await a.timers.fireSessions();
  const finished = (await a.api('/api/dashboard?force=1')).body.threads.find((row) => row.id === remoteId);
  assert.deepEqual([finished.state, finished.completionAttention], ['idle', true]);
  assert.deepEqual(a.sounds, [1]);

  // The gateway does not serve the loopback group or engine routes.
  const credentials = await a.gateway.credentials();
  const member = { machineId: b.machineId, certFingerprint: (await b.gateway.credentials()).fingerprint,
    addresses: [{ kind: 'lan', address: '127.0.0.3' }], port: b.gatewayPort };
  for (const route of ['/api/group', '/api/group/invite', '/api/group/join', '/api/engine/stop', '/api/engine/show-window', '/api/agent/status', '/api/agent/resolve-session', '/api/agent/resolve-bound',
    '/api/agent/send-member', '/api/agent/list-references', '/api/relay/receipt']) {
    for (const method of ['GET', 'POST']) {
      const reply = await peerRequest({ member, path: route, method, ...(method === 'POST' ? { body: {} } : {}), tls: credentials });
      assert.equal(reply.status, 404, `${method} ${route}`);
    }
  }

  // B stops answering: after 3 failed polls its rows are Unknown with the note, and they leave after 10 minutes.
  await b.gateway.stop();
  for (let round = 0; round < 3; round += 1) await a.timers.fireSessions();
  assert.equal(a.group.peerStates()[0].online, false);
  const offline = (await a.api('/api/dashboard?force=1')).body.threads.find((row) => row.id === remoteId);
  assert.deepEqual([offline.state, offline.reason], ['unknown', 'engine-b is not reachable.']);
  assert.equal((await a.api('/api/group')).body.members[1].online, false);
  clock.now += 600_000;
  assert.equal((await a.api('/api/dashboard?force=1')).body.threads.some((row) => row.remote), false);

  // B leaves: A gets the leave and drops B; B deletes group.json and keeps its certificate.
  assert.deepEqual(await b.api('/api/group/leave', { method: 'POST', body: {} }), { status: 200, body: { left: true } });
  await assert.rejects(stat(groupPath(b.env)), { code: 'ENOENT' });
  assert.equal((await b.api('/api/group')).body.groupId, '');
  assert.equal((await b.gateway.identity()), b.machineId);
  assert.deepEqual((await a.api('/api/group')).body.members.map((item) => item.name), ['engine-a']);
  assert.deepEqual(a.group.peerStates(), []);

  // A third machine joins and A removes it; A cannot remove itself.
  const c = await engine(t, 'engine-c', '127.0.0.4', clock);
  const link = (await a.api('/api/group/invite', { method: 'POST', body: {} })).body.link;
  assert.deepEqual(await c.api('/api/group/join', { method: 'POST', body: { link, name: 'Engine-A' } }),
    { status: 409, body: { error: 'Another machine in the group has this name.', suggestion: 'Engine-A-2' } });
  assert.equal((await c.api('/api/group/join', { method: 'POST', body: { link, name: '' } })).status, 200);
  await waitFor(() => c.timers.pending.some((item) => [2000, 5000, 10_000].includes(item.ms)), 'the first poll of A by C');
  assert.deepEqual((await a.api('/api/group')).body.members.map((item) => item.name), ['engine-a', 'engine-c']);
  assert.deepEqual(await a.api('/api/group/remove', { method: 'POST', body: { machineId: a.machineId } }),
    { status: 409, body: { error: 'Use asb group leave to leave the group.' } });
  const removed = await a.api('/api/group/remove', { method: 'POST', body: { machineId: c.machineId } });
  assert.deepEqual([removed.status, removed.body.members.map((item) => item.name)], [200, ['engine-a']]);
  assert.deepEqual(a.group.peerStates(), []);
  const group = JSON.parse(await readFile(groupPath(a.env), 'utf8'));
  assert.deepEqual(group.removed.map((item) => item.machineId).sort(), [b.machineId, c.machineId].sort());
  // In this group of two, the removed machine learns it at its next poll (410) and leaves.
  assert.equal((await stat(groupPath(c.env))).isFile(), true);
  const poll = c.timers.pending.findLast((item) => [2000, 5000, 10_000].includes(item.ms));
  c.timers.pending.splice(c.timers.pending.indexOf(poll), 1);
  poll.run();
  await waitFor(() => c.logs.length > 0, 'the removal on engine C');
  await assert.rejects(stat(groupPath(c.env)), { code: 'ENOENT' });
  assert.equal((await c.api('/api/group')).body.groupId, '');
  assert.deepEqual(c.timers.pending, []);
  assert.deepEqual([...a.logs, ...b.logs], []);
  assert.deepEqual(c.logs, ['ASB: this machine was removed from the machine group.']);
});

// Finding 5: a member that cannot reach the new port of another member learns it from the next hello of that member.
tlsTest('a member learns the new port of another member from its hello and reaches it again', async (t) => {
  const clock = { now: Date.now() };
  const desk = await engine(t, 'desk', '127.0.0.11', clock);
  const laptop = await engine(t, 'laptop', '127.0.0.12', clock);
  const invite = await desk.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal((await laptop.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'laptop' } })).status, 200);
  const deskState = () => laptop.group.peerStates()[0];
  await waitFor(() => laptop.timers.pending.some((item) => [2000, 5000].includes(item.ms)), 'the first poll of desk');
  for (let round = 0; round < 3 && !deskState().online; round += 1) await laptop.timers.fireSessions();
  assert.equal(deskState().error, '');
  // Desk moves to another port; laptop keeps the old one and cannot reach desk.
  const port = await freePort();
  assert.equal((await desk.gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.11'], port })).running, true);
  await laptop.timers.fireSessions();
  assert.notEqual(deskState().error, '');
  assert.equal(deskState().member.port, desk.gatewayPort);
  // The next hello of desk carries its new port: laptop saves it and its poller uses it.
  await waitFor(() => desk.timers.pending.some((item) => item.ms === 60_000), 'the hello timer of desk');
  const hello = desk.timers.pending.find((item) => item.ms === 60_000);
  desk.timers.pending.splice(desk.timers.pending.indexOf(hello), 1);
  hello.run();
  const saved = async () => JSON.parse(await readFile(groupPath(laptop.env), 'utf8')).members.find((item) => item.machineId === desk.machineId);
  await waitFor(async () => (await saved()).port === port, 'the new port of desk on laptop');
  assert.deepEqual((await saved()).addresses, [{ kind: 'lan', address: '127.0.0.11' }]);
  assert.equal(deskState().member.port, port);
  await laptop.timers.fireSessions();
  assert.deepEqual([deskState().error, deskState().online], ['', true]);
  assert.deepEqual([...desk.logs, ...laptop.logs], []);
});

// Exact member sends over real mutual TLS: the sender's resolve, then one deliver, with the v2 functions of the member.
tlsTest('an exact member send asks an old member once with no text, and a new member gets one resolve and one deliver', async (t) => {
  const clock = { now: Date.now() };
  const calls = [];
  const a = await engine(t, 'engine-a', '127.0.0.5', clock);
  const b = await engine(t, 'engine-b', '127.0.0.6', clock, {
    resolveExact: async (value, fingerprint) => { calls.push(['resolve', value, fingerprint]); return { status: 200, body: { api: 2, outcome: 'ready' } }; },
    deliverExact: async (value, fingerprint) => { calls.push(['deliver', value, fingerprint]);
      return { status: 200, body: { api: 2, msgId: value.message.msgId, outcome: 'submitted' } }; } });
  const old = await engine(t, 'engine-old', '127.0.0.7', clock);
  for (const member of [b, old]) {
    const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
    assert.equal((await member.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: member.name } })).status, 200);
  }
  // Two pollers: each check fires the sessions timers that are due, until both members answer.
  await waitFor(() => {
    for (const handle of a.timers.pending.filter((item) => [2000, 5000, 10_000].includes(item.ms))) {
      a.timers.pending.splice(a.timers.pending.indexOf(handle), 1);
      handle.run();
    }
    return a.group.peerStates().length === 2 && a.group.peerStates().every((state) => state.online);
  }, 'both members online');
  const sent = [];
  const relay = createRelaySupervisor({ group: a.group, port: a.port, sourceToken: 'x', request: (options) => { sent.push(options); return peerRequest(options); } });
  const target = { sourceId: 'codex', scopeTag: 'c'.repeat(32), type: 'codex', appId: uuid(7) };
  const send = (machineId) => relay.sendExact({ identity: { reference: '', machineId, ...target },
    sender: { sessionId: uuid(8), name: 'codex-task', mode: 'prompting', agent: 'codex' }, message: { msgId: uuid(9), text: 'secret text', hopChain: [] },
    remainingMs: 10_000 });

  assert.deepEqual(await send(old.machineId), { outcome: 'not-sent', reason: 'peer-upgrade-required' });
  assert.deepEqual(sent.map((item) => [item.path, item.member.machineId]), [['/peer/v2/resolve-session', old.machineId]]);
  assert.equal(JSON.stringify(sent[0].body).includes('secret text'), false);
  sent.length = 0;
  assert.deepEqual(await send(b.machineId), { outcome: 'submitted' });
  assert.deepEqual(sent.map((item) => item.path), ['/peer/v2/resolve-session', '/peer/v2/deliver']);
  const fingerprint = (await a.gateway.credentials()).fingerprint;
  assert.deepEqual(calls.map(([route, , caller]) => [route, caller]), [['resolve', fingerprint], ['deliver', fingerprint]]);
  assert.deepEqual(calls[0][1], { api: 2, target });
  assert.deepEqual(calls[1][1], { api: 2, target, sender: { machineId: a.machineId, sessionId: uuid(8), name: 'codex-task', mode: 'prompting', agent: 'codex' },
    message: { msgId: uuid(9), text: 'secret text', hopChain: [] }, remainingMs: 9_000 });
});

// Exact member receipts over real mutual TLS: the target member sends the control variant of /peer/v2/deliver back.
tlsTest('a receipt control from the target member reaches the outbox of the sending task once; another member or an unknown ID writes nothing', async (t) => {
  const clock = { now: Date.now() };
  const writes = [];
  let relay;
  const a = await engine(t, 'engine-ra', '127.0.0.8', clock, { deliverExact: (value, fingerprint) => relay.peerDeliverExact(value, fingerprint) });
  const b = await engine(t, 'engine-rb', '127.0.0.9', clock, { resolveExact: async () => ({ status: 200, body: { api: 2, outcome: 'ready' } }),
    deliverExact: async (value) => ({ status: 200, body: { api: 2, msgId: value.message.msgId, outcome: 'submitted' } }) });
  const c = await engine(t, 'engine-rc', '127.0.0.10', clock);
  for (const member of [b, c]) {
    const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
    assert.equal((await member.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: member.name } })).status, 200);
  }
  await waitFor(() => {
    for (const handle of a.timers.pending.filter((item) => [2000, 5000, 10_000].includes(item.ms))) {
      a.timers.pending.splice(a.timers.pending.indexOf(handle), 1);
      handle.run();
    }
    return a.group.peerStates().length === 2 && a.group.peerStates().every((state) => state.online);
  }, 'both members online');
  relay = createRelaySupervisor({ group: a.group, port: a.port, sourceToken: 'x', outbox: async (...args) => { writes.push(args); return 1; } });
  const target = { sourceId: 'codex', scopeTag: 'c'.repeat(32), type: 'codex', appId: uuid(7) };
  const reference = `asb:1/${b.machineId}/codex/${'c'.repeat(32)}/codex:${uuid(7)}`;
  const returnTo = { runtimeSessionId: uuid(8), pid: 4242, procStart: '4242000', messagingSocketPath: '/synthetic/run/4242.sock', configDir: '/synthetic/codex' };
  assert.deepEqual(await relay.sendExact({ identity: { reference, machineId: b.machineId, ...target },
    sender: { sessionId: uuid(8), name: 'codex-task', mode: 'prompting', agent: 'codex' }, message: { msgId: uuid(9), text: 'secret text', hopChain: [] },
    remainingMs: 10_000, returnTo }), { outcome: 'submitted' });

  const toA = async (from, orig) => {
    const { member } = from.group.peerStates().find((state) => state.member.machineId === a.machineId);
    return peerRequest({ member, path: '/peer/v2/deliver', method: 'POST', tls: await from.gateway.credentials(),
      body: { api: 2, control: { action: 'peer_message_status', orig_msg_id: orig, status: 'delivered' } } });
  };
  const expired = (orig) => ({ api: 2, msgId: orig, outcome: 'not-sent', reason: 'binding-expired' });
  for (const [from, orig] of [[c, uuid(9)], [b, uuid(10)]]) {
    const reply = await toA(from, orig);
    assert.deepEqual([reply.status, reply.body], [200, expired(orig)]);
  }
  assert.deepEqual(writes, []);
  const reply = await toA(b, uuid(9));
  assert.deepEqual([reply.status, reply.body], [200, { api: 2, msgId: uuid(9), outcome: 'submitted' }]);
  assert.deepEqual(writes, [[returnTo.messagingSocketPath, { exactReceipt: { runtimeSessionId: uuid(8), pid: 4242, procStart: '4242000', reference,
    msgIds: [uuid(9)], status: 'delivered' } }, 2_000, returnTo.configDir]]);
});

// Board sync over real mutual TLS: the pins and marks of one machine show on the other, sync off keeps them local, and a synced
// change plays no sound.
tlsTest('board sync: pins, mutes, and the drawer go to the other machine; sync off keeps the board local; the phone sees the same', async (t) => {
  const clock = { now: Date.now() };
  const a = await engine(t, 'engine-a', '127.0.0.13', clock);
  const b = await engine(t, 'engine-b', '127.0.0.14', clock);
  const outsider = await engine(t, 'engine-c', '127.0.0.15', clock);
  a.fixture.threads = [done(1, clock.now), done(2, clock.now)];
  b.fixture.threads = [working(5, clock.now)];
  const row = (n) => `claude-desktop-code:${local(n)}`;
  const on = (engine, n) => `m:${engine.machineId}:${row(n)}`;
  const action = (engine, id, name, body = {}) => engine.api(`/api/threads/${encodeURIComponent(id)}/${name}`, { method: 'POST', body });
  const dashboard = async (engine) => (await engine.api('/api/dashboard?force=1')).body;
  const card = async (engine, id) => (await dashboard(engine)).threads.find((item) => item.id === id);

  // A pins its own card before it is in a group: this stays local until the first sync.
  await dashboard(a);
  assert.equal((await action(a, row(1), 'pin')).status, 200);
  const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal((await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'engine-b' } })).status, 200);
  await waitFor(() => {
    for (const engine of [a, b]) {
      for (const handle of engine.timers.pending.filter((item) => [2000, 5000, 10_000].includes(item.ms))) {
        engine.timers.pending.splice(engine.timers.pending.indexOf(handle), 1);
        handle.run();
      }
    }
    return [a, b].every((engine) => engine.group.peerStates().length === 1 && engine.group.peerStates()[0].online);
  }, 'both machines online');
  assert.equal((await b.api('/api/group')).body.boardSync, true);
  // The board is open on A, so A plays sounds; this dashboard is its sound baseline.
  assert.equal((await a.api('/api/agent/ui', { method: 'POST', body: { clientId: '11111111-1111-4111-8111-111111111111', dirty: false,
    profilesRevision: null, profilesVisible: false, sourcesRevision: null } })).status, 200);
  await dashboard(a);

  // First sync: B gets the pin of A from the pull when A comes online.
  await waitFor(async () => (await card(b, on(a, 1)))?.pinned === true, 'the first-sync pin of A on B');
  // A pin on A (pushed) and a pin on B of its own card (pushed back).
  assert.equal((await action(a, row(2), 'pin')).status, 200);
  await waitFor(async () => (await card(b, on(a, 2)))?.pinned === true, 'the pin of A on B');
  assert.deepEqual((await dashboard(b)).pinnedOrder, [on(a, 1), on(a, 2)]);
  assert.equal((await action(b, row(5), 'pin')).status, 200);
  await waitFor(async () => (await card(a, on(b, 5)))?.pinned === true, 'the pin of B on A');
  assert.deepEqual((await dashboard(a)).pinnedOrder, [row(1), row(2), on(b, 5)]);

  // A mute of a card of A, made on B, is the same on A: end and start.
  assert.equal((await action(b, on(a, 1), 'mute', { durationMs: MUTE_DURATIONS_MS[0] })).status, 200);
  const mutedOnB = await card(b, on(a, 1));
  await waitFor(async () => (await card(a, row(1)))?.muted === true, 'the mute of B on A');
  const mutedOnA = await card(a, row(1));
  assert.deepEqual([mutedOnA.mutedUntilMs, mutedOnA.mutedAtMs], [mutedOnB.mutedUntilMs, mutedOnB.mutedAtMs]);

  // B's task ends: A plays Done once. B puts the Done card in the timed drawer and takes it out: A follows, and the result that
  // comes back plays no sound on A.
  b.fixture.threads = [done(5, clock.now)];
  b.server.invalidateDashboard('test');
  assert.equal((await card(b, row(5))).completionAttention, true);
  await a.timers.fireSessions();
  assert.equal((await card(a, on(b, 5))).completionAttention, true);
  assert.deepEqual(a.sounds, [1]);
  assert.equal((await action(b, row(5), 'drawer-in', { durationMs: DRAWER_DURATIONS_MS[0] })).status, 200);
  await waitFor(async () => (await card(a, on(b, 5)))?.drawer === true, 'the drawer of B on A');
  assert.equal((await action(b, row(5), 'drawer-out')).status, 200);
  await waitFor(async () => (await card(a, on(b, 5)))?.drawer === false, 'the drawer out of B on A');
  assert.equal((await card(a, on(b, 5))).completionAttention, true);
  assert.deepEqual(a.sounds, [1]);

  // Sync off on B: A's push gets 409, B keeps its board; on again, B pulls at once.
  const off = await b.api('/api/group/settings', { method: 'POST', body: { boardSync: false } });
  assert.deepEqual([off.status, off.body.boardSync], [200, false]);
  assert.equal(JSON.parse(await readFile(path.join(b.home, 'config', 'asb', 'group-settings.json'), 'utf8')).boardSync, false);
  assert.equal((await action(a, row(2), 'unpin')).status, 200);
  const bMember = { machineId: b.machineId, certFingerprint: (await b.gateway.credentials()).fingerprint,
    addresses: [{ kind: 'lan', address: '127.0.0.14' }], port: b.gatewayPort };
  const pull = await peerRequest({ member: bMember, path: '/peer/v2/board?since=0', tls: await a.gateway.credentials() });
  assert.deepEqual([pull.status, pull.body], [409, { error: 'board-sync-off' }]);
  assert.equal((await card(b, on(a, 2))).pinned, true);
  assert.equal((await b.api('/api/group/settings', { method: 'POST', body: { boardSync: true } })).body.boardSync, true);
  await waitFor(async () => (await card(b, on(a, 2)))?.pinned === false, 'the unpin of A on B after sync on');

  // The phone of the group reads B's dashboard through B's gateway: the same pins and mute.
  const phoneToken = 'f'.repeat(43);
  await b.group.onPhonePaired({ id: 'a'.repeat(12), name: 'Phone', tokenSha256: createHash('sha256').update(phoneToken).digest('hex') });
  const phone = await peerRequest({ member: bMember, path: '/phone/v1/dashboard', headers: { authorization: `Bearer ${phoneToken}` },
    tls: await a.gateway.credentials() });
  const loopback = await dashboard(b);
  assert.equal(phone.status, 200);
  assert.deepEqual(phone.body.pinnedOrder, loopback.pinnedOrder);
  assert.deepEqual(phone.body.threads.filter((item) => item.pinned || item.muted).map((item) => [item.id, item.pinned, item.muted]),
    loopback.threads.filter((item) => item.pinned || item.muted).map((item) => [item.id, item.pinned, item.muted]));

  // The gateway serves no group settings route; the board route needs a member certificate and a valid query.
  for (const method of ['GET', 'POST']) {
    const reply = await peerRequest({ member: bMember, path: '/api/group/settings', method, ...(method === 'POST' ? { body: { boardSync: false } } : {}),
      tls: await a.gateway.credentials() });
    assert.equal(reply.status, 404, method);
  }
  assert.equal((await peerRequest({ member: bMember, path: '/peer/v2/board?since=0', tls: await outsider.gateway.credentials() })).status, 401);
  assert.equal((await peerRequest({ member: bMember, path: '/peer/v2/board?since=x', tls: await a.gateway.credentials() })).status, 400);
  assert.equal((await peerRequest({ member: bMember, path: '/peer/v2/board', method: 'POST', body: { api: 1, entries: {}, extra: 1 },
    tls: await a.gateway.credentials() })).status, 400);
  assert.deepEqual([...a.logs, ...b.logs], []);
});

// With Persistent unread off, an open reads the row, and the group gets that read; with Persistent unread on, an open records nothing.
tlsTest('board sync: an open that reads the row with Persistent unread off makes the row read on the other machine', async (t) => {
  const clock = { now: Date.now() };
  const opened = { openThread: async () => ({ opened: true }) };
  const a = await engine(t, 'engine-a', '127.0.0.16', clock, {}, opened);
  const b = await engine(t, 'engine-b', '127.0.0.17', clock);
  a.fixture.threads = [working(1, clock.now), working(2, clock.now)];
  const row = (n) => `claude-desktop-code:${local(n)}`;
  const remote = (n) => `m:${a.machineId}:${row(n)}`;
  const card = async (engine, id) => (await engine.api('/api/dashboard?force=1')).body.threads.find((item) => item.id === id);
  const open = (n) => a.api(`/api/threads/${encodeURIComponent(row(n))}/open`, { method: 'POST', body: {} });
  await card(a, row(1));
  const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal((await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'engine-b' } })).status, 200);
  await waitFor(() => {
    for (const engine of [a, b]) {
      for (const handle of engine.timers.pending.filter((item) => [2000, 5000, 10_000].includes(item.ms))) {
        engine.timers.pending.splice(engine.timers.pending.indexOf(handle), 1);
        handle.run();
      }
    }
    return [a, b].every((engine) => engine.group.peerStates().length === 1 && engine.group.peerStates()[0].online);
  }, 'both machines online');
  assert.equal((await card(b, remote(1))).state, 'working');
  // Both tasks end: Done on both machines.
  a.fixture.threads = [done(1, clock.now), done(2, clock.now)];
  a.server.invalidateDashboard('test');
  assert.equal((await card(a, row(1))).completionAttention, true);
  await b.timers.fireSessions();
  assert.deepEqual([(await card(b, remote(1))).completionAttention, (await card(b, remote(2))).completionAttention], [true, true]);

  // Persistent unread on (the default): the open keeps the row unread and records nothing.
  assert.equal((await open(2)).status, 200);
  assert.equal((await card(a, row(2))).completionAttention, true);
  const saved = async () => JSON.parse(await readFile(path.join(a.home, 'board-sync.json'), 'utf8')).entries;
  assert.equal((await saved())[`${a.machineId}:${row(2)}`]?.read, undefined);

  // Persistent unread off: the open reads the row on A, and B gets the read.
  assert.equal((await a.api('/api/settings/unread', { method: 'POST', body: { persistentUnread: false } })).status, 200);
  assert.equal((await open(1)).status, 200);
  assert.equal((await card(a, row(1))).completionAttention, false);
  assert.equal((await saved())[`${a.machineId}:${row(1)}`].read.value, 'read');
  await waitFor(async () => (await card(b, remote(1)))?.completionAttention === false, 'the read of the open on B');
  assert.equal((await card(b, remote(2))).completionAttention, true);
  assert.deepEqual([...a.logs, ...b.logs], []);
});

tlsTest('machine update: a member installs the ASB of another member over the member connection', async (t) => {
  const clock = { now: Date.now() };
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-link-update-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  // A has a stamped copy of the runtime files; B has an older build and a fake spawn, so no updater runs.
  const builds = { a: { asbVersion: '1.26.0', asbBuild: 'a'.repeat(40), asbBuildAtMs: 2000 }, b: { asbVersion: '1.26.0', asbBuild: 'b'.repeat(40), asbBuildAtMs: 1000 } };
  const root = path.join(temporary, 'asb', 'releases', '1.26.0');
  for (const file of RUNTIME_FILES) await cp(fileURLToPath(new URL(`../${file}`, import.meta.url)), path.join(root, file));
  await writeFile(path.join(root, 'src/build.txt'), `${builds.a.asbBuild} 2\n`);
  const spawned = [];
  const updater = (name) => createMachineUpdate({ ...builds[name], root, directory: path.join(temporary, name), platform: 'linux', now: () => clock.now,
    env: { ASB_INSTALLED_LAUNCHER: '/nonexistent/asb' }, log: () => {}, spawn: (...args) => {
      spawned.push([name, args]);
      const child = Object.assign(new EventEmitter(), { unref() {} });
      setImmediate(() => child.emit('spawn'));
      return child;
    } });
  const a = await engine(t, 'engine-a', '127.0.0.18', clock, {}, {}, { ...builds.a, updater: updater('a') });
  const b = await engine(t, 'engine-b', '127.0.0.19', clock, {}, {}, { ...builds.b, updater: updater('b') });
  const outsider = await engine(t, 'outsider', '127.0.0.20', clock);
  const invite = await a.api('/api/group/invite', { method: 'POST', body: {} });
  assert.equal((await b.api('/api/group/join', { method: 'POST', body: { link: invite.body.link, name: 'engine-b' } })).status, 200);
  await waitFor(() => {
    for (const handle of a.timers.pending.filter((item) => item.ms !== 30_000)) {
      a.timers.pending.splice(a.timers.pending.indexOf(handle), 1);
      handle.run();
    }
    const [state] = a.group.peerStates();
    return state?.online && state.member.asbBuild;
  }, 'the hello of B on A');

  // The two routes need the certificate of an active member, the right method, and an empty body.
  const at = async (name, address, port) => ({ machineId: name.machineId, certFingerprint: (await name.gateway.credentials()).fingerprint, addresses: [{ kind: 'lan', address }], port });
  const memberA = await at(a, '127.0.0.18', a.gatewayPort);
  const call = async (caller, route, options = {}) => peerRequest({ member: memberA, path: route, tls: await caller.gateway.credentials(), maxBytes: 32 * 1024 * 1024, ...options });
  assert.equal((await call(outsider, '/peer/v1/package')).status, 401);
  assert.equal((await call(outsider, '/peer/v1/update', { method: 'POST', body: {} })).status, 401);
  assert.equal((await call(b, '/peer/v1/package', { method: 'POST', body: {} })).status, 405);
  assert.equal((await call(b, '/peer/v1/update')).status, 405);
  assert.equal((await call(b, '/peer/v1/update', { method: 'POST', body: { extra: 1 } })).status, 400);
  for (const route of ['/phone/v1/package', '/phone/v1/update', '/api/group/update']) assert.equal((await call(b, route, { method: 'POST', body: {} })).status, 404, route);
  // This version sends the same files to each system.
  for (const route of ['/peer/v1/package', PACKAGE_PATH]) assert.deepEqual((await call(b, route)).body.files.map((file) => file.path), RUNTIME_FILES);
  // A is newer than B, so A does not take the ASB of B.
  assert.equal((await call(b, '/peer/v1/update', { method: 'POST', body: {} })).status, 409);
  assert.deepEqual(spawned, []);

  for (const body of [{}, { machineId: 1 }, { machineId: b.machineId, extra: 1 }]) assert.equal((await a.api('/api/group/update', { method: 'POST', body })).status, 400);
  for (const body of [{}, { autoUpdate: 'on' }, { autoUpdate: true, extra: 1 }]) assert.equal((await a.api('/api/group/settings', { method: 'POST', body })).status, 400);
  assert.deepEqual(await a.api('/api/group/update', { method: 'POST', body: { machineId: a.machineId } }), { status: 409, body: { error: 'This machine has the newest version.' } });
  const started = await a.api('/api/group/update', { method: 'POST', body: { machineId: b.machineId } });
  assert.equal(started.status, 200);
  assert.deepEqual(started.body.members.map(({ canUpdate, update }) => [canUpdate, update.state]), [[true, 'idle'], [true, 'running']]);
  const folder = path.join(temporary, 'b', builds.a.asbBuild, 'package');
  assert.deepEqual(spawned.map(([name, [, [script]]]) => [name, script]), [['b', path.join(folder, 'scripts', 'asb-update.mjs')]]);
  const written = (await readdir(folder, { recursive: true, withFileTypes: true })).filter((entry) => entry.isFile());
  assert.equal(written.length, RUNTIME_FILES.length);
  for (const file of RUNTIME_FILES) assert.ok((await readFile(path.join(folder, file))).equals(await readFile(path.join(root, file))), file);
  assert.deepEqual([(await b.api('/api/group')).body.self.update.state, (await b.group.peer.hello()).update.state], ['running', 'running']);
  assert.deepEqual([...a.logs, ...b.logs], []);
});
