// Makes leaves.json: the results of the baseline modules of part 1.0 for fixed and random input (always the same input). Each table is a
// list of rows: the arguments, then the result; `null` in place of a result of `undefined`.
// Use: HOME=<empty folder> ASB_BASELINE=<baseline folder> node make-leaves.mjs [<random cases for each table>] > leaves.json
// A longer check: a larger count or another SEED, then `ASB_LEAVES=<file> cargo test -p asb-core --test baseline leaves`.
import { execFileSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const baseline = process.env.ASB_BASELINE;
if (!baseline) throw new Error('Set ASB_BASELINE to the baseline folder.');
const count = Number(process.argv[2] ?? 40);
const load = (name) => import(pathToFileURL(path.resolve(baseline, name)));
const references = await load('src/session-references.mjs');
const { subagentInfo } = await load('src/thread-classification.mjs');
const { accountOf, checkConnectorTitle, validConnectorApp } = await load('src/connector-accounts.mjs');
const phone = await load('src/phone-files.mjs');
const rune = await load('src/opencode-rune.mjs');
const opener = await load('src/session-opener.mjs');
const raise = await load('src/app-raise.mjs');
const { applyBridgeWaits, SESSION_MESSAGE_WINDOW_MS } = await load('src/codex-data.mjs');
const { AGY_FOCUS_ERROR, AGY_LISTEN_ON, agyProcess } = await load('src/antigravity-data.mjs');
const { bodyHash, messageBody, messageText } = await load('src/activity-messages.mjs');
const { suggestName, validName } = await load('src/machine-group.mjs');
const board = await load('src/switchboard.mjs');
const { reuseCheck } = await load('src/dashboard-snapshot.mjs');
const { CONNECTOR_DEVICE } = await load('src/phone-gateway.mjs');
const { MAX_ACTIVITY_BYTES, MAX_ACTIVITY_MESSAGES, MAX_REPLY_BYTES } = await load('src/machine-peers.mjs');
const chat = await load('src/claude-chat.mjs');
const { BOARD_SYNC_MAX_BYTES, BOARD_SYNC_MAX_ENTRIES } = await load('src/board-sync.mjs');
const { executable, RUNTIME_FILES, safeRelativeFile } = await load('scripts/asb-package.mjs');

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261222);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const many = (make) => Array.from({ length: count }, make);
const words = (list, max, separator = '') => Array.from({ length: int(max + 1) }, () => pick(list)).join(separator);
const maybe = (value) => (random() < 0.5 ? value : undefined);
// One edit of a text: a character goes, changes, or comes in.
const edit = (text) => {
  const at = int(text.length + 1);
  const extra = pick(['', '', 'a', 'A', '0', 'g', '-', '_', '/', ':', '.', ' ', '\n', '\u007f', 'é', '😀', '%', '\\']);
  return text.slice(0, at) + extra + text.slice(at + int(2));
};
const attempt = (work) => { try { return work(); } catch (error) { return { error: error.message, ...(error.code ? { code: error.code } : {}) }; } };
const rows = (inputs, work) => inputs.map((args) => [...args, work(...args) ?? null]);
const single = (list) => list.map((value) => [value]);

const MACHINE = '0123456789abcdef', SCOPE = '0123456789abcdef'.repeat(2), UUID = '11111111-1111-4111-8111-11111111aBcD';
const appIds = { codex: UUID, 'claude-local': `local_${UUID}`, 'claude-cli': UUID, 'claude-remote': 'cse_AbC-1_x', opencode: 'ses_Abc-09_z', agy: UUID,
  pi: 'pi_1-A', mcode: `mvs_${'0123456789abcdef'.repeat(2)}` };
const fullTexts = Object.entries(appIds).map(([type, appId]) => `asb:1/${MACHINE}/codex-2/${SCOPE}/${type}:${appId}`);
const compactTexts = fullTexts.map(references.formatCompactReference);
const shortTexts = Object.values(appIds).map((appId) => `claude-personal/${appId}`);
const token = (size) => 'a'.repeat(size);
const limits = [...[0, 1, 80, 81].map((size) => `asb:1/${MACHINE}/${token(size)}/${SCOPE}/codex:${UUID}`),
  ...[0, 1, 128, 129].flatMap((size) => ['opencode:', 'pi:', 'claude-remote:session_'].map((type) => `asb:1/${MACHINE}/s/${SCOPE}/${type}${token(size)}`)),
  ...['', '2', '01', '10', '999999999', '1234567890', 'v1', '1 '].map((version) => fullTexts[0].replace('asb:1/', `asb:${version}/`))];
const referenceTexts = [...fullTexts, ...compactTexts, ...shortTexts, ...limits, ...many(() => edit(pick(fullTexts))), ...many(() => edit(edit(pick(fullTexts)))),
  ...many(() => edit(pick(compactTexts))), ...many(() => edit(pick(shortTexts)))];
const code = (work) => { try { return work(); } catch (error) { return `${error.code}: ${error.message}`; } };

const providers = ['codex', 'claude-desktop-code', 'opencode', 'antigravity', 'pi', 'mcode', 'claude-duet', undefined];
const referenceRow = () => JSON.parse(JSON.stringify({ provider: pick(providers), externalId: pick([...Object.values(appIds), ...Object.values(appIds), 'bad id', '', undefined, 7]),
  surface: pick(['app', 'cli', 'other', undefined]), remoteCache: pick([true, false, undefined, 'true']),
  sourceName: pick([undefined, undefined, '', 'claude-personal', 'a b', 'café', 'x'.repeat(400), null]) }));
const referenceRows = many(referenceRow).concat(many(referenceRow), many(referenceRow));

// Every way in which a Codex row or a thread names its parent.
const spawnKeys = ['parent_thread_id', 'parentThreadId', 'depth', 'agent_nickname', 'agentNickname', 'agent_role', 'agentRole'];
const spawnValue = () => pick(['p-1', ' p-2 ', '', ' ', null, 0, 1, 2, '3', -1, true, false, 'x', ['a'], {}]);
const spawnObject = (keys = spawnKeys) => Object.fromEntries(keys.filter(() => random() < 0.4).map((key) => [key, spawnValue()]));
const sourceObject = () => {
  const inner = () => pick([spawnObject(), spawnObject(), [], 'text', null, 0, {}]);
  const agent = { ...spawnObject(), ...(random() < 0.6 ? { [pick(['thread_spawn', 'threadSpawn'])]: inner() } : {}) };
  return { ...spawnObject(), ...(random() < 0.6 ? { [pick(['subagent', 'subAgent'])]: pick([agent, agent, agent, inner()]) } : {}),
    ...(random() < 0.3 ? { [pick(['thread_spawn', 'threadSpawn'])]: inner() } : {}) };
};
const sourceValue = () => pick([sourceObject, sourceObject, () => JSON.stringify(sourceObject()), () => JSON.stringify(sourceObject()), () => ` ${JSON.stringify(sourceObject())}\n`,
  () => edit(JSON.stringify(sourceObject())), () => JSON.stringify(sourceObject()).slice(0, 40), () => pick(['cli', 'vscode', 'subagent', 'SubAgent', 'sub-agent', 'thread_spawn', 'guardian_review', '', null, 0, 5, true, [],
    ['subagent'], '{"parent_thread_id" : "p-text"', '{bad "parentThreadId":\ufeff"p-camel"', '{"parent_thread_id":" "', '"parent_thread_id":\u0085"p"'])])();
const codexRow = () => ({ ...(random() < 0.8 ? { source: sourceValue() } : {}), ...(random() < 0.3 ? { thread_source: sourceValue() } : {}),
  ...(random() < 0.2 ? { threadSource: sourceValue() } : {}),
  ...(random() < 0.3 ? spawnObject(['parentThreadId', 'parent_thread_id', 'subagentDepth', 'subagent_depth', 'agentNickname', 'agent_nickname', 'agentNickName', 'agentRole', 'agent_role']) : {}),
  ...(random() < 0.1 ? { [pick(['isSubagent', 'isSubAgent', 'subagent', 'subAgent'])]: spawnValue() } : {}) });

const nameParts = ['a', 'photo', '.', '..', ' ', '/', '\\', 'CON', 'con', 'com1', 'COM0', 'lpt9', 'NUL', '.png', '.PNG', '.txt', '.exe', '.jpeg', '\u202e', '\u2066', '\u0000', '\u0085', '\ufeff', ':', '*', '"',
  '😀', 'é', '\u00a0', 'K'];
const encodedParts = ['a', 'photo.png', '%20', '%C3%A9', '%C3', '%A9', '%F0%9F%98%80', '%f0%9f', '%', '%2', '%zz', '%00', 'é', '😀', '%ED%A0%80', '%C0%AF', '+', '/'];
const store = `/home/u/.local/state/asb/phone-files/${'0123456789abcdef'.repeat(2)}`;
// Most parts are right, so that several lines of one text can be attachments.
const usually = (value, others) => (random() < 0.9 ? value : pick(others));
const attachedLine = () => {
  const name = pick(['a.png', 'a.png', 'a (1).png', 'a, b (2 KB).txt', '😀.md', ' x.txt ', random() < 0.1 ? 'n'.repeat(pick([255, 256])) : 'b.md']);
  const folder = usually(store, ['/tmp/x', `C:\\Users\\u\\phone-files\\${'a'.repeat(32)}`, '/phone-files/x', store.toUpperCase()]);
  const size = `${usually(pick(['1', '1.5', '10.0', '007']), ['0', '9007199254740993', '1.', '.5'])} ${usually(pick(['KB', 'MB', 'B']), ['GB', 'kb'])}`;
  return `${usually('Attached file: ', ['attached file: ', ''])}${folder}${usually('/', ['\\', ''])}${name} (${usually(name, ['other.txt', 'a/b', ''])}, ${size}${usually(')', [') ', ''])}`;
};
const attachedText = () => [...(random() < 0.6 ? ['[Header line]'] : []), ...Array.from({ length: int(7) }, attachedLine), ...Array.from({ length: int(3) }, () => pick(['Hello', '', 'Attached file: none']))].join('\n');
const turn = () => ({ role: pick(['user', 'assistant', 'peer']), text: attachedText(), ...(random() < 0.6 ? { fromPhone: true } : {}) });

const uploadResult = async (headers, chunks, maxBytes) => {
  const request = Object.assign(new EventEmitter(), { headers: JSON.parse(JSON.stringify(headers)), complete: true });
  const body = phone.readFileBody(request, { maxBytes });
  setImmediate(() => { for (const size of chunks) request.emit('data', Buffer.alloc(size, 1)); request.emit('end'); });
  return body.then(({ name, data }) => ({ name, size: data.length }), (error) => ({ status: error.statusCode, error: error.message }));
};
const uploadInputs = [...[undefined, '', '0', '8', ' 8 ', '9', '16', '17', '+8', '8.0', '-1', '1e1', '0x8', '9007199254740992', '9'.repeat(400), '8é'].flatMap((length) =>
  [[8], [4, 4], [9], [], [16], [17], [0, 8]].map((chunks) => ['a.txt', length, chunks])), [undefined, '8', [8]], ['', '8', [8]], ['%FF', '17', [8]], ['%C3%A9.txt', undefined, [8]]];
const uploads = [];
for (const [name, length, chunks] of uploadInputs) {
  uploads.push([name ?? null, length ?? null, chunks, await uploadResult({ 'x-asb-file-name': name, 'content-length': length }, chunks, 16)]);
}

const envParts = ['/a', '/b/c', 'relative', '', '/d/', '/e/../f', '.'];
const envs = Array.from({ length: 30 }, () => ({ ...(random() < 0.7 ? { XDG_DATA_HOME: pick(envParts) } : {}), ...(random() < 0.7 ? { XDG_DATA_DIRS: words(envParts, 4, ':') } : {}),
  ...(random() < 0.7 ? { XDG_CONFIG_HOME: pick(envParts) } : {}), ...(random() < 0.7 ? { XDG_CONFIG_DIRS: words(envParts, 4, ':') } : {}) }));
const urls = ['codex://threads/0123-AB', 'claude://code/continue?session=local_1', 'x:', 'a.b+c-1:/?=._:~-', '1a:x', ':x', 'a_b:x', 'a:%41', 'a:&', 'a:x\n', 'é:x', 'a:é', 'nocolon', ...many(() => edit('codex://threads/a?b=c'))];
const execs = ['', ' ', '\ufeffx y', '"a b" c', '"a\\"b"', '"a\\\\"', '"open', '"end\\', "'a b'", 'a\u0085b', '\ta\tb', ...many(() => words(['"', '\\', 'a', ' ', '/bin/x', '\t', '\u00a0', '%u'], 8))];
const mimeLists = many(() => Array.from({ length: 7 }, () => pick(['[Default Applications]', ' [Default Applications] ', '[Added Associations]', 'x/y=a.desktop;b.desktop', 'x/y =c.desktop', ' x/y= d', '=e', 'x/y', 'x/z=f', '#x/y=g', ''])).join(pick(['\n', '\r\n'])));

const messageParts = ['<cross-session-message from="x">', '</cross-session-message>', ' </cross-session-message>\t', '', 'Hello', ' ', '\r', '\u0085', 'a\u2028b', '</cross-session-message> x', '<cross-session-messages'];
const messages = [...many(() => words(messageParts, 6, '\n')), ...[1999, 2000, 2001].map((size) => 'z'.repeat(size)), '😀'.repeat(2000), ` ${'😀'.repeat(2001)} `];
const bodies = ['', 'a', 'é😀', '\ud800 lone', ...messages.slice(0, 10)];

const hostNames = ['', 'my host.local!', '..Debian', '-_.', 'x'.repeat(31), 'x'.repeat(32), 'x'.repeat(33), 'é', 'a.', 'homeLP.lan', 'work lp_2-x.example.com', '..', ...many(() => words(['a', 'B', '1', '.', '-', '_', ' ', 'é', 'x'.repeat(20)], 5))];
const taken = (name) => { const base = suggestName(name); return [[], [base], [base.toUpperCase(), suggestName(name, [base])], ['machine', 'MACHINE-2'], Array.from({ length: 12 }, (_, index) => `${base}-${index}`).concat(base)]; };
const models = ['', 'claude-opus', ' ', '\u0001', 'a\u009fb', 'é'.repeat(64), '😀'.repeat(64), '😀'.repeat(65), 'a'.repeat(64), 'a'.repeat(65), `${'a'.repeat(64)}\n`, '\ud800'];
const efforts = ['', 'max', 'high-2', 'MAX', '2high', '-a', 'a_b', 'a b', 'é', 'aé', 'a'.repeat(15), 'a'.repeat(16), 'a'.repeat(17), 'a\n'];
const titles = ['', 'Short', 'a'.repeat(299), 'a'.repeat(300), 'a'.repeat(301), '😀'.repeat(150), '😀'.repeat(151), '😀'.repeat(300), '😀'.repeat(301), `${'a'.repeat(298)}😀bbb`, `${'a'.repeat(299)}\ud83d`];
const titleOf = (title) => board.buildSwitchboardDashboard([{ id: 'x', provider: 'codex', title, updatedAtMs: 1 }], [], 1).threads[0].title;
const sourceList = () => Array.from({ length: int(4) }, () => ({ enabled: random() < 0.7, provider: pick(['codex', 'claude-desktop-code', 'opencode', 'antigravity', 'pi', 'mcode']) }));
// A row of another program can have no time: such a list has no total order, and 63 is the longest one that V8 sorts without a merge
// (`mergedRowTimes` has longer ones).
const partTimes = [0, 1, 2, 3, 6, 21, 32, 33, 62, 63].flatMap((size) => Array.from({ length: 4 }, () => Array.from({ length: size }, () => ({ id: `${pick(['a', 'B', 'é', '😀', '\uffee'])}${int(30)}`,
  ...(random() < 0.7 ? { updatedAtMs: pick([0, 1, 2.5, 2, -1, 1e15, null]) } : {}) }))));
const rowTimes = many(() => Array.from({ length: 6 }, () => ({ id: pick(['a', 'b', 'B', 'é', '😀', '\uffee', 'aa']), updatedAtMs: pick([0, 1, 2.5, 2, -1, 1e15]) })));

// The numbers are the ones of Linux. Not here: signals that do not end a process, and the two that glibc keeps.
delete process.env.INVOCATION_ID;
const openerSignals = [];
for (const signal of [...Array(16).keys()].map((index) => index + 1).concat(24, 25, 26, 27, 29, 30, 31, 34, 35, 50, 63, 64)) {
  openerSignals.push([signal, await opener.runOpener('/bin/sh', ['-c', `ulimit -c 0; kill -${signal} $$`]).then(() => null, (error) => error.message)]);
}

// Openers that cannot start: the program, the PATH, and the length of the one argument. `@` is a folder with a file, an executable script
// without a `#!` line, an empty one, a folder, and a link to itself. Linux takes an argument of at most 131071 bytes.
const openerFolder = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-leaves-'));
fs.writeFileSync(path.join(openerFolder, 'file'), 'text');
fs.writeFileSync(path.join(openerFolder, 'script'), 'exit ${#1}', { mode: 0o755 });
fs.writeFileSync(path.join(openerFolder, 'empty'), '', { mode: 0o755 });
fs.mkdirSync(path.join(openerFolder, 'folder'));
fs.symlinkSync('loop', path.join(openerFolder, 'loop'));
const startErrors = async (cases) => {
  const list = [], oldPath = process.env.PATH;
  for (const [program, searchPath, length] of cases) {
    process.env.PATH = searchPath.replaceAll('@', openerFolder);
    const error = await opener.runOpener(program.replace('@', openerFolder), ['a'.repeat(length)]).then(() => null, (failure) => failure.message);
    list.push([program, searchPath, length, error && error.replaceAll(openerFolder, '@')]);
  }
  process.env.PATH = oldPath;
  return list;
};
const openerStartErrors = await startErrors([['xdg-open', '/nope', 1], ['xdg-open', '', 1], ['xdg-open', '/nope:@/file', 1], ['xdg-open', '@/file:/nope', 1], ['@/nope', '/bin', 1], ['@/file/x', '/bin', 1],
  ['@/file', '/bin', 1], ['file', '@', 1], ['file', '@:/nope', 1], ['@/folder', '/bin', 1], ['true', '/usr/bin:/bin', 131071], ['true', '/usr/bin:/bin', 131072], ['true', '/usr/bin:/bin', 200000],
  ['@/script', '/bin', 3], ['@/script', '/bin', 0], ['script', '/nope:@', 3], ['@/empty', '/bin', 1], ['empty', '@', 1]]);
const openerStartErrorNames = await startErrors([['@/loop', '/bin', 1], ['loop', '@', 1], ['xdg-open', '@/loop', 1], ['xdg-open', '@/loop:/nope', 1], ['a'.repeat(255), '/bin', 1], ['a'.repeat(256), '/bin', 1]]);
fs.rmSync(openerFolder, { recursive: true });

const waits = many(() => [{ ...(random() < 0.5 ? { pendingToolAtMs: pick([0, 5, 50]), awaitingPermission: true } : {}), ...(random() < 0.5 ? { latestBlockingQuestionAtMs: pick([0, 5, 50]), latestUserQuestionAtMs: pick([0, 7, 70]) } : {}),
  ...(random() < 0.3 ? { questionNonBlocking: true } : {}) }, { approvals: int(3), questions: int(3), approvalAtMs: pick([0, 10, 60]), questionAtMs: pick([0, 10, 60]) }]);
const waitResult = (thread, wait) => {
  const next = applyBridgeWaits(thread, wait);
  return [next.awaitingPermission === true, next.pendingToolAtMs || 0, next.awaitingUserInput === true, next.userQuestionBlocking === true, next.latestBlockingQuestionAtMs || 0,
    next.latestUserQuestionAtMs || 0, next.questionNonBlocking === true];
};

const stat = (pid, comm, parent) => `${pid} (${comm}) S ${parent} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 ${pid}000 0\n`;
const trees = many(() => Array.from({ length: 11 }, (_, index) => {
  const pid = 600 + index, comm = pick(['sh', 'sh', 'sh', 'node', 'a) b', 'agy']);
  return { pid, comm: `${comm}\n`, stat: usually(stat, [stat, () => 'broken', () => null])(pid, comm, usually(pid + 1, [pid + 1, 1, 0, 9999])) };
}));
// A stat text that ends after the parent, which `Number` reads.
for (const parent of ['601\n', '601', '\t601', '0x259', '6.01e2', '601.0', '601.5', '+601', '-601', '601\u00a0', '601\u0085', '601x', '', '\n', '1\n', '2\n', '4294967295', '4294967296', 'Infinity'])
  trees.push([{ pid: 600, comm: 'sh\n', stat: `600 (sh) S ${parent}` }, { pid: 601, comm: 'agy\n', stat: stat(601, 'agy', 1) }]);
trees.push([{ pid: 600, comm: 'sh\n', stat: '600 (sh) S' }]);
const walks = [];
for (const tree of trees) {
  const read = async (pid, name) => { const text = tree.find((item) => item.pid === pid)?.[name]; if (typeof text !== 'string') throw new Error('no such process'); return text; };
  walks.push([600, tree, await agyProcess(600, read)]);
}

// The UTF-16 units of a text: a lone surrogate has no other form that each language can hold.
const unitsOf = (text) => Array.from({ length: text.length }, (_, index) => text.charCodeAt(index));
// A profile folder in sources.json can have a lone surrogate.
const scopeFolders = ['/a\ud800', '/a\udc00/\ud83d', '/😀\ud83d', '/a\ufffd', '/a\ufdd0', '/\ud83d\ude00', ''];
// The size of the one file in each ID folder: the status, and the answer to a new upload. It needs a temporary folder in memory (tmpfs), because
// another file system has no such sizes.
const folderSizes = [[2 ** 62, 2 ** 62, 2 ** 62, 2 ** 62], [2 ** 53, 1, 1], [1, 2 ** 53, 1], [2 ** 53 + 2, 3], [100 * 1024 * 1024, 100 * 1024 * 1024 - 1], [100 * 1024 * 1024, 100 * 1024 * 1024]];
const phoneFolders = [];
for (const sizes of folderSizes) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-leaves-files-'));
  sizes.forEach((size, index) => {
    fs.mkdirSync(path.join(dir, String(index).padStart(32, '0')));
    // `fs.truncate` takes no size above 2^53.
    execFileSync('truncate', ['-s', String(BigInt(size)), path.join(dir, String(index).padStart(32, '0'), 'a.txt')]);
  });
  const store = phone.createPhoneFiles({ dir });
  phoneFolders.push([sizes.map((size) => String(BigInt(size))), JSON.stringify(await store.status()), (await store.receive({ deviceId: 'd', rawName: 'b.txt', data: Buffer.from('x') })).status]);
  fs.rmSync(dir, { recursive: true });
}
// The seconds and nanoseconds on the disk after a `utimes` with a time in ms.
const timeFile = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'asb-leaves-')), 'file');
fs.writeFileSync(timeFile, '');
const fileTime = (atMs) => {
  fs.utimesSync(timeFile, new Date(atMs), new Date(atMs));
  const { mtimeNs, atimeNs } = fs.statSync(timeFile, { bigint: true });
  if (mtimeNs !== atimeNs) throw new Error(`${atMs}: two times`);
  const nanoseconds = ((mtimeNs % 1000000000n) + 1000000000n) % 1000000000n;
  return [Number((mtimeNs - nanoseconds) / 1000000000n), Number(nanoseconds)];
};

const watchPaths = ['/m', '/m/p1', '/m/p1/', '/m/p1/a.jsonl', '/m/p1/a.jsonl/b', '/m/p1/a.jsonlx', '/m/p2', '/m/p2/deep/b.jsonl', '/M/P1/a.jsonl', '/m/p1/../p2/c', '/m//p1/a.jsonl', '/m/p1/./a.jsonl', '/m/p1/.hidden',
  '/m/p1/..x', '/', '/other', 'relative/x', '/m/é/x'];
const watchCases = Array.from({ length: 30 }, () => ({ platform: pick(['linux', 'win32']), changed: Array.from({ length: int(3) }, () => pick(watchPaths)), directories: Array.from({ length: int(4) }, () => pick(watchPaths)),
  recursive: Array.from({ length: int(3) }, () => pick(watchPaths)) }));
const relativeNames = ['a', 'a/b.txt', '', '.', '..', 'a/../b', '/a', 'a/', 'a//b', 'a\\b', 'C:/x', 'é', 'a b', 'a/\u0000', 'a\n', '.hidden', '...', 'src/%2e', ...many(() => edit('src/file-1.mjs'))];

const tables = {
  limits: [['MUTE_DURATIONS_MS', board.MUTE_DURATIONS_MS], ['DRAWER_DURATIONS_MS', board.DRAWER_DURATIONS_MS], ['SESSION_MESSAGE_WINDOW_MS', SESSION_MESSAGE_WINDOW_MS],
    ['MAX_ACTIVITY_MESSAGES', MAX_ACTIVITY_MESSAGES], ['MAX_ACTIVITY_BYTES', MAX_ACTIVITY_BYTES], ['MAX_MEMBER_REPLY_BYTES', MAX_REPLY_BYTES], ['CHAT_HISTORY_LIMIT', chat.CHAT_HISTORY_LIMIT],
    ['MAX_CHAT_REPLY_BYTES', chat.MAX_REPLY_BYTES], ['BOARD_SYNC_MAX_BYTES', BOARD_SYNC_MAX_BYTES], ['BOARD_SYNC_MAX_ENTRIES', BOARD_SYNC_MAX_ENTRIES],
    ['MAX_REFERENCE_BYTES', references.MAX_REFERENCE_BYTES], ['AGY_FOCUS_ERROR', AGY_FOCUS_ERROR], ['RUNE_SCHEMES', rune.RUNE_SCHEMES],
    ...Object.entries(phone).filter(([, value]) => ['number', 'string'].includes(typeof value)), ['ALLOWED_EXTENSIONS', [...phone.ALLOWED_EXTENSIONS]]],
  connectorDevices: rows(single(['Claude connector', 'Claude connector (a)', `Claude connector (${'a'.repeat(32)})`, `Claude connector (${'a'.repeat(33)})`, 'Claude connector ()', 'Claude connector (A)',
    'Claude connector (a) ', 'Claude connector\n', ' Claude connector', 'Phone', '', ...many(() => edit('Claude connector (work-1)'))]), (name) => CONNECTOR_DEVICE.test(name)),
  parseReference: rows(single(referenceTexts), (text) => code(() => references.parseReference(text))),
  parseShortReference: rows(single(referenceTexts), (text) => code(() => references.parseShortReference(text))),
  parseCompactReference: rows(single(referenceTexts), (text) => code(() => references.parseCompactReference(text))),
  compactReference: rows(single(fullTexts), references.formatCompactReference),
  referenceRows: rows(single(referenceRows), (row) => [references.referenceType(row), references.shortReference(row),
    ...[[MACHINE, 'codex', SCOPE], ['', 'codex', SCOPE], [MACHINE, '', SCOPE], [MACHINE, 'codex', '']].map(([machineId, sourceId, scopeTag]) =>
      references.rowReference(row, { machineId, sourceId, scopeTag }, 'old-peer'))]),
  scopeInput: rows([['codex', '/a', '/x'], ['codex', '/a"\\\n', ''], ['claude-desktop-code', '/a', '/b'], ['claude-desktop-code', '/é\u2028', '/b\u007f'], ['opencode', '', '']],
    (provider, dataDir, projectsDir) => references.scopeInput({ provider, dataDir, projectsDir })),
  scopeInputUnits: rows(['codex', 'claude-desktop-code'].flatMap((provider) => scopeFolders.flatMap((dataDir) => scopeFolders.map((projectsDir) => [provider, unitsOf(dataDir), unitsOf(projectsDir)])))
    .filter(([provider, , projectsDir]) => provider === 'codex' || projectsDir.length),
    (provider, dataDir, projectsDir) => references.scopeInput({ provider, dataDir: String.fromCharCode(...dataDir), projectsDir: String.fromCharCode(...projectsDir) })),
  subagentInfo: rows(single(Array.from({ length: count * 8 }, codexRow)), subagentInfo),
  connectorTitles: rows(single(['', ' ', ' One   two ', 'a\tb', 'a\u2028b', 'a\u2029b', 'a\u200bb', 'a\u00adb', 'a\u00a0\u3000b', '\ufeffa', '😀'.repeat(40), '😀'.repeat(41), 'a'.repeat(40), 'a'.repeat(41), `${'a'.repeat(40)}  `, '\ud800']), checkConnectorTitle),
  connectorAccounts: rows([undefined, 'chatgpt', 'other', 'claude-duet', 'x', '', 'constructor'].flatMap((app) => [undefined, 'My  title', '', 'a\tb'].map((title) => ['work', { app, title }])), accountOf)
    .map(([label, entry, account]) => [label, { ...entry }, validConnectorApp(entry.app), account]),
  fileNames: rows(single([...many(() => words(nameParts, 6)), ...many(() => `${words(nameParts, 5)}.png`), ...['CON', 'com1', 'COM10', 'COM0', 'lpt9.x', 'nul.', 'ı'].map((base) => `${base}.txt`),
    ...[99, 100, 101].flatMap((size) => [`${'a'.repeat(size)}.txt`, `${'😀'.repeat(size)}.txt`, `${'a'.repeat(size - 1)}. b.txt`])]), phone.safeFileName),
  fileNameHeaders: rows(single(['', ...many(() => words(encodedParts, 4)), ...[255, 256].map((size) => 'a'.repeat(size)), '%61'.repeat(341), '%61'.repeat(342), 'é'.repeat(127), 'é'.repeat(128)]), phone.decodeFileName),
  attachmentSizes: rows(single([0, 1, 511, 512, 513, 1023, 1024, 1535, 1536, 1537, 2560, 1048575, 1048576, 1101004, 1101005, 1310720, 1310719, 1363148, 1363149, 10485760, ...many(() => int(20 * 1024 * 1024))]), phone.formatAttachmentSize),
  attachments: rows(Array.from({ length: count * 6 }, () => [turn(), random() < 0.5]), (value, tools) => { const next = phone.applyPhoneAttachments(value, { tools }); return next === value ? null : { text: next.text, attachments: next.attachments }; }),
  uploads,
  phoneFolders,
  phoneFilesFolders: rows(single(['', ' ', '/nope', 'nope', '\n']), (dir) => attempt(() => phone.createPhoneFiles({ dir }).dir)),
  uriComponents: rows(single(['', "Az09-_.!~*'()", ' /?&=#+%', 'é😀\u0000\u007f\u0085', ...many(() => words(encodedParts, 5))]), (text) => [encodeURIComponent(text), attempt(() => [decodeURIComponent(text)]).error ? null : decodeURIComponent(text)]),
  runeLinks: rows([...rune.RUNE_SCHEMES, 'opencodex', '', 'OPENCODE'].flatMap((scheme) => ['ses_a', 'a b/c?d&e=f#g', 'é'.repeat(128), 'é'.repeat(129), 'a'.repeat(256), 'a'.repeat(257), '', '\u0085', "!~*'()", '\u2028'].map((id) => [scheme, id])), rune.openCodeRuneLink),
  // The UTF-16 units of the ID: a lone surrogate has no other form that each language can hold.
  runeLinkUnits: rows([...rune.RUNE_SCHEMES, ''].flatMap((scheme) => ['\ud800', 'ses_\ud800', 'ses_\ude00x', '\ude00\ud83d', '\ud83d\ude00', '\ufffd', 'ses_\ufffd', 'ses_a', '']
    .map((id) => [scheme, Array.from({ length: id.length }, (_, index) => id.charCodeAt(index))])), (scheme, units) => rune.openCodeRuneLink(scheme, String.fromCharCode(...units))),
  isRuneLink: rows([...many(() => [edit('opencode-rune://session?id=ses_a'), 'ses_a']), ['opencode://session?id=ses%5Fa', 'ses_a'], ['', ''], ['opencode://session?id=', ''], ['opencode://session?id=a%20b', 'a b']], rune.isOpenCodeRuneLink),
  applicationFolders: rows(envs.map((env) => [env]), (env) => [rune.applicationFolders(env, '/home/u'), raise.mimeAppsFolders(env, '/home/u')]),
  openCommands: rows(urls.flatMap((url) => ['linux', 'darwin', 'win32'].map((platform) => [url, platform])), (url, platform) => attempt(() => opener.openCommandForUrl(url, platform))),
  scopedCommands: rows([{}, { INVOCATION_ID: '' }, { INVOCATION_ID: 'x' }].flatMap((env) => ['linux', 'darwin', 'win32'].map((platform) => [env, platform])), (env, platform) => opener.scopedCommand('xdg-open', ['a', 'b'], { env, platform })),
  openerSignals,
  openerStartErrors,
  openerStartErrorNames,
  openerEnvs: rows([{}, { PATH: '/bin', DESKTOP_STARTUP_ID: 'old', Z: '1' }].flatMap((env) => ['', 'tok'].flatMap((value) => ['linux', 'darwin', 'win32'].map((platform) => [value, env, platform]))), (...args) => Object.entries(opener.openerEnv(...args))),
  execPrograms: rows(single(execs), raise.execProgram),
  defaultApplications: rows(mimeLists.map((text) => [text, 'x/y']), raise.defaultApplication),
  bodyHashes: rows(single(bodies.filter((body) => body.isWellFormed())), bodyHash),
  messageBodies: rows(single(messages), (text) => [messageBody(text), messageText(text)]),
  names: rows(single([...hostNames, 'a b', 'pc\n']), (name) => [validName(name), board.localMachineName(name || ' ')]),
  suggestedNames: rows(hostNames.flatMap((name) => taken(name).map((list) => [name, list])), suggestName),
  rowModels: rows(single(models), board.rowModelValue),
  rowEfforts: rows(single(efforts), board.rowEffortValue),
  rowTitles: rows(single(titles), titleOf),
  phoneMessageSources: rows(many(() => [sourceList(), random() < 0.5, random() < 0.5, random() < 0.5, random() < 0.5]), board.phoneMessageSource),
  rowTimes: rows(single([...rowTimes, ...partTimes, [{ id: 'a' }, { id: 'b', updatedAtMs: 5 }]]), (list) => [...list].sort(board.byRowTime)),
  bridgeWaits: rows(waits, waitResult),
  listenOn: rows(single(['unix:/a', 'unix:@a', 'unix:/', 'unix:@', 'unix:a', 'tcp:/a', 'unix:/a\u0000', 'unix:/a\u007f', 'unix:/a\u0085', 'unix:/a b', '-unix:/a', '', 'unix:/a\n']), (value) => AGY_LISTEN_ON.test(value)),
  agyProcess: walks,
  reuseChecks: rows(single(watchCases), (options) => { const check = reuseCheck(options); return watchPaths.map((target) => [target, check(target)]); }),
  executableFiles: rows(single(['install.sh', 'scripts/asb', 'scripts/asb.mjs', 'scripts/asb-agent.mjs', 'a.sh.txt', '.sh']), executable),
  safeRelativeFiles: rows(single(relativeNames), safeRelativeFile),
  runtimeFiles: single(RUNTIME_FILES),
};

// Longer lists, which V8 sorts with merges: the time (-1 for none) and the number of the ID of each row, then the places of the sorted rows
// in the list. Long blocks in order make the merges gallop.
const mergedSizes = [64, 65, 127, 128, 129, 100, 191, 300];
const mergedList = (_, index) => {
  const size = mergedSizes[index % mergedSizes.length], block = pick([1, 1, 20, 50, 150]), missing = pick([0.02, 0.1, 0.3]), range = pick([5, 100, 1000]);
  let start = 0, step = 1;
  return Array.from({ length: size }, (_, place) => {
    if (place % block === 0) { start = int(range); step = pick([0, 1, 1, -1]); }
    return [random() < missing ? -1 : Math.max(0, start - step * (place % block)), int(random() < 0.5 ? 1000 : 10)];
  });
};
tables.mergedRowTimes = rows(single(many(mergedList)), (list) => list.map(([time, id], place) => ({ id: `r${id}`, place, ...(time < 0 ? {} : { updatedAtMs: time }) }))
  .sort(board.byRowTime).map((row) => row.place));
tables.fileTimes = rows(single([0, 1, -1, 999, 1000, -999, -1000, -1001, -1500, 2147483647999, 2147483648000, 2147483648001, 2524608000123, -86400000001, 4102444800999, ...many(() => 1784814496927 + int(1e9)), ...many(() => 2147483648000 + int(1e12)), ...many(() => -int(1e12))]), fileTime);
// `path.resolve` on Windows with the process folder: a path with a root and no drive has the drive of that folder.
tables.windowsPaths = rows(['D:\\work', 'D:\\', '\\\\srv\\share\\work'].flatMap((folder) => ['/pi', '\\pi', '\\pi\\agent', '/pi/../q', '/', '\\', '\\\\pi', 'C:\\pi', 'c:/pi/../q', '\\\\srv\\other\\pi', '\\\\?\\C:\\pi', 'pi', '.', '..\\pi', '']
  .map((name) => [folder, name])), path.win32.resolve);
console.log(`{\n${Object.entries(tables).map(([name, list]) => `${JSON.stringify(name)}: [\n${list.map((row) => JSON.stringify(row)).join(',\n')}\n]`).join(',\n')}\n}`);
fs.rmSync(path.dirname(timeFile), { recursive: true });
