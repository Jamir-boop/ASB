import { test, expect } from 'bun:test';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { Database } from 'bun:sqlite';
import { Bridge, type Host } from '../src/bridge';

const host: Host = {
  entrypoint: 'opencode-asb-bridge', transport: 'opencode', remoteAgent: 'claude', identity: { pid: process.pid },
  nameBase: () => 'opencode-test', receiverError: 'No receiver',
  async runtime() { return { status: 'unknown', mode: 'unknown' }; },
  async inputs() { return { latest: undefined, consumed: [] }; },
  async deliver() { throw new Error('Unexpected delivery'); },
};

type Waits = { approvals: number; questions: number; approval_at: number | null; question_at: number | null };
const waits = (path: string) => {
  const db = new Database(path, { readonly: true });
  try { return db.query<Waits, []>('SELECT approvals,questions,approval_at,question_at FROM runtime WHERE singleton=1').get()!; }
  finally { db.close(); }
};

test('an unknown runtime and a new session clear the waits', async () => {
  const stateDir = mkdtempSync(join(tmpdir(), 'asb-waits-'));
  const threadId = randomUUID();
  const file = join(stateDir, `${threadId}.sqlite`);
  const bridge = new Bridge(threadId, stateDir, stateDir, host);
  try {
    bridge.setWaits({ approvals: 2, questions: 1, approvalAt: 1000, questionAt: 2000 });
    expect(waits(file)).toEqual({ approvals: 2, questions: 1, approval_at: 1000, question_at: 2000 });
    // OpenCode has no approval field: its runtime updates keep the waits.
    bridge.updateRuntime({ status: 'busy', mode: 'prompting' });
    expect(waits(file).approvals).toBe(2);
    bridge.updateRuntime({ status: 'unknown', mode: 'unknown' });
    expect(waits(file)).toEqual({ approvals: 0, questions: 0, approval_at: null, question_at: null });
    bridge.setWaits({ approvals: 1, questions: 0, approvalAt: 1000, questionAt: 3000 });
    expect(waits(file)).toEqual({ approvals: 1, questions: 0, approval_at: 1000, question_at: null });
    bridge.beginSession();
    expect(waits(file)).toEqual({ approvals: 0, questions: 0, approval_at: null, question_at: null });
  } finally { await bridge.close(); rmSync(stateDir, { recursive: true }); }
});

test('a state database from an older Bridge gets the wait columns', async () => {
  const stateDir = mkdtempSync(join(tmpdir(), 'asb-waits-'));
  const threadId = randomUUID();
  const file = join(stateDir, `${threadId}.sqlite`);
  const old = new Database(file, { create: true });
  old.exec(`CREATE TABLE runtime (singleton INTEGER PRIMARY KEY CHECK(singleton=1), status TEXT NOT NULL, mode TEXT NOT NULL, updated_at INTEGER, hop_token TEXT);
    INSERT INTO runtime (singleton,status,mode,updated_at,hop_token) VALUES (1,'idle','prompting',5,'abc');`);
  old.close();
  const bridge = new Bridge(threadId, stateDir, stateDir, host);
  try {
    expect(waits(file)).toEqual({ approvals: 0, questions: 0, approval_at: null, question_at: null });
    const db = new Database(file, { readonly: true });
    expect(db.query('SELECT status,hop_token FROM runtime').get()).toEqual({ status: 'idle', hop_token: 'abc' });
    db.close();
  } finally { await bridge.close(); rmSync(stateDir, { recursive: true }); }
});
