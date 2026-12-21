import { expect, test } from 'bun:test';
import { Database } from 'bun:sqlite';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { agyProcessStart } from '../../src/antigravity-data.mjs';
import { takeMcodeMailbox } from '../../src/mcode-mailbox.mjs';
import { mcodeBridgeId, mcodeRecordsDir } from '../../src/mcode-live.mjs';
import { peers } from '../src/claude';
import { bindMcode } from '../src/mcode';
import { keeperEnv, keeperFile, keeperParent, mcodeState } from '../src/mcode-keeper';

const linux = test.skipIf(process.platform !== 'linux');
const identity = { agyPid: 123, agyStartTicks: '456' };
const session = `mvs_${'a'.repeat(32)}`;

test('keeper permits only parent and terminal fields and a small environment', () => {
  expect(keeperEnv({ ASB_MCODE_SESSION: session, SECRET: 'no', XDG_SECRET: 'no' })).toEqual({ ASB_MCODE_SESSION: session });
  for (const bad of [{ agyPid: -1 }, { agyStartTicks: '../' }, { kittyWindowId: '12345678901' }, { kittyListenOn: 'tcp:localhost' }]) {
    expect(keeperParent.safeParse({ ...identity, ...bad }).success).toBe(false);
  }
});

linux('handover checks owner, mode and start ticks before SIGTERM and preserves another keeper', async () => {
  const root = mkdtempSync(join(tmpdir(), 'keeper-'));
  const path = join(root, 'keeper-123-456.json');
  const file = keeperFile(root, identity, async () => '42');
  const signals: number[] = [];
  const stop = () => file.handover(pid => { signals.push(pid); rmSync(path); return true; });
  try {
    writeFileSync(path, JSON.stringify({ pid: 456, startTicks: '43' }), { mode: 0o600 });
    await stop();
    writeFileSync(path, JSON.stringify({ pid: 456, startTicks: '42' }));
    chmodSync(path, 0o644);
    await stop();
    chmodSync(path, 0o600);
    const uid = process.getuid!;
    try { process.getuid = () => uid() + 1; await stop(); } finally { process.getuid = uid; }
    file.remove({ pid: 456, startTicks: '43' });
    expect(signals).toEqual([]);
    await stop();
    expect(signals).toEqual([456]);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

async function until(condition: () => boolean) {
  for (let i = 0; i < 150; i++) { if (condition()) return; await Bun.sleep(20); }
  throw new Error(`Timed out after 3 s: ${condition}`);
}

// A fake parent keeps one stdin pipe per MCP child. No mcode install or user configuration.
const parentScript = `
const children = [];
for await (const chunk of Bun.stdin.stream()) {
  for (const command of new TextDecoder().decode(chunk)) {
    if (command === '+') {
      const child = Bun.spawn([process.execPath, 'receiver.js'], { stdin: 'pipe', stderr: 'inherit' });
      children.push(child);
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {
        protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } } }) + '\\n');
      child.stdin.flush();
      const reply = await child.stdout.getReader().read();
      if (!JSON.parse(new TextDecoder().decode(reply.value)).result?.serverInfo) throw new Error('Initialize failed');
      await Bun.write('child', String(child.pid));
    } else if (command === '-') children.shift().stdin.end();
  }
}`;

for (const end of ['parent', 'bundle', 'before-parent', 'before-bundle']) linux(`mcode handover gaps under 3 s, stop on ${end}`, async () => {
  const root = mkdtempSync(join(tmpdir(), 'keeper-'));
  const config = join(root, 'config'), bundle = join(root, 'receiver.js');
  const env = { HOME: root, XDG_RUNTIME_DIR: root, XDG_STATE_HOME: root, CLAUDE_CONFIG_DIR: config, ASB_MCODE_SESSION: session };
  const build = await Bun.build({ target: 'bun', entrypoints: [join(import.meta.dir, '../src/mcode.ts')] });
  await Bun.write(bundle, build.outputs[0]!);
  const parent = Bun.spawn([process.execPath, '-e', parentScript, 'mcode'], { cwd: root, env, stdin: 'pipe', stderr: 'inherit' });
  const parentId = { agyPid: parent.pid, agyStartTicks: (await agyProcessStart(parent.pid))! };
  const state = mcodeState(env, root), path = join(state, `keeper-${parent.pid}-${parentId.agyStartTicks}.json`);
  const sender = bindMcode({ identity: { ...identity, agyPid: process.pid }, home: root,
    env: { ...env, ASB_MCODE_SESSION: `mvs_${'b'.repeat(32)}` }, kittyDelivery: false,
    read: async () => [], startOf: async () => identity.agyStartTicks });
  const receiver = () => peers(config).find(row => row.entrypoint === 'mcode-asb-bridge' && row.sessionId === mcodeBridgeId(session));
  const command = (value: string) => { parent.stdin.write(value); parent.stdin.flush(); };
  const child = () => existsSync(join(root, 'child')) ? Number(readFileSync(join(root, 'child'), 'utf8')) : 0;
  try {
    command('+');
    await until(() => !!receiver() && receiver()?.pid === child());
    const first = child();
    if (end.startsWith('before')) {
      if (end === 'before-parent') { parent.kill(); await parent.exited; }
      else { rmSync(bundle); command('-'); }
      await until(() => !receiver());
      for (let i = 0; i < 100 && await agyProcessStart(first); i++) await Bun.sleep(20);
      expect(await agyProcessStart(first)).toBeNull();
      expect(existsSync(path)).toBe(false);
      return;
    }
    writeFileSync(path, JSON.stringify({ pid: first, startTicks: '1' }), { mode: 0o600 });
    command('+');
    await until(() => child() > 0 && child() !== first);
    const second = child();
    command('--');
    await until(() => {
      const row = receiver();
      return !!row && ![first, second].includes(row.pid);
    });
    const keeper = receiver()!.pid;
    expect(JSON.parse(readFileSync(path, 'utf8'))).toEqual({ pid: keeper, startTicks: await agyProcessStart(keeper) });
    if (end === 'bundle') {
      await sender.tick();
      await keeperFile(state, parentId).handover();
      const bridge = sender.current(undefined);
      await expect(bridge.sendMessage(mcodeBridgeId(session), 'retry me')).rejects.toThrow('unavailable');
      expect(bridge.status().messages).toEqual([]);
    }
    if (end === 'parent') {
      // The Stop hook takes the input, but mcode only starts its turn after initialize succeeds.
      await sender.tick();
      const bridge = sender.current(undefined);
      const sent = await bridge.sendMessage(mcodeBridgeId(session), 'keeper delivery');
      const mailbox = join(root, 'asb-mcode-mailbox', session);
      await until(() => existsSync(`${mailbox}.msg`));
      // Model an input released from hold, which requires a delivered receipt.
      const db = new Database(join(state, `${mcodeBridgeId(session)}.sqlite`));
      try { db.run('UPDATE messages SET released_from_hold=1 WHERE id=?', [sent.messageId]); }
      finally { db.close(); }
      const input = JSON.parse(readFileSync(`${mailbox}.msg`, 'utf8')).id;
      expect(await takeMcodeMailbox({ session_id: session }, env)).toContain('keeper delivery');
      expect(readFileSync(`${mailbox}.taken`, 'utf8')).toBe(input);
      command('+');
      await until(() => child() > 0 && child() !== second);
      expect(receiver()?.pid).toBe(keeper);
      const records = mcodeRecordsDir(env, root);
      mkdirSync(records, { recursive: true, mode: 0o700 });
      writeFileSync(join(records, `${session}.json`), JSON.stringify({ ...parentId, conversationId: session, workspace: root,
        event: 'PreInvocation', state: 'working', stateAtMs: Date.now(), createdAtMs: Date.now() }), { mode: 0o600 });
      await until(() => bridge.status().messages[0]?.status === 'delivered');
    } else command('+');
    await until(() => !existsSync(path) && receiver()?.pid === child());
    if (end === 'bundle') {
      const bridge = sender.current(undefined);
      await bridge.sendMessage(mcodeBridgeId(session), 'retry me');
      expect(bridge.status().messages).toHaveLength(1);
    }
    command('-');
    await until(() => existsSync(path) && !!receiver() && receiver()?.pid !== child());
    const last = receiver()!.pid;
    if (end === 'parent') {
      expect(sender.current(undefined).status().messages).toHaveLength(1);
      expect(existsSync(join(root, 'asb-mcode-mailbox', `${session}.msg`))).toBe(false);
    }
    if (end === 'parent') parent.kill(); else rmSync(bundle);
    await until(() => !existsSync(path) && !receiver());
    for (let i = 0; i < 100 && await agyProcessStart(last); i++) await Bun.sleep(20);
    expect(await agyProcessStart(last)).toBeNull();
  } finally {
    await sender.close();
    parent.kill();
    await parent.exited;
    rmSync(root, { recursive: true, force: true });
  }
}, 15_000);
