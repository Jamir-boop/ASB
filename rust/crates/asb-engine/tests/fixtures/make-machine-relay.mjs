// Makes machine-relay.json with the baseline, for random input (always the same): the checks of the relay bodies, whole lives of a relay supervisor with
// a made-up group, relay program, binder, outbox, and clock, and whole lives of an updater in a temporary folder.
// Use: node make-machine-relay.mjs <baseline folder> <output folder> [<cases for each check>] [<lives>]
// A larger count or another SEED gives a longer check: `ASB_MACHINE_RELAY_DIR=<output folder> cargo test -p asb-engine --test baseline part_relay`.
import { createHash } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { PassThrough } from 'node:stream';
import { pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const [baseline, output, count = '500', lives = '200'] = process.argv.slice(2);
const load = (name) => import(pathToFileURL(path.resolve(baseline, 'src', name)));
const relayModule = await load('machine-relay.mjs');
const { createRelaySupervisor, EXACT_REASONS } = relayModule;
const { createMachineUpdate, installKind, newerAsb, writePackage, writeUpdateState } = await load('machine-update.mjs');
const { formatReference } = await load('session-references.mjs');

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261224);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const some = (chance) => random() < chance;
const json = JSON.stringify;
const clean = (value) => Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined));

// JSON texts with a few short forms, which both sides expand before they read them: `"@x*70@"` is the text of 70 `x`, and `"#-0#"` is `-0`. So a case can
// have a long text, a number form, and a key that `JSON.stringify` does not write.
const textOf = (value) => json(value).replace(/"#([^"#]*)#"/g, '$1').replace(/"proto#"/g, '"__proto__"');
const expand = (text) => text.replace(/@(.)\*(\d+)@/gu, (_, letter, times) => letter.repeat(Number(times)));
const read = (text) => JSON.parse(expand(text));

const A = 'a'.repeat(16);
const B = 'b'.repeat(16);
const C = 'c'.repeat(16);
const uuid = (n) => `${String(n).padStart(8, '0')}-e89b-42d3-a456-42661417400f`;
const anyUuid = () => { const id = uuid(int(6)); return some(0.1) ? id.toUpperCase() : id; };
const names = ['codex-task', 'Phone', 'Phone-2', 'user', ' user-12 ', '\u00a0Phone\ufeff', 'phone', 'user-', 'user-1x', 'line\nbreak', 'c1\x85', 'del\x7f', 'half \ud83d', 'Task 😀',
  '@n*127@', '@n*128@', '@n*129@', '@😀*64@', '@😀*64@n', '', ' '];
const sender = () => ({ machineId: pick([A, B, B]), sessionId: anyUuid(), name: some(0.7) ? 'codex-task' : pick(names), mode: pick(['prompting', 'bypass', 'unknown']), agent: pick(['claude', 'codex']) });
const hop = () => pick(['1'.repeat(24), 'abcdef012345678901234567']);
const texts = ['hello', 'half \ud83d\n', '\udc00 "x" \\', '😀 ü', 'x'.repeat(60)];
const message = () => ({ msgId: anyUuid(), text: pick(texts), hopChain: Array.from({ length: some(0.9) ? int(3) : pick([31, 32, 33]) }, hop) });
const control = () => clean({ action: 'peer_message_status', orig_msg_id: anyUuid(), status: pick(['held', 'denied', 'expired', 'delivered', 'refused', 'dropped', 'dropped']),
  status_detail: some(0.3) ? pick(['refused', 'half \ud83d', '@d*63@', '@d*64@', '@d*65@', '']) : undefined, reason: some(0.3) ? pick(['Why', '\udc00x', '@r*999@', '@r*1000@', '@r*1001@']) : undefined,
  drop_reason: some(0.3) ? pick(['queue-full', '', '@d*64@', '@d*65@']) : undefined, dropped_msg_ids: some(0.3) ? Array.from({ length: some(0.95) ? int(4) : pick([255, 256, 257]) }, anyUuid) : undefined });
const relayBody = () => ({ targetSessionId: anyUuid(), sender: sender(), ...(some(0.6) ? { message: message() } : { control: control() }) });
const appIds = { codex: uuid(1), 'claude-local': `local_${uuid(2)}`, 'claude-cli': uuid(3), 'claude-remote': 'session_Tok-1', opencode: 'ses_1asbTestOpenCode0', agy: uuid(4), pi: 'made-up_1', mcode: `mvs_${'a'.repeat(32)}` };
const target = (type = pick(Object.keys(appIds))) => ({ sourceId: pick(['codex', 'claude-desktop-code', 'work-2']), scopeTag: 'c'.repeat(32), type, appId: appIds[type] });
const deliverRequest = () => ({ api: 2, target: target(), sender: sender(), message: message(), remainingMs: pick([0, 500, 6000, 9000, 10_000, 10_001, 9999, '#9000.0#', '#-0#', -1, 1.5]) });
const reason = () => pick([...EXACT_REASONS, 'machine-offline', 'refused', 'weird']);
const resolveReply = () => some(0.5) ? { api: 2, outcome: 'ready' } : { api: 2, outcome: 'unavailable', reason: reason() };
const outcome = (extra = {}) => ({ ...extra, ...(some(0.6) ? { outcome: pick(['submitted', 'unknown']) } : { outcome: 'not-sent', reason: reason() }) });
const deliverReply = () => outcome({ api: 2, msgId: anyUuid() });
const relayReply = () => some(0.4) ? { ok: true, outcome: 'socket-written' } : { ok: false, reason: pick(['machine-offline', 'target-unavailable', 'too-large', 'rate-limited', 'refused', 'other']) };
const peer = () => ({ sessionId: anyUuid(), name: some(0.6) ? 'task' : pick(names), agent: pick(['claude', 'codex']), status: pick(['idle', 'busy', '', '@s*32@', '@s*33@', 'half \ud83d']), remoteControl: some(0.5) });
const peerList = (few = 0.99) => ({ peers: Array.from({ length: some(few) ? int(5) : pick([255, 256, 257]) }, peer) });

// One change at a random place of the value.
const values = [null, true, false, 0, '#-0#', 1, 2, '#2.0#', '#3.0#', 1.5, -1, '', 'x', 'half \ud83d', [], {}, ['x'], '1', 'claude', 'delivered', uuid(1), 'A'.repeat(16)];
function change(value) {
  const places = [];
  const walk = (parent) => {
    for (const key of Object.keys(parent)) {
      places.push([parent, key]);
      if (parent[key] !== null && typeof parent[key] === 'object') walk(parent[key]);
    }
  };
  const box = { value };
  walk(box);
  const objects = [box, ...places.map(([parent, key]) => parent[key])].slice(1).filter((item) => item !== null && typeof item === 'object' && !Array.isArray(item));
  const kind = int(10);
  if (kind < 3 && objects.length) pick(objects)[pick(['extra', 'proto#', 'half \ud83d', 'message', 'control', 'machineId', 'reason', 'target', 'text'])] = structuredClone(pick(values));
  else {
    const [parent, key] = pick(places);
    if (kind < 6 && parent !== box) { if (Array.isArray(parent)) parent.splice(Number(key), 1); else delete parent[key]; } else parent[key] = structuredClone(pick(values));
  }
  return box.value;
}
const changed = (make) => { let value = make(); for (let times = pick([0, 0, 1, 1, 2]); times > 0; times -= 1) if (value !== null && typeof value === 'object') value = change(value); return value; };
const table = (make, check, total = Number(count)) => Array.from({ length: total }, () => { const text = textOf(changed(make)); return [text, check(read(text))]; });

const checks = {
  relayBody: table(relayBody, (value) => relayModule.validRelayBody(value)),
  relayBodyWithMachine: table(() => ({ ...relayBody(), machineId: pick([A, B]) }), (value) => relayModule.validRelayBody(value, { withMachine: true })),
  resolveRequest: table(() => ({ api: 2, target: target() }), (value) => relayModule.validResolveRequest(value, A)),
  resolveReply: table(resolveReply, (value) => relayModule.validResolveReply(value)),
  deliverRequest: table(deliverRequest, (value) => relayModule.validDeliverRequest(value, A)),
  deliverReply: table(deliverReply, (value) => relayModule.validDeliverReply(value)),
  boundReply: table(outcome, (value) => relayModule.validBoundReply(value)),
  receiptBody: table(() => ({ machineId: pick([A, B]), control: control() }), (value) => relayModule.validReceiptBody(value)),
  receiptRequest: table(() => ({ api: 2, control: control() }), (value) => relayModule.validReceiptRequest(value)),
  relayReply: table(relayReply, (value) => relayModule.validRelayReply(value)),
  peerList: table(peerList, (value) => { const list = relayModule.validPeerList(value); return list && createHash('sha256').update(json(list)).digest('hex'); }),
};
const limits = [1_048_575, 1_048_576, 1_048_577].map((length) => textOf({ ...relayBody(), targetSessionId: uuid(1), sender: { ...sender(), name: 'task' },
  control: undefined, message: { msgId: uuid(1), text: `@x*${length}@`, hopChain: [] } }));
checks.relayBody.push(...limits.map((text) => [text, relayModule.validRelayBody(read(text))]));

const idle = () => new Promise((resolve) => setImmediate(resolve));

const root = mkdtempSync(path.join(os.tmpdir(), 'asb-make-relay-'));
process.on('exit', () => rmSync(root, { recursive: true, force: true }));
mkdirSync(path.join(root, 'bridge', 'dist'), { recursive: true });
mkdirSync(path.join(root, 'bin'));
writeFileSync(path.join(root, 'bridge', 'dist', 'relay.js'), '');
for (const name of ['bun', 'cat']) writeFileSync(path.join(root, 'bin', name), '#!/bin/sh\n', { mode: 0o755 });

const pin = (id) => id + 'f'.repeat(48);
const answerOf = (spec, options) => {
  if (spec.error !== undefined) throw Object.assign(new Error('timeout'), { handedOff: spec.error });
  // `"$msgId"` is the ID of the request.
  return { status: spec.status, body: spec.body === undefined ? null : JSON.parse(spec.body.replaceAll('$msgId', options.body?.message?.msgId ?? '')), address: '10.0.0.9' };
};

// The replies of a member, of the relay, and of the binder.
const requestError = () => ({ error: some(0.5) });
const status = () => pick([400, 401, 403, 404, 410, 413, 429, 500]);
const resolves = () => some(0.75) ? { status: 200, body: json({ api: 2, outcome: 'ready' }) } : some(0.3) ? requestError() : some(0.5) ? { status: status(), body: '{"error":"x"}' }
  : { status: 200, body: textOf(changed(resolveReply)) };
const delivers = () => some(0.4) ? { status: 200, body: json({ api: 2, msgId: '$msgId', outcome: 'submitted' }) } : some(0.2) ? requestError() : some(0.3) ? { status: status(), body: '{"error":"x"}' }
  : { status: 200, body: textOf(changed(() => outcome({ api: 2, msgId: '$msgId' }))) };
const v1 = () => some(0.4) ? { status: 200, body: json(relayReply()) } : some(0.3) ? requestError() : some(0.5) ? { status: status(), body: '{"error":"x"}' }
  : { status: 200, body: textOf(changed(relayReply)) };
const relayAnswers = () => some(0.15) ? [200, list()] : some(0.35) ? [200, json({ outcome: 'submitted' })] : some(0.3) ? [200, json(relayReply())] : some(0.3) ? [pick([400, 401, 404, 500]), '{"error":"x"}']
  : some(0.5) ? [200, textOf(changed(outcome))] : [200, pick(['', '{', 'null', '{"peers":[]}', '{"applied":1}'])];
const binds = () => some(0.7) ? { lifeMs: pick([10_000, 10_000, 2000, 1, 0]), hostSessionId: some(0.3) ? `local_${uuid(1)}` : undefined } : { code: pick([...EXACT_REASONS, 'scope-required', 'throw']) };
const list = () => textOf(some(0.9) ? { peers: Array.from({ length: int(3) }, () => ({ ...peer(), name: pick(['task', 'half \ud83d', 'live']), status: 'idle' })) } : changed(() => peerList(1)));

const desktop = (n) => ({ sourceId: 'claude-desktop-code', scopeTag: 'c'.repeat(32), type: 'claude-local', appId: `local_${uuid(n)}` });
const exactTarget = () => some(0.6) ? desktop(int(6)) : target();
// The message IDs of the last sends, for their receipts.
let recent = [];
const receipt = () => { const value = control(); if (recent.length && some(0.85)) value.orig_msg_id = pick(recent); return value; };
const keep = (value) => { recent.push(value.msgId); return value; };
// A life of `kind` has mostly these steps.
const step = (usual) => {
  const kind = usual && some(0.7) ? pick(usual) : pick(['deliver', 'resolve', 'deliverExact', 'deliverExact', 'receipt', 'receipt', 'receipt', 'open', 'open', 'send', 'send', 'send', 'send', 'exact', 'exact', 'exact', 'sendReceipt',
    'bound', 'clock', 'members', 'relay', 'bind', 'answers', 'answers', 'outbox', 'peers', 'restart']);
  const caller = some(usual ? 0.9 : 0.6) ? pin(B) : pick([pin(C), B + 'e'.repeat(48)]);
  const mostly = (make) => (some(0.85) ? make() : changed(make));
  const goodSender = (machineId) => ({ ...sender(), machineId, name: 'made-up-task' });
  switch (kind) {
    case 'deliver': return { do: kind, value: textOf(mostly(() => ({ ...relayBody(), sender: goodSender(pick([B, B, A])) }))), caller };
    case 'resolve': return { do: kind, value: textOf(mostly(() => ({ api: 2, target: target() }))), caller };
    case 'deliverExact': return { do: kind, value: textOf(mostly(() => ({ ...deliverRequest(), remainingMs: pick([9000, 9000, 6100, 6000, 500, 0, 10_000]), sender: goodSender(pick([B, B, B, A])),
      message: { ...message(), hopChain: [] } }))), caller };
    case 'receipt': return { do: 'deliverExact', value: textOf(some(0.95) ? { api: 2, control: receipt() } : changed(() => ({ api: 2, control: control() }))), caller };
    case 'open': return { do: kind, target: exactTarget(), sessionIds: some(0.1) ? ['local_x'] : [anyUuid(), 'bridge:x', anyUuid()].slice(int(3)),
      name: pick(['Made-up task', 'Made-up\ntask', '', ' \x85 ', '@n*127@😀', '@n*126@ 😀', 'half \ud83d']), machineId: some(0.75) ? B : pick([C, A]) };
    case 'send': return { do: kind, value: textOf(mostly(() => ({ targetSessionId: anyUuid(), sender: goodSender(pick([A, A, A, A, B])), machineId: pick([B, B, B, C, A]),
      ...(some(0.8) ? { message: keep({ ...message(), msgId: uuid(10 + int(90)) }) } : { control: control() }) }))) };
    case 'exact': return { do: kind, target: usual ? desktop(1) : exactTarget(), machineId: usual ? B : pick([B, B, B, C, A]), sender: textOf(clean({ ...goodSender(A), machineId: undefined })), message: textOf(mostly(() => keep({ ...message(), msgId: uuid(10 + int(90)) }))),
      remainingMs: pick([10_000, 10_000, 20_000, 5000, 1001, 1000, 0]), pid: pick([4242, 4242, 4243]), receiptReference: some(0.2) ? 'asb:abcd/abcdefgh' : undefined };
    case 'sendReceipt': return { do: kind, value: textOf(mostly(() => ({ machineId: pick([A, A, B, C]), control: some(0.5) ? { ...control(), status: 'dropped', drop_reason: pick(['queue-full', 'half \ud83d', '']) } : control() }))) };
    case 'bound': return { do: kind, sender: textOf(goodSender(A)), message: textOf(message()), phoneInput: some(0.4) ? textOf({ requestId: 'x', text: 'half \ud83d' }) : undefined };
    case 'clock': return { do: kind, ms: pick([1, 1000, 14_999, 15_001, 9 * 60_000, 10 * 60_000 - 1, 10 * 60_000, 30 * 60_000]) };
    case 'members': return { do: kind, members: [[B, some(0.9), pick(['', '10.0.0.3'])], ...(some(0.7) ? [[C, some(0.7), '']] : [])] };
    case 'relay': return { do: kind, answer: relayAnswers() };
    case 'bind': return { do: kind, bind: clean(binds()) };
    case 'answers': return { do: kind, resolve: resolves(), deliver: delivers(), v1: v1() };
    case 'outbox': return { do: kind, outbox: pick(['ok', 'unsent', 'lost']) };
    case 'peers': return { do: kind, peers: { [B]: list(), [C]: list() } };
    default: return { do: 'restart' };
  }
};

async function life() {
  recent = [];
  const start = { runs: some(0.9), peers: { [B]: list(), [C]: list() } };
  const usual = pick([undefined, undefined, ['exact', 'exact', 'receipt', 'receipt', 'receipt'], ['open', 'send', 'send', 'receipt', 'receipt']]);
  const answers = { do: 'answers', resolve: { status: 200, body: json({ api: 2, outcome: 'ready' }) }, deliver: delivers(), v1: v1() };
  if (usual) answers.deliver = { status: 200, body: json({ api: 2, msgId: '$msgId', outcome: pick(['submitted', 'unknown']) }) };
  const steps = [answers, ...Array.from({ length: 6 + int(14) }, () => step(usual))];
  const world = { clock: 1_000_000, relay: [200, '{"outcome":"submitted"}'], bind: { lifeMs: 10_000 }, outbox: 'ok', peers: start.peers, listed: new Set(), retries: 0 };
  let seen = [];
  const members = (items) => items.map(([machineId, online, lastAddress]) => ({ online, lastAddress, member: { machineId, name: machineId === B ? 'beta' : 'gamma 😀', certFingerprint: pin(machineId),
    addresses: [{ kind: 'lan', address: '10.0.0.2' }], port: 4630 } }));
  world.members = members([[B, true, '10.0.0.2'], [C, true, '']]);
  const relayServer = http.createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    seen.push(['relay', request.method, request.url, Buffer.concat(chunks).toString()]);
    response.writeHead(world.relay[0], { 'content-type': 'application/json' });
    response.end(world.relay[1]);
  });
  await new Promise((resolve) => relayServer.listen(0, '127.0.0.1', resolve));
  const group = { self: () => ({ machineId: A, name: 'alpha' }), selfName: () => 'alpha', peerStates: () => world.members, tls: async () => ({ fingerprint: 'own' }) };
  const supervisor = createRelaySupervisor({ group, port: 4659, sourceToken: 'd'.repeat(64), root, platform: 'linux', env: { PATH: path.join(root, 'bin'), XDG_RUNTIME_DIR: path.join(root, 'run') },
    log: (line) => seen.push(['log', line]), now: () => world.clock, stopMs: 5000,
    bindTarget: async ({ reference, msgId, remainingMs, wakeReady, wakeWithinMs }) => {
      seen.push(['bind', reference, remainingMs === 0 && wakeReady ? 'uuid' : msgId, remainingMs, wakeReady ? 'ready' : wakeWithinMs]);
      if (world.bind.code === 'throw') throw new Error('boom');
      if (world.bind.code) return { ok: false, code: world.bind.code };
      return { ok: true, binding: clean({ registryHome: '/synthetic/sessions', runtimeSessionId: uuid(5), pid: 5, procStart: '50', messagingSocketPath: '/synthetic/5.sock', msgId,
        hostSessionId: world.bind.hostSessionId, expiresAtMs: world.clock + world.bind.lifeMs }) };
    },
    outbox: async (inbox, request, timeoutMs, configDir) => {
      seen.push(['outbox', inbox, json(request), timeoutMs, configDir]);
      if (world.outbox !== 'ok') throw Object.assign(new Error('x'), { unsent: world.outbox === 'unsent' });
      return 1;
    },
    request: async (options) => {
      const { machineId } = options.member;
      if (options.path === '/peer/v1/peers') {
        if (world.listed.has(machineId)) throw new Error('offline');
        world.listed.add(machineId);
        return { status: 200, body: read(world.peers[machineId]) };
      }
      seen.push(['request', machineId, options.method, options.path, options.timeoutMs, options.lastAddress ?? '', json(options.body)]);
      return answerOf(world.answers[{ '/peer/v2/resolve-session': 'resolve', '/peer/v2/deliver': 'deliver', '/peer/v1/deliver': 'v1' }[options.path]], options);
    },
    spawn: () => {
      const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), exitCode: null, signalCode: null });
      child.kill = () => { setImmediate(() => { child.signalCode = 'SIGTERM'; child.emit('exit', null, 'SIGTERM'); }); };
      setImmediate(() => child.stdout.write(`${json({ port: relayServer.address().port, token: 'e'.repeat(64) })}\n`));
      return child;
    } });
  const starting = async () => {
    world.listed.clear();
    await supervisor.start();
    await idle();
    await idle();
  };
  if (start.runs) await starting();
  const run = async (item) => {
    switch (item.do) {
      case 'deliver': return supervisor.peerDeliver(read(item.value), item.caller);
      case 'resolve': return supervisor.peerResolveExact(read(item.value), item.caller);
      case 'deliverExact': return supervisor.peerDeliverExact(read(item.value), item.caller);
      case 'open': {
        const identity = { reference: formatReference({ machineId: item.machineId, ...item.target }), machineId: item.machineId, ...item.target };
        return supervisor.openOnDemand({ identity, sessionIds: item.sessionIds, name: expand(item.name) });
      }
      case 'send': return supervisor.send(read(item.value));
      case 'exact': {
        const identity = { reference: formatReference({ machineId: item.machineId, ...item.target }), machineId: item.machineId, ...item.target };
        return supervisor.sendExact({ identity, sender: read(item.sender), message: read(item.message), remainingMs: item.remainingMs, receiptReference: item.receiptReference,
          returnTo: { runtimeSessionId: uuid(9), pid: item.pid, procStart: '42', messagingSocketPath: '/synthetic/run/4242.sock', configDir: '/synthetic/codex' } });
      }
      case 'sendReceipt': return supervisor.sendReceipt(read(item.value), (msgId, why) => seen.push(['drop', msgId, why]));
      case 'bound': {
        const binding = { registryHome: '/synthetic/sessions', runtimeSessionId: uuid(5), pid: 5, procStart: '50', messagingSocketPath: '/synthetic/5.sock', msgId: uuid(1), expiresAtMs: 5 };
        try { return await supervisor.deliverBoundPhone(binding, read(item.sender), read(item.message), item.phoneInput && read(item.phoneInput)); }
        catch (error) { return { code: error.code, message: error.message, status: error.status ?? null }; }
      }
      case 'clock': world.clock += item.ms; return null;
      case 'members': world.members = members(item.members); return null;
      case 'relay': world.relay = item.answer; return null;
      case 'bind': world.bind = item.bind; return null;
      case 'answers': world.answers = item; return null;
      case 'outbox': world.outbox = item.outbox; return null;
      case 'peers': world.peers = item.peers; return null;
      default: await supervisor.stop(); await starting(); return null;
    }
  };
  const results = [];
  let last = null;
  for (const item of steps) {
    seen = [];
    const result = await run(item);
    const remote = json(supervisor.remotePeers());
    // `null`: the same as after the step before. The list that this machine gives comes from the relay.
    const events = seen;
    seen = [];
    results.push([json(result), events, remote === last ? null : remote, item.do === 'relay' || item.do === 'restart' ? json(await supervisor.peerPeers()) : null, supervisor.status().state]);
    last = remote;
  }
  await supervisor.stop();
  await new Promise((resolve) => { relayServer.closeAllConnections(); relayServer.close(resolve); });
  return { ...start, steps, results };
}
const supervisors = [];
for (let done = 0; done < Number(lives); done += 40) supervisors.push(...await Promise.all(Array.from({ length: Math.min(40, Number(lives) - done) }, life)));

// `memberOutcome` through one send for each reply.
const outcomes = [];
{
  let reply;
  const states = [{ online: true, member: { machineId: B, name: 'beta', certFingerprint: pin(B), addresses: [], port: 4630 } }];
  const supervisor = createRelaySupervisor({ group: { self: () => ({ machineId: A }), selfName: () => '', peerStates: () => states, tls: async () => ({}) }, port: 1, sourceToken: 'x', root, platform: 'linux',
    env: { PATH: path.join(root, 'bin'), XDG_RUNTIME_DIR: path.join(root, 'run') }, log: () => {},
    request: async (options) => (options.path === '/peer/v1/peers' ? { status: 200, body: { peers: [] } } : reply),
    spawn: () => {
      const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), exitCode: null, signalCode: null });
      child.kill = () => setImmediate(() => child.emit('exit', 0, null));
      setImmediate(() => child.stdout.write(`${json({ port: 1, token: 'e'.repeat(64) })}\n`));
      return child;
    } });
  await supervisor.start();
  await idle();
  for (let index = 0; index < Number(count); index += 1) {
    const text = textOf(changed(relayReply));
    reply = { status: pick([200, 200, 200, 200, 204, 400, 401, 403, 404, 410, 413, 500]), body: read(text) };
    const sent = await supervisor.send({ machineId: B, targetSessionId: uuid(1), sender: { machineId: A, sessionId: uuid(2), name: 'x', mode: 'unknown', agent: 'codex' }, message: { msgId: uuid(3), text: 'x', hopChain: [] } });
    outcomes.push([reply.status, text, json(sent.body)]);
  }
  await supervisor.stop();
}

// The updater. A package of the port also has its packed programs, which are usual files for the baseline.
const version = () => pick(['1.26.0', '1.26.0', '1.26.1', '1.27.0', '1.9.10', '2.0.0', '1.26.0-rc.1', '1.26.0+x', '01.26.0', '', 'x', '1.26', '1.26.0-', '1.26.0-a+b.c', '99999999999999999999.0.0']);
const builds = ['a', 'b', 'c'].map((letter) => letter.repeat(40));
const asb = () => ({ asbVersion: version(), asbBuild: pick([...builds, '']), asbBuildAtMs: pick([0, 1000, 1001, 2000]) });
const newer = Array.from({ length: Number(count) }, () => { const [other, own] = [asb(), asb()]; return [other, own, newerAsb(other, own)]; });
const roots = ['/home/a/.local/share/asb/releases/1.26.0', '/home/a/asb/releases/1.26.0-rc', '/home/a/asb/releases/v1.26.0', 'C:\\Users\\a\\asb\\releases\\1.26.0', '/asb/releases/12.0.345', 'asb/releases/1.2.3', '/x/asb\\releases/1.2.3',
  '/usr/lib/node_modules/agent-switch-board', 'C:\\npm\\node_modules\\agent-switch-board', '/usr/lib/node_modules/agent-switch-board/x', 'node_modules/agent-switch-board', '/x/node_modules/agent-switch-board\n', '/home/a/ASB', ''];
const kinds = Array.from({ length: Number(count) }, () => {
  const env = clean({ ASB_SYSTEM_INSTALL: pick([undefined, undefined, undefined, '1', '0', '']), ASB_INSTALLED_LAUNCHER: pick(['/home/a/.local/bin/asb', '/home/a/.local/bin/asb', undefined, '']) });
  const root = pick(roots);
  const { kind, refusal } = installKind(root, env);
  return [root, env, kind, refusal];
});

// A `ustar` archive with these files.
function tar(files) {
  const blocks = [];
  for (const [name, text] of files) {
    const header = Buffer.alloc(512);
    const field = (value, at, length) => header.write(value, at, length, 'latin1');
    field(name, 0, 100);
    field('0000755\0', 100, 8);
    field('0000000\0', 108, 8);
    field('0000000\0', 116, 8);
    field(`${text.length.toString(8).padStart(11, '0')}\0`, 124, 12);
    field('00000000000\0', 136, 12);
    field('        ', 148, 8);
    field('0', 156, 1);
    field('ustar\u000000', 257, 8);
    field(`${header.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, '0')}\0 `, 148, 8);
    blocks.push(header, Buffer.from(text), Buffer.alloc((512 - (text.length % 512)) % 512));
  }
  return Buffer.concat([...blocks, Buffer.alloc(1024)]);
}
const base64 = (value) => Buffer.from(value).toString('base64');
const archive = gzipSync(tar([['asb-board', 'x'.repeat(700)], ['asb', '#!/bin/sh\n'], ['asb-tray', '']]));
const program = [{ path: 'programs/linux-x64.tar.gz', data: archive.toString('base64') },
  { path: 'programs/sha256.json', data: base64(json({ 'linux-x64': createHash('sha256').update(archive).digest('hex') })) }];

const [OLD, NEW] = builds;
const packageOf = () => {
  const build = pick([NEW, NEW, NEW, NEW, builds[2], OLD]);
  const files = [{ path: 'package.json', data: base64('{}') }, { path: 'src/build.txt', data: base64(some(0.85) ? `${build} 2\n` : pick([build, `${build}\n`])) }, { path: 'scripts/asb-package.mjs', data: '' },
    { path: 'scripts/asb', data: base64('#!/bin/sh\n') }, { path: 'install.sh', data: base64('x') }, { path: 'src/a.mjs', data: pick(['YWJj', 'YWJ', 'YW', 'Y', 'Y W\nJj', 'YWJj====YWJj', '-_-_', '+/+/', 'YQ==YQ==', 'half\ud83d', 'é€YWJj']) }, ...program];
  const value = { api: 1, version: some(0.7) ? '1.26.0' : pick(['1.27.0', '1.25.0', '', ['1.27.0'], 1, null]), build, builtAtMs: some(0.7) ? 2000 : pick([1000, 500, '2000', 1000.5, null, 'x']), files };
  if (some(0.25)) {
    pick([() => { value.files.push({ path: pick(['../x', '/etc/x', 'a//b', 'a\\b', 'C:x', '', 'src/..', 'src/a\n', 'src/ü', 'half\ud83d']), data: '' }); }, () => { value.files.push({ path: 'x', data: pick([1, null]) }); },
      () => { value.files.splice(int(3), 1); }, () => { value.files = pick([null, {}, 'x', []]); }, () => { value.build = pick(['../x', NEW.toUpperCase(), 7, `${NEW}\n`, null]); },
      () => { value.files.push({ path: 'src/a.mjs', data: base64('twice') }); }, () => { value.files.push(null); }, () => { delete value.version; }, () => { delete value.builtAtMs; }])();
  }
  return value;
};
const hash = (file) => createHash('sha256').update(readFileSync(file)).digest('hex').slice(0, 12);
async function updaterLife() {
  const folder = mkdtempSync(path.join(root, 'update-'));
  const directory = path.join(folder, 'update');
  const world = { now: 1_000_000 };
  const own = { asbVersion: '1.26.0', asbBuild: some(0.9) ? OLD : '', asbBuildAtMs: 1000 };
  const env = clean({ ASB_INSTALLED_LAUNCHER: some(0.8) ? '/home/a/.local/bin/asb' : undefined, OTHER: 'ü' });
  const installRoot = some(0.92) ? pick(['/home/a/.local/share/asb/releases/1.26.0/', '/usr/lib/node_modules/agent-switch-board//']) : '/home/a/ASB';
  let seen = [];
  let child = null;
  let starts = true;
  const settings = { ...own, env, platform: 'linux', root: installRoot, directory, node: '/node', pid: 77, now: () => world.now, log: (line) => seen.push(['log', line.replaceAll(folder, '<folder>')]),
    spawn: (program, args, options) => {
      const started = Object.assign(new EventEmitter(), { unref() {} });
      seen.push(['start', args[1].replaceAll(folder, '<folder>'), json(options.env)]);
      child = started;
      setImmediate(() => (starts ? started.emit('spawn') : started.emit('error', new Error('spawn updater EACCES'))));
      return started;
    } };
  let update = createMachineUpdate(settings);
  const makeStep = () => {
    const kind = pick(['start', 'start', 'start', 'exit', 'clock', 'tried', 'mark', 'mark', 'refresh', 'refresh', 'file', 'file', 'updated', 'result']);
    switch (kind) {
      case 'start': return { do: kind, package: some(0.12) ? { error: pick(['/secret/path', 'half \ud83d']), status: some(0.5) ? 409 : 500 } : { value: json(some(0.03) ? null : packageOf()) }, starts: some(0.9) };
      case 'exit': return { do: kind, code: pick([0, 1, 1, null]) };
      case 'clock': return { do: kind, ms: pick([1, 599_999, 600_000]) };
      case 'tried': return { do: kind, build: pick(builds) };
      case 'mark': return { do: kind, builds: some(0.8) ? [pick(builds)] : Array.from({ length: pick([48, 49, 50, 51]) }, (_, index) => `b${index}`) };
      case 'refresh': return { do: kind };
      case 'updated': return { do: kind, build: pick(builds) };
      case 'result': return { do: kind, state: json(changed(() => ({ state: pick(['done', 'running', 'failed']), build: pick([NEW, OLD]), from: pick([OLD, OLD, NEW]), startedAtMs: pick([1_000_000, '1000000', '#1.0e6#']),
        error: pick(['', 'The installation failed.', 'half \ud83d']) }))).replace(/"#([^"#]*)#"/g, '$1').replace(/"proto#"/g, '"__proto__"') };
      default: return { do: kind, name: pick(['state.json', 'history.json']), text: pick(['', 'x', 'null', '[]', '{"schema":2,"state":"failed","from":"' + OLD + '"}', '{"schema":1,"z":{"1":2},"tried":["x"],"bridge":"y","a":null}',
        '{"a":1,"schema":1,"2":3}', `{"schema":1.0,"state":"failed","from":"${OLD}"}`]) };
    }
  };
  const file = (name) => { try { return readFileSync(path.join(directory, name), 'utf8').replaceAll(folder, '<folder>'); } catch { return null; } };
  const tree = () => (existsSync(directory) ? readdirSync(directory, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile() && !entry.name.endsWith('.json') || /package$|scripts|src|programs/.test(entry.parentPath))
    .filter((entry) => entry.isFile()).map((entry) => path.join(entry.parentPath, entry.name)).sort().map((name) => [path.relative(directory, name), statSync(name).mode & 0o777, hash(name)]) : []);
  const run = async (item) => {
    switch (item.do) {
      case 'start': {
        starts = item.starts;
        const { error, status: code, value } = item.package;
        try {
          await update.start(async () => { if (error !== undefined) throw Object.assign(new Error(error), code === 409 ? { statusCode: 409 } : {}); return JSON.parse(value); });
          return 'started';
        } catch (failure) { return [failure.statusCode ?? 500, failure.message]; }
      }
      case 'exit': if (child) { await Promise.all(child.listeners('exit').map((listener) => listener(item.code))); child = null; } return null;
      case 'clock': world.now += item.ms; return null;
      case 'tried': return update.tried(item.build);
      case 'mark': for (const build of item.builds) await update.markTried(build); return null;
      case 'refresh': { let runs = 0; await update.refreshBridge(async () => { runs += 1; }); return runs; }
      case 'updated': update = createMachineUpdate({ ...settings, asbBuild: item.build }); child = null; return null;
      case 'result': await writeUpdateState(directory, JSON.parse(item.state)); return null;
      default: mkdirSync(directory, { recursive: true, mode: 0o700 }); writeFileSync(path.join(directory, item.name), item.text); chmodSync(path.join(directory, item.name), 0o600); return null;
    }
  };
  const steps = Array.from({ length: 5 + int(8) }, makeStep);
  const results = [];
  for (const item of steps) {
    seen = [];
    const result = await run(item);
    results.push([json(result), seen, json(await update.state()), file('state.json'), file('history.json'), createHash('sha256').update(json(tree())).digest('hex')]);
  }
  return { own, env, root: installRoot, refusal: update.refusal, steps, results };
}
const updates = [];
for (let done = 0; done < Number(lives); done += 40) updates.push(...await Promise.all(Array.from({ length: Math.min(40, Number(lives) - done) }, updaterLife)));

// The file bytes of odd base64 texts, also with units whose low byte is a letter, a digit, `-`, or `=`.
const base64Units = [...'ABYZabyz0189+/-_', ...'= \n!'];
const base64Unit = () => (some(0.7) ? pick(base64Units.slice(0, 16)) : some(0.4) ? pick(base64Units) : some(0.8) ? String.fromCharCode(pick(base64Units).charCodeAt(0) + 256 * pick([1, 2, 0x4e, 0xd8, 0xdc, 0xff])) : pick(['é', '😀', '\ud83d']));
const datas = Array.from({ length: 400 }, () => Array.from({ length: int(14) }, base64Unit).join(''));
const dataFolder = path.join(root, 'datas');
await writePackage({ build: NEW, files: [...['package.json', 'scripts/asb-package.mjs'].map((name) => ({ path: name, data: '' })), { path: 'src/build.txt', data: base64(NEW) },
  ...datas.map((data, index) => ({ path: `src/${index}.mjs`, data }))] }, dataFolder);
const base64Texts = datas.map((data, index) => [data, readFileSync(path.join(dataFolder, 'src', `${index}.mjs`)).toString('hex')]);

// An updater in its own folder, with its log lines.
const plainUpdate = (name) => {
  const directory = path.join(root, name);
  mkdirSync(directory, { mode: 0o700 });
  const logs = [];
  const shown = (text) => text.replaceAll(root, '<folder>').replaceAll(`<folder>/${name}`, '<folder>/update');
  const update = createMachineUpdate({ asbVersion: '1.26.0', asbBuild: OLD, asbBuildAtMs: 1000, env: { ASB_INSTALLED_LAUNCHER: '/asb' }, platform: 'linux', root: '/home/a/asb/releases/1.26.0', directory,
    node: '/node', pid: 77, now: () => 1_000_000, log: (line) => logs.push(shown(line)), spawn: () => { throw new Error('spawn updater EACCES'); } });
  return { directory, logs, shown, update };
};

// `tried` and `markTried` with a `tried` that is no list of builds: [file text, result or error of `tried`, error of `markTried`, file text after it].
const histories = [];
for (const tried of ['1', '1.5', '0', '-0', 'true', 'false', 'null', '{}', '{"length":1}', '{"includes":1}', '[]', '["a",1,null]', json([NEW]), '""', '"x"', json(NEW), json(`z${NEW}y`), json(NEW.slice(1)),
  '"\\ud83dx😀"', json('n'.repeat(49)), json('n'.repeat(50)), json('😀'.repeat(51))]) {
  const { directory, update } = plainUpdate(`history-${histories.length}`);
  const file = path.join(directory, 'history.json');
  const text = `{"schema":1,"tried":${tried},"z":2}`;
  writeFileSync(file, text);
  const wasTried = await update.tried(NEW).catch((error) => error.message);
  const marked = await update.markTried(NEW).then(() => null, (error) => error.message);
  histories.push([text, wasTried, marked, readFileSync(file, 'utf8')]);
}

// The folders of a package that ASB cannot make: [fault, status, message, log lines].
const faults = [];
for (const fault of ['locked update folder', 'locked build folder', 'link to nothing']) {
  const { directory, logs, shown, update } = plainUpdate(`fault-${faults.length}`);
  const folder = path.join(directory, NEW);
  if (fault === 'locked update folder') chmodSync(directory, 0o500);
  if (fault === 'locked build folder') mkdirSync(folder, { mode: 0o500 });
  if (fault === 'link to nothing') symlinkSync('nothing', folder);
  const value = { version: '1.27.0', build: NEW, builtAtMs: 2000, files: [{ path: 'package.json', data: '' }, { path: 'src/build.txt', data: base64(NEW) }, { path: 'scripts/asb-package.mjs', data: '' }, ...program] };
  const error = await update.start(async () => value).then(() => null, (failure) => failure);
  chmodSync(directory, 0o700);
  faults.push([fault, error.statusCode ?? 500, shown(error.message), logs]);
}

// An update to a build whose folder is there with other rights, and whose updater does not start: [folder with the rights, rights, files, status, message,
// log lines, what is left of the build]. Only one entry of a folder fails, because the calls of `rm` run at the same time.
const removals = [];
for (const place of ['.', 'package', 'package/src']) {
  for (const files of [[], place === 'package/src' ? ['package/a', 'package/src/x', 'package/z'] : ['package/src/x']]) {
    for (let mode = 0; mode <= 0o700; mode += 0o100) {
      const { directory, logs, shown, update } = plainUpdate(`removal-${removals.length}`);
      const folder = path.join(directory, NEW);
      for (const name of [place, ...files.map((file) => path.dirname(file))]) mkdirSync(path.join(folder, name), { recursive: true });
      for (const file of files) writeFileSync(path.join(folder, file), 'old');
      chmodSync(path.join(folder, place), mode);
      const value = { version: '1.27.0', build: NEW, builtAtMs: 2000, files: [{ path: 'package.json', data: '' }, { path: 'src/build.txt', data: base64(NEW) }, { path: 'scripts/asb-package.mjs', data: '' }, ...program] };
      const error = await update.start(async () => value).then(() => null, (failure) => failure);
      // `rm` gives its first error while it still deletes other entries.
      await new Promise((resolve) => setTimeout(resolve, 20));
      if (existsSync(path.join(folder, place))) chmodSync(path.join(folder, place), 0o700);
      const left = existsSync(folder) ? readdirSync(folder, { recursive: true }).sort() : null;
      removals.push([place, mode, files, error.statusCode ?? 500, shown(error.message), logs, left]);
    }
  }
}

writeFileSync(path.join(output, 'machine-relay.json'), `{\n${Object.entries({ checks, supervisors, outcomes, newer, kinds, updates, base64Texts, histories, faults, removals }).map(([name, value]) => `${json(name)}: ${json(value)}`).join(',\n')}\n}\n`);
const tally = (items) => json(items.reduce((sums, item) => ({ ...sums, [item]: (sums[item] ?? 0) + 1 }), {}));
for (const [name, cases] of Object.entries(checks)) console.log(name, tally(cases.map(([, result]) => (typeof result === 'string' ? 'list' : String(result)))));
console.log('supervisor steps', supervisors.reduce((sum, item) => sum + item.steps.length, 0));
const replies = supervisors.flatMap((item) => item.steps.map((one, index) => `${one.do} ${item.results[index][0].slice(0, 160).replace(/[0-9a-fA-F]{8}-[0-9a-fA-F-]+/g, 'ID')}`));
if (process.env.TALLY) console.log(replies.filter((text, index) => replies.indexOf(text) === index).map((text) => `${replies.filter((item) => item === text).length} ${text}`).join('\n'));
console.log('update results', tally(updates.flatMap((item) => item.steps.map((one, index) => (one.do === 'start' ? item.results[index][0] : one.do)))));
process.exit(0);
