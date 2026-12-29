// One machine with the group and the phone gateway of the baseline on 127.0.0.1, for `part_group/two_machines.rs`: one JSON step on each line of stdin,
// and its JSON answer on a line of stdout. The home comes with HOME and the XDG folders, so no path is a real one.
// Use: node run-machine-group.mjs <baseline folder> <name> <port> <board JSON>
import path from 'node:path';
import { createInterface } from 'node:readline';
import { pathToFileURL } from 'node:url';

const [baseline, name, firstPort, threads] = process.argv.slice(2);
const load = (file) => import(pathToFileURL(path.resolve(baseline, 'src', file)));
const { createMachineGroup, groupPath } = await load('machine-group.mjs');
const { createPhoneGateway } = await load('phone-gateway.mjs');
const { buildSwitchboardDashboard, CLAUDE_QUESTION } = await load('switchboard.mjs');
if (!groupPath().startsWith(process.env.HOME)) throw new Error('not a home of a test');

const pending = [];
const timers = { setTimeout: (run, ms) => { const handle = { run, ms, unref() {} }; pending.push(handle); return handle; },
  clearTimeout: (handle) => { const at = pending.indexOf(handle); if (at >= 0) pending.splice(at, 1); } };
const logs = [];
const calls = [];
const call = (values, done) => { calls.push(values); return { status: 200, body: { [done]: true } }; };
const scan = () => {
  const board = buildSwitchboardDashboard(JSON.parse(threads), [], Date.now(), { machineId: '', machineName: name });
  for (const row of board.threads) Object.assign(row, { chat: true, canMessage: true });
  return group.merge(board);
};
const server = { dashboardForRequest: async () => scan(),
  answerLocalThread: async (threadId, answer, device) => call([threadId, answer, device ?? null], 'answered'),
  chatMember: async (threadId) => ({ status: 200, body: { api: 1, threadId, more: true, turns: [], older: 'cursor' } }),
  messageMember: async (threadId, { messageId, text, files }, device, owner, board) =>
    call([threadId, messageId, text, files ?? null, device, owner ?? null, board === true], 'sent'),
  activityMember: async () => ({ messages: [], usage: [], scan: { complete: true, files: 2, scannedFiles: 2 } }) };
const group = createMachineGroup({ gateway: () => gateway, server: () => server, asbVersion: '1.26.0', addressOk: () => true, hostName: name, timers,
  log: (line) => logs.push(line) });
const gateway = createPhoneGateway({ localPort: 9, asbVersion: '1.26.0', hostName: name, listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }],
  peer: group.peer, onPhonePaired: group.onPhonePaired, onPhoneRevoked: group.onPhoneRevoked });

const listen = async (port) => (await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true, answer: true, approve: true,
  message: true })).running;
// Each poller waits with three timers.
const idle = async () => {
  for (const end = Date.now() + 10_000; pending.length !== 3 * group.peerStates().length;) {
    if (Date.now() > end) throw new Error('the polls do not end');
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
};
const refused = (error) => ({ error: [error.statusCode ?? 500, error.message, error.suggestion ?? null] });
const plain = ({ status, body }) => ({ status, body });
const row = (id) => scan().threads.find((item) => item.id === id);
const steps = {
  invite: async () => (await group.invite()).link,
  join: async ({ link, name: wanted }) => (await group.join({ link, name: wanted })).groupId,
  poll: async () => {
    await idle();
    for (const { run } of pending.splice(0)) run();
    await idle();
    return group.status();
  },
  status: () => group.status(),
  board: () => {
    const { messages, refreshIntervalMs, threads: rows } = scan();
    return { messages, refreshIntervalMs, rows: rows.map((item) => ({ ...item, requests: item[CLAUDE_QUESTION] ?? [] })) };
  },
  phone: ({ device }) => group.onPhonePaired(device),
  answer: ({ id, answer, device }) => group.answerMember(row(id), answer, device),
  message: ({ id, messageId, text, device, files }) => group.sendPhoneMessage(row(id), { messageId, text }, device, files).then(plain),
  fetch: ({ machineId, route }) => group.fetchMember(machineId, route).then(plain),
  activity: async () => (await group.activity('7d')).map((item) => [item.name, item.state, item.scan.files]),
  move: async ({ port }) => listen(port),
  remove: ({ machineId }) => group.remove(machineId),
  leave: async () => { await group.leave(); return null; },
  calls: () => calls.splice(0),
  logs: () => logs.splice(0),
};

await gateway.start();
const isRunning = await listen(Number(firstPort));
await group.start();
const say = (value) => process.stdout.write(`${JSON.stringify(value ?? null)}\n`);
say({ isRunning, machineId: await gateway.identity() });
for await (const line of createInterface({ input: process.stdin })) {
  const step = JSON.parse(line);
  say(await Promise.resolve().then(() => steps[step.do](step)).catch(refused));
}
await group.stop();
await gateway.stop();
process.exit(0);
