import { expect, test } from 'bun:test';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import type { AgyRecord } from '../../src/antigravity-data.mjs';
import { readMcodeWt } from '../../src/mcode-live.mjs';
import { bindMcode } from '../src/mcode';

const id = `mvs_${'d'.repeat(32)}`;
const identity = { agyPid: 4100, agyStartTicks: '134085888000000001' };
const guid = '0f1e2d3c-4b5a-6978-8a9b-0c1d2e3f4a5b';

async function bindOnce(extra: NodeJS.ProcessEnv) {
  const root = mkdtempSync('/tmp/asb-mcode-wt-');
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

test('the mcode Bridge saves no WT file without valid Windows Terminal values', async () => {
  const { root, recordsDir } = await bindOnce({ ASB_MCODE_WT_WINDOW: 'asb-pi-dddddddd', WT_SESSION: 'made-up' });
  try { expect(existsSync(join(recordsDir, `${id}.wt.json`))).toBe(false); }
  finally { rmSync(root, { recursive: true, force: true }); }
});
