// Generates tests/fixtures/bridge-relay.json by running baseline 1.26.0 pure functions
// from bridge/src/relay.ts and bridge/src/claude-input.ts on >= 500 seeded cases each.
// Usage: ASB_BASELINE=/path/to/baseline-1.26 bun tests/fixtures/make-bridge-relay.mjs

import { writeFileSync } from 'node:fs';
import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE to the baseline-1.26 worktree');
  process.exit(1);
}

const relay = await import(path.resolve(baseline, 'bridge/src/relay.ts'));
const claudeInput = await import(path.resolve(baseline, 'bridge/src/claude-input.ts'));

const SEED = Number(process.env.ASB_SEED ?? '50012026');
let state = BigInt(SEED) & 0xffffffffffffffffn;
if (state === 0n) state = 1n;
function nextU64() {
  state ^= (state << 13n) & 0xffffffffffffffffn;
  state ^= state >> 7n;
  state ^= (state << 17n) & 0xffffffffffffffffn;
  return state;
}
function randInt(n) {
  return Number(nextU64() % BigInt(n));
}
function pick(arr) {
  return arr[randInt(arr.length)];
}
function maybe(num, den) {
  return randInt(den) < num;
}

const UUIDS = Array.from({ length: 48 }, (_, i) =>
  `019b2c3d-4e5f-7a6b-8c7d-${i.toString(16).padStart(12, '0')}`
);
const MACHINES = ['aaaaaaaaaaaaaaaa', 'bbbbbbbbbbbbbbbb', 'cccccccccccccccc', '0123456789abcdef'];
const COUNT = 520;

// 1. proxyPlan (520 cases)
const proxyPlanCases = [];
for (let i = 0; i < COUNT; i++) {
  const nowMs = 10_000_000_000;
  const homeCount = 1 + randInt(4);
  const homePaths = ['/h0', '/h1', '/h2', '/h0'];
  const homes = Array.from({ length: homeCount }, (_, k) => ({
    path: homePaths[k % homePaths.length],
    remoteClaude: pick(['auto', 'bridge', 'native']),
    hasRemoteControl: maybe(1, 2),
  }));
  const remoteCount = i < 20 ? 35 + randInt(10) : randInt(14);
  const remote = [];
  for (let r = 0; r < remoteCount; r++) {
    remote.push({
      machineId: pick(MACHINES),
      machineName: pick(['alpha', 'beta', 'Gamma', 'm-1']),
      online: maybe(3, 4),
      sessionId: UUIDS[r % UUIDS.length],
      name: `task-${r}`,
      agent: pick(['claude', 'codex']),
      status: pick(['idle', 'busy', 'unknown']),
      remoteControl: maybe(1, 2),
    });
  }
  const reverseCount = randInt(8);
  const reverse = [];
  const ages = [
    0, 1, 119_999, 120_000, 120_001, 1_799_999, 1_800_000, 1_800_001,
    3_719_999, 3_720_000, 3_720_001, 600_000,
  ];
  for (let rv = 0; rv < reverseCount; rv++) {
    const listedPeer = remote.length && maybe(1, 2) ? pick(remote) : null;
    const machineId = listedPeer ? listedPeer.machineId : pick(MACHINES);
    const sessionId = listedPeer ? listedPeer.sessionId : pick(UUIDS);
    const agent = pick(['claude', 'codex', 'phone']);
    const age = pick(ages);
    const agyDelta = pick([undefined, -1, 0, 1, 5000]);
    const need = {
      home: pick(['/h0', '/h1', '/h2', '/other']),
      machineId,
      sessionId,
      atMs: nowMs - age,
      peer: {
        machineId,
        machineName: 'rev-machine',
        online: true,
        sessionId,
        name: agent === 'phone' ? pick(['user', 'Claude connector (a)']) : `rev-${rv}`,
        agent,
        status: 'old-status',
        remoteControl: false,
      },
    };
    if (agyDelta !== undefined) need.agyPhoneUntil = nowMs + agyDelta;
    reverse.push(need);
  }
  const out = [...relay.proxyPlan(homes, remote, reverse, nowMs).entries()];
  proxyPlanCases.push({ homes, remote, reverse, nowMs, out });
}

// 2. proxyName (520 cases)
const proxyNameCases = [];
const machineSamples = [
  'Beta', 'user', 'Phone', '---', '中文', '😀', 'a'.repeat(40), 'a'.repeat(64),
  'my-pc_1', 'A--B..C', 'x!@#', 'k\u212a', '', 'user-2', 'peer', '99',
];
const nameSamples = [
  'Fix the Bug!', '--a__b..c--', '2', '', '中文', '😀', 'x'.repeat(100),
  'y'.repeat(60) + '---', 'a'.repeat(59) + '-b', 'Phone', 'user', 'task_1', 'A/B\\C',
];
for (let i = 0; i < COUNT; i++) {
  const machineName = i === 0 ? '中文' : i === 1 ? 'user' : pick(machineSamples);
  const name = i === 0 ? '测试' : i === 1 ? '2' : pick(nameSamples);
  const taken = [];
  if (maybe(2, 3)) {
    const first = relay.proxyName(machineName, name, []);
    taken.push(first);
    const extra = randInt(12);
    for (let k = 0; k < extra; k++) {
      taken.push(relay.proxyName(machineName, name, taken));
    }
  }
  if (maybe(1, 3)) taken.push('unrelated', '', '-2', 'user', 'peer-user');
  const out = relay.proxyName(machineName, name, taken);
  proxyNameCases.push({ machineName, name, taken, out });
}

// 3. phoneName (520 cases)
const phoneNameCases = [];
const phoneBases = ['user', 'Phone', 'Claude connector (demo)', 'Claude connector', 'User'];
for (let i = 0; i < COUNT; i++) {
  const name = pick(phoneBases);
  const taken = [];
  const n = randInt(10);
  for (let k = 0; k < n; k++) {
    if (maybe(2, 3)) taken.push(k === 0 ? name : `${name}-${k + 1}`);
    else taken.push(pick(['phone', 'USER', 'user-1', 'other', `${name}-${k + 2}`]));
  }
  const out = relay.phoneName(taken, name);
  phoneNameCases.push({ taken, name, out });
}

// 4. receiptParts (520 cases)
const receiptPartsCases = [];
const statuses = ['held', 'denied', 'expired', 'delivered', 'refused', 'dropped'];
const detailSamples = [
  undefined, '', 'refused', 'a'.repeat(63), 'a'.repeat(64), 'a'.repeat(70),
  'x'.repeat(63) + '😀', 'x'.repeat(62) + '\ud800y',
];
const reasonSamples = [
  undefined, '', 'r'.repeat(999), 'r'.repeat(1000), 'r'.repeat(1010),
  'z'.repeat(999) + '😀', 'z'.repeat(998) + '\udc00!',
];
for (let i = 0; i < COUNT; i++) {
  const nowMs = 10_000_000_000;
  const writer = {
    pid: 50 + randInt(3),
    procStart: pick(['500', '501', undefined]),
    messagingSocketPath: pick(['/s/50.sock', '/s/51.sock']),
  };
  const rowKey = pick(['row-a', 'row-b']);
  const exactList = [];
  const exactMap = new Map();
  const exactCount = randInt(6);
  const ages = [0, 1000, 1_799_999, 1_800_000, 1_800_001];
  for (let k = 0; k < exactCount; k++) {
    const id = UUIDS[k];
    const entry = {
      rowKey: pick(['row-a', 'row-b', '']),
      machineId: pick(MACHINES),
      pid: 50 + randInt(3),
      procStart: pick(['500', '501']),
      messagingSocketPath: pick(['/s/50.sock', '/s/51.sock']),
      atMs: nowMs - pick(ages),
    };
    exactMap.set(id, entry);
    exactList.push([id, entry]);
  }
  const status = pick(statuses);
  const orig = UUIDS[randInt(8)];
  const frame = {
    msgV: 1,
    type: 'control',
    from: 'uds:/s/50.sock',
    action: 'peer_message_status',
    orig_msg_id: orig,
    status,
  };
  const sd = pick(detailSamples);
  if (sd !== undefined) frame.status_detail = sd;
  const rs = pick(reasonSamples);
  if (rs !== undefined) frame.reason = rs;
  const dr = pick(detailSamples);
  if (dr !== undefined) frame.drop_reason = dr;
  if (maybe(2, 3)) {
    const dlen = randInt(6);
    frame.dropped_msg_ids = Array.from({ length: dlen }, () => UUIDS[randInt(9)]);
  }
  const out = relay.receiptParts(frame, rowKey, writer, exactMap, nowMs);
  receiptPartsCases.push({ frame, rowKey, writer, exact: exactList, nowMs, out });
}

// 5. agyPhoneDrop (520 cases)
const agyPhoneDropCases = [];
const dropReasons = [
  undefined, '', 'agy-not-at-stop', 'expired-in-mailbox', 'paste-unverified', 'receiver-closed',
  'queue-full', 'delivery-refused',
];
for (let i = 0; i < COUNT; i++) {
  const nowMs = 20_000_000_000;
  const orig = UUIDS[randInt(3)];
  const rowKey = pick(['phone-row', 'other-row']);
  const writer = {
    entrypoint: pick(['agy-asb-bridge', 'cli', 'mcode-asb-bridge', undefined]),
    sessionId: UUIDS[10 + randInt(2)],
  };
  const exactList = [];
  const exactMap = new Map();
  if (maybe(4, 5)) {
    const age = pick([0, 3_719_999, 3_720_000, 3_720_001, 3_600_000]);
    const entry = {
      rowKey: pick(['phone-row', 'other-row', '']),
      machineId: pick(MACHINES),
      pid: 1,
      procStart: '100',
      messagingSocketPath: '/s/1.sock',
      atMs: nowMs - age,
    };
    if (maybe(4, 5)) entry.agyPhoneSession = UUIDS[10 + randInt(2)];
    exactMap.set(UUIDS[0], entry);
    exactList.push([UUIDS[0], entry]);
  }
  const frame = {
    msgV: 1,
    type: 'control',
    from: 'uds:/s/1.sock',
    action: 'peer_message_status',
    orig_msg_id: orig,
    status: pick(['dropped', 'delivered', 'expired']),
  };
  const dr = pick(dropReasons);
  if (dr !== undefined) frame.drop_reason = dr;
  if (maybe(1, 2)) frame.dropped_msg_ids = [orig, UUIDS[2]];
  const out = relay.agyPhoneDrop(frame, rowKey, writer, exactMap, nowMs) ?? null;
  agyPhoneDropCases.push({ frame, rowKey, writer, exact: exactList, nowMs, out });
}

// 6. forwardOutcome (520 cases)
const forwardOutcomeCases = [];
const validReplies = [
  { ok: true, outcome: 'socket-written' },
  { ok: false, reason: 'machine-offline' },
  { ok: false, reason: 'target-unavailable' },
  { ok: false, reason: 'too-large' },
  { ok: false, reason: 'rate-limited' },
  { ok: false, reason: 'refused' },
  { ok: false, reason: 'unknown' },
];
const badReplies = [
  null, true, false, 42, 'ok', [], {},
  { ok: true }, { ok: true, outcome: 'other' }, { ok: true, outcome: 'socket-written', extra: 1 },
  { ok: false }, { ok: false, reason: 'other' }, { ok: false, reason: 'refused', extra: 1 },
];
const errorKinds = [
  { kind: 'conn-refused' },
  { kind: 'http', status: 399 },
  { kind: 'http', status: 400 },
  { kind: 'http', status: 403 },
  { kind: 'http', status: 404 },
  { kind: 'http', status: 499 },
  { kind: 'http', status: 500 },
  { kind: 'http', status: 503 },
  { kind: 'other' },
];
for (let i = 0; i < COUNT; i++) {
  if (maybe(3, 5)) {
    const reply = maybe(1, 2) ? pick(validReplies) : pick(badReplies);
    const out = await relay.forwardOutcome(Promise.resolve(reply));
    forwardOutcomeCases.push({ kind: 'ok', reply, out });
  } else {
    const errSpec = pick(errorKinds);
    let err;
    if (errSpec.kind === 'conn-refused') {
      err = maybe(1, 2)
        ? Object.assign(new Error('refused'), { code: 'ECONNREFUSED' })
        : Object.assign(new Error('refused'), { cause: { code: 'ConnectionRefused' } });
    } else if (errSpec.kind === 'http') {
      err = Object.assign(new Error(`HTTP ${errSpec.status}`), { status: errSpec.status });
    } else {
      err = new Error('timeout');
    }
    const out = await relay.forwardOutcome(Promise.reject(err));
    forwardOutcomeCases.push({ kind: 'err', err: errSpec, out });
  }
}

// 7. ptyMasterInfo (520 cases)
const ptyMasterInfoCases = [];
const nonBlockFlags = [0o4000, 0o4, 0o100000, 0];
const eols = ['\n', '\r\n', '\r', '\u2028', '\u2029'];
const indexVals = ['0', '5', '12', '999', '-1', 'abc', '', '5 ', ' 5'];
const flagVals = ['02004002', '02100002', '0', '4000', '037777777777', '0888', '', '4000 '];
for (let i = 0; i < COUNT; i++) {
  const nonBlockFlag = pick(nonBlockFlags);
  const eol = pick(eols);
  const lines = [];
  if (maybe(2, 3)) lines.push('pos:\t0');
  if (maybe(4, 5)) lines.push(`flags:\t${pick(flagVals)}`);
  if (maybe(1, 4)) lines.push(`flags:\t${pick(flagVals)}`);
  if (maybe(2, 3)) lines.push('mnt_id:\t24');
  if (maybe(4, 5)) lines.push(`tty-index:\t${pick(indexVals)}`);
  if (maybe(1, 4)) lines.push(`tty-index:\t${pick(indexVals)}`);
  const fdinfo = lines.join(eol) + (maybe(1, 2) ? eol : '');
  const out = claudeInput.ptyMasterInfo(fdinfo, nonBlockFlag);
  ptyMasterInfoCases.push({ fdinfo, nonBlockFlag, out });
}

// 8. inForeground (520 cases)
const inForegroundCases = [];
const comms = ['claude', 'a b) c', '((x))', '😀)', '', 'no-paren'];
const pgrps = ['4242', '4000', '1', '0', '-1', '0123', 'abc', ''];
for (let i = 0; i < COUNT; i++) {
  const comm = pick(comms);
  const pgrp = pick(pgrps);
  const tpgid = maybe(1, 2) ? pgrp : pick(pgrps);
  const stateCh = pick(['S', 'R', 'T']);
  const stat = comm === 'no-paren'
    ? (maybe(1, 2) ? `x a ${pgrp} 4000 34821 ${tpgid} 0` : 'TERM=xterm-256color\0')
    : `4242 (${comm}) ${stateCh} 4000 ${pgrp} 4000 34821 ${tpgid} 4194304 0`;
  const out = claudeInput.inForeground(stat);
  inForegroundCases.push({ stat, out });
}

// 9. parseSsPeerInode (520 cases)
const parseSsCases = [];
const inodes = ['12345', '67890', '0', '01234', '99999', '*', '1'];
const wsChoices = [' ', '  ', '\t', ' \t ', '\u00a0', '\ufeff'];
for (let i = 0; i < COUNT; i++) {
  const localInode = pick(['12345', '67890', '99999']);
  const lineCount = 1 + randInt(5);
  const lines = [];
  for (let k = 0; k < lineCount; k++) {
    const ws = pick(wsChoices);
    const f5 = pick(inodes);
    const f7 = pick(inodes);
    const extra = maybe(1, 2) ? `${ws}users:(("p",pid=1,fd=0))` : '';
    const line = maybe(1, 5)
      ? `short${ws}line${ws}${f5}`
      : `${maybe(1, 3) ? ws : ''}u_str${ws}ESTAB${ws}0${ws}0${ws}*${ws}${f5}${ws}*${ws}${f7}${extra}`;
    lines.push(line);
  }
  const output = lines.join('\n');
  const out = claudeInput.parseSsPeerInode(output, localInode);
  parseSsCases.push({ output, localInode, out });
}

// 10. isStreamJson (520 cases)
const isStreamJsonCases = [];
const argTokens = ['claude', '--input-format', 'stream-json', '--output-format', '--input-format=stream-json', '-p', ''];
for (let i = 0; i < COUNT; i++) {
  const len = randInt(7);
  const argv = Array.from({ length: len }, () => pick(argTokens));
  const out = claudeInput.isStreamJson(argv);
  isStreamJsonCases.push({ argv, out });
}

// 11. claudeInputLine & isClaudeTarget (520 cases)
const claudeLineCases = [];
const textSamples = ['', 'hello', 'line1\nline2', 'a\tb\r\nc', 'quote"\\slash', '😀', 'a\ud800b', '\udc00'];
for (let i = 0; i < COUNT; i++) {
  const text = pick(textSamples) + (maybe(1, 3) ? `-${i}` : '');
  const out = claudeInput.claudeInputLine(text);
  claudeLineCases.push({ text, out });
}
const targetCases = [undefined, '', 'cli', 'claude-desktop', 'codex-asb-bridge', 'opencode-asb-bridge',
  'agy-asb-bridge', 'mcode-asb-bridge', 'pi-asb-bridge', 'asb-relay', '-asb-bridge', 'asb-relay-2']
  .map(entrypoint => ({ entrypoint: entrypoint ?? null, out: claudeInput.isClaudeTarget(entrypoint === undefined ? {} : { entrypoint }) }));

const fixture = {
  seed: SEED,
  proxyPlan: proxyPlanCases,
  proxyName: proxyNameCases,
  phoneName: phoneNameCases,
  receiptParts: receiptPartsCases,
  agyPhoneDrop: agyPhoneDropCases,
  forwardOutcome: forwardOutcomeCases,
  ptyMasterInfo: ptyMasterInfoCases,
  inForeground: inForegroundCases,
  parseSsPeerInode: parseSsCases,
  isStreamJson: isStreamJsonCases,
  claudeInputLine: claudeLineCases,
  isClaudeTarget: targetCases,
};

const outPath = path.resolve(import.meta.dir, 'bridge-relay.json');
writeFileSync(outPath, JSON.stringify(fixture) + '\n');
console.error(`Wrote ${outPath} (seed=${SEED}, ${COUNT} cases per function)`);
