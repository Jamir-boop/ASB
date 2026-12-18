import { expect, test } from 'bun:test';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { AgyRecord } from '../../src/antigravity-data.mjs';
import { mcodeBridgeId, readMcodeWt } from '../../src/mcode-live.mjs';
import { bindMcode } from '../src/mcode';
import { createAgyHost } from '../src/agy-host';
import { peers } from '../src/claude';
import { uuidV5 } from '../src/opencode-host';
import { randomUUID } from 'node:crypto';

const id = `mvs_${'d'.repeat(32)}`;
const identity = { agyPid: 4100, agyStartTicks: '134085888000000001' };
const guid = '0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b';

async function bindOnce(extra: NodeJS.ProcessEnv) {
  const root = mkdtempSync(join(tmpdir(), 'asb-mcode-wt-'));
  const recordsDir = join(root, 'records');
  mkdirSync(recordsDir, { mode: 0o700 });
  const record: AgyRecord = { ...identity, conversationId: id, workspace: root, state: 'idle', event: 'SessionStart', stateAtMs: 1, createdAtMs: 1 };
  const env = { HOME: root, XDG_RUNTIME_DIR: root, CLAUDE_CONFIG_DIR: join(root, 'claude'), ...extra };
  const binding = bindMcode({ identity, env, home: root, kittyDelivery: false, windows: false, recordsDir,
    read: async () => [record], startOf: async () => identity.agyStartTicks });
  try { await binding.tick(); } finally { await binding.close(); }
  return { root, recordsDir };
}

test('the mcode Bridge saves the ASB Windows Terminal window and tab of its process for the engine focus', async () => {
  const { root, recordsDir } = await bindOnce({ ASB_MCODE_WT_WINDOW: 'asb-mcode-dddddddd', WT_SESSION: guid });
  try {
    expect(JSON.parse(readFileSync(join(recordsDir, `${id}.wt.json`), 'utf8')))
      .toEqual({ ...identity, wtWindow: 'asb-mcode-dddddddd', wtSession: guid });
    expect(await readMcodeWt(recordsDir, id, identity)).toEqual({ wtWindow: 'asb-mcode-dddddddd', wtSession: guid });
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('the mcode Bridge registers its receiver under the UUID of the mvs_ session ID and keeps the mvs_ ID in its row', async () => {
  const root = mkdtempSync(join(tmpdir(), 'asb-mcode-id-'));
  const record: AgyRecord = { ...identity, conversationId: id, workspace: root, state: 'idle', event: 'SessionStart', stateAtMs: 1, createdAtMs: 1 };
  const config = join(root, 'claude');
  const binding = bindMcode({ identity, env: { HOME: root, XDG_RUNTIME_DIR: root, CLAUDE_CONFIG_DIR: config }, home: root, kittyDelivery: false,
    windows: false, recordsDir: join(root, 'records'), read: async () => [record], startOf: async () => identity.agyStartTicks });
  try {
    await binding.tick();
    const bridgeId = mcodeBridgeId(id);
    expect(bridgeId).toBe(uuidV5(`mcode:${id}`));
    expect(binding.current(undefined).threadId).toBe(bridgeId);
    expect(peers(config).filter(peer => peer.pid === process.pid).map(peer => peer.sessionId)).toEqual([bridgeId]);
    expect(JSON.parse(readFileSync(join(config, 'sessions', `${process.pid}.json`), 'utf8')).mcodeSessionId).toBe(id);
    // A second tick with the same record keeps the same receiver.
    const bridge = binding.current(undefined);
    await binding.tick();
    expect(binding.current(undefined)).toBe(bridge);
  } finally {
    await binding.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test('the mcode Bridge saves no WT file without valid Windows Terminal values', async () => {
  const { root, recordsDir } = await bindOnce({ ASB_MCODE_WT_WINDOW: 'asb-pi-dddddddd', WT_SESSION: 'made-up' });
  try { expect(existsSync(join(recordsDir, `${id}.wt.json`))).toBe(false); }
  finally { rmSync(root, { recursive: true, force: true }); }
});

// Windows: a message goes through one console helper run per try (here a fake), only while the session is idle.
function consoleHost(results: { typed: boolean; complete: boolean; ok?: boolean }[]) {
  let time = 1_000_000;
  let record: AgyRecord = { ...identity, conversationId: id, workspace: '/work/demo', state: 'idle', event: 'Stop', stateAtMs: time - 5_000, createdAtMs: 1 };
  const calls: { record: AgyRecord; text: string }[] = [];
  const host = createAgyHost({ id, pid: process.pid, mailbox: null, read: async () => record, kittyDelivery: true, provider: 'mcode', now: () => time,
    consoleInput: async (gate, text) => {
      calls.push({ record: gate, text });
      const next = results.shift() ?? { typed: false, complete: false };
      return { ok: next.ok ?? next.complete, reason: '', after: next.complete ? 'gone' : null, ...next };
    } });
  return { host, calls, poll: () => host.poll(record), advance: (ms: number) => { time += ms; }, set: (fields: Partial<AgyRecord>) => { record = { ...record, ...fields }; },
    now: () => time };
}

test('Windows refuses a message with a newline or an emoji before any typing', async () => {
  const f = consoleHost([]);
  for (const text of ['line one\nline two', 'party 🎉']) {
    await expect(f.host.deliver(randomUUID(), text, true, undefined, true)).rejects.toThrow('MiniMax Code on Windows takes one line of text with no emoji.');
  }
  expect(f.calls).toEqual([]);
});

test('Windows types an idle message once per try, waits 10 s after no match, and Enter that went out needs the PreInvocation proof', async () => {
  const f = consoleHost([{ typed: false, complete: false }, { typed: true, complete: true }]);
  const inputId = randomUUID();
  await f.host.deliver(inputId, 'hello\tthere', true, undefined, true);
  f.set({ state: 'working', event: 'PreInvocation', stateAtMs: f.now() - 5_000 });
  await f.poll();
  expect(f.calls).toEqual([]); // Busy: no helper run.
  f.set({ state: 'done', event: 'Stop', stateAtMs: f.now() - 5_000 });
  await f.poll();
  expect(f.calls.map(call => call.text)).toEqual(['hello    there']);
  expect(f.calls[0]!.record.agyPid).toBe(identity.agyPid);
  await f.poll();
  expect(f.calls.length).toBe(1);
  f.advance(10_000);
  await f.poll();
  expect(f.calls.length).toBe(2);
  f.set({ state: 'working', event: 'PreInvocation', stateAtMs: f.now() + 100 });
  await f.poll();
  expect((await f.host.inputs([])).consumed.map(input => input.id)).toEqual([inputId]);
});

test('Windows withdraws a message whose typed text did not verify, and types nothing for a record without the mcode PID', async () => {
  const f = consoleHost([{ typed: true, complete: false }]);
  const inputId = randomUUID();
  await f.host.deliver(inputId, 'hello', true, undefined, true);
  await f.poll();
  expect((await f.host.inputs([])).withdrawn).toEqual([{ id: inputId, clientId: inputId, reason: 'paste-unverified' }]);
  const g = consoleHost([{ typed: true, complete: true }]);
  g.set({ agyPid: undefined, agyStartTicks: undefined });
  await g.host.deliver(randomUUID(), 'hello', true, undefined, true);
  await g.poll();
  expect(g.calls).toEqual([]);
});
