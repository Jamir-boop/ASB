// The baseline side of the two-way wire test (`tests/baseline/wire.rs`): a receiver of the real TypeScript modules under Bun.
// It takes one JSON command on each line of stdin, and answers with one JSON line. Use: ASB_BASELINE=<folder> bun bridge-peer.mjs <root> <token or ''>
import { setSystemTime } from 'bun:test';
import { Database } from 'bun:sqlite';
import path from 'node:path';

const load = (name) => import(path.resolve(process.env.ASB_BASELINE, 'bridge/src', name));
const claude = await load('claude.ts');
const outbound = await load('outbound.ts');
const { outboxPath } = await load('platform.ts');
const { PeerGuard } = await load('guard.ts');

const [root, token] = process.argv.slice(2);
const config = path.join(root, 'claude');
const sessionId = crypto.randomUUID();
const frames = [];
const receipts = [];
let requests = 0;
let isOpen = true;
const listener = await claude.inbox(path.join(root, 'ts'), (frame) => { frames.push(frame); }, undefined, token ? { token } : {});
const registration = await claude.register(config, sessionId, listener.address, root, 'idle', token || undefined);
const socket = claude.socketPath(listener.address);
const closeOutbox = await outbound.outboundServer(outboxPath(socket), config, listener.address, () => isOpen, () => { requests++; }, undefined,
  (receipt) => { receipts.push(receipt); return receipt.msgIds.length; });
const database = new Database(path.join(root, 'guard.sqlite'));
const guard = new PeerGuard(database);

const peer = (id) => claude.peers(config).find((item) => item.sessionId === id);
const attempt = async (run) => {
  try { return { value: await run() ?? null }; }
  catch (error) { return { error: error.message, refused: error instanceof claude.SendRefused }; }
};
const commands = {
  peers: () => claude.peers(config).sort((a, b) => a.pid - b.pid),
  // The frames that came since the last time.
  frames: () => frames.splice(0),
  state: () => ({ requests, receipts: receipts.splice(0) }),
  open: ({ open }) => { isOpen = open; },
  send: ({ to, list }) => claude.sendFrames(config, peer(to), list),
  request: ({ to, request }) => outbound.requestReceiver(config, peer(to), request),
  via: ({ through, to, list }) => outbound.sendViaReceiver(config, peer(through), peer(to), list),
  bound: ({ through, binding, list }) => outbound.sendBoundViaReceiver(config, peer(through), binding, list),
  refresh: ({ to }) => outbound.refreshReceiver(config, peer(to)),
  parse: ({ list }) => list.map((value) => claude.frameSchema.safeParse(value).data ?? null),
  update: ({ status }) => registration.update(status),
  admit: ({ now, sender, text, chain, own }) => {
    setSystemTime(now);
    try { return guard.admit(sender, text, chain, own); } finally { setSystemTime(); }
  },
  close: async () => { registration.close(); await closeOutbox(); await listener.close(); database.close(); },
};
const say = (value) => process.stdout.write(`${JSON.stringify(value)}\n`);
say({ sessionId, address: listener.address, pid: process.pid });
for await (const line of console) {
  const { command, ...values } = JSON.parse(line);
  say(await attempt(() => commands[command](values)));
  if (command === 'close') process.exit(0);
}
