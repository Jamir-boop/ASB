// Makes claude-cli.json: the results of the CLI reader, the claude.ai cache reader, and the positions file of the baseline for fixed and
// random input (always the same input).
// Use: ASB_BASELINE=<baseline folder> node make-claude-cli.mjs [<random cases of each table>] > claude-cli.json
// A larger count or another SEED gives a longer check: `ASB_CLAUDE_CLI_VALUES=<file> cargo test -p asb-core --test baseline part_claude_cli::oracle`.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import zlib from 'node:zlib';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src', name)));
const { loadClaudeCliThreads } = await load('claude-cli-data.mjs');
const remote = await load('claude-remote-data.mjs');
const { createReaderPositions } = await load('reader-positions.mjs');
const { loadSwitchboardDashboard } = await load('switchboard.mjs');
const { reuseCheck } = await load('dashboard-snapshot.mjs');
const { invalidateClaudeData } = await load('claude-data.mjs');
const count = Number(process.argv[2] ?? 40);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261223);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const list = (length, make) => Array.from({ length }, (_, index) => make(index));
const maybe = (chance, value) => random() < chance ? value() : undefined;

const NOW = Date.parse('2026-10-07T14:00:00.000Z');
const HOUR = 3_600_000, DAY = 24 * HOUR;
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-claude-cli-'));
process.on('exit', () => fs.rmSync(root, { recursive: true, force: true }));
let folders = 0;
// Writes the files of a case into a new folder. `PID` in a path or text is this process.
const entryCount = (folder) => { try { return fs.readdirSync(folder).length; } catch { return 0; } };
const place = (files, folder = path.join(root, String(folders += 1))) => {
  const cacheRoot = path.join(folder, 'Cache', 'Cache_Data'), before = entryCount(cacheRoot);
  for (const [name, text, mtimeMs, isBase64] of files) {
    const file = path.join(folder, name.replaceAll('PID', process.pid));
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, isBase64 ? Buffer.from(text, 'base64') : text.replaceAll('PID', process.pid));
    // Node takes a negative number as the time of now.
    const time = mtimeMs < 0 ? new Date(mtimeMs) : mtimeMs / 1000;
    if (mtimeMs) fs.utimesSync(file, time, time);
  }
  // Two steps in one clock tick of the kernel give the folder the same times, and the reader would not see a new entry.
  const count = entryCount(cacheRoot);
  if (count !== before) fs.utimesSync(cacheRoot, NOW / 1000 + count, NOW / 1000 + count);
  return folder;
};

// The values that both sides compare. A default value is left out.
const FIELDS = ['id', 'externalId', 'provider', 'providerLabel', 'source', 'surface', 'title', 'cwd', 'projectName', 'model', 'reasoningEffort', 'archived', 'createdAtMs', 'updatedAtMs',
  'canOpen', 'appDeepLink', 'agentRunning', 'agentActivityAtMs', 'latestLifecycleKind', 'latestLifecycleAtMs', 'latestAgentFinalAtMs', 'transcriptActivityAtMs', 'awaitingPermission',
  'pendingToolCount', 'pendingToolAtMs', 'permissionAtMs', 'awaitingUserInput', 'liveWaitingFor', 'approvalCheckAtMs', 'cliProcessEnded', 'cliProcessCheckAtMs', 'cliNoTranscript',
  'embeddedSubagentCount', 'embeddedSubagentUpdatedAtMs', 'limitResetsAtMs', 'cliSessionId', 'priorCliSessionIds', 'bridgeSessionIds', 'remoteWorkerStatus', 'remoteSessionStatus',
  'remoteConnectionStatus', 'remoteEnvironmentKind', 'remoteObservedAtMs', 'readStatus'];
const isDefault = (value) => value === undefined || value === null || value === 0 || value === '' || value === false || (Array.isArray(value) && !value.length);
const plain = (value) => typeof value === 'number' && !Number.isFinite(value) ? String(value) : value;
const well = (value) => JSON.parse(JSON.stringify(value, (key, item) => typeof item === 'string' ? item.toWellFormed() : item));
const threadView = (thread) => well({ ...Object.fromEntries(FIELDS.map((key) => [key, plain(thread[key])]).filter(([, value]) => !isDefault(value))),
  lifecycleRunning: thread.lifecycleRunning ?? null, nativeUnread: thread.nativeUnread ?? null });

// The bodies of claude.ai.
const cursorOf = (digits) => Buffer.from(String(digits)).toString('base64');
const cursor = (atMs) => cursorOf(BigInt(atMs) * 1_000_000n);
const iso = (atMs) => new Date(atMs).toISOString();
const session = (id = 'cse_1', extra = {}) => ({ id, title: `Remote ${id}`, created_at: iso(NOW - 10_000), updated_at: iso(NOW - 5_000), last_event_at: iso(NOW - 1_000),
  environment_kind: 'bridge', connection_status: 'connected', status: 'active', worker_status: 'running', unread: true, ...extra });
const frame = (event, data, id = '') => `event: ${event}\n${id ? `id: ${id}\n` : ''}data: ${typeof data === 'string' ? data : JSON.stringify(data)}\n\n`;
const watch = (rows, atMs = NOW) => rows.map((row) => frame('added', row)).join('') + frame('sync', {}, cursor(atMs));
const listBody = (rows, atMs = NOW, extra = {}) => JSON.stringify({ data: rows, resume_token: cursor(atMs), ...extra });
const bodyView = (response) => response && well([response.kind, response.startCursor, response.lastCursor, plain(response.observedAtMs), response.mtimeMs,
  [...response.records].map(([id, row]) => row.removed ? [id, null] : [id, [row.title, row.projectName, row.workerStatus, row.sessionStatus, row.connectionStatus, row.environmentKind,
    row.unread, row.createdAtMs, row.updatedAtMs, row.eventAtMs, row.statusBucket]])]);
// A long body has repeated parts: [text, count, step, modulo], where `#` in the text is `(index * step) % modulo`.
const makeBody = (parts) => Buffer.from(parts.map((part) => typeof part === 'string' ? part
  : part.length === 2 ? part[0].repeat(part[1]) : list(part[1], (index) => part[0].replaceAll('#', (index * part[2]) % part[3])).join('')).join(''));
const PACK = { plain: (body) => body, gzip: (body) => zlib.gzipSync(body), zstd: (body) => zlib.zstdCompressSync(body) };
const bodyRow = (body, options = {}) => [Buffer.from(body).toString('base64'), options, bodyView(remote.parseClaudeRemoteBody(Buffer.from(body), options))];
const listOf = (value) => bodyRow(JSON.stringify(value), { kind: 'list' });

const strange = [null, 0, 7, -1, true, false, '', ' ', 'text', [], {}, ['a'], '\ud83d', 'x\ud83dy', '😀', '\u0085', '\ufeffa'];
const ids = ['cse_1', 'cse_2', 'cse_3', 'session_1', 'session_a-B_9', `cse_${'a'.repeat(128)}`, `cse_${'a'.repeat(129)}`, 'cse_', 'cse_a b', 'cse_a\n', 'local_1', 'CSE_1', '', null, 5];
const times = [iso(NOW), iso(NOW - 1), '2026-10-07', '2026-10-07 10:00:00.5Z', '1969-12-31T23:59:59Z', '1970-01-01T00:00:00Z', '1970-01-01T00:00:00.001Z', 'bad', '',
  null, NOW, '2026-13-01', 'Wed, 07 Oct 2026 14:00:00 GMT', '+275760-09-13T00:00:00.000Z'];
const urls = ['https://github.com/a/orchid.git', 'https://github.com/a/orchid', 'https://github.com/a/orchid/', 'https://github.com/', 'https://github.com', 'http://github.com/a/b', 'https:github.com/a/b',
  'HTTPS://Github.com/a/B.GIT', 'https:\\\\github.com\\a\\b', ' https://a.b/c d\n', 'https://a.b/c\td', 'https://token@a.b/c', 'https://:@a.b/c', 'https://@a.b/c', 'https://a:b@c.d/e', 'https://a@b@c.d/e',
  'https://a.b/c?', 'https://a.b/c?d', 'https://a.b/c#', 'https://a.b/c#d', 'https://a.b/c?#', 'https://a.b/.git', 'https://a.b/x.git.git', 'https://a.b/ä', 'https://a.b/%zz', 'https://a.b/%2f',
  'https://a.b/a/..', 'https://a.b/a/%2E%2e/b', 'https://a.b/a/.', 'https://a.b/a/./b', 'https://a.b/../../b', 'https://a.b/a//', 'https://a.b//', `https://a.b/${'n'.repeat(128)}`,
  `https://a.b/${'n'.repeat(129)}`, `https://a.b/${'n'.repeat(128)}.git`, `https://a.b/${'ä'.repeat(21)}`, `https://a.b/${'ä'.repeat(22)}`, 'https://a.b:443/c', 'https://a.b:0443/c', 'https://a.b:65535/c',
  'https://a.b:65536/c', 'https://a.b:/c', 'https://a.b:x/c', 'https://a.b:1:2/c', 'https://[::1]/c', 'https://[::1]:8/c', 'https://[::1]x/c', 'https://[::1/c', 'https://[1:2]/c', 'https://[::1.2.3.4]/c',
  'https:///a.b/c', 'https://', 'https:///', 'https://?', 'https://a b/c', 'https://a%20b/c', 'https://a%/c', 'https://a%41/c', 'https://a%2eb/c', 'https://a_b/c', 'https://a|b/c', 'https://a^b/c',
  'https://a<b/c', 'https://a}b/c', 'https://1.2.3/c', 'https://1.2.3.4/c', 'https://1.2.3.4./c', 'https://1.2.3.4../c', 'https://1.2.3.4.5/c', 'https://1.2.3.256/c', 'https://1.256/c', 'https://256.1/c',
  'https://4294967295/c', 'https://4294967296/c', 'https://0x7f.1/c', 'https://0xffffffff/c', 'https://0x/c', 'https://0xg/c', 'https://08/c', 'https://07/c', 'https://a.1/c', 'https://a.1a/c', 'https://a.0x/c',
  'https://a.09/c', 'https://1../c', 'https://./c', 'https://../c', 'https://ä.b/c', 'https://a.b/^|{}`"<>\'~!$&()*+,;=:@[]', 'https://a.b/\u0000x\u007f', 'https://a.b/\ud83d', 'https://a.b/😀.git', 'ftp://a.b/c',
  'a.b/c', '//a.b/c', '', 'https', 'https:', 'https:/a.b/c', 'https://a.b\\c\\d', 'git@github.com:a/b.git', 'https://a.b/C:/d', 'https://a.b/a/b/../../..', 'https://a.b/..a', 'https://a.b/a/%2e%2E',
  `https://a.b/${' '.repeat(3)}`, 'https://%zz/c', 'https://a.b/c%20d.git'];
// Hosts that are not ASCII: the ones that IDNA refuses, and some that are valid.
const hosts = ['git\u200dhub.com', 'git\u200chub.com', 'git\u200ehub.com', '\u200egithub.com', 'git\u00a0hub.com', '\u00ad', '\u05d0a\u05d0.com', 'a\uff0fb.c', 'a\u2100b', 'a\u2024b.c', '\uff11.2.3.4',
  'git\u00adhub.com', 'b\u00fccher.example', 'fa\u00df.de', '\uff27\uff29\uff34.example', 'a\u3002b', '\ud83d\ude00.example', '\u05d0\u05d1.example', '\u0301a.example', 'xn--\u00e4.example', '\uff10x7f.1',
  '\uff11.2.3.256', '\ufffd.example', 'a\ud83d.example', '%E2%80%8Egithub.com', '%C3%A4.example'];
// Texts that the `url` crate alone reads in another way. They are not in `urls`, so that the random rows stay the same.
const oddUrls = ['https://xn--a/b', 'https://xn--/a', 'https://XN--A/b', 'https://xn--ab-cd/e', 'https://x.xn--a.com/b', 'https://%78n--a/b', 'https://xn-%2da/b', 'https://\u00e9.xn--a/b', 'https://xn--bcher-kva.example/a',
  'https://a.b/C:/..', 'https://a.b/C|/..', 'https://a.b/C:/../d.git', 'https://a.b/x/C:/..', 'https://a.b//C:/..', 'https://a.b/C:\\..\\d', 'https://a.b/C:', 'https://a.b/C|', 'https://a.b/x--y', 'https:C:/../d',
  'https://xn--a/C:/../d', 'https:///a.b/c', 'https:////a.b/c', 'https:/\\/a.b/c', 'https://a.b/asb00000000c', 'https://xn--a/asb00000000h', 'file:///a/b', 'file://a.b/c', 'file:///C:/../d'];
const source = () => pick([() => ({ type: 'git', url: pick(urls) }), () => ({ type: 'git', url: pick(urls) }), () => ({ type: 'git', url: `https://a.b/${pick('abcdef')}${pick(['', '/x', '.git'])}` }),
  () => ({ type: pick(['folder', null]), url: pick(urls) }), () => pick(strange), () => ({ type: 'git', url: pick(strange) })])();
const statuses = { status: ['active', 'SESSION_STATUS_ACTIVE', 'archived', 'paused', 'failed', 'Failed', 'x'], worker_status: ['running', 'WORKER_STATUS_IDLE', 'WORKER_STATUS_REQUIRES_ACTION', 'idle', 'ΑΣ', 'worker_status_idle'],
  connection_status: ['connected', 'CONNECTION_STATUS_CONNECTED', 'disconnected', 'CONNECTION_STATUS_'], environment_kind: ['bridge', 'anthropic_cloud', 'Bridge'], unread: [true, false, 1, 'true'],
  status_bucket: ['completed', 'review_ready', 'generic'] };
const titles = ['A', ' a \n b ', 'x'.repeat(140), 'x'.repeat(141), `${'x'.repeat(139)}😀y`, '😀'.repeat(141), `${' '.repeat(5)}`, 'a\u0085b\ufeffc\u2028d'];
const randomSession = () => {
  const row = session(pick(ids));
  for (const [key, values] of Object.entries(statuses)) if (random() < 0.6) row[key] = pick([...values, ...values, pick(strange), undefined]);
  for (const key of ['created_at', 'updated_at', 'last_event_at']) if (random() < 0.4) row[key] = pick(times);
  if (random() < 0.5) row.title = pick([...titles, ...strange]);
  if (random() < 0.5) row.config = pick([() => ({ sources: list(int(4), source) }), () => ({ sources: list(int(4), source) }), () => pick(strange), () => ({ sources: pick(strange) })])();
  return random() < 0.05 ? pick(strange) : row;
};
const cursors = [cursor(NOW), cursor(NOW - 5000), cursorOf('9'.repeat(17)), cursorOf('9'.repeat(18)), cursorOf('9'.repeat(20)), cursorOf('9'.repeat(21)), cursorOf('0'.repeat(18)), cursorOf('0'.repeat(18) + '9'),
  cursorOf('1700000000000000000').replace('=', ''), cursorOf('1700000000000000000').replaceAll('=', ''), `${cursorOf('1700000000000000000')}=`, `${cursorOf('170000000000000000')}A`,
  `${cursorOf('170000000000000000')}=`, `${cursorOf('170000000000000000')}==`, `${cursorOf('170000000000000000')}===`, cursorOf('170000000000000000x'), cursorOf(' 170000000000000000'), 'zz', 'zzz', 'zzzz', '====',
  Buffer.from([...'170000000000000000'].map((digit) => digit.charCodeAt(0) | 0x80)).toString('base64'), cursorOf('170000000000000000\n'), `${cursor(NOW)}\n`, cursor(NOW).replace('=', '-'), 'A'.repeat(80), 'A'.repeat(81),
  'MTcwMDAwMDAwMDAwMDAwMDAwMB==', 'MTcwMDAwMDAwMDAwMDAwMDAwMR=='];
const lineEnds = ['\n', '\r\n'];
const randomFrame = () => {
  const end = pick(lineEnds), data = pick([() => JSON.stringify(randomSession()), () => JSON.stringify(randomSession()), () => JSON.stringify(randomSession(), null, 1), () => '{', () => 'null', () => '{"id":"cse_1"}'])();
  const lines = [maybe(0.9, () => `event:${pick(['', ' ', ' ', '  '])}${pick(['added', 'changed', 'changed', 'removed', 'deleted', 'sync', 'ping', ''])}`), maybe(0.3, () => `id: ${pick([...cursors, cursor(NOW - int(10_000)), ''])}`),
    ...data.split('\n').map((line) => `data:${pick(['', ' '])}${line}`), maybe(0.1, () => ': comment'), maybe(0.1, () => 'retry: 5'), maybe(0.05, () => 'data: {"id":\u2028'), maybe(0.05, () => 'data'), maybe(0.05, () => 'Event: added'),
    maybe(0.05, () => 'event: added\rx'), maybe(0.05, () => 'event: removed')].filter((line) => line !== undefined);
  return `${lines.join(end)}${end}${pick(['', end, end, end, end])}`;
};
const randomText = (kind) => kind === 'list' && random() < 0.9
  ? pick([() => JSON.stringify({ data: list(int(5), randomSession), resume_token: pick([...cursors, undefined, 5]) }), () => listBody(list(int(5), randomSession), NOW - int(9000))])()
  : pick(['', '', '', '', '\ufeff', '\n\n', '\r\n\r\n']) + list(int(6), randomFrame).join('');
const bytesOf = (text) => { const bytes = Buffer.from(text); if (random() < 0.05 && bytes.length) bytes[int(bytes.length)] = 0xff; return bytes; };
const damage = (body) => pick([() => body, () => body, () => body, () => body, () => body.subarray(0, -1 - int(12)), () => Buffer.concat([body, Buffer.from(pick(['', 'x', '\x1f', '\x1f\x8b', '\x1f\x8b\x08'].map(String)), 'latin1')]),
  () => Buffer.concat([body, Buffer.from([0, 120, 120])]), () => Buffer.concat([body, zlib.gzipSync(watch([session('cse_3')]))]), () => Buffer.concat([body, zlib.zstdCompressSync(watch([session('cse_3')]))]),
  () => Buffer.concat([body, Buffer.from([0]), zlib.gzipSync(watch([session('cse_3')]))])])();
const two = watch([session('cse_1')]), other = watch([session('cse_2')]);
// zstd frames one behind the other: Node.js reads the next one only after a text of N * 16 KiB.
const BLOCK = 16 * 1024;
const zstdOf = (size, text) => zlib.zstdCompressSync(Buffer.from(`${'a'.repeat(size - Buffer.byteLength(text) - 2)}\n\n${text}`));
const third = zlib.zstdCompressSync(watch([session('cse_3')])), next = zlib.zstdCompressSync(other), emptyFrame = zlib.zstdCompressSync(Buffer.alloc(0));
const skipped = Buffer.from([0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, 9, 9]);
const frameRows = [
  ...[BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK, 3 * BLOCK - 1, 8 * BLOCK, 8 * BLOCK + 1, 9 * BLOCK, 24 * BLOCK].flatMap((size) => [[zstdOf(size, two), next], [zstdOf(size, two), Buffer.from([0])]]),
  ...[[], [third], [Buffer.from('x')]].flatMap((more) => [[zstdOf(BLOCK, two), zstdOf(BLOCK, other), ...more], [zstdOf(BLOCK, two), zstdOf(BLOCK + 1, other), ...more], [zstdOf(BLOCK - 600, two), zstdOf(600, other), ...more],
    [zstdOf(BLOCK, two), emptyFrame, ...more], [zstdOf(BLOCK, two), skipped, ...more], [emptyFrame, ...more], [skipped, ...more]]),
  ...[1, 4, 9].map((length) => [zstdOf(BLOCK, two), next.subarray(0, length)]), [zstdOf(BLOCK, two), next.subarray(0, -1)], [zstdOf(BLOCK, two), zlib.gzipSync(other)], [zstdOf(BLOCK, two).subarray(0, -1)],
];

const bodies = [
  ...cursors.map((token) => listOf({ data: [], resume_token: token })), ...cursors.map((token) => bodyRow(frame('sync', '{}', token), { mtimeMs: 5 })),
  ...[...urls, ...hosts.map((host) => `https://${host}/name`)].map((url) => listOf({ data: [session('cse_1', { config: { sources: [{ type: 'git', url }] } })] })),
  ...oddUrls.map((url) => listOf({ data: [session('cse_1', { config: { sources: [{ type: 'git', url }, { type: 'git', url: 'https://a.b/last' }] } })] })), ...frameRows.map((frames) => bodyRow(Buffer.concat(frames))),
  ...ids.map((id) => listOf({ data: [session(id)] })), ...ids.map((id) => bodyRow(frame('removed', { id }))), ...titles.map((title) => listOf({ data: [session('cse_1', { title })] })),
  ...times.map((time) => listOf({ data: [session('cse_1', { created_at: time, updated_at: time, last_event_at: time }), session('cse_2', { last_event_at: time })] })),
  listOf({ data: [session('cse_1', { config: { sources: list(21, (index) => ({ type: 'git', url: `https://a.b/r${index}` })) } })] }),
  listOf({ data: [session('cse_1', { config: { sources: list(12, (index) => ({ type: 'git', url: `https://a.b/${'r'.repeat(20)}${index}` })) } })] }),
  bodyRow('invalid JSON', { kind: 'list' }), bodyRow('{"data":{}}', { kind: 'list' }), bodyRow('null', { kind: 'list' }), bodyRow(`\ufeff${listBody([session()])}`, { kind: 'list' }), bodyRow('', { kind: 'list' }), bodyRow(''),
  bodyRow(JSON.stringify({ data: [session()] }), { kind: 'list', mtimeMs: 5.25 }), bodyRow(frame('added', session()), { mtimeMs: 9.5, startCursor: 'x' }),
  bodyRow('event: added\ndata:{"id":"cse_a",\ndata: "title":"t"}\n\n'), bodyRow(frame('added', session('cse_1')) + 'event: added\ndata: {\n\n' + frame('added', session('cse_2'))),
  bodyRow('event: added\ndata: {"id":"cse_a",\r"title":"A"}\n\n'), bodyRow('event: added\ndata: {"id":"cse_a","title":"\u2028"}\n\n'), bodyRow(`\ufeff${two}${other}`),
  bodyRow(frame('added', session(), cursor(NOW)) + frame('ping', {}, cursor(NOW - 100_000))), bodyRow(two, { incomplete: true }), bodyRow(two + frame('sync', '{}')),
  bodyRow('a\n\r\n\nevent: added\r\ndata: {"id":"cse_1"}\r\n\r\n\n'), bodyRow('event: added\ndata: {"id":"cse_1"}\n\r\n'), bodyRow('event: added\ndata: {"id":"cse_1"}\n\n\n'), bodyRow('event: added\ndata: {"id":"cse_1"}\r\r\n\r\n'),
  ...['gzip', 'zstd'].flatMap((name) => {
    const pack = PACK[name], one = pack(two), next = pack(other);
    return [one, one.subarray(0, -8), one.subarray(0, -1), one.subarray(0, 9), one.subarray(0, 10), one.subarray(0, 11), one.subarray(0, 60), Buffer.concat([one, next]), Buffer.concat([one, next.subarray(0, -9)]), Buffer.concat([one, Buffer.from('xx')]),
      Buffer.concat([one, Buffer.from('\x1f', 'latin1')]), Buffer.concat([one, Buffer.from('\x1f\x8b', 'latin1')]), Buffer.concat([one, Buffer.from([0])]), Buffer.concat([one, Buffer.from([0, 120])]), Buffer.concat([one, Buffer.from([0]), next]),
      Buffer.concat([pack(Buffer.alloc(0)), one]), pack(Buffer.alloc(0))].flatMap((body) => [bodyRow(body), bodyRow(body, { incomplete: true })]);
  }),
  bodyRow(Buffer.from([0x1f, 0x8b, 0])), bodyRow(Buffer.from([0x1f, 0x8b])), bodyRow(Buffer.from([0x1f, 0x8b]), { incomplete: true }), bodyRow(Buffer.from([0x1f, 0x8b, 9, 0, 0, 0, 0, 0, 0, 0]), { incomplete: true }), bodyRow(Buffer.from([0x1f])),
  bodyRow(Buffer.from([0x28, 0xb5, 0x2f, 0xfd])),
  ...list(count, () => {
    const kind = pick(['list', 'watch', 'watch']);
    return bodyRow(damage(pick([PACK.plain, PACK.gzip, PACK.zstd])(bytesOf(randomText(kind)))), { kind, ...maybe(0.5, () => ({ mtimeMs: NOW - int(1e6) / 4 })), ...maybe(0.3, () => ({ startCursor: pick(cursors) })), ...maybe(0.2, () => ({ incomplete: true })) });
  }),
];

// Bodies at the limits, as repeated parts: [pack, parts, options, count of the records, first ID, last ID, observedAtMs].
const sizes = [];
for (const [name, limit] of [['plain', 8 * 1024 * 1024], ['gzip', 16 * 1024 * 1024], ['zstd', 16 * 1024 * 1024]]) for (const more of [-1, 0, 1]) {
  sizes.push([name, [['a', limit + more - Buffer.byteLength(two) - 2], '\n\n', two], {}]);
}
const added = frame('added', { id: 'cse_#' });
for (const total of [4999, 5000, 5001]) {
  sizes.push(['plain', ['{"data":[', ['{"id":"cse_#"},', total - 1, 1, 1e9], '{"id":"cse_last"}]}'], { kind: 'list', mtimeMs: 1 }]);
  sizes.push(['plain', [[added, total, 1, 1e9], frame('removed', { id: 'cse_0' }) + frame('changed', { id: 'cse_2' })], { mtimeMs: 1 }]);
}
for (const total of [19_999, 20_000, 21_000, 41_000]) sizes.push(['plain', [[added, total, 7919, 6000]], { mtimeMs: 1 }]);
for (const row of sizes) {
  const response = remote.parseClaudeRemoteBody(PACK[row[0]](makeBody(row[1])), row[2]);
  const all = response && [...response.records.keys()];
  row.push(response && [all.length, all[0], all.at(-1), createHash('sha256').update(all.join('\n')).digest('hex'), response.observedAtMs]);
}

// The positions file. The records of `before` go through a load and a save of a new engine.
// This table comes before the caches: their replies stay in the baseline module and would go into each saved file.
const KEY = Buffer.from('a1'.repeat(32), 'hex');
const hex = (text) => createHash('sha256').update(String(text)).digest('hex').slice(0, 32);
const numbers = () => ({ dev: 1 + int(9), ino: int(1e9), size: 5000 + int(1e6), mtimeMs: NOW - int(1e9) / 4, ctimeMs: NOW - int(1e9) / 8 });
const life = () => ({ agentRunning: pick([true, false, null]), agentStartedAtMs: pick([null, NOW]), agentActivityAtMs: null, latestLifecycleAtMs: NOW - 5, latestLifecycleKind: pick(['', 'task_started', 'failed']), latestTaskStartedAtMs: 0, latestTaskEndedAtMs: 0,
  latestTaskEndKind: '', limitStopped: false, limitStoppedAtMs: 0, limitWindowAtMs: 0, limitWindows: [], limitResetsAtMs: 0 });
const made = {
  codex: (k, atMs) => ({ k, atMs, ...numbers(), offset: 4000, guard: hex(`g${k}`), guardBytes: 64, full: true, lifecycle: life(), questions: [] }),
  remote: (k, atMs) => ({ k, atMs, count: 3 + int(5), open: pick([[], [0], [0, 2], [1, 2]]), guard: hex(`g${k}`) }),
};
const VERSIONS = { codex: 'codex-1', claude: 'claude-3', codexTail: 'codex-tail-1', claudeTail: 'claude-tail-3', remote: 'remote-1' };
const { createHmac } = await import('node:crypto');
const check = createHmac('sha256', KEY).update('asb reader positions key check').digest().subarray(0, 16).toString('hex');
const store = (parts, extra = {}) => ({ version: 2, keyCheck: check, ...Object.fromEntries(Object.entries(VERSIONS).map(([name, version]) => [name, { version, records: parts[name] ?? [] }])), ...extra });
const spoil = (record) => pick([
  () => ({ ...record, note: 'x' }), () => ({ ...record, k: record.k.toUpperCase().replace('0', 'A') }), () => ({ ...record, k: `${record.k}0` }), () => ({ ...record, guard: 5 }), () => ({ ...record, guard: undefined }), () => ({ ...record, atMs: pick([-1, -0.5, null, '5', 0]) }),
  () => ({ ...record, atMs: NOW - 30 * DAY - pick([-1, 0, 1]) }), () => ({ ...record, count: pick([0, 1, 2.5, 50_000, 50_001, '3']) }), () => ({ ...record, open: pick([[2, 1], [1, 1], [-1], [9], ['1'], 'x', null, [0.5], [1.0]]) }), () => null, () => 'x', () => [],
  () => { const { guard, ...rest } = record; return { guard, ...rest }; }])();
const randomRecordsOf = (name, total) => list(total, () => { const record = made[name](hex(int(30)), NOW - int(20) * 1000 - (random() < 0.2 ? 0.5 : 0)); return random() < 0.25 ? spoil(record) : record; });
const fileTexts = [
  ['', null], ['{"version":2,', null], ['null', null], ['5', null], ['[]', null], [JSON.stringify(store({}, { version: 1 })), null], [JSON.stringify(store({}, { version: '2' })), null], [JSON.stringify(store({}, { version: 3 })), null],
  [JSON.stringify(store({ codex: randomRecordsOf('codex', 3) }, { keyCheck: '0'.repeat(32) })), null], [JSON.stringify(store({ codex: randomRecordsOf('codex', 3) }, { codex: undefined })), null], [JSON.stringify(store({}, { codex: { version: 'codex-0', records: randomRecordsOf('codex', 2) } })), null],
  [JSON.stringify(store({}, { codex: { version: 'codex-1', records: {} }, remote: { version: 'remote-1', records: randomRecordsOf('remote', 4) } })), null], [JSON.stringify(store({}, { codex: null, remote: 5 })), null], [`\ufeff${JSON.stringify(store({}))}`, null],
  [` ${JSON.stringify(store({ remote: randomRecordsOf('remote', 4) }), null, 2)}\n`, null],
  ...list(Math.max(count, 40), (index) => {
    const text = JSON.stringify(store({ codex: randomRecordsOf('codex', int(8)), remote: randomRecordsOf('remote', int(12)) }));
    return [text, random() < 0.5 ? null : Buffer.byteLength(text) - pick([-2, -1, 0, 0, 0]) + (index % 3 ? 0 : 1)];
  }),
];
// A key or a guard that is no text: a list with one digest passes the pattern, and an own `toString` throws. No random value, so the tables below stay.
const oddRecord = (fields) => ({ k: hex(1), atMs: NOW - 5000, count: 3, open: [0], guard: hex(2), ...fields });
for (const record of [{ k: [hex(1)] }, { k: [[hex(1)]] }, { k: [hex(1), null] }, { k: [null] }, { k: {} }, { k: { toString: 1 } }, { k: { valueOf: 1 } }, { k: ['x', { toString: 1 }] }, { k: 'x', guard: { toString: 1 } },
  { guard: [hex(2)] }, { guard: { toString: 1 } }, { k: [hex(1)], atMs: -1 }, { k: [hex(1)], atMs: NOW }]) {
  fileTexts.push([JSON.stringify(store({ remote: [oddRecord({ atMs: NOW - 9000 }), oddRecord(record), oddRecord(record), oddRecord({ k: hex(3) })] })), null]);
}
const positions = [];
for (const [text, maxFileBytes] of fileTexts) {
  const file = path.join(place([]), 'readers', 'positions.json'), logs = [];
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.chmodSync(path.dirname(file), 0o700);
  fs.writeFileSync(file, text, { mode: 0o600 });
  const options = { file, key: () => KEY, now: () => NOW, log: (line) => logs.push(line), saveDelayMs: 0 };
  const first = createReaderPositions({ ...options, ...(maxFileBytes === null ? {} : { maxFileBytes }) });
  await first.ready();
  await first.flush();
  positions.push([text, maxFileBytes, fs.readFileSync(file, 'utf8'), logs]);
}

// The entries of the cache folder.
const INITIAL = 0xfcfb6d1ba7725c30n, FINAL = 0xf4fa6f45970d41d8n;
const nameOf = (key) => `${createHash('sha1').update(key).digest().subarray(0, 8).reverse().toString('hex')}_0`;
const entry = (key, body, { magic = INITIAL, version = 5, keyLength, footerMagic = FINAL, tailMagic = FINAL, flags = 2, headersLength, zeros = 4096, open = false, sha = 32, cut = 0 } = {}) => {
  const keyBytes = Buffer.from(key), packed = Buffer.isBuffer(body) ? body : zlib.gzipSync(body), headers = Buffer.from('HTTP/1.1 200 OK\0');
  const header = Buffer.alloc(24); header.writeBigUInt64LE(magic); header.writeUInt32LE(version, 8); header.writeUInt32LE(keyLength ?? keyBytes.length, 12);
  const footer = Buffer.alloc(24); footer.writeBigUInt64LE(footerMagic);
  const tail = Buffer.alloc(24); tail.writeBigUInt64LE(tailMagic); tail.writeUInt32LE(flags, 8); tail.writeUInt32LE(headersLength ?? headers.length, 16);
  const bytes = open ? Buffer.concat([header, keyBytes, packed, Buffer.alloc(zeros)]) : Buffer.concat([header, keyBytes, packed, footer, headers, Buffer.alloc(sha), tail]);
  return bytes.subarray(0, bytes.length - cut);
};
const LIST = '1/0/https://claude.ai/v1/code/sessions', WATCH = `${LIST}/watch`;
const after = (atMs) => `${WATCH}?resume_token=${encodeURIComponent(cursor(atMs))}`;
const cacheFile = (key, bytes, mtimeMs = NOW, name = nameOf(key)) => [`Cache/Cache_Data/${name}`, bytes.toString('base64'), mtimeMs, true];
const listEntry = cacheFile(LIST, entry(LIST, listBody([session('cse_list')], NOW - 2000)), NOW - 2000);
const newWatch = (key, body = watch([session('cse_watch')])) => cacheFile(key, entry(key, body));
const start = encodeURIComponent(cursor(NOW - 2000)), rawStart = cursor(NOW - 2000);
const keys = [WATCH, `${WATCH}?resume_token=${start}`, `${WATCH}?resume_token=${rawStart}`, `${WATCH}?a=b&resume_token=${start}`, `${WATCH}?resume_token=&resume_token=${start}`, `${WATCH}?resume_token=${start}&resume_token=x`,
  `${WATCH}?resume%5Ftoken=${start}`, `${WATCH}?&&resume_token=${start}`, `${WATCH}?resume_token=${start}#`, `${WATCH}?resume_token=${start}#x`, `${WATCH}#`, `${WATCH}/`, `${WATCH}/.`, `${WATCH}/..`, `${LIST}/./watch`, `${LIST}/x/../watch`,
  `${LIST}/%2e/watch`, `${LIST}/x/%2E./watch`, `${LIST}//watch`, `${LIST}\\watch`, `${LIST}/wat\tch`, `${LIST}/watch \n`, `${LIST}/Watch`, `${LIST}/w%61tch`, `${WATCH}?resume_token=${start}\u0000`, `${WATCH}?resume_token`,
  ` ${WATCH}`, WATCH.slice(2), WATCH.replace('1/0/', '1/1/'), WATCH.replace('https', 'HTTPS'), WATCH.replace('claude.ai/', 'claude.ai:443/'), WATCH.replace('claude.ai', 'claude.ai.'), WATCH.replace('.ai/', '.ai//'), WATCH.replace('https', 'http'),
  `${WATCH}?x=ä\ud83d&resume_token=${start}`, `${WATCH}?resume_token=%zz`, `${WATCH}?resume_token=%ff`, `${LIST}?resume_token=${start}`, `${LIST}/cse_1/events`];
const oddKeys = ['C:/..', 'C|/..', 'x/C:/../..', 'C:'].map((part) => WATCH.replace('.ai/', `.ai/${part}/`)).concat(`${WATCH}/C:/..`, `${WATCH}/C|/../`, `${WATCH}?resume_token=${start}&x=/C:/..`);
const steps = (...sets) => sets;
const caches = [
  ...[...keys, ...oddKeys].map((key) => steps([listEntry, newWatch(key)])),
  ...[{ magic: 1n }, { version: 4 }, { keyLength: 0 }, { keyLength: 2049 }, { keyLength: 20 }, { footerMagic: 1n }, { tailMagic: 1n }, { flags: 0 }, { flags: 0, sha: 0 }, { flags: 1, sha: 0 }, { flags: 3 }, { flags: 4 }, { flags: 0x80000002 },
    { headersLength: 0 }, { headersLength: 0xffffffff }, { headersLength: 10_000 }, { open: true }, { open: true, zeros: 24 }, { open: true, zeros: 23 }, { open: true, zeros: 25 }, { open: true, zeros: 0 }, { cut: 1 }, { cut: 24 }, { cut: 100 }]
    .map((change) => steps([cacheFile(WATCH, entry(WATCH, watch([session()]), change))])),
  ...[2048, 2049].map((length) => { const key = `${WATCH}?x=`.padEnd(length, 'x'); return steps([newWatch(key)]); }),
  steps([cacheFile(LIST, entry(LIST, listBody([session()]), { open: true }))]), steps([cacheFile(WATCH, entry(WATCH, Buffer.from(watch([session()])), { open: true }))]),
  steps([cacheFile(WATCH, entry(WATCH, Buffer.concat([zlib.gzipSync(two), Buffer.from(entry('', '').subarray(-24))]), { open: true }))]),
  steps([cacheFile(WATCH, entry(WATCH, Buffer.alloc(0)))]), steps([cacheFile(WATCH, entry(WATCH, zlib.gzipSync(two).subarray(0, -8), { open: true }))]),
  steps([cacheFile(WATCH, entry(WATCH, two), NOW, 'ABCDEF0123456789_0'), cacheFile(LIST, entry(LIST, listBody([session()])), NOW, '0123456789abcdef_1')]), steps([]), steps([['Cache/other', '', 0]]),
  // Files with the same time, a changed entry, and one with a new header.
  steps([newWatch(WATCH)], [cacheFile(WATCH, entry(WATCH, watch([session('cse_new')])), NOW + 5)], [cacheFile(WATCH, Buffer.alloc(10), NOW + 6)], [cacheFile(WATCH, entry(WATCH, two), NOW + 7)]),
  steps([cacheFile(WATCH, entry(WATCH, two, { magic: 1n }))], [cacheFile(WATCH, entry(WATCH, two), NOW + 5)]),
  // The chain: a list, two watches, and a watch of an older login; then a removal.
  steps([listEntry, cacheFile(after(NOW - 2000), entry(after(NOW - 2000), watch([session('cse_a')], NOW - 1000)), NOW - 1000), cacheFile(after(NOW - 1000), entry(after(NOW - 1000), frame('changed', session('cse_list', { title: 'Newer' })) + watch([], NOW)), NOW),
    cacheFile(after(NOW - 9000), entry(after(NOW - 9000), watch([session('cse_old')], NOW - 8000)), NOW - 8000)], [cacheFile(after(NOW), entry(after(NOW), frame('removed', { id: 'cse_a' }) + frame('added', session('cse_a')) + frame('removed', { id: 'cse_list' }) + watch([], NOW + 9)), NOW + 9)]),
  ...[5 * 60_000, 5 * 60_000 + 1].map((ahead) => steps([listEntry, cacheFile(WATCH, entry(WATCH, watch([session('cse_ahead')], NOW + ahead)))])),
  // A watch that would go on from itself or from a later reply.
  steps([cacheFile(after(NOW), entry(after(NOW), watch([session('cse_loop')], NOW)))]), steps([cacheFile(after(NOW - 5), entry(after(NOW - 5), watch([session('cse_1')], NOW))), cacheFile(after(NOW), entry(after(NOW), watch([session('cse_2')], NOW - 5)), NOW - 1)]),
  ...list(count, () => {
    const at = (index) => NOW - index * 1000;
    const files = list(1 + int(6), (index) => {
      const key = pick([LIST, `${LIST}?limit=${int(3)}`, after(at(index + 1)), after(at(int(6))), WATCH, `${WATCH}?x=${int(3)}`]), isList = !key.includes('watch');
      const rows = list(int(4), randomSession), mtimeMs = at(index) - (index + 1) / 4;
      const body = isList ? listBody(rows, at(index)) : list(int(4), randomFrame).join('') + pick([() => watch(rows, at(index)), () => watch(rows, at(index)), () => rows.map((row) => frame('changed', row)).join('')])();
      return cacheFile(key, entry(key, pick([() => body, () => Buffer.from(body), () => zlib.zstdCompressSync(body)])(), pick([{}, {}, {}, {}, { open: true }, { flags: 0, sha: 0 }])), mtimeMs);
    });
    return steps(...pick([[files], [files, files.slice(0, 1).map(([name, , mtimeMs]) => cacheFile(WATCH, entry(WATCH, watch([randomSession()], NOW)), mtimeMs + 60_000, path.basename(name)))]]));
  }),
];
const remoteView = (result) => [result.threads.map(threadView), result.partial];
for (const row of caches) {
  const appDir = place([]);
  fs.mkdirSync(appDir, { recursive: true });
  for (const [index, files] of row.entries()) {
    place(files, appDir);
    row[index] = [files, remoteView(await remote.loadClaudeRemoteThreads({ appDir, nowMs: NOW }))];
  }
}

const stateValues = { remoteObservedAtMs: [0, NOW, NOW + 300_000, NOW + 300_001, NOW - 6 * HOUR, NOW - 6 * HOUR - 1, NOW - 5], remoteEnvironmentKind: ['bridge', 'bridge', 'anthropic_cloud', '', 'x'],
  remoteSessionStatus: ['active', 'active', 'archived', 'paused', 'failed', '', 'x'], remoteConnectionStatus: ['connected', 'connected', 'disconnected', ''], remoteWorkerStatus: ['running', 'requires_action', 'idle', '', 'x'] };
const states = list(Math.max(count, 120), () => { const thread = Object.fromEntries(Object.entries(stateValues).map(([key, values]) => [key, pick(values)])); return [thread, Object.values(remote.claudeRemoteStatus(thread, NOW))]; });

// The CLI rows. Two processes live: this one and process 1.
const lines = (records) => records.map((record) => `${typeof record === 'string' ? record : JSON.stringify(record)}\n`).join('');
const event = (type, offset, extra = {}) => ({ type, timestamp: iso(NOW + offset), ...extra });
const turn = (offset, extra = {}) => [event('user', offset - 1000, { cwd: '/work/cli', entrypoint: 'cli', message: { content: 'Do it.' }, ...extra }), event('assistant', offset, { message: { model: 'claude-a', stop_reason: 'end_turn', content: 'Done.' } })];
const open = (offset, extra = {}) => turn(offset, extra).slice(0, 1);
const transcript = (id, records, mtimeMs = NOW, project = 'project') => [`projects/${project}/${id}.jsonl`, lines(records), mtimeMs];
const live = (fields, pid = 'PID') => [`sessions/${pid}.json`, JSON.stringify({ pid: 0, procStart: '1', name: 'Live', cwd: '/work/live', entrypoint: 'cli', kind: 'interactive', startedAt: NOW - 120_000, status: 'idle', statusUpdatedAt: NOW - 60_000, ...fields })
  .replace('"pid":0', `"pid":${pid}`), 0];
const limit = (resetsAt) => event('assistant', -1000, { isApiErrorMessage: true, error: 'rate_limit', quotaLimits: { status: 'rejected', resetsAt }, message: { stop_reason: 'stop_sequence', content: 'x' } });
const child = (session, id, records, project = 'project') => [`projects/${project}/${session}/subagents/agent-${id}.jsonl`, lines(records), NOW];
const titlesOf = (custom, agent) => [{ type: 'custom-title', customTitle: custom }, { type: 'agent-name', agentName: agent }];
const cliIds = ['aaaaaaaa-1', 'bbbbbbbb-2', 'c', '😀😀😀😀😀', 'dddddddd'];
const names = ['Live name', '', '  ', ' two\n lines ', 'half \ud83d', 'n'.repeat(141), '\ud83d', null, 5];
const randomRecords = () => {
  const offset = -pick([1000, 5000, 60_000, HOUR, 6 * DAY, 7 * DAY - 1, 7 * DAY, 7 * DAY + 1, 8 * DAY]);
  return [...(random() < 0.4 ? titlesOf(pick(names), pick(names)) : []), ...pick([() => turn(offset), () => turn(offset), () => open(offset), () => turn(offset, { entrypoint: pick(['sdk-ts', 'claude-desktop', '']) }), () => [], () => [event('progress', offset)],
    () => [...open(offset), limit(pick([1e400, NOW / 1000, NOW / 1000 + 60, '1e999', -1]))]])()];
};
const cli = [
  [[transcript('a', turn(-7 * DAY), NOW), transcript('b', turn(-7 * DAY - 1), NOW), transcript('c', turn(-1000), NOW - 7 * DAY), transcript('d', turn(-1000), NOW - 7 * DAY - 1), transcript('e', turn(NOW), NOW + DAY)]],
  [[transcript('a', turn(-1000), NOW - 1), transcript('b', turn(-1000), NOW - 2), transcript('c', turn(-1000), NOW - 3)], { maxCount: 2 }], [[transcript('a', turn(-1000, { entrypoint: 'sdk-ts' }), NOW - 1), transcript('b', turn(-1000), NOW - 2)], { maxCount: 1 }],
  [[transcript('a', turn(-1000)), transcript('b', turn(-1000)), live({ sessionId: 'c' })], { desktopSessionIds: ['a', 'c'] }],
  // Two processes with one session, with and without a transcript.
  [[live({ sessionId: 'a', name: 'One' }), live({ sessionId: 'a', name: 'Two', startedAt: NOW - 5, status: 'waiting', waitingFor: 'permission prompt' }, 1)]],
  [[transcript('a', open(-60_000)), live({ sessionId: 'a', name: 'One', statusUpdatedAt: NOW - 5, status: 'waiting' }), live({ sessionId: 'a', name: 'Two', cwd: '' }, 1)]],
  [[transcript('a', [...open(-60_000), limit(1e400)])]], [[transcript('a', [...open(-60_000), limit('1e999')])]], [[transcript('a', [...open(-60_000), limit(NOW / 1000 + 3600)])]],
  [[transcript('a', open(-10_001)), transcript('b', open(-9_000)), live({ sessionId: 'x' })]], [[transcript('a', open(-60_000)), live({ sessionId: 'a', entrypoint: 'claude-desktop' })]], [[transcript('a', open(-60_000))]],
  [[transcript('a', turn(-1000), NOW - 5, 'one'), transcript('a', turn(-2000), NOW - 1, 'two'), transcript('a', turn(-3000), NOW - 9, 'three')]], [[transcript('a', turn(-1000)), child('a', 'kid', turn(-500)), child('b', 'kid', turn(-500))]],
  [[transcript('a', turn(-1000), NOW, 'one/two'), ['projects/b.jsonl', lines(turn(-1000)), NOW], ['projects/project/.jsonl', lines(turn(-1000)), NOW], ['projects/project/c.txt', 'x', NOW]]],
  [[live({ sessionId: 'a', cwd: '/', bridgeSessionId: 'session_1' }), live({ sessionId: 'b', cwd: '', startedAt: 0, bridgeSessionId: 'bad' }, 1)]], [[transcript('a', turn(-1000), -5000)]],
  ...names.flatMap((name) => [[[live({ sessionId: 'aaaaaaaa-1', name })]], [[transcript('😀😀😀😀😀', [...turn(-1000), ...titlesOf(name, 'Agent')])]], [[transcript('a', [...turn(-1000), ...titlesOf('', name)])]]]),
  ...list(count, () => {
    // Files with one time come in the order in which the baseline's parallel reads end, so each file has its own time.
    const files = cliIds.filter(() => random() < 0.6).map((id, index) => transcript(id, randomRecords(), NOW - pick([0, 1, 5000, DAY, 7 * DAY, 7 * DAY + 1]) - index * 10, pick(['project', 'project', 'other'])));
    for (const pid of ['PID', 1]) if (random() < 0.5) files.push(live({ sessionId: pick([...cliIds, 'dead']), name: pick(names), entrypoint: pick(['cli', 'cli', 'cli', 'claude-desktop']), status: pick(['idle', 'busy', 'waiting', 'waiting']),
      waitingFor: pick(['permission prompt', 'input needed', '', undefined]), statusUpdatedAt: NOW - pick([0, 9_999, 10_000, 60_000]), startedAt: pick([0, NOW - 5, NOW - DAY]), cwd: pick(['/work/live', '', undefined]),
      bridgeSessionId: pick(['cse_1', undefined, 'bad']) }, pid));
    return [files, { ...maybe(0.2, () => ({ maxCount: 1 + int(3) })), ...maybe(0.3, () => ({ desktopSessionIds: [pick(cliIds)] })), ...maybe(0.1, () => ({ platform: 'darwin' })) }];
  }),
];
for (const row of cli) {
  const folder = place(row[0]), options = row[1] ?? (row[1] = {});
  const { threads } = await loadClaudeCliThreads({ projectsDir: path.join(folder, 'projects'), nowMs: NOW, platform: 'win32', ...options, desktopSessionIds: new Set(options.desktopSessionIds) });
  row.push(threads.map(threadView));
}

// The rows of one source. The folder is a new one for each case, so a text with its path has no place here.
const localId = (index) => `local_00000000-0000-4000-8000-00000000000${index}`;
const appSession = (index, fields = {}) => [`claude-code-sessions/${localId(index)}.json`, JSON.stringify({ sessionId: localId(index), cliSessionId: `cli-${index}`, title: `Desktop ${index}`, lastActivityAt: NOW - index, ...fields }), NOW - index];
const rowsOf = (rows, extra) => cacheFile(LIST, entry(LIST, listBody(rows, NOW, extra)));
const sources = [
  [[]], [[transcript('a', turn(-1000))]], [[['claude-code-sessions', 'a file', 0]]], [[['claude-code-sessions', 'a file', 0], transcript('a', turn(-1000))]], [[['Cache/Cache_Data', 'a file', 0]]],
  [[['Cache/Cache_Data', 'a file', 0], transcript('a', turn(-1000))]], [[['Cache/Cache_Data', 'a file', 0], appSession(1)]], [[rowsOf([session()])]], [[newWatch(WATCH)]], [[newWatch(WATCH), appSession(1)]],
  [[['claude-code-sessions/local_bad.json', '{', NOW]]], [[['claude-code-sessions/local_bad.json', '{', NOW], transcript('a', turn(-1000))]], [[['claude-code-sessions/local_bad.json', '{', NOW], appSession(1), rowsOf([session()])]],
  [[appSession(1), appSession(2, { priorCliSessionIds: ['old', 5] }), transcript('cli-1', turn(-1000)), transcript('old', turn(-1000)), transcript('new', turn(-1000))]], [[['claude-code-sessions/x', '', 0], transcript('a', turn(-1000))]],
  [[appSession(1, { bridgeSessionIds: ['session_1', 'cse_2'] }), appSession(2, { bridgeSessionIds: ['session_2'] }), appSession(3, { sessionId: 'local_legacy', bridgeSessionIds: ['cse_3'] }), live({ sessionId: 'x', bridgeSessionId: 'session_session_4' }),
    rowsOf([session('cse_1'), session('session_1'), session('cse_2'), session('session_2'), session('cse_3'), session('session_4'), session('cse_session_4'), session('session_1x'), session('cse_5', { environment_kind: 'anthropic_cloud' })])]],
  [[appSession(1, { bridgeSessionIds: ['session_1', 'cse_2'] }), rowsOf(['cse_1', 'session_1', 'cse_2', 'session_2'].map((id) => session(id, { environment_kind: 'anthropic_cloud' })))]],
  ...list(Math.min(count, 400), () => {
    const bridge = () => pick(['session_1', 'cse_1', 'session_2', 'cse_2', 'session_3', 'bad', 'session_session_1']);
    const files = [1, 2, 3].filter(() => random() < 0.6).map((index) => appSession(index, { bridgeSessionIds: list(int(4), bridge), ...maybe(0.1, () => ({ sessionId: 'local_legacy' })), ...maybe(0.3, () => ({ priorCliSessionIds: [pick(cliIds)] })) }));
    files.push(...cliIds.slice(0, 3).filter(() => random() < 0.4).map((id, index) => transcript(id, turn(-1000 - int(5000)), NOW - index)));
    if (random() < 0.4) files.push(live({ sessionId: pick(cliIds), bridgeSessionId: bridge() }));
    if (random() < 0.8) files.push(rowsOf(['cse_1', 'session_1', 'cse_2', 'session_2', 'cse_3', 'cse_4'].filter(() => random() < 0.7).map((id) => session(id, { environment_kind: pick(['bridge', 'bridge', 'anthropic_cloud', '']) }))));
    if (random() < 0.2) files.push(newWatch(WATCH, watch([session('cse_9')], NOW + 5)));
    return [files];
  }),
];
const sourceView = ({ threads, provider }) => [threads.map((thread) => [thread.source, thread.id]), provider.installed, provider.status, provider.message, provider.threadCount ?? null, provider.metadataReadErrors ?? null];
for (const row of sources) {
  const appDir = place(row[0]);
  fs.mkdirSync(appDir, { recursive: true });
  // The baseline takes the registry rules of its own system here, so a live record has the real start of this process.
  const own = row[0].some(([name]) => name.startsWith('sessions/'));
  if (own) {
    const { processStart } = await load('claude-registry.mjs');
    const file = path.join(appDir, 'sessions', `${process.pid}.json`);
    fs.writeFileSync(file, JSON.stringify({ ...JSON.parse(fs.readFileSync(file, 'utf8')), procStart: await processStart(process.pid) }));
  }
  const options = { appDir, projectsDir: path.join(appDir, 'projects'), nowMs: NOW, maxCount: 5000, strictMetadataRead: true };
  try {
    row.push(sourceView(await remote.loadSwitchboardClaudeThreads(options)));
  } catch (error) { row.push(error.code ?? 'error'); }
}

// The loads that a source keeps between its scans. Each step gives the result of one scan: `full` trusts no watcher, `same` has no change, `new` adds a
// desktop session, `break` puts a file in the place of the folder above the app folder with no reported change, `restore` puts the folder back, and
// `forget` is a change with no file name, after which a scan is a full one.
const kept = [
  ...list(8, (total) => [['full', ...list(total, () => 'new'), 'break', 'same', 'full', 'restore', 'same']]),
  [['full', 'new', 'new', 'new', 'forget', 'new', 'break', 'restore', 'new', 'break']], [['full', 'new', 'new', 'same', 'new', 'break', 'restore', 'new', 'break', 'restore', 'new', 'break', 'full']],
  ...list(count / 4, () => {
    let isAway = false, total = 0;
    return [['full', ...list(12, () => {
      const step = pick(isAway ? ['same', 'full', 'forget', 'restore', 'restore'] : ['new', 'new', 'new', 'new', 'same', 'full', 'forget', 'break', 'break']);
      if (step === 'break' || step === 'restore') isAway = !isAway;
      return step === 'new' && (total += 1) > 8 ? 'same' : step;
    })]];
  }),
];
// Another setting of a source drops its kept loads. The source keeps them while it is off, and loses them when it is away. `color` and `plain` give
// the source another color and the first one again.
const keptSettings = ['', 'color', 'plain', 'off', 'on', 'away', 'back', 'color plain', 'off on', 'away back', 'off color on', 'off away back'].map((between) => [['full', 'break', ...between.split(' ').filter(Boolean), 'same']]);
keptSettings.push([['full', 'color', 'break', 'same', 'plain']], [['off', 'break', 'on', 'restore', 'full', 'off', 'break', 'on', 'full', 'on']]);
for (const row of [...kept, ...keptSettings]) {
  const folder = place([transcript('a', turn(-1000)), ...[appSession(1)].map(([name, ...file]) => [`home/app/${name}`, ...file])]);
  const home = path.join(folder, 'home'), away = path.join(folder, 'away'), loaderCache = new Map();
  const sources = [{ id: 'claude-desktop-code', provider: 'claude-desktop-code', label: 'Claude', enabled: true, builtin: true, dataDir: path.join(home, 'app'), projectsDir: path.join(folder, 'projects') }];
  let total = 1;
  const scanAfter = async (step) => {
    const changed = [];
    if (step === 'new') {
      const [name, ...file] = appSession(total += 1);
      place([[`home/app/${name}`, ...file]], folder);
      changed.push(path.join(home, 'app', name));
    } else if (step === 'break') { fs.renameSync(home, away); fs.writeFileSync(home, ''); }
    else if (step === 'restore') { fs.rmSync(home); fs.renameSync(away, home); }
    for (const hint of step === 'forget' ? [{}] : changed.map((filePath) => ({ filePath, index: true }))) { invalidateClaudeData(hint); remote.invalidateClaudeRemoteData(hint); }
    // `unchanged` of src/dashboard-snapshot.mjs:318.
    const canReuse = reuseCheck({ changed, recursive: [folder] });
    const unchanged = (root, ignore = () => false) => canReuse(root) && !changed.some((file) => (file === root || file.startsWith(`${root}${path.sep}`)) && !ignore(file, true));
    let result = null;
    const loadClaude = async (options) => result = await remote.loadSwitchboardClaudeThreads(options);
    if (step === 'color' || step === 'plain') sources[0].color = step === 'color' ? '#102030' : undefined;
    if (step === 'off' || step === 'on') sources[0].enabled = step === 'on';
    const inputs = step === 'away' ? [] : sources;
    const { providers } = await loadSwitchboardDashboard({ nowMs: NOW, sources: inputs, loaderCache, loadClaude, sourceScans: { claude: step === 'full' || step === 'forget' ? null : { canReuse, unchanged } } });
    return result ? sourceView(result) : providers[0]?.status ?? step;
  };
  const results = [];
  for (const step of row[0]) results.push(await scanAfter(step));
  row.push(results);
}

const table = (name, rows) => `${JSON.stringify(name)}: [\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
await remote.shutdownClaudeRemoteParser();
process.stdout.write(`{\n${Object.entries({ bodies, sizes, caches, states, cli, sources, kept, keptSettings, positions }).map(([name, rows]) => table(name, rows)).join(',\n')}\n}\n`);
