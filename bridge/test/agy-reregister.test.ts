import { expect, test } from 'bun:test';
import { Database } from 'bun:sqlite';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdtempSync, rmSync, statSync } from 'node:fs';
import { join } from 'node:path';
import type { AgyRecord } from '../../src/antigravity-data.mjs';
import { takeAgyMailbox } from '../../src/agy-mailbox.mjs';
import { bindAgy } from '../src/agy';
import { findPeer, inbox, peers, register, sendFrames } from '../src/claude';

const linux = test.skipIf(process.platform !== 'linux');

function fixture() {
  const home = mkdtempSync('/tmp/asb-agy-bind-');
  const config = join(home, 'claude');
  const env = { HOME: home, XDG_RUNTIME_DIR: home, CLAUDE_CONFIG_DIR: config };
  const id = randomUUID();
  const meta = { 'antigravity.google/root_conversation_id': id };
  const identity = { agyPid: process.pid, agyStartTicks: '333' };
  const record: AgyRecord = { ...identity, conversationId: id, workspace: home,
    state: 'idle', event: 'SessionStart', stateAtMs: Date.now(), createdAtMs: Date.now() };
  const bind = (read: () => Promise<AgyRecord[]>, pid = process.pid) => bindAgy({
    identity: { ...identity, agyPid: pid }, pid, env, home, kittyDelivery: false, read, startOf: async () => identity.agyStartTicks,
  });
  return { home, config, env, id, meta, record, bind, clean: () => rmSync(home, { recursive: true, force: true }) };
}

linux('three contested polls keep the agy receiver and deliver each in-flight message once', async () => {
  const f = fixture();
  let rows = [f.record];
  let pendingRead: Promise<AgyRecord[]> | undefined;
  const binding = f.bind(async () => pendingRead ?? rows);
  const sender = await inbox(f.home, () => {}, 'sender.sock');
  const senderRow = await register(f.config, randomUUID(), sender.address, f.home, 'idle', undefined,
    { pid: process.ppid, entrypoint: 'cli', nameBase: () => 'fixture' });
  try {
    await binding.tick();
    const bridge = binding.current(f.meta);
    const peer = findPeer(f.config, f.id); // The engine binds an agy reference by this conversation ID.
    expect(peer).toMatchObject({ agyConversationId: f.id, name: expect.stringMatching(new RegExp(`${f.id.slice(-2)}$`)) });
    const socket = peer.messagingSocketPath;
    const inode = statSync(socket).ino;
    const claim = bridge.session();
    using db = new Database(join(f.home, '.local/state/asb-bridge/agy', `${f.id}.sqlite`), { readonly: true });
    const receiver = db.query('SELECT pid FROM receiver WHERE singleton=1');
    for (let i = 0; i < 3; i++) {
      const root = { ...f.record, stateAtMs: Date.now(), event: 'Stop' } as const;
      const rival: AgyRecord = { ...root, conversationId: randomUUID(), stateAtMs: root.stateAtMs + 1,
        event: i === 0 ? 'SessionStart' : 'Stop' };
      // If the root is missing for one read, neither new activity nor an old start replaces it.
      rows = i === 1 ? [rival, { ...f.record, conversationId: randomUUID(), stateAtMs: f.record.stateAtMs - 1 }] : [root, rival];
      const read = Promise.withResolvers<AgyRecord[]>();
      pendingRead = read.promise;
      const poll = binding.tick();
      let noClaim = false;
      const monitor = setInterval(() => {
        if (!receiver.get() || !existsSync(socket) || !peers(f.config).some(p => p.sessionId === f.id)) noClaim = true;
      }, 1);
      const msgId = randomUUID(), text = `Fixture message ${i}`;
      const frame = { msgV: 1, type: 'user', msg_id: msgId, from: sender.address, session_id: f.id,
        message: { role: 'user', content: text } };
      try {
        expect(await sendFrames(f.config, peer, [frame, frame])).toBe(true);
        expect(bridge.status().messages.filter(row => row.id === msgId)).toEqual([expect.objectContaining({ status: 'accepted' })]);
      } finally {
        pendingRead = undefined;
        read.resolve(rows);
        try { await poll; } finally { clearInterval(monitor); }
      }
      expect(noClaim).toBe(false);
      expect(binding.current(f.meta)).toBe(bridge);
      expect(bridge.session()).toEqual(claim);
      expect(statSync(socket).ino).toBe(inode);
      expect(findPeer(f.config, f.id)).toMatchObject({ sessionId: peer.sessionId, name: peer.name, messagingSocketPath: socket });
      if (i === 1) {
        expect(await takeAgyMailbox({ conversationId: f.id }, f.env)).toBeNull();
        rows = [root];
        await binding.tick();
      }
      expect(await takeAgyMailbox({ conversationId: f.id }, f.env)).toEndWith(text);
      rows = [{ ...root, event: 'PreInvocation', state: 'working', stateAtMs: Date.now() + 1 }];
      await binding.tick();
      expect(bridge.status().unreadCount).toBe(0);
      expect(await takeAgyMailbox({ conversationId: f.id }, f.env)).toBeNull();
      await binding.tick();
      expect(await takeAgyMailbox({ conversationId: f.id }, f.env)).toBeNull();
    }
  } finally {
    await binding.close();
    senderRow.close();
    await sender.close();
    f.clean();
  }
});

linux('a new agy PID gets a fresh receiver claim without changing the conversation identity', async () => {
  const f = fixture();
  const next = Bun.spawn(['/bin/sleep', '30'], { stdout: 'ignore', stderr: 'ignore' });
  let rows = [f.record];
  const first = f.bind(async () => rows);
  const second = f.bind(async () => rows, next.pid);
  try {
    await first.tick();
    const original = findPeer(f.config, f.id);
    const claim = first.current(f.meta).session();
    await first.close();
    expect(peers(f.config)).toEqual([]);
    rows = [{ ...f.record, agyPid: next.pid }];
    await second.tick();
    const replacement = findPeer(f.config, f.id);
    expect(replacement).toMatchObject({ pid: next.pid, sessionId: original.sessionId, name: original.name });
    expect(replacement.messagingSocketPath).not.toBe(original.messagingSocketPath);
    const restarted = second.current(f.meta);
    expect(restarted.session()?.generation).not.toBe(claim?.generation);
    rows.push({ ...rows[0]!, conversationId: randomUUID(), event: 'PreInvocation', stateAtMs: Date.now() + 1 });
    await second.tick();
    expect(second.current(f.meta)).toBe(restarted);
    expect(peers(f.config)).toEqual([replacement]);
  } finally {
    await first.close();
    await second.close();
    next.kill();
    await next.exited;
    f.clean();
  }
});
