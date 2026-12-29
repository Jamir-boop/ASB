// Runs the hook programs of 1.26.0 (`asb agent agy-hook`, `agy-title`, `mcode-hook`, `claude-wait`, `codex-wait`) as real processes, with made-up
// homes, a made-up agent process above them, and a made-up engine. `agent_hooks.rs` plays each case with the port.
//
//   ASB_BASELINE=<1.26.0> [SEED=n] [COUNT=n] node make-agent-hooks.mjs > agent-hooks.json
//
// COUNT is the number of random cases for each program. Placeholders: `<D>` is the folder of the case, `<X:n>` is n times the letter x, `<BAD>` is
// the byte 0xff, `<now>` is a time of the run, `<pid>` and `<ticks>` are the made-up agent.
import { spawn } from 'node:child_process';
import { chmod, copyFile, mkdir, mkdtemp, readdir, readFile, readlink, rm, stat, lstat, symlink, utimes, writeFile } from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const BASE = process.env.ASB_BASELINE;
const { agyHookLine } = await import(pathToFileURL(path.join(BASE, 'src/agy-hook.mjs')));
const COUNT = Number(process.env.COUNT || 45);
let state = Number(process.env.SEED || 1) >>> 0;
const random = () => {
  state = (state + 0x6d2b79f5) >>> 0;
  let value = Math.imul(state ^ (state >>> 15), 1 | state);
  value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
  return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
};
const chance = (part) => random() < part;
const pick = (list) => list[Math.floor(random() * list.length)];
// A field that is missing stays out of the JSON.
const MISSING = undefined;

const ID = '9d482c79-a221-41ba-96c9-1c571ac0565b';
const PARENT = '42b74c00-a221-41ba-96c9-1c571ac0565b';
const THIRD = '5e1f0a11-a221-41ba-96c9-1c571ac0565b';
const INPUT = '16a48bd1-8ff3-41c6-8c77-fd1124d4aa7a';
const MCODE = `mvs_${'a'.repeat(32)}`;
const REQUEST = 'b'.repeat(32);
const TOKEN = 'c'.repeat(64);
const x = (count) => `<X:${count}>`;

const TEXTS = ['ls -la', 'Pick a fruit', ' two words ', '', 'tab\there', 'line\nbreak', 'cr\rhere', 'bell\u0007', 'del\u007f', 'c1\u0085', 'mark\u202ebad', 'zero\u200bwidth',
  '\ufeffbom', 'emoji 🎉🎉', 'half \ud83d', 'Grüße', 'nbsp\u00a0', x(300), x(500), x(501), `${x(498)}🎉`, `${x(497)}🎉🎉`, x(3999), x(4000), x(4001), `${x(3999)}🎉`];
const ODD = [null, 5, true, false, [], {}, 'text', ['a'], { a: 1 }];
const text = () => chance(0.9) ? pick(TEXTS) : pick(ODD);
const good = (value, other = ODD) => chance(0.85) ? value : pick(other);
const folder = () => pick(['<D>/ws', '<D>/ws', '/work/demo', '/a/../b//c/', '/ä/🎉', 'relative', '', '/bell\u0007', `/${x(4095)}`, `/${x(4096)}`, 5, null, MISSING]);

// The text of a hook on stdin.
function inputOf(hook) {
  const json = JSON.stringify(hook);
  if (chance(0.88)) return json;
  return pick(['', 'not json', '[]', 'null', '5', '"text"', `\ufeff${json}`, `${json} x`, ` \n${json}\n`, json.slice(0, -1), json.replace(/"([^"]*)"\}$/, '"<BAD>$1"}'),
    `${json.slice(0, -1)},"pad":"${x(300 * 1024)}"}`, `${json.slice(0, -1)},"pad":"${x(200 * 1024)}"}`, `${json.slice(0, -1)},"cwd":"/twice"}`]);
}

const KITTY = () => ({
  ...(chance(0.7) ? { KITTY_WINDOW_ID: pick(['2', '0', '12345678901', '2;rm', '']) } : {}),
  ...(chance(0.7) ? { KITTY_PID: pick(['3280986', '-1', '1.5']) } : {}),
  ...(chance(0.7) ? { KITTY_LISTEN_ON: pick(['unix:<D>/kitty.sock', 'unix:@kitty-1', 'tcp:localhost:1', 'unix:', `unix:/${x(294)}`, `unix:/${x(295)}`]) } : {}),
});
const environment = () => ({ HOME: chance(0.95) ? '<D>/home' : '', XDG_RUNTIME_DIR: '<D>/run',
  ...(chance(0.8) ? { XDG_STATE_HOME: pick(['<D>/state', '<D>/state', '<D>/state', '<D>/flat', 'relative-state', '<D>/locked/state']) } : {}) });
const WORLD = [{ path: 'flat', text: 'x', mode: 0o644 }, { path: 'locked', dir: true, mode: 0o500 }];

const ENGINE_REPLIES = [{ json: { wait: false } }, { status: 400, json: { error: 'Invalid question.' } }, { close: true }, { raw: 'HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{' },
  { json: { wait: true, requestId: REQUEST } }, { status: 200, raw: 'junk\r\n\r\n' }];
const engine = () => chance(0.8) ? [pick(ENGINE_REPLIES)] : null;

// The mailbox of a session: the message, its age, and the files around it.
function mailbox(name, id) {
  if (chance(0.35)) return [];
  const files = [{ path: `run/${name}`, dir: true, mode: chance(0.9) ? 0o700 : 0o755 }];
  const message = pick([{ id: INPUT, text: 'Made-up message.\nSecond\tline' }, { id: INPUT, text: 'Made-up 🎉 "quoted"' }, { id: INPUT, text: 'half \ud83d' }, { id: 'bad', text: 'x' },
    { id: INPUT, text: 'bad\x9b' }, { id: INPUT }, null, { id: INPUT, text: x(6000) }, { id: INPUT, text: x(6001) }]);
  const file = `run/${name}/${id}`;
  if (chance(0.9)) files.push({ path: `${file}.msg`, text: chance(0.95) ? JSON.stringify(message) : 'not json', mode: chance(0.9) ? 0o600 : 0o644, ...(chance(0.1) ? { ageMs: 3_700_000 } : {}) });
  if (chance(0.2)) files.push({ path: `${file}.continued`, text: '', mode: 0o600 });
  if (chance(0.2)) files.push(chance(0.7) ? { path: `${file}.taken`, text: 'previous', mode: 0o600 } : { path: `${file}.taken`, dir: true, mode: 0o700 });
  return files;
}

// An older or damaged record of a session.
function oldRecord(file, fields) {
  if (chance(0.5)) return [];
  const record = { ...fields, state: 'working', stateAtMs: 900, createdAtMs: pick([1000, 1000, 1000.5, '1200', ' 7 ', -5, 0, null, [8], {}, 'x', 1e300, MISSING]), event: 'PreInvocation',
    agyPid: pick([399, '399', 0, MISSING]), agyStartTicks: pick(['111', 5, MISSING]), kittyWindowId: pick(['1', '', 5, MISSING]), kittyPid: pick(['1111', MISSING]),
    kittyListenOn: pick(['unix:/old.sock', MISSING]) };
  const value = pick([JSON.stringify(record), JSON.stringify(record), JSON.stringify(record), JSON.stringify(record), 'null', '5', '{bad', '[]', `{"pad":"${x(16 * 1024)}","createdAtMs":5}`,
    `{"createdAtMs":77,"pad":"${x(16 * 1024 - 28)}"}`]);
  const entry = chance(0.9) ? { path: file, text: value, mode: chance(0.8) ? 0o600 : 0o644 } : pick([{ path: file, dir: true, mode: 0o700 }, { path: file, link: '<D>/elsewhere.json' }]);
  return [{ path: 'elsewhere.json', text: '{"createdAtMs":55}', mode: 0o600 }, entry];
}

const AGY_EVENTS = ['SessionStart', 'PreInvocation', 'PreToolUse', 'PreToolUse', 'PreToolUse', 'PostToolUse', 'Stop', 'Stop', 'Stop', 'PostInvocation'];
function agyTool() {
  const name = pick(['ask_question', 'ask_question', 'run_command', 'run_command', 'write_file', 'edit_file', 'read_file']);
  const question = () => good({ question: text(), options: good([pick(['Kiwi', 'half \ud83d', '']), 'Plum'], [[], ['a', 5], 'x', MISSING]), is_multi_select: pick([true, false, 'yes', MISSING]) });
  const args = name === 'ask_question' ? { questions: good(Array.from({ length: pick([1, 1, 2, 5]) }, question), [[], 'x', null, MISSING]) }
    : { CommandLine: text(), Path: text(), Content: pick([x(1000), 'secret 🎉', 5, MISSING]), Target: 'secret-old', Replacement: 'secret-new' };
  return good({ id: 'call-1', name, args: good(args) }, [...ODD, { name }, MISSING]);
}
function agyHook(event, id) {
  return { hookEventName: chance(0.95) ? event : pick([...AGY_EVENTS, MISSING]), conversationId: chance(0.9) ? pick([id, id, id.toUpperCase()]) : pick(['../bad', 5, MISSING]),
    workspacePaths: good([folder()], [[], '/ws', MISSING, [5, '/x']]), cwd: folder(), lastUserInput: 'made-up prompt',
    transcriptPath: pick([`<D>/home/.gemini/antigravity-cli/brain/${ID}/transcript.jsonl`, '<D>/home/.gemini/antigravity-cli/../x', '/etc/passwd', 5, MISSING]),
    parentConversationId: chance(0.7) ? MISSING : pick([PARENT, PARENT.toUpperCase(), id.toUpperCase(), 'bad', null, '']),
    agentName: chance(0.5) ? MISSING : pick([' research ', 'a'.repeat(80), 'a'.repeat(81), '🎉'.repeat(40), 'a\u009fb', 'a\u202eb', '', 5]),
    ...(event.endsWith('ToolUse') ? { toolCall: agyTool() } : {}),
    ...(event === 'Stop' ? { error: pick(['', '', '', 'made-up error', null, MISSING]), fullyIdle: pick([true, true, true, false, null, MISSING]), continuationActive: pick([false, false, false, true, 'true', MISSING]) } : {}) };
}
function agyCase() {
  const steps = Array.from({ length: pick([1, 1, 2, 3]) }, () => {
    const event = pick(AGY_EVENTS);
    return { args: ['agy-hook', ...(chance(0.97) ? [event] : [])], by: pick(['line', 'sh', 'direct']), input: inputOf(agyHook(event, pick([ID, ID, ID, PARENT, THIRD]))) };
  });
  return { name: 'agy', tree: pick(['agy', 'agy', 'agy', 'sh']), env: { ...environment(), ...KITTY() }, engine: engine(), steps,
    before: [...WORLD, ...oldRecord(`state/asb/agy/${ID}.json`, { conversationId: ID, workspace: '/w', parentConversationId: pick([PARENT, ID, 5, MISSING]) }), ...mailbox('asb-agy-mailbox', ID)] };
}

function titleCase() {
  const title = () => pick(['made-up title', '  made-up title  ', '', '   ', x(200), x(201), 'bell\u0007', 'bidi\u202e', '🎉 party', '\ud83d half', 5, null, MISSING]);
  const saved = pick([[], [], [{ path: `state/asb/agy/${ID}.title`, text: 'made-up title', mode: pick([0o600, 0o600, 0o644]) }], [{ path: `state/asb/agy/${ID}.title`, text: x(1025), mode: 0o600 }],
    [{ path: `state/asb/agy/${ID}.title`, dir: true, mode: 0o700 }]]);
  const steps = Array.from({ length: pick([1, 1, 2]) }, () => ({ args: ['agy-title'], by: pick(['sh', 'sh', 'direct']),
    input: inputOf({ conversation_id: pick([ID, ID, ID, ID.toUpperCase(), '../bad', 5, MISSING]), conversation_title: title(), workspace: folder(), cwd: folder(), email: 'made-up@example.invalid' }) }));
  return { name: 'title', tree: pick(['agy', 'agy', 'sh']), env: { ...environment(), ...KITTY() }, engine: null, steps,
    before: [...WORLD, ...saved, ...oldRecord(`state/asb/agy/${ID}.json`, { conversationId: ID, workspace: pick(['/w', '/w/../v', 'rel', 5, MISSING]), parentConversationId: pick([PARENT, 5, MISSING]), agentName: pick(['research', MISSING]),
      transcriptMtimePath: pick([`<D>/home/.gemini/antigravity-cli/brain/${ID}/transcript.jsonl`, '/x', MISSING]) })] };
}

const MCODE_EVENTS = ['SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PreToolUse', 'PreToolUse', 'PermissionRequest', 'PermissionRequest', 'PostToolUse', 'Stop', 'Stop', 'SessionEnd'];
function mcodeTool(event) {
  const option = () => good({ label: good(pick(['Teal', ' Amber ', 'half \ud83d', x(200), x(201), '', 'Teal']), [5, MISSING]), description: pick(['Cool', '  ', 5, x(1001), MISSING]) });
  const step = () => good({ question: text(), header: pick(['Header', ' Header ', x(99), x(100), x(120), `${x(99)}🎉`, '   ', 5, 'bad\u0007', MISSING]), selectionMode: pick(['multiple', 'single', MISSING]),
    options: good(Array.from({ length: pick([2, 2, 3, 4, 1, 5]) }, option), [[], 'x', MISSING]) });
  if (event === 'PreToolUse' && chance(0.8)) {
    return { tool_name: 'ask_user', tool_input: good({ mode: pick([MISSING, MISSING, MISSING, 'questionnaire', 'other', null]), steps: good(Array.from({ length: pick([1, 1, 2, 4, 5]) }, step), [[], MISSING]) }) };
  }
  return { tool_name: pick(['bash', 'write', 'edit', 'mcp__made_up__tool', 'bad name!', 'n'.repeat(100), 'n'.repeat(101), 5, MISSING]),
    tool_input: good({ command: chance(0.5) ? text() : MISSING, path: chance(0.4) ? text() : MISSING, file_path: chance(0.6) ? text() : MISSING, content: 'secret text' }) };
}
function mcodeCase() {
  const steps = Array.from({ length: pick([1, 1, 2]) }, () => {
    const event = pick(MCODE_EVENTS);
    const hook = { hook_event_name: chance(0.95) ? event : pick([...MCODE_EVENTS, MISSING]), session_id: chance(0.92) ? MCODE : pick(['mvs_BAD', 5, MISSING]), cwd: folder(), ...mcodeTool(event),
      agent_id: chance(0.85) ? MISSING : pick([null, 'agent-1', '']), continuationActive: chance(0.9) ? MISSING : true,
      ...(event === 'SessionEnd' ? { reason: pick(['logout', 'archive', 'other', 'idle_timeout', 5, MISSING]) } : {}) };
    return { args: ['mcode-hook', ...(chance(0.97) ? [event] : [])], by: pick(['sh', 'direct']), input: inputOf(hook) };
  });
  const dir = 'home/.local/state/asb/mcode';
  return { name: 'mcode', tree: pick(['mcode', 'mcode', 'mcode', 'sh']), env: environment(), treeEnv: KITTY(), engine: engine(), steps,
    before: [...WORLD, ...oldRecord(`${dir}/${MCODE}.json`, { conversationId: MCODE, workspace: '/w' }), ...mailbox('asb-mcode-mailbox', MCODE),
      ...(chance(0.5) ? [{ path: `${dir}/${MCODE}.ask.json`, text: '{"askAtMs":5}', mode: 0o600 }, { path: `${dir}/${MCODE}.wt.json`, text: '{}', mode: 0o600 }] : [])] };
}

function waitCase(provider) {
  const tool = pick(provider === 'codex' ? ['Bash', 'Bash', 'Bash', 'Read'] : ['Bash', 'Write', 'Edit', 'NotebookEdit', 'WebFetch', 'WebSearch', 'mcp__spike__echo', 'mcp__', 'mcp__a__b__c', 'SyntheticTool',
    'ExitPlanMode', 'ExitPlanMode', 'AskUserQuestion', 'AskUserQuestion', 'AskUserQuestion', 'hidden\u202e', 'tab\tname', '', x(292), x(293), `${x(291)}🎉🎉`, 5]);
  const many = Object.fromEntries(Array.from({ length: pick([0, 1, 20, 21, 25]) }, (_, index) => [`${pick(['k', '', 'half \ud83d', 'é'])}${index}`, 'secret']));
  const values = { command: text(), description: text(), file_path: text(), content: pick([x(1000), '🎉', 5, MISSING]), old_string: pick(['secret old', '🎉', MISSING]), new_string: pick(['secret', '', 5]),
    replace_all: pick([true, false, 'true', MISSING]), notebook_path: text(), url: pick(['https://example.invalid/x', x(2000), x(2001), 5]), prompt: 'secret prompt', query: text() };
  const input = tool === 'AskUserQuestion' ? { questions: good([{ question: pick(['Which item?', 'half \ud83d?']), 2: 'b', 1: 1.50, options: [{ label: 'One' }] }], [[], 'x', MISSING]), other: 1 }
    : tool === 'ExitPlanMode' ? { plan: pick(['# Plan\n\n1. Step', x(16_000), x(16_001), '', 'half \ud83d', 5, MISSING]), planFilePath: '/made-up/plan.md', 10: 1e21, 9: -0 }
      : chance(0.6) ? values : many;
  const hook = { hook_event_name: chance(0.95) ? 'PermissionRequest' : pick(['PreToolUse', MISSING]), session_id: chance(0.93) ? 's-made-up' : pick(['', 5, 'half \ud83d', MISSING]), tool_name: tool, tool_input: good(input),
    cwd: chance(0.8) ? '/work/demo' : text(), agent_id: chance(0.85) ? MISSING : pick([null, 'a-1']), mcp_server: chance(0.7) ? MISSING : pick([{ name: 'spike' }, { name: '' }, { name: 5 }, 'x', { name: x(4001) }]) };
  const answered = pick([{ decision: 'allow' }, { decision: 'allow' }, { decision: 'deny' }, { decision: 'deny', note: 'Use "x" 🎉' }, { decision: 'deny', note: 'half \ud83d' }, { decision: 'deny', note: null }, { decision: 'other' }]);
  const answers = pick([{ answers: { 'Which item?': 'One' } }, { answers: { 'Which item?': 'One', 2: 'x' } }, { answers: { 'half \ud83d?': 'One' } }, { answers: [] }, {}]);
  const last = pick([{ json: { state: 'answered', ...(tool === 'AskUserQuestion' ? answers : answered) } }, { json: { state: 'answered', ...(tool === 'AskUserQuestion' ? answers : answered) } },
    { json: { state: 'closed' } }, { status: 404, json: { error: 'x' } }, { json: { state: 'odd' } }, { close: true }, { json: [] }]);
  const opened = chance(0.8) ? { json: { wait: true, requestId: REQUEST } } : pick([...ENGINE_REPLIES, { json: { wait: true, requestId: 'BAD' } }, { json: { wait: 1, requestId: REQUEST } }, { json: { wait: true, requestId: REQUEST, pad: x(4096) } }]);
  const open = Array.from({ length: pick([0, 0, 1, 2]) }, () => ({ json: { state: 'open' }, delay: pick([0, 20]) }));
  return { name: provider, tree: 'sh', env: { HOME: '<D>/home', XDG_RUNTIME_DIR: '<D>/run' }, engine: chance(0.93) ? [opened, ...open, last] : null, before: [],
    steps: [{ args: [`${provider}-wait`], by: 'direct', input: inputOf(hook) }] };
}

// Input that comes slowly or never ends.
const slow = (name, args, parts, end, others = {}) => ({ name, tree: 'pipe', env: { HOME: '<D>/home', XDG_RUNTIME_DIR: '<D>/run', XDG_STATE_HOME: '<D>/state' }, engine: null, before: [],
  steps: [{ args, parts, end }], ...others });
const agyInput = JSON.stringify({ hookEventName: 'Stop', conversationId: ID, cwd: '/work/demo', fullyIdle: true });
const mcodeInput = JSON.stringify({ hook_event_name: 'Stop', session_id: MCODE, cwd: '/work/demo' });
const question = JSON.stringify({ hookEventName: 'PreToolUse', conversationId: ID, cwd: '/work/demo', toolCall: { name: 'ask_question', args: { questions: [{ question: 'Q?', options: ['A', 'B'] }] } } });
const codexInput = JSON.stringify({ hook_event_name: 'PermissionRequest', session_id: 's', tool_name: 'Bash', cwd: '/work', tool_input: { command: 'ls' } });
const SLOW = [
  slow('agy: an open stdin ends at 3 s', ['agy-hook', 'PreToolUse'], ['{"made-up":'], false),
  slow('agy: an open stdin of a Stop ends at 3 s', ['agy-hook', 'Stop'], [agyInput], false),
  slow('title: an open stdin ends at 3 s', ['agy-title'], ['{'], false),
  slow('agy: input byte by byte', ['agy-hook', 'Stop'], [...agyInput].flatMap((char) => [char, 5]), true),
  slow('mcode: input after 3.5 s', ['mcode-hook', 'Stop'], [mcodeInput.slice(0, 20), 3500, mcodeInput.slice(20)], true),
  slow('claude: input after 3.5 s', ['claude-wait'], ['{', 3500, '}'], true),
  slow('agy: too much input ends at once', ['agy-hook', 'Stop'], [x(300 * 1024)], false),
  slow('mcode: too much input ends at once', ['mcode-hook', 'Stop'], [x(300 * 1024)], false),
  slow('title: too much input ends at once', ['agy-title'], [x(70 * 1024)], false),
  slow('codex: too much input ends at once', ['codex-wait'], [x(300 * 1024)], false),
  slow('agy: an engine that hangs', ['agy-hook', 'PreToolUse'], [question], true, { engine: [{ hang: true }] }),
  slow('codex: an engine that hangs', ['codex-wait'], [codexInput], true, { engine: [{ hang: true }] }),
];

const compress = (value) => value.replace(/x{50,}/g, (run) => x(run.length));
const expand = (value, dir) => value.replaceAll('<D>', dir).replace(/<X:(\d+)>/g, (_, count) => 'x'.repeat(Number(count)));
const bytesOf = (value, dir) => {
  const parts = expand(value, dir).split('<BAD>').map((part) => Buffer.from(part));
  return Buffer.concat(parts.flatMap((part, index) => index ? [Buffer.from([0xff]), part] : [part]));
};
const wait = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });

// A raw server, so that a damaged reply and each header are possible.
async function startEngine(replies, requests) {
  const sockets = new Set();
  const server = net.createServer((socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket)).on('error', () => {});
    let data = Buffer.alloc(0);
    let done = false;
    socket.on('data', async (chunk) => {
      data = Buffer.concat([data, chunk]);
      const end = data.indexOf('\r\n\r\n');
      if (done || end < 0) return;
      const [line, ...headers] = data.subarray(0, end).toString().split('\r\n');
      const length = Number(headers.map((header) => /^content-length: (\d+)$/i.exec(header)).find(Boolean)?.[1] || 0);
      if (data.length < end + 4 + length) return;
      done = true;
      const known = headers.map((header) => header.replace(/^[^:]+/, (name) => name.toLowerCase()).replaceAll(String(server.address().port), '<port>')).sort();
      requests.push({ line, headers: known, body: compress(data.subarray(end + 4).toString()) });
      const reply = replies[Math.min(requests.length, replies.length) - 1];
      if (reply.hang) return;
      if (reply.delay) await wait(reply.delay);
      if (reply.close) { socket.destroy(); return; }
      const body = reply.json === undefined ? '' : JSON.stringify(reply.json).replace(/<X:(\d+)>/g, (_, count) => 'x'.repeat(Number(count)));
      socket.end(reply.raw ?? `HTTP/1.1 ${reply.status || 200} OK\r\nContent-Type: application/json\r\nContent-Length: ${Buffer.byteLength(body)}\r\nConnection: close\r\n\r\n${body}`);
    });
  });
  await new Promise((resolve) => { server.listen(0, '127.0.0.1', resolve); });
  return { port: server.address().port, close: () => { for (const socket of sockets) socket.destroy(); server.close(); } };
}

async function listFiles(dir, start = '') {
  const files = {};
  for (const name of await readdir(path.join(dir, start)).catch(() => [])) {
    const file = path.join(start, name);
    if (['bin', 'io', 'run/asb'].includes(file)) continue;
    const info = await lstat(path.join(dir, file));
    const mode = (info.mode & 0o777).toString(8);
    if (info.isSymbolicLink()) files[file] = `link ${await readlink(path.join(dir, file))}`;
    else if (info.isDirectory()) Object.assign(files, { [file]: `folder ${mode}` }, await listFiles(dir, file));
    else files[file] = `${mode} ${await readFile(path.join(dir, file), 'utf8')}`;
  }
  return files;
}

const root = await mkdtemp(path.join(os.tmpdir(), 'asb-agent-hooks-'));
const launcher = path.join(root, 'asb');
await writeFile(launcher, `#!/bin/sh\nexec '${process.execPath}' '${path.join(BASE, 'scripts/asb.mjs')}' "$@"\n`, { mode: 0o755 });

async function play(item, index) {
  const dir = path.join(root, String(index));
  for (const name of ['home', 'run', 'bin', 'io', 'cwd']) await mkdir(path.join(dir, name), { recursive: true, mode: 0o700 });
  await copyFile('/bin/sh', path.join(dir, 'bin', item.tree));
  const requests = [];
  const server = item.engine && await startEngine(item.engine, requests);
  if (server) {
    await mkdir(path.join(dir, 'run/asb'), { mode: 0o700 });
    await writeFile(path.join(dir, 'run/asb/service.json'), JSON.stringify({ schema: 1, pid: 1, port: server.port, sourceToken: TOKEN }), { mode: 0o600 });
  }
  for (const file of item.before) {
    const target = path.join(dir, file.path);
    await mkdir(path.dirname(target), { recursive: true, mode: 0o700 });
    if (file.dir) await mkdir(target, { recursive: true });
    else if (file.link) await symlink(expand(file.link, dir), target);
    else await writeFile(target, bytesOf(file.text, dir));
    if (!file.link) await chmod(target, file.mode);
    if (file.ageMs) await utimes(target, new Date(Date.now() - file.ageMs), new Date(Date.now() - file.ageMs));
  }
  const env = Object.fromEntries(Object.entries({ PATH: '/usr/bin:/bin', ...item.env }).map(([name, value]) => [name, expand(value, dir)]));
  const treeEnv = Object.fromEntries(Object.entries(item.treeEnv || {}).map(([name, value]) => [name, expand(value, dir)]));
  const startedAtMs = Date.now();
  let ticks = '';
  let pid = 0;
  const results = [];
  if (item.tree === 'pipe') {
    const [step] = item.steps;
    const child = spawn(launcher, ['agent', ...step.args], { cwd: path.join(dir, 'cwd'), env, stdio: 'pipe' });
    child.stdin.on('error', () => {});
    let stdout = '', stderr = '';
    child.stdout.on('data', (data) => { stdout += data; });
    child.stderr.on('data', (data) => { stderr += data; });
    const closed = new Promise((resolve) => { child.on('close', (code) => resolve(code)); });
    for (const part of step.parts) {
      if (typeof part === 'number') await wait(part);
      else child.stdin.write(bytesOf(part, dir));
    }
    if (step.end) child.stdin.end();
    const code = await closed;
    results.push({ stdout: compress(stdout), stderr, code, seconds: Math.floor((Date.now() - startedAtMs) / 1000) });
  } else {
    const script = [];
    for (const [at, step] of item.steps.entries()) {
      const file = path.join(dir, 'io', String(at));
      await writeFile(`${file}.in`, bytesOf(step.input, dir));
      const words = `'${launcher}' agent ${step.args.map((word) => `'${word}'`).join(' ')}`;
      await writeFile(`${file}.sh`, `${step.by === 'line' && step.args[1] ? agyHookLine(launcher, step.args[1], 'linux') : words}\nexit $?\n`);
      script.push(`${step.by === 'direct' ? words : `/bin/sh '${file}.sh'`} < '${file}.in' > '${file}.out' 2> '${file}.err'; echo $? > '${file}.code'`);
    }
    const child = spawn(path.join(dir, 'bin', item.tree), ['-c', `${script.join('\n')}\n:`], { cwd: path.join(dir, 'cwd'), env: { ...env, ...treeEnv }, stdio: 'ignore' });
    pid = child.pid;
    ticks = (await readFile(`/proc/${pid}/stat`, 'utf8')).split(') ').pop().split(' ')[19];
    await new Promise((resolve) => { child.on('close', resolve); });
    for (const at of item.steps.keys()) {
      const read = (end) => readFile(path.join(dir, 'io', `${at}.${end}`), 'utf8');
      results.push({ stdout: compress(await read('out')), stderr: await read('err'), code: Number(await read('code')) });
    }
  }
  server?.close();
  const normal = (value) => compress(value.replaceAll(dir, '<D>').replaceAll(`"agyPid":${pid},"agyStartTicks":"${ticks}"`, '"agyPid":<pid>,"agyStartTicks":"<ticks>"')
    .replace(/"(stateAtMs|createdAtMs|askAtMs)":(\d+)/g, (all, name, time) => Number(time) >= startedAtMs && Number(time) <= Date.now() ? `"${name}":<now>` : all)
    .replace(/[0-9a-f-]{36}\.tmp/g, '<uuid>.tmp'));
  const files = Object.fromEntries(Object.entries(await listFiles(dir)).map(([name, value]) => [normal(name), normal(value)]));
  await chmod(path.join(dir, 'locked'), 0o700).catch(() => {});
  await rm(dir, { recursive: true, force: true });
  // As a text, because a JSON text with half an emoji is no value for every reader.
  const engineTexts = item.engine?.map(({ json, ...reply }) => json === undefined ? reply : { ...reply, text: JSON.stringify(json) }) ?? null;
  return { ...item, engine: engineTexts, results, requests, files };
}

const cases = [...SLOW, ...[agyCase, titleCase, mcodeCase, () => waitCase('claude'), () => waitCase('codex')].flatMap((make, at) =>
  Array.from({ length: at === 1 || at === 4 ? Math.ceil(COUNT / 2) : COUNT }, make))];
const played = new Array(cases.length);
let next = 0;
await Promise.all(Array.from({ length: 5 }, async () => {
  while (next < cases.length) {
    const index = next++;
    played[index] = await play(cases[index], index);
  }
}));
await rm(root, { recursive: true, force: true });
process.stdout.write(`[\n${played.map((item) => JSON.stringify(item)).join(',\n')}\n]\n`);
