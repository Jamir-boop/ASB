import { expect, test } from 'bun:test';
import { Database } from 'bun:sqlite';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import type { AgyRecord } from '../../src/antigravity-data.mjs';
import { mcodeBridgeId, mcodeDataDir, mcodeStoreFile, readMcodeWt } from '../../src/mcode-live.mjs';
import { bindMcode } from '../src/mcode';
import { keeperEnv } from '../src/mcode-keeper';
import { createAgyHost } from '../src/agy-host';
import { peers } from '../src/claude';
import { uuidV5 } from '../src/opencode-host';
import { randomUUID } from 'node:crypto';

const linux = test.skipIf(process.platform !== 'linux');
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

function resumeFixture(session = id) {
  const root = mkdtempSync(join(tmpdir(), 'asb-mcode-resume-'));
  const records: AgyRecord[] = [];
  const env = { HOME: root, XDG_RUNTIME_DIR: root, CLAUDE_CONFIG_DIR: join(root, 'claude'), ASB_MCODE_SESSION: session };
  const bind = (pid = process.pid) => bindMcode({ identity: { ...identity, agyPid: process.pid }, env, home: root, pid,
    kittyDelivery: false, windows: false, recordsDir: join(root, 'records'), now: () => 100,
    read: async () => records, startOf: async () => identity.agyStartTicks });
  const binding = bind();
  return { binding, bind, records, async close() {
    await binding.close();
    rmSync(root, { recursive: true, force: true });
  } };
}

const hook: AgyRecord = { ...identity, agyPid: process.pid, conversationId: id, workspace: '/work/demo', state: 'working',
  event: 'PreInvocation', stateAtMs: 101, createdAtMs: 101 };

linux('a resumed mcode is idle before the first turn and the same session hook takes over in place', async () => {
  const f = resumeFixture();
  try {
    await f.binding.tick();
    const bridge = f.binding.current(undefined);
    expect(bridge.threadId).toBe(mcodeBridgeId(id));
    expect(bridge.status().runtime.status).toBe('idle');
    f.records.push(hook);
    await f.binding.tick();
    expect(f.binding.current(undefined)).toBe(bridge);
    expect(bridge.status().runtime.status).toBe('busy');
    f.records.pop();
    await f.binding.tick();
    expect(bridge.status().runtime.status).toBe('unknown');
  } finally { await f.close(); }
});

test('a newer SessionStart replaces the mcode launch ID', async () => {
  const f = resumeFixture();
  try {
    await f.binding.tick();
    const other = `mvs_${'e'.repeat(32)}`;
    f.records.push({ ...hook, conversationId: other, event: 'SessionStart', state: 'idle' });
    await f.binding.tick();
    expect(f.binding.current(undefined).threadId).toBe(mcodeBridgeId(other));
  } finally { await f.close(); }
});

test('mcode ignores a malformed launch ID', async () => {
  const f = resumeFixture(id + '0');
  try {
    await f.binding.tick();
    expect(() => f.binding.current(undefined)).toThrow('Waiting');
  } finally { await f.close(); }
});

linux('a nested mcode cannot claim the launch ID of another live receiver', async () => {
  const f = resumeFixture();
  const nested = f.bind(process.pid + 1);
  try {
    await f.binding.tick();
    expect(f.binding.current(undefined).threadId).toBe(mcodeBridgeId(id));
    await nested.tick();
    expect(() => nested.current(undefined)).toThrow('Waiting');
  } finally { await nested.close(); await f.close(); }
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

test('Windows marks before the console helper, restores only on no keys, and never retries an uncertain helper', async () => {
  let now = 10_000;
  const record: AgyRecord = { ...identity, conversationId: id, workspace: '/work/demo', state: 'idle', event: 'Stop', stateAtMs: 1, createdAtMs: 1 };
  const marks: (number | null)[] = [];
  let attempts = 0;
  const host = createAgyHost({ id, pid: process.pid, mailbox: null, read: async () => record, kittyDelivery: false,
    provider: 'mcode', now: () => now, consoleInput: async () => {
      attempts++;
      if (attempts > 1) throw new Error('helper interrupted');
      return { typed: false, complete: false, ok: false, reason: '', after: null };
    } });
  const input = randomUUID();
  await host.deliver(input, 'test', true, { createdAt: 0, expiresAt: 100_000, checkpoint: deadline => marks.push(deadline) });
  await host.poll(record);
  expect(marks).toEqual([100_000, null, 100_000]);
  now += 10_000;
  await host.poll(record);
  await host.poll(record);
  expect(marks).toEqual([100_000, null, 100_000, null]);
  expect(attempts).toBe(2);
  expect((await host.inputs([input])).lost).toEqual([{ id: input, clientId: input }]);
  await host.close();
});

// mcode sends no hook event for an interrupted turn: a made-up mcode store in a temp home has its end.
function storeFixture(extra: NodeJS.ProcessEnv = {}) {
  const root = mkdtempSync(join(tmpdir(), 'asb-mcode-store-'));
  const env = { HOME: root, XDG_RUNTIME_DIR: root, CLAUDE_CONFIG_DIR: join(root, 'claude'), ...extra };
  const file = mcodeStoreFile(mcodeDataDir({ env, homeDir: root }));
  const at = 1_000_000;
  let time = at + 50_000;
  let record: AgyRecord = { ...identity, conversationId: id, workspace: root, state: 'working', event: 'PostToolUse', stateAtMs: at, createdAtMs: 1 };
  const typed: string[] = [];
  const binding = bindMcode({ identity, env, home: root, kittyDelivery: false, windows: false, recordsDir: join(root, 'records'), now: () => time,
    read: async () => [record], startOf: async () => identity.agyStartTicks,
    consoleInput: async (_record, text) => { typed.push(text); return { ok: true, typed: true, complete: true, reason: '', after: 'gone' }; } });
  const sql = (run: (db: Database) => void) => {
    mkdirSync(dirname(file), { recursive: true });
    const db = new Database(file, { create: true });
    try { run(db); } finally { db.close(); }
  };
  return { at, binding, typed, sql, now: () => time, advance: (ms: number) => { time += ms; },
    set: (fields: Partial<AgyRecord>) => { record = { ...record, ...fields }; },
    row: (status: string, updatedAtMs: number) => sql(db => {
      db.run('create table if not exists local_runtime_sessions (session_id text primary key, status text, updated_at_ms integer)');
      db.run('insert or replace into local_runtime_sessions values (?, ?, ?)', [id, status, updatedAtMs]);
    }),
    // The runtime that the poll saves, and the runtime that the host reads itself, must agree.
    async status() {
      await binding.tick();
      const bridge = binding.current(undefined), saved = bridge.status().runtime.status;
      expect((await bridge['host'].runtime()).status).toBe(saved);
      return saved;
    },
    async close() { await binding.close(); rmSync(root, { recursive: true, force: true }); } };
}

test('an mcode turn that ended only in the store makes the session idle, until the next hook event', async () => {
  for (const [state, status] of [['working', 'aborted'], ['question', 'aborted'], ['working', 'error']] as const) {
    const f = storeFixture();
    try {
      f.set({ state });
      f.row(status, f.at + 1);
      expect(await f.status()).toBe('idle');
      f.set({ state: 'working', event: 'PreInvocation', stateAtMs: f.at + 2 });
      expect(await f.status()).toBe('busy');
    } finally { await f.close(); }
  }
});

test('an mcode session stays busy without a later ended row that is one second old', async () => {
  const f = storeFixture();
  try {
    expect(await f.status()).toBe('busy'); // No store file.
    f.sql(db => db.run('create table other (id text)'));
    expect(await f.status()).toBe('busy'); // No such table.
    f.row('started', f.at + 1);
    expect(await f.status()).toBe('busy');
    f.row('aborted', f.at - 1);
    expect(await f.status()).toBe('busy');
    f.row('aborted', f.now() - 999);
    expect(await f.status()).toBe('busy');
    f.advance(1);
    expect(await f.status()).toBe('idle');
  } finally { await f.close(); }
});

test('a hook record just after the end of its mcode turn keeps the session busy for one minute at most', async () => {
  const f = storeFixture();
  try {
    f.row('aborted', f.at - 1);
    f.advance(9_999);
    expect(await f.status()).toBe('busy');
    f.advance(1);
    expect(await f.status()).toBe('idle');
  } finally { await f.close(); }
});

test('a message that waits behind an interrupted mcode turn goes out after the store has its end', async () => {
  const f = storeFixture();
  try {
    f.row('started', f.at + 1);
    await f.binding.tick();
    await f.binding.current(undefined)['host'].deliver(randomUUID(), 'hello', true, undefined, true);
    await f.binding.tick();
    expect(f.typed).toEqual([]);
    f.row('aborted', f.at + 2);
    await f.binding.tick();
    expect(f.typed).toEqual(['hello']);
  } finally { await f.close(); }
});

test('the mcode Bridge and its keeper read the store of the selected data folder', async () => {
  const folder = mkdtempSync(join(tmpdir(), 'asb-mcode-data-'));
  const env = { MINIMAX_DATA_DIR: folder, MAVIS_DATA_DIR: folder, MINIMAX_PROFILE: 'work' };
  expect(keeperEnv(env)).toEqual(env);
  const f = storeFixture(env);
  try {
    f.row('aborted', f.at + 1);
    expect(existsSync(mcodeStoreFile(folder))).toBe(true);
    expect(await f.status()).toBe('idle');
  } finally { await f.close(); rmSync(folder, { recursive: true, force: true }); }
});
