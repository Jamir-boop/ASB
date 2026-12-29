// Makes phone-gateway.json: requests to the baseline phone gateway (src/phone-gateway.mjs) with the bytes of its replies, what its loopback server and its
// machine group got, and its files; the names of new phones; settings files and settings changes with their results; certificate files; and
// the addresses.
// Use, on Linux with openssl: ASB_BASELINE=<baseline folder> node make-phone-gateway.mjs > phone-gateway.json
// Another SEED and more COUNT give a longer check: `ASB_PHONE_GATEWAY=<file> cargo test -p asb-engine phone_gateway_oracle`.
// It uses only made-up data, temp folders, and random ports of 127.0.0.1. The port of a listener is 4630 in the values, and the one of the loopback server 4629.
import { execFile, execFileSync } from 'node:child_process';
import { createHash, createPrivateKey, X509Certificate } from 'node:crypto';
import { promises as fs, readFileSync } from 'node:fs';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import tls from 'node:tls';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';
import { gunzipSync, gzipSync } from 'node:zlib';

const { addressKind, createPhoneGateway, isAllowedRemote, listPhoneAddresses } =
  await import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, 'src/phone-gateway.mjs')));
const COUNT = Number(process.env.COUNT ?? 1);

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261224);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const many = (make, times) => Array.from({ length: times * COUNT }, make);
const chance = (part) => random() < part;

const { certificates } = JSON.parse(readFileSync(new URL('http.json', import.meta.url), 'utf8'));
const pem = (label, data) => `-----BEGIN ${label}-----\n${data.toString('base64').replace(/.{64}(?=.)/g, '$&\n')}\n-----END ${label}-----\n`;
const pair = (name) => ({ key: pem('PRIVATE KEY', Buffer.from(certificates[name].key, 'base64')), cert: pem('CERTIFICATE', Buffer.from(certificates[name].cert, 'base64')) });
const sha256 = (data) => createHash('sha256').update(data).digest('hex');
const pin = (name) => sha256(Buffer.from(certificates[name].cert, 'base64'));
const GATEWAY = pair('gateway');
const root = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-phone-gateway-'));
let folders = 0;

// ---- A gateway with its files. ----
async function store({ phone = null, devices = null, message = null, tlsFiles = { 'key.pem': GATEWAY.key, 'cert.pem': GATEWAY.cert } }) {
  const home = path.join(root, String(folders += 1));
  const config = path.join(home, 'asb');
  await fs.mkdir(path.join(config, 'phone-tls'), { recursive: true, mode: 0o700 });
  for (const [name, text] of [['phone.json', phone], ['phone-devices.json', devices], ['phone-message.json', message]]) {
    if (text !== null) await fs.writeFile(path.join(config, name), text);
  }
  for (const [name, data] of Object.entries(tlsFiles)) await fs.writeFile(path.join(config, 'phone-tls', name), data);
  return { config, options: { settingsPath: path.join(config, 'phone.json'), tlsDir: path.join(config, 'phone-tls'), env: { HOME: home }, asbVersion: '1.8.1',
    hostName: 'Test PC & lab', openssl: '/nonexistent/openssl' } };
}
async function filesOf(config) {
  const names = (await fs.readdir(config)).sort().filter((name) => !['phone-tls', 'phone-files'].includes(name));
  return Promise.all(names.map(async (name) => [name, ((await fs.stat(path.join(config, name))).mode & 0o777).toString(8), await fs.readFile(path.join(config, name), 'utf8')]));
}
const listen = (server, port = 0) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(port, '127.0.0.1', () => resolve(server.address().port));
});
async function freePort() {
  const server = net.createServer();
  const port = await listen(server);
  await new Promise((resolve) => server.close(resolve));
  return port;
}

// ---- Requests. ----
const bytes = (value) => typeof value === 'string' ? Buffer.from(value) : Buffer.concat([Buffer.from(value[0]), Buffer.alloc(value[1], 'x'), Buffer.from(value[2])]);
const headOf = (data) => {
  const end = data.indexOf('\r\n\r\n');
  if (end < 0) return null;
  const [first, ...lines] = data.subarray(0, end).toString('latin1').split('\r\n');
  return { first, end: end + 4, headers: lines.map((line) => [line.slice(0, line.indexOf(':')).toLowerCase(), line.slice(line.indexOf(':') + 1).trim()]) };
};
const header = (headers, name) => headers.find(([key]) => key === name)?.[1];
// The reply at the start of these bytes, or null when it is not complete.
function replyOf(data, isHead) {
  const head = headOf(data);
  if (!head) return null;
  const status = Number(head.first.split(' ')[1]);
  let at = head.end;
  let body = Buffer.alloc(0);
  if (!isHead && status !== 304 && status !== 204) {
    if (header(head.headers, 'transfer-encoding') === 'chunked') {
      const parts = [];
      for (;;) {
        const line = data.indexOf('\r\n', at);
        if (line < 0) return null;
        const size = parseInt(data.subarray(at, line).toString(), 16);
        if (data.length < line + size + 4) return null;
        parts.push(data.subarray(line + 2, line + 2 + size));
        at = line + size + 4;
        if (!size) break;
      }
      body = Buffer.concat(parts);
    } else {
      const size = Number(header(head.headers, 'content-length') ?? 0);
      if (data.length < at + size) return null;
      body = data.subarray(at, at + size);
    }
  }
  return { status, headers: head.headers.filter(([name]) => name !== 'date'), body };
}
// A long text is its length and its hash.
const short = (data) => data.length > 2000 ? [data.length, sha256(data)] : data.toString();

// Each request has its own connection. A second request on it shows if it stays open.
function exchange(port, item) {
  return new Promise((resolve) => {
    const own = item.certificate ? pair(item.certificate) : {};
    const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false, servername: 'asb', ...own });
    const isHead = item.head.startsWith('HEAD ');
    let data = Buffer.alloc(0);
    let result = null;
    const done = (isOpen) => { socket.destroy(); clearTimeout(timer); resolve(result && { ...result, open: isOpen }); };
    const timer = setTimeout(() => { throw new Error(`no reply: ${item.head}`); }, 20_000);
    socket.on('secureConnect', () => { socket.write(item.head); if (item.body !== undefined) socket.write(bytes(item.body)); });
    socket.on('data', (chunk) => {
      data = Buffer.concat([data, chunk]);
      if (result) { if (headOf(data)) done(true); return; }
      result = replyOf(data, isHead);
      if (!result) return;
      data = Buffer.alloc(0);
      if (header(result.headers, 'connection') !== 'close') socket.write('GET /second HTTP/1.1\r\nHost: a\r\n\r\n');
    });
    socket.on('error', () => {});
    socket.on('close', () => done(false));
  });
}

// A loopback server that writes the bytes of the case. It ends the connection after them when the case says so.
function loopback(state) {
  return net.createServer((socket) => {
    let data = Buffer.alloc(0);
    socket.on('error', () => {});
    socket.on('data', (chunk) => {
      data = Buffer.concat([data, chunk]);
      const head = headOf(data);
      if (!head) return;
      const size = Number(header(head.headers, 'content-length') ?? 0);
      if (data.length < head.end + size) return;
      state.got.push({ first: head.first, headers: head.headers.filter(([name]) => name !== 'connection'), body: short(data.subarray(head.end, head.end + size)) });
      data = Buffer.alloc(0);
      const { text, encoding = 'utf8', ends = false } = state.item.reply ?? DEFAULT_REPLY;
      const reply = encoding === 'base64' ? Buffer.from(text, 'base64') : bytes(text);
      if (ends) socket.end(reply); else socket.write(reply);
    });
  });
}
const DEFAULT_REPLY = { text: 'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: "e"\r\nSet-Cookie: a=1\r\nContent-Length: 11\r\n\r\n{"ok":true}' };

const GROUP_TOKEN = 'g'.repeat(43);
// A group that writes down its calls. The reply of the case goes to each function.
function group(state, optional) {
  const call = (name, reply) => async (...args) => {
    state.calls.push([name, ...args.map((arg) => arg instanceof URLSearchParams ? [...arg] : arg === undefined ? null : arg)]);
    const { status = 200, body = { ok: true }, etag = '', fails } = state.item.answer ?? {};
    if (fails !== undefined && name !== 'seen') throw Object.assign(new Error('Private text.'), fails ? { statusCode: fails } : {});
    return reply({ status, body, etag });
  };
  const own = (names, reply) => Object.fromEntries(names.map((name) => [name, call(name, reply)]));
  const exact = { resolveExact: 1, deliverExact: 1, board: 1, boardPull: 1 };
  const more = ['bridge', 'activity', 'chat', 'message', 'answer', 'package', 'update', ...Object.keys(exact)];
  return {
    memberFingerprint: (caller) => caller === pin('member'), removedFingerprint: (caller) => caller === pin('good'),
    phones: () => [{ deviceId: 'abcdefabcdef', name: 'Shared', tokenHash: sha256(GROUP_TOKEN) }],
    engines: () => [{ machineId: pin('gateway').slice(0, 16), name: 'debian', port: 4999, fingerprint: pin('gateway'), addresses: [{ kind: 'lan', address: '192.168.1.10' }] },
      { machineId: 'b'.repeat(16), name: 'homeLP', port: 4631, fingerprint: 'b'.repeat(64), addresses: [] }],
    ...own(['hello', 'group'], ({ body }) => body), ...own(['peers', 'join', 'leave', 'deliver', ...(optional ? more : [])], ({ status, body }) => ({ status, body })),
    seen: call('seen', () => {}), sessions: call('sessions', ({ status, body, etag }) => ({ status, etag, body: JSON.stringify(body) })),
  };
}

const START = 1_800_000_000_000;
const withPort = (text, from, to) => text?.replaceAll(`"port":${from}`, `"port":${to}`).replaceAll(`"port": ${from}`, `"port": ${to}`) ?? null;
async function world({ phone, devices = null, message = null, peer = '', bodyMs = 15_000, cases }) {
  const state = { item: {}, got: [], calls: [] };
  const local = loopback(state);
  const localPort = await listen(local);
  const port = await freePort();
  const { config, options } = await store({ phone: withPort(phone, 4630, port), devices, message });
  let now = START;
  const gateway = createPhoneGateway({ ...options, localPort, now: () => now, jsonBodyMs: bodyMs, peer: peer ? group(state, peer === 'whole') : null,
    listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }] });
  const plain = (text) => text.replaceAll(`127.0.0.1:${localPort}`, '127.0.0.1:4629').replaceAll(`"port":${port}`, '"port":4630').replaceAll(`"port": ${port}`, '"port": 4630');
  const started = await gateway.start();
  if (!started.running && !peer) throw new Error(started.error);
  const results = [];
  for (const item of cases) {
    Object.assign(state, { item, got: [], calls: [] });
    // No case is in the minute of another one, unless it says so.
    now += item.after ?? 61_000;
    const reply = await exchange(port, item);
    if (reply) {
      const isGzip = header(reply.headers, 'content-encoding') === 'gzip';
      // Another gzip library gives other bytes.
      reply.body = short(Buffer.from(plain((isGzip ? gunzipSync(reply.body) : reply.body).toString())));
    }
    results.push({ ...item, wanted: { reply, got: JSON.parse(plain(JSON.stringify(state.got))), calls: JSON.stringify(state.calls) } });
  }
  const status = plain(JSON.stringify(await gateway.status()));
  await gateway.stop();
  local.close();
  const files = (await filesOf(config)).map((file) => file.map(plain));
  return { phone, devices, message, peer, bodyMs, cases: results, status, files };
}

const TOKENS = ['a', 'b', 'c', 'd'].map((letter) => letter.repeat(43));
const NAMES = ['Zoë 📱 (1)', 'No rights', 'Claude connector (work)', "Only' messages*"];
const DEVICES = TOKENS.map((token, index) => ({ id: String(index + 1).repeat(12), name: NAMES[index], tokenSha256: sha256(token), createdAtMs: 1, lastSeenAtMs: 0 }));
const phoneFile = (extra = {}) => JSON.stringify({ schema: 2, enabled: true, bindAddresses: ['127.0.0.1'], port: 4630, devices: DEVICES, ...extra });
const none = { answer: false, approve: false, message: false };
const RIGHTS = JSON.stringify({ schema: 1, devices: { [DEVICES[1].id]: none, [DEVICES[2].id]: none, [DEVICES[3].id]: { ...none, message: true } } });
const ON = { phone: phoneFile({ sendText: true, answer: true, approve: true }), devices: RIGHTS, message: '{"schema":1,"message":true}' };

const head = (method, target, { token = TOKENS[0], headers = [], length } = {}) => [`${method} ${target} HTTP/1.1`, 'Host: a',
  ...(token ? [`Authorization: Bearer ${token}`] : []), ...headers, ...(length === undefined ? [] : [`Content-Length: ${length}`]), '', ''].join('\r\n');
const request = (method, target, body, { more = {}, ...rest } = {}) => ({ head: head(method, target, { ...rest, length: rest.length ?? (body === undefined ? undefined : bytes(body).length) }),
  ...(body === undefined ? {} : { body }), ...more });

const ID = 'a'.repeat(32);
const ANSWER = JSON.stringify({ requestId: ID, answers: [{ selected: ['A'] }] });
const DECISION = JSON.stringify({ requestId: ID, decision: 'allow' });
const ACTIONS = ['open', 'mark-read', 'mark-unread', 'pin', 'unpin', 'move-pin', 'discard-result', 'keep-result', 'drawer-in', 'drawer-out', 'mute', 'unmute', 'message'];
const PATHS = ['hello', 'pair', 'dashboard', 'connector/inbox', 'settings/unread', 'files', 'activity/messages', 'activity/usage', 'activity/thread?all=1', 'activity/thread', 'threads/x/chat',
  'threads/m%3Aa%3Ab/chat', 'threads/m:a:b/chat', 'threads/x/chat/', 'threads//open', 'threads/x/y/open', 'threads/x/none', 'threads/x', 'hello/', 'Hello', '', 'activity', 'activity/none', 'files/x',
  ...ACTIONS.map((action) => `threads/x/${action}`)].map((name) => `/phone/v1/${name}`);
const OTHER_PATHS = ['/', '/phone/v1', '/phone/v2/hello', '/api/dashboard', '/api/threads/x/open', '/api/phone/settings', '/peer/v1/hello', '/peer/v2/board', '//phone/v1/hello', '/x/../phone/v1/hello',
  '/phone/v1/./hello', '/phone/v1/%68ello', '/phone/v1/threads/%2e%2e/open', '/phone/v1/threads/../hello', '/phone/v1/threads/a%2Fb/open', '/phone/v1/threads/a%/open', '/phone/v1/threads/;,=@/open',
  '/phone/v1/threads/a\\b/open', '/phone/v1/hello?a=1#b', '/phone/v1/hello#x', 'http://b/phone/v1/hello', 'https://b:99/phone/v1/hello', 'http://[', 'http://b:99999/', '*',
  `/phone/v1/threads/${'x'.repeat(512)}/open`, `/phone/v1/threads/${'x'.repeat(513)}/open`, `/phone/v1/threads/${'%41'.repeat(170)}/mute`];

function routeCases() {
  const cases = [];
  for (const target of [...PATHS, ...OTHER_PATHS]) {
    cases.push(request('GET', target), request('POST', target, '{}'));
  }
  for (const target of PATHS.slice(0, 11)) cases.push(request(pick(['HEAD', 'PUT', 'OPTIONS', 'DELETE', 'PATCH']), target), request('HEAD', target));
  cases.push(request('POST', '/phone/v1/threads/x/answer', ANSWER), request('POST', '/phone/v1/threads/x/answer', DECISION), request('POST', '/phone/v1/files', 'file', { headers: ['X-ASB-File-Name: a.txt'] }));
  return cases;
}

const [A] = TOKENS;
const authorizations = [[], [`Authorization: bearer ${A}`], [`Authorization: Bearer  ${A}`], [`Authorization:   Bearer ${A}  `], [`Authorization: Bearer ${A}x`], [`Authorization: Bearer ${A.slice(1)}`],
  [`Authorization: Bearer ${'z'.repeat(43)}`], [`Authorization: Bearer ${A.slice(1)}+`], [`Authorization: Basic ${A}`], ['Authorization:'], ['Authorization: Bearer'],
  [`Authorization: Bearer ${A}`, `Authorization: Bearer ${'z'.repeat(43)}`], [`Authorization: Bearer ${'z'.repeat(43)}`, `Authorization: Bearer ${A}`], [`AUTHORIZATION: Bearer ${A}`],
  [`Authorization: Bearer ${GROUP_TOKEN}`]];
const tokenCases = () => [
  ...authorizations.flatMap((headers) => [request('GET', '/phone/v1/hello', undefined, { token: '', headers }), request('GET', '/phone/v1/dashboard', undefined, { token: '', headers })]),
  ...TOKENS.flatMap((token) => [request('GET', '/phone/v1/hello', undefined, { token }), request('GET', '/phone/v1/connector/inbox', undefined, { token }),
    request('POST', '/phone/v1/threads/x/answer', ANSWER, { token }), request('POST', '/phone/v1/threads/x/answer', DECISION, { token }), request('POST', '/phone/v1/threads/x/message', '{}', { token }),
    request('POST', '/phone/v1/files', 'data', { token, headers: ['X-ASB-File-Name: a.txt'] })])];

// Queries from good and bad parts, in random order.
const QUERIES = {
  'threads/x%3Ay/chat': ['limit=1', 'limit=30', 'limit=31', 'limit=07', 'limit=', 'limit=1e1', 'tools=1', 'tools=0', 'tools', 'before=abc', 'before=a%2Bb%2F%3D', 'before=%0A', 'before=', 'before=a b', 'before=a+b',
    'before=caf%C3%A9', `before=${'y'.repeat(128)}`, `before=${'y'.repeat(129)}`, 'extra=1', '%74ools=1', '', '=', 'before=%'],
  'activity/thread': ['period=7d', 'period=24h', 'period=30d', 'period=90d', 'period=91d', 'a=x', 'b=y', 'b=caf%C3%A9+%26', 'seat=x', 'seat=', 'seat=%7F', 'seat=%C2%80', 'seat=%F0%9F%93%B1', `seat=${'x'.repeat(512)}`,
    `seat=${'x'.repeat(513)}`, 'status=held', 'status=written', 'status=not-sent', 'status=bogus', 'all=1', 'all=0', 'from=0', 'from=01', 'from=1234567890123456', 'from=12345678901234567', 'to=2', 'to=-1',
    'limit=200', 'limit=201', 'limit=1', 'extra=1', 'toString=1', 'constructor=1', '__proto__=1', 'hasOwnProperty=1', 'a%2Cb=1', 'a%2Cb=1', ''],
  'activity/messages': ['period=24h', 'period=7d', 'period=30d', 'period=90d', 'period=91d', 'period=all', 'period=', 'period', 'text=1', 'period=%37d', 'x=1'],
  'activity/usage': ['period=24h', 'period=7d', 'period=30d', 'period=90d', 'period=91d', 'period=all', 'period=', 'x=1', 'period=toString'],
  dashboard: ['force=1', 'force=true', 'archived=1', 'archived=0', 'text=1', 'force=1&force=2', 'force=0&force=1', 'x=1', 'FORCE=1'],
};
const queryCases = () => many(() => {
  const name = pick(['threads/x%3Ay/chat', 'activity/thread', 'activity/thread', 'activity/messages', 'activity/usage', 'dashboard']);
  const parts = Array.from({ length: pick([1, 1, 2, 2, 3, 4]) }, () => pick(QUERIES[name]));
  return request('GET', `/phone/v1/${name}?${parts.join('&')}`);
}, 160);

// Random changes of a value: a key or an item goes, comes, or gets another value.
const ODD = [null, true, false, 0, 1, -1, 1.5, 1e21, '', 'x', '1', '📱', '\ud83d', '\u0000', '\u007f', '\u0085', [], {}, [null], { a: 1 }];
function change(value) {
  if (value === null || typeof value !== 'object' || chance(0.15)) return pick(ODD);
  const copy = Array.isArray(value) ? [...value] : { ...value };
  const keys = Object.keys(copy);
  const key = pick(keys.length ? keys : ['extra']);
  const how = random();
  if (how < 0.15) { if (Array.isArray(copy)) copy.splice(Number(key), 1); else delete copy[key]; }
  else if (how < 0.3) { if (Array.isArray(copy)) copy.push(chance(0.5) ? structuredClone(copy[0] ?? 'x') : pick(ODD)); else copy[pick(['extra', '', '1', 'other', 'note', 'a,b', '__proto__x'])] = pick(ODD); }
  else copy[key] = change(copy[key]);
  return copy;
}
const changed = (value) => { let own = value; for (let times = pick([0, 1, 1, 1, 2, 3]); times > 0; times -= 1) own = change(own); return JSON.stringify(own); };
const NO_JSON = ['', ' ', '{', 'null', '1', '"x"', '[]', '{}', '{}x', ' {} ', '{"a":1,"a":2}', '\ufeff{}', '{"":1}', 'NaN'];
const ANSWERS = [{ requestId: ID, answers: [{ selected: ['A', 'B'] }, { selected: [], other: 'text' }] }, { requestId: ID, decision: 'allow' }, { requestId: ID, decision: 'allow_always' },
  { requestId: ID, decision: 'deny' }, { requestId: ID, decision: 'deny', note: 'line\n\ttab' }, { requestId: ID, decision: 'allow', note: 'x' }, { requestId: ID, decision: 'deny', note: '📱'.repeat(250) },
  { requestId: ID, decision: 'deny', note: `${'📱'.repeat(250)}x` }, { requestId: ID, answers: [{ selected: ['📱'.repeat(100)] }] }, { requestId: ID, answers: [{ selected: ['📱'.repeat(101)] }] },
  { requestId: ID, answers: Array(4).fill({ selected: Array(8).fill('x') }) }, { requestId: ID, answers: Array(5).fill({ selected: ['x'] }) }, { requestId: ID, answers: [{ selected: Array(9).fill('x') }] }];
const bodyCases = () => [
  ...['answer', 'mute', 'unmute', 'drawer-in', 'open', 'pin', 'message'].flatMap((action) => NO_JSON.map((body) => request('POST', `/phone/v1/threads/x/${action}`, body))),
  ...many(() => request('POST', '/phone/v1/threads/x/answer', changed(pick(ANSWERS))), 130),
  ...many(() => { const [action, value] = pick([['mute', { durationMs: pick([1800000, 3600000, 28800000, 86400000, 60000]) }], ['drawer-in', { durationMs: pick([3600000, 28800000, 86400000, 1800000]) }],
    ['unmute', {}], ['open', { via: 'resume' }]]); return request('POST', `/phone/v1/threads/x/${action}`, changed(value)); }, 60),
  ...['{"durationMs":3.6e6}', '{"durationMs":3600000.0}', '{"durationMs":3600000.0000000001}', '{"durationMs":60000,"durationMs":3600000}'].map((body) => request('POST', '/phone/v1/threads/x/mute', body)),
  // The largest body and one byte more, with a length and in chunks.
  request('POST', '/phone/v1/threads/x/pin', ['', 65_536, '']), request('POST', '/phone/v1/threads/x/pin', ['', 65_537, '']), request('POST', '/phone/v1/pair', ['', 65_537, '']),
  { head: head('POST', '/phone/v1/threads/x/pin', { headers: ['Transfer-Encoding: chunked'] }), body: '3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n' },
  { head: head('POST', '/phone/v1/threads/x/pin', { headers: ['Transfer-Encoding: chunked'] }), body: ['10001\r\n', 65_537, '\r\n0\r\n\r\n'] },
  request('POST', '/phone/v1/threads/x/pin'), request('GET', '/phone/v1/hello', 'a body'),
  // Pairing without a code.
  ...['{"code":"x","deviceName":"y"}', '{"code":"","deviceName":""}', '{"code":1,"deviceName":"y"}', '{"code":"x"}', '{"code":"x","deviceName":"y","z":1}', '[]', ''].map((body) => request('POST', '/phone/v1/pair', body, { token: '' }))];

// What the HTTP server refuses before the handler, and headers that are there two times.
const headerCases = () => [
  ...['\\phone\\v1\\hello', '/phone\\v1\\hello', '/phone/v1/é', '/phone/v1/hello?a=é', '/phone/v1/a\tb', '/phone/v1/hello?\x01', '//host/phone/v1/hello', '/phone/v1/x/%2e%2e/hello', '/phone/v1/x/../hello?a=1',
    '/phone/v1/activity/thread?a%2Cb=1', '/phone/v1/activity/thread?a%2Cb=1&period=7d'].map((target) => request('GET', target)),
  request('CONNECT', 'a:443'), request('GET', '/phone/v1/hello', undefined, { headers: ['Connection: Upgrade', 'Upgrade: websocket'] }), request('POST', '/phone/v1/threads/x/mute', '{}', { headers: ['Content-Type: text/plain', 'Origin: https://b', 'Sec-Fetch-Site: cross-site', 'Cookie: a=1'] }),
  request('GET', '/phone/v1/dashboard', undefined, { headers: ['Accept-Encoding: gzip', 'Accept-Encoding: gzip;q=0', 'If-None-Match: "a"', 'If-None-Match: "b"'] }), request('GET', '/phone/v1/dashboard', undefined, { headers: ['Accept-Encoding: gzip;q=0', 'Accept-Encoding: gzip'] }),
  request('POST', '/phone/v1/files', 'data', { headers: ['X-ASB-File-Name: a.txt', 'X-ASB-File-Name: b.txt'] }), request('POST', '/phone/v1/files', 'data', { headers: ['X-ASB-File-Name: é.png'] }), request('POST', '/phone/v1/files', ['', 10_485_761, ''], { headers: ['X-ASB-File-Name: %'] }),
  request('POST', '/phone/v1/pair', '{"code":"x","deviceName":"y"}'), { head: 'GET /phone/v1/hello HTTP/1.0\r\n\r\n' }, { head: 'GET /phone/v1/hello HTTP/1.1\r\n\r\n' }, { head: 'no request\r\n\r\n' }];

// ---- Replies of the loopback server. ----
const gzipped = (text) => ({ encoding: 'base64', text: Buffer.concat([Buffer.from(`HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: ${gzipSync(text).length}\r\n\r\n`), gzipSync(text)]).toString('base64') });
const REPLIES = [
  ...['200 OK', '201 Created', '204 No Content', '304 Not Modified', '400 Bad Request', '409 Conflict', '500 Internal Server Error', '503 Service Unavailable'].map((first) => {
    const body = /^(204|304)/.test(first) ? '' : '{"error":"é"}';
    return { text: `HTTP/1.1 ${first}\r\nContent-Type: application/json; charset=utf-8\r\nETag: W/"a"\r\n${body ? 'Content-Length: 14\r\n' : ''}\r\n${body}` };
  }),
  { text: 'HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n' },
  { text: 'HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n' }, { text: 'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag:\r\nContent-Type:\r\n\r\n' },
  { text: 'HTTP/1.1 200 OK\r\nETag: "a"\r\nETag: "b"\r\nContent-Type: a/b\r\nContent-Type: c/d\r\nContent-Length: 1\r\n\r\nx' },
  { text: 'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{"until":"the end"}', ends: true },
  { text: 'HTTP/1.1 200 OK\r\nLocation: http://b/\r\nX-Other: 1\r\nCache-Control: public\r\nContent-Length: 1\r\n\r\nx' },
  { text: 'HTTP/1.1 302 Found\r\nLocation: http://b/\r\nContent-Length: 1\r\n\r\nx' },
  // A server that breaks before its reply or in its head.
  { text: '', ends: true }, { text: 'no HTTP\r\n\r\n', ends: true }, { text: 'HTTP/1.1 200 OK\r\nContent-Le', ends: true },
  { text: ['HTTP/1.1 200 OK\r\nETag: "l"\r\nContent-Length: 2097152\r\n\r\n', 2_097_152, ''] }, { text: ['HTTP/1.1 200 OK\r\nETag: "l"\r\nContent-Length: 2097153\r\n\r\n', 2_097_153, ''] },
  gzipped('{"packed":true}'),
];
const replyCases = () => REPLIES.flatMap((reply) => [
  ...[[], ['Accept-Encoding: gzip'], ['Accept-Encoding: br, *;q=0.5', 'If-None-Match: "a"']].map((headers) => request('GET', '/phone/v1/dashboard', undefined, { headers, more: { reply } })),
  request('GET', '/phone/v1/threads/x/chat', undefined, { headers: ['Accept-Encoding: gzip', 'If-None-Match: W/"a", "b"'], more: { reply } }), request('POST', '/phone/v1/threads/x/pin', '{}', { headers: ['If-None-Match:'], more: { reply } }),
  request('GET', '/phone/v1/connector/inbox', undefined, { headers: ['If-None-Match: "a"', 'If-None-Match: "b"', 'Accept-Encoding: gzip'], more: { reply } })]);

const fileCases = () => ['a.txt', 'caf%C3%A9.png', '%', '%00', '', undefined, 'a'.repeat(1024), 'a'.repeat(1025), '..%2F..%2Fx', '   ', 'a b.txt', '%F0%9F%93%B1'].flatMap((name) => {
  const headers = name === undefined ? [] : [`X-ASB-File-Name: ${name}`];
  return [request('POST', '/phone/v1/files', 'data', { headers }), request('POST', '/phone/v1/files', '', { headers })];
}).concat(request('POST', '/phone/v1/files', undefined, { headers: ['X-ASB-File-Name: a'] }), request('POST', '/phone/v1/files', undefined, { headers: ['X-ASB-File-Name: a'], length: 10_485_761 }),
  { head: head('POST', '/phone/v1/files', { headers: ['X-ASB-File-Name: a', 'Transfer-Encoding: chunked', 'Content-Type: a/b'] }), body: '3\r\nabc\r\n0\r\n\r\n' });

// ---- The machine group. ----
const JOIN = { code: 'x', name: 'laptop', addresses: [], port: 4999 };
const PEER_ROUTES = { 'v1/join': JOIN, 'v1/hello': 0, 'v1/group': 0, 'v1/sessions': 0, 'v1/leave': {}, 'v1/peers': 0, 'v1/deliver': { text: 'x' }, 'v1/bridge': 0, 'v1/activity': 0, 'v1/chat?threadId=x': 0,
  'v1/message': { text: 'x' }, 'v1/answer': { threadId: 'x', answer: JSON.parse(ANSWER) }, 'v1/package': 0, 'v1/update': {}, 'v2/resolve-session': { api: 2 }, 'v2/deliver': { api: 2 }, 'v2/board': { api: 1 },
  'v2/board?since=5': 0, 'v1/files': 0, 'v1/none': 0, 'v2/none': 0, 'v2/hello': 0, 'v1/join/': 0, '': 0 };
const PEER_ANSWERS = [{}, { status: 401, body: { error: 'A text of the group.', private: 1 } }, { status: 409, body: { error: 'é', suggestion: null } }, { status: 200, body: [1, 'x', null] }, { fails: 0 }, { fails: 400 }, { fails: 413 },
  { status: 304, etag: '"a"' }, { status: 200, etag: '"b"', body: { text: 'z'.repeat(300) } }, { status: 503, etag: '"c"', body: { error: 'x' } }];
const peerRequest = (method, target, body, certificate, more = {}, headers = []) => request(method, `/peer/${target}`, body, { token: '', headers, more: { ...(certificate ? { certificate } : {}), ...more } });
function peerCases() {
  const cases = [];
  for (const [target, value] of Object.entries(PEER_ROUTES)) {
    const body = value ? JSON.stringify(value) : undefined;
    for (const certificate of ['', 'member', 'good', 'gateway']) cases.push(peerRequest(value ? 'POST' : 'GET', target, body, certificate));
    cases.push(peerRequest(value ? 'GET' : 'POST', target, value ? undefined : '{}', 'member'), peerRequest('PUT', target, undefined, 'member'));
    for (const answer of PEER_ANSWERS) cases.push(peerRequest(value ? 'POST' : 'GET', target, body, 'member', { answer }, chance(0.5) ? ['Accept-Encoding: gzip', 'If-None-Match: "a"'] : []));
  }
  for (const target of ['v1/join', 'v1/leave', 'v1/deliver', 'v1/message', 'v1/answer', 'v1/update', 'v2/resolve-session', 'v2/deliver', 'v2/board']) {
    for (const body of ['', '{', 'null', '[]', '{}', '{"":1}', '1']) cases.push(peerRequest('POST', target, body, 'member'));
  }
  cases.push(...many(() => peerRequest('POST', 'v1/join', changed(JOIN), 'member'), 30), ...many(() => peerRequest('POST', 'v1/answer', changed({ threadId: 'x', answer: pick(ANSWERS) }), 'member'), 40));
  const chat = [...QUERIES['threads/x%3Ay/chat'], 'threadId=x', 'threadId=x', 'threadId=', 'threadId=a%3Ab', 'board=1', 'board=0'];
  cases.push(...many(() => peerRequest('GET', `v1/chat?threadId=x&${Array.from({ length: pick([1, 1, 2, 3]) }, () => pick(chat)).join('&')}`, undefined, 'member'), 60));
  for (const query of ['', '?', '?since=', '?since=0', '?since=00', '?since=9007199254740991', '?since=9007199254740992', '?since=9999999999999999', '?since=1&since=2', '?since=1&x=1', '?since=1&', '?%73ince=1', '?since=%31', '?since=1%0A']) {
    cases.push(peerRequest('GET', `v2/board${query}`, undefined, 'member'));
  }
  for (const query of ['?period=7d', '?period=91d', '?period=90d', '?period=all', '?period=', '?period=x&period=7d', '?x=1']) cases.push(peerRequest('GET', `v1/activity${query}`, undefined, 'member'));
  for (const query of ['?a=1&a=2', '?a=%E0%A4%A&p=1', '?a+b=c+d', '?=x', '?a']) cases.push(peerRequest('GET', `v1/hello${query}`, undefined, 'member'));
  for (const [target, size] of [['v1/deliver', 2_097_152], ['v2/deliver', 2_097_153], ['v1/message', 65_536], ['v1/message', 65_537], ['v2/resolve-session', 65_537]]) cases.push(peerRequest('POST', target, ['', size, ''], 'member'));
  for (const id of [undefined, '', 'a b', 'a_b', 'a'.repeat(65)]) cases.push(peerRequest('POST', 'v1/files', 'x', 'member', {}, ['X-ASB-File-Name: a', ...(id === undefined ? [] : [`X-ASB-Phone-Device-Id: ${id}`])]));
  cases.push(peerRequest('POST', 'v1/files', 'x', 'member', {}, ['X-ASB-Phone-Device-Id: a']), peerRequest('POST', 'v1/files', '', 'member', {}, ['X-ASB-Phone-Device-Id: a', 'X-ASB-File-Name: a']));
  return cases;
}

// 20 failures in a minute, then the end of the block; and the 20 older pages of the chat.
const limitCases = () => {
  const bad = () => request('GET', '/phone/v1/hello', undefined, { token: '', more: { after: 1000 } });
  const good = (after, target = '/phone/v1/hello') => request('GET', target, undefined, { more: { after } });
  const older = (after) => good(after, '/phone/v1/threads/x/chat?before=a');
  return [...Array.from({ length: 19 }, bad), good(1), request('POST', '/phone/v1/pair', '{"code":"x","deviceName":"y"}', { more: { after: 1 } }), good(1), good(59_998), good(1), bad(), good(41_000), bad(), good(1),
    ...Array.from({ length: 20 }, () => older(100)), older(100), good(1, '/phone/v1/threads/x/chat'), older(57_999), older(1), older(1), older(99), older(1), good(600_000), good(1)];
};

const slow = (target, headers = []) => ({ head: head('POST', target, { headers, length: 100 }), body: '{' });
const worlds = [
  await world({ ...ON, cases: [...routeCases(), ...tokenCases(), ...queryCases(), ...bodyCases(), ...replyCases(), ...fileCases(), ...headerCases()] }),
  await world({ phone: phoneFile(), cases: [...routeCases(), ...tokenCases(), ...queryCases().slice(0, 30)] }),
  await world({ phone: phoneFile({ sendText: true, answer: true }), message: '{"schema":1,"message":false}', cases: [...routeCases().slice(0, 74), ...tokenCases().slice(30)] }),
  await world({ phone: phoneFile({ answer: true, approve: true }), message: ON.message, devices: '{"schema":2}', cases: tokenCases().slice(30) }),
  await world({ ...ON, peer: 'whole', cases: [...peerCases(), ...tokenCases()] }),
  await world({ ...ON, phone: phoneFile({ enabled: false, sendText: true }), peer: 'small', cases: [...routeCases().slice(0, 30), ...Object.entries(PEER_ROUTES).map(([target, value]) => peerRequest(value ? 'POST' : 'GET', target, value ? JSON.stringify(value) : undefined, 'member')),
    ...tokenCases().slice(26, 34)] }),
  await world({ ...ON, cases: limitCases() }),
  await world({ ...ON, peer: 'whole', bodyMs: 150, cases: [slow('/phone/v1/pair'), slow('/phone/v1/threads/x/mute'), { ...slow('/peer/v1/deliver'), certificate: 'member' }] }),
];

// ---- Settings files, and changes of the settings. ----
const LISTED = ['192.0.2.1', '192.0.2.2', '192.0.2.3'].map((address, index) => ({ address, interface: `eth${index}`, kind: 'lan' }));
const device = (index, extra = {}) => ({ id: String(index).repeat(12), name: pick(['Phone', 'Zoë 📱', 'x'.repeat(64), '📱'.repeat(64), 'x'.repeat(65), 'Claude connector', ' a ']), tokenSha256: sha256(String(index)), createdAtMs: 5, lastSeenAtMs: int(100), ...extra });
const goodFile = () => ({ schema: 2, enabled: chance(0.4), bindAddresses: pick([[], ['192.0.2.1'], ['192.0.2.2', '192.0.2.9'], ['x', '']]), port: pick([4630, 1024, 65535, 5000]), devices: pick([[], [device(1)], [device(1), device(2)]]),
  ...(chance(0.4) ? { sendText: chance(0.7) } : {}), ...(chance(0.4) ? { answer: chance(0.7) } : {}), ...(chance(0.4) ? { approve: chance(0.7) } : {}) });
const oldFile = () => ({ schema: 1, enabled: chance(0.3), bindAddress: pick(['', '192.0.2.1', '\ud83d']), port: 4630, devices: [device(1)] });
const shuffled = (value) => Object.fromEntries(Object.entries(value).map((entry) => [random(), entry]).sort(([a], [b]) => a - b).map(([, entry]) => entry));
const goodRights = () => ({ schema: 1, devices: Object.fromEntries(pick([[1], [1, 2], [2, 7], []]).map((id) => [String(id).repeat(12), shuffled({ answer: chance(0.5), approve: chance(0.5), message: chance(0.5) })])) });
const update = () => shuffled({ enabled: chance(0.4), bindAddresses: pick([[], ['192.0.2.1'], ['192.0.2.2', '192.0.2.1'], ['192.0.2.9'], ['192.0.2.1', '192.0.2.1']]), port: pick([4630, 5000, 4629, 1023, 65536]),
  ...(chance(0.5) ? { sendText: chance(0.6) } : {}), ...(chance(0.5) ? { answer: chance(0.6) } : {}), ...(chance(0.5) ? { approve: chance(0.6) } : {}), ...(chance(0.5) ? { message: chance(0.6) } : {}) });
const step = () => {
  const how = random();
  if (how < 0.7) return ['settings', chance(0.7) ? JSON.stringify(update()) : changed(update())];
  const id = String(pick([1, 1, 2, 3])).repeat(12);
  if (how < 0.85) return ['rights', chance(0.8) ? id : pick(['', 'x', id.toUpperCase()]), chance(0.6) ? JSON.stringify(pick(Object.values(goodRights().devices).concat(none))) : changed(none)];
  return ['revoke', chance(0.8) ? id : pick(['', 'x', `${id}1`])];
};
// The name of a new phone, as `phone.json` has it, and the status of its first forwarded request.
const names = [];
{
  const state = { item: {}, got: [], calls: [] };
  const local = loopback(state);
  const localPort = await listen(local);
  const port = await freePort();
  const { config, options } = await store({ phone: withPort(phoneFile({ devices: [] }), 4630, port) });
  const gateway = createPhoneGateway({ ...options, localPort, listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }] });
  if (!(await gateway.start()).running) throw new Error('The gateway of the names does not run.');
  const EMOJI = ['\\ud83d', '\\u0001', '\\udcf1'].join('');
  const part = () => pick(['x', 'x'.repeat(int(66)), '\\ud83d', '\\udcf1', '\\u0001', '\\u0085', '\\u007f', '📱', '📱'.repeat(int(40)), ' ', '\\u00a0', '\\ufeff', '\\ufffd', 'é', EMOJI, EMOJI]);
  const texts = [...[61, 62, 63, 64].flatMap((size) => ['', 'yz'].map((end) => 'x'.repeat(size) + EMOJI + end)), EMOJI.repeat(65), '\\ud83d\\udcf1'.repeat(65), '\\u0001', '\\u0001 a', '\\ufffd'.repeat(65),
    ...many(() => Array.from({ length: 1 + int(6) }, part).join(''), 60)].filter((text) => text.trim());
  for (const text of texts) {
    const code = new URL((await gateway.createPairing()).uri).searchParams.get('c');
    const paired = await exchange(port, request('POST', '/phone/v1/pair', `{"code":"${code}","deviceName":"${text}"}`));
    if (paired.status !== 200) { names.push([text, paired.status, null, null]); continue; }
    const { deviceId, token } = JSON.parse(paired.body);
    const { name } = JSON.parse(readFileSync(path.join(config, 'phone.json'), 'utf8')).devices[0];
    names.push([text, paired.status, JSON.stringify(name), (await exchange(port, request('GET', '/phone/v1/dashboard', undefined, { token }))).status]);
    await gateway.revokeDevice(deviceId);
  }
  await gateway.stop();
  local.close();
}

const caught = async (work) => { try { return JSON.stringify(await work()); } catch (error) { return { status: error.statusCode ?? 500, message: error.message }; } };
const withNumbers = (text) => JSON.stringify({ schema: 2, enabled: false, bindAddresses: [], port: 4630, devices: [] }).replace(...text);
const FIXED_FILES = [withNumbers(['"schema":2', '"schema":2.0']), withNumbers(['"port":4630', '"port":5000,"port":4.63e3']), `\ufeff${withNumbers(['', ''])}`, '', ' ', 'null', '[]', '{}', '{', '\ufeff{}', JSON.stringify(goodFile()).replace('"port"', '"port":1,"port"'), `${JSON.stringify(goodFile(), null, 2)}\n`, null, null, null];
const settings = [];
for (const phone of [...FIXED_FILES, ...many(() => { const own = chance(0.85) ? goodFile() : oldFile(); const mixed = chance(0.3) ? shuffled(own) : own; return chance(0.55) ? JSON.stringify(mixed) : changed(mixed); }, 320)]) {
  const devices = chance(0.4) ? chance(0.6) ? JSON.stringify(goodRights()) : changed(goodRights()) : null;
  const message = chance(0.4) ? pick(['{"schema":1,"message":true}', '{"message":true,"schema":1}', changed({ schema: 1, message: true }), '{']) : null;
  const { config, options } = await store({ phone, devices, message });
  const heard = [];
  const hear = (name) => (on) => heard.push([name, on]);
  const gateway = createPhoneGateway({ ...options, localPort: 4629, now: () => START, listAddresses: () => LISTED, onSendText: hear('sendText'), onAnswer: hear('answer'), onApprove: hear('approve'), onMessage: hear('message'),
    onPhoneRevoked: (id) => heard.push(['revoked', id]) });
  const results = [[null, await caught(() => gateway.start()), await filesOf(config)]];
  for (const own of Array.from({ length: 4 }, step)) {
    const [name, first, second] = own;
    results.push([own, await caught(() => name === 'settings' ? gateway.updateSettings(JSON.parse(first)) : name === 'rights' ? gateway.updateDevicePermissions(first, JSON.parse(second)) : gateway.revokeDevice(first)), await filesOf(config)]);
  }
  const denials = ['1', '2', '3'].flatMap((id) => ['answer', 'approve', 'message'].map((right) => gateway.deviceDenial(id.repeat(12), right)));
  await gateway.stop();
  settings.push({ phone, devices, message, results, heard, denials });
}

// ---- Certificate files. ----
const base64 = (data) => Buffer.from(data).toString('base64');
const run = (args, input = '') => execFileSync('openssl', args, { input, stdio: ['pipe', 'pipe', 'pipe'] });
const other = pair('member');
const pkcs8 = createPrivateKey(GATEWAY.key);
const sec1 = pkcs8.export({ type: 'sec1', format: 'pem' });
const locked = pkcs8.export({ type: 'pkcs8', format: 'pem', cipher: 'aes-256-cbc', passphrase: 'x' });
// Forms of `cert.pem` that a stopped write, an editor, or a bad disk leaves.
function damagedCertificates() {
  const own = GATEWAY.cert, more = other.cert, der = new X509Certificate(own).raw;
  const cutEnd = (text) => text.replace(/-\n$/, '\n'), noEnd = (text) => text.replace(/-----END.*\n/, ''), label = (text, name) => text.replaceAll('CERTIFICATE', name), first = (text, line) => text.replace('\n', `\n${line}`);
  const forms = [
    der, Buffer.concat([der, Buffer.from(`\n${own}`)]), `${own}-----BEGIN CERT`, `-----BEGIN CERTIFICATE\n${own}`, noEnd(own), noEnd(own) + more, own.replace('-----END', '----END'), own.replace('-----END', '----END') + more, cutEnd(own), cutEnd(own) + more,
    own + cutEnd(more), own + noEnd(more), own + noEnd(more) + own, own + more.replace('MII', 'M*I'), own.replace('MII', 'M*I') + more, own.replace('MII', 'MI'), first(own, '\n'), own + first(more, '\n'), own.replace(/(\n.{64}\n)/, '$1\n'), own + more.replace(/(\n.{64}\n)/, '$1\n'),
    first(own, 'a: b\n'), first(own, 'a: b\n\n'), own + first(more, 'a: b\n'), own + first(more, 'a: b\n\n'), first(own, '\n').replace(/\n(?=.*\n.*\n-----END)/, ''), `-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n${own}`, `${own}-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n`,
    label(own, 'X509 CERTIFICATE'), label(own, 'TRUSTED CERTIFICATE'), own + label(more, 'X509 CERTIFICATE'), own + label(more, 'TRUSTED CERTIFICATE'), own + label(more, 'PRIVATE KEY'), own + label(cutEnd(more), 'PRIVATE KEY'), GATEWAY.key + own, cutEnd(GATEWAY.key) + own,
    `\ufeff${own}`, `\ufeff\ufeff${own}`, `${own}\ufeff${more}`, `text\n\ufeff${own}`, `\ufeff`, '\0'.repeat(2000), own + '\0'.repeat(600), own + '\0'.repeat(600) + more, `${own}${'\0'.repeat(600)}\n${more}`, own.slice(0, 300) + '\0'.repeat(200) + own.slice(500),
    own.replace(/=*\n-----END/, '\n-----END'), own.replace('-----BEGIN', `${'x'.repeat(253)}\n-----BEGIN`), ...[253, 254, 255, 508].map((size) => 'x'.repeat(size) + own), ...[254, 255, 508, 600].map((size) => own.replace(/\n-----END/, `${' '.repeat(size)}\n-----END`)),
    own.replace(/\n(?=[^-]*\n-----END)/g, ''), own + own.split('\n')[0] + '\n' + more, own.replace('\n-----END', '-----END'), own.replaceAll('\n', '\r'), own.replaceAll('\n', '  \t\r\n'), own.replaceAll('\n', '\xa0\n'),
    ...[1, 100, der.length - 1].map((size) => pem('CERTIFICATE', der.subarray(0, size))), ...[1, 100, der.length - 1].map((size) => own + pem('CERTIFICATE', der.subarray(0, size))),
    ...['xxxx', '0\0', '\0'].flatMap((end) => [pem('CERTIFICATE', Buffer.concat([der, Buffer.from(end)])), own + pem('CERTIFICATE', Buffer.concat([der, Buffer.from(end)]))]),
  ];
  const lineBreak = () => pick(['\n', '\n\n', '\r\n', '', ' ', '\r', '\n \n', '\n\0\n']);
  return [...forms, ...many(() => {
    let text = pick([own, own, own + more, own + more + own, `${own}\n${more}`, GATEWAY.key + own, own + GATEWAY.key]);
    for (let times = pick([1, 1, 1, 2, 3]); times; times -= 1) {
      const lines = text.split('\n'), at = int(lines.length), column = int(lines[at].length + 1), line = lines[at];
      const edge = pick(lines.flatMap((own, index) => own.includes('---') ? [index] : []).concat(0));
      pick([
        () => lines.splice(at, 1), () => lines.splice(at, 0, line), () => lines.splice(edge, 1), () => lines.splice(edge, 0, lines[edge]), () => lines.splice(at, 0, pick(['', ' ', 'text', 'a: b', '-', '-----', 'Proc-Type: 1', '\ufeff', '='])),
        () => { lines[at] = line.slice(0, column); }, () => { lines[at] = line.slice(column); }, () => { lines[edge] = pick([lines[edge].slice(1), lines[edge].slice(0, -1), `${lines[edge]}-`, `-${lines[edge]}`, ` ${lines[edge]}`, `${lines[edge]} `, `${lines[edge]}x`, lines[edge].toLowerCase()]); },
        () => { lines[at] = line.slice(0, column) + pick(['*', '-', '=', '==', ' ', '\t', ':', '\0', 'é', '\n']) + line.slice(column + int(2)); }, () => { lines[at] = `${line}${lineBreak()}${lines[at + 1] ?? ''}`; lines.splice(at + 1, 1); },
        () => { lines.length = at + 1; lines[at] = line.slice(0, column); },
      ])();
      text = lines.join('\n');
    }
    return text;
  }, 200), ...many(() => {
    const isFirst = chance(0.3), data = isFirst ? der : new X509Certificate(more).raw, at = int(data.length), start = data.subarray(0, at);
    const damaged = pem('CERTIFICATE', pick([() => start, () => Buffer.concat([start, data.subarray(at + 1 + int(3))]), ...Array(4).fill(() => Buffer.concat([start, Buffer.from([int(256)]), data.subarray(at + int(2))]))])());
    return isFirst ? damaged : own + damaged;
  }, 200)];
}
// One changed byte in the key that `openssl req` writes. OpenSSL looks neither at the version of the inner key (33) nor compares the number (36 to 67)
// with the public point: its listener starts, and with another number no client takes its signature.
function changedKeys() {
  const der = Buffer.from(certificates.gateway.key, 'base64');
  const flips = Array.from(der, (byte, at) => [at, byte ^ 1]).filter(([at]) => at < 40 || (at > 66 && at < 76) || at > 135);
  const changes = [...flips, [5, 2], [5, 255], [30, 0x25], [30, 0x24], [33, 2], [33, 129], [33, 255], [35, 0x66], [36, 0], [36, 255], [50, 0], [67, 0], [72, 2], [72, 3], [72, 4], [73, 2], [73, 6], [73, 7]];
  return changes.map(([at, value]) => { const own = Buffer.from(der); own[at] = value; return pem('PRIVATE KEY', own); });
}
// What follows the certificate in the block of a `TRUSTED CERTIFICATE`: its uses, the refused uses, a name, a key ID, and others.
function trustedCertificates() {
  const der = new X509Certificate(GATEWAY.cert).raw;
  const whole = '302d300a06082b06010505070301a00a06082b060105050703020c0341534204021234a10c300a06082a8648ce3d040302';
  return [whole, whole.replace('0c03', '0c02'), whole.replace('302d', '302c'), whole.replace('a00a', 'a20a'), whole.replace('0403020c', '0403020a'), whole.replace('0c03415342', '0c03ff5342'), whole.slice(0, 20), '300a06082b06010505070301', '300c300a06082b06010505070301', '3000', '30800000', '3080', '0500', '00']
    .map((more) => pem('TRUSTED CERTIFICATE', Buffer.concat([der, Buffer.from(more, 'hex')])));
}
const value = (tag, ...parts) => { const own = Buffer.concat(parts), size = own.length; return Buffer.concat([Buffer.from(size < 128 ? [tag, size] : size < 256 ? [tag, 0x81, size] : [tag, 0x82, size >> 8, size & 255]), own]); };
// The certificate of an authority with each kind of algorithm for its signature, as the first and as the second one: OpenSSL refuses one with less than
// 112 bits of strength or that it does not know. Also short keys.
function signedCertificates() {
  const own = pair('good'), der = new X509Certificate(own.cert).raw, end = 8 + der.readUInt16BE(6), signature = der.subarray(end + 12);
  const strong = ['2a864886f70d01010a', '2a864886f70d01010b', '2a864886f70d01010e', '2a8648ce3d0402', '2a8648ce3d0403', '2a8648ce3d040301', '2a8648ce3d040304', '608648016503040301', '608648016503040302', '608648016503040309', '60864801650304031f', '2b8104010b00', '2b8104010e03', '2b6570', '2b6571', '2a811ccf55018375'];
  const weak = ['2a864886f70d010102', '2a864886f70d010103', '2a864886f70d010104', '2a864886f70d010105', '2a864886f70d010109', '2a864886f70d01010f', '2a864886f70d010110', '2a8648ce3d0401', '2a8648ce3d0404', '2a8648ce3d040300', '2a8648ce3d040305', '608648016503040300', '608648016503040303', '608648016503040308', '608648016503040320', '2b8104010b04', '2b656f', '2b6572', '2a811ccf55018374', '2a'];
  const changed = [...strong, ...weak].map((algorithm) => pem('CERTIFICATE', value(0x30, der.subarray(4, end), value(0x30, value(6, Buffer.from(algorithm, 'hex'))), signature)));
  return [...changed.map((cert) => [own.key, cert]), ...changed.map((cert) => [GATEWAY.key, GATEWAY.cert + cert]), ...['good', 'sha1', 'weak-server', 'weak-self', 'rsa-server', 'rsa-1962'].map((name) => [pair(name).key, pair(name).cert])];
}
const pems = [[GATEWAY.key, GATEWAY.cert], ['', GATEWAY.cert], ['damaged', GATEWAY.cert], [GATEWAY.key.slice(0, 100), GATEWAY.cert], [other.key, GATEWAY.cert], [GATEWAY.cert, GATEWAY.cert], [sec1, GATEWAY.cert], [locked, GATEWAY.cert],
  [GATEWAY.key, ''], [GATEWAY.key, 'damaged'], [GATEWAY.key, GATEWAY.key], [GATEWAY.key, GATEWAY.cert.slice(0, 200)], [GATEWAY.key, `text\n${GATEWAY.cert}`], [GATEWAY.key, GATEWAY.cert + other.cert], [GATEWAY.key, other.cert + GATEWAY.cert],
  [GATEWAY.key.replaceAll('\n', '\r\n'), GATEWAY.cert.replaceAll('\n', '\r\n')], [`${GATEWAY.key}${other.key}`, GATEWAY.cert], [`${other.key}${GATEWAY.key}`, GATEWAY.cert], [GATEWAY.key, `${GATEWAY.cert}more`],
  [GATEWAY.key, `${GATEWAY.cert}-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n`],
  ...[locked.slice(0, 150), locked.replace('\nMI', '\nMA'), GATEWAY.key + locked, locked.replaceAll('\n', '\r\n'), pkcs8.export({ type: 'sec1', format: 'pem', cipher: 'aes-256-cbc', passphrase: 'x' })].map((key) => [key, GATEWAY.cert]),
  ...changedKeys().map((key) => [key, GATEWAY.cert]), ...signedCertificates(), ...[...trustedCertificates(), ...damagedCertificates()].map((cert) => [GATEWAY.key, cert])].map(([key, cert]) => ({ 'key.pem': base64(key), 'cert.pem': base64(cert) }));
const PASS = 'c'.repeat(64);
const keyFile = path.join(root, 'key.pem'), certFile = path.join(root, 'cert.pem'), moreFile = path.join(root, 'more.pem');
await fs.writeFile(keyFile, GATEWAY.key);
await fs.writeFile(certFile, GATEWAY.cert);
await fs.writeFile(moreFile, other.cert);
const pfx = (...args) => run(['pkcs12', '-export', '-inkey', keyFile, '-in', certFile, '-passout', `pass:${PASS}`, ...args]);
const DES = ['-keypbe', 'PBE-SHA1-3DES', '-certpbe', 'PBE-SHA1-3DES', '-macalg', 'sha1'];
const good = pfx();
const cer = new X509Certificate(GATEWAY.cert).raw;
// A PFX with no encryption and no check sum, whose certificates can have each order and no local key ID.
const plainPfx = (names, ownId) => {
  const oid = (last) => value(6, Buffer.from(`2a864886f70d01${last}`, 'hex')), id = value(0x31, value(0x30, oid('0915'), value(0x31, value(4, Buffer.from([1])))));
  const bags = names.map((name, at) => value(0x30, oid('0c0a0103'), value(0xa0, value(0x30, oid('091601'), value(0xa0, value(4, Buffer.from(certificates[name].cert, 'base64'))))), at === ownId ? id : Buffer.alloc(0)));
  const own = value(0x30, oid('0c0a0101'), value(0xa0, Buffer.from(certificates.gateway.key, 'base64')), ownId === undefined ? Buffer.alloc(0) : id);
  const data = (content) => value(0x30, oid('0701'), value(0xa0, value(4, content)));
  return value(0x30, value(2, Buffer.from([3])), data(value(0x30, data(value(0x30, own, ...bags)))));
};
const withVersion = (version) => Buffer.from(good.map((byte, at) => at === 6 ? version : byte));
const pfxFiles = [
  ['the defaults of openssl', good], ['3DES and SHA-1, as Windows exports', pfx(...DES)], ['3DES and SHA-256', pfx(...DES.slice(0, 4), '-macalg', 'sha256')], ['a name', pfx('-name', 'ASB', '-CSP', 'Microsoft Software Key Storage Provider')],
  ['more certificates', pfx('-certfile', moreFile)], ['many iterations', pfx('-iter', '10000')], ['RC2-40', pfx('-legacy', '-keypbe', 'PBE-SHA1-3DES', '-certpbe', 'PBE-SHA1-RC2-40', '-macalg', 'sha1')],
  ['RC2-128', pfx('-legacy', '-keypbe', 'PBE-SHA1-RC2-128', '-certpbe', 'PBE-SHA1-3DES', '-macalg', 'sha1')], ['no encryption', pfx('-keypbe', 'NONE', '-certpbe', 'NONE')], ['no key', run(['pkcs12', '-export', '-nokeys', '-in', certFile, '-passout', `pass:${PASS}`])],
  ['another passphrase', good, 'x'], ['no passphrase', good, ''], ['white space at the passphrase', good, `  ${PASS}\r\n`], ['the start of a file', good.subarray(0, 500)], ['an empty file', Buffer.alloc(0)], ['no PFX', Buffer.from('synthetic pfx')],
  ['a changed byte', Buffer.from(good.map((byte, at) => at === 300 ? byte ^ 1 : byte))],
  ...[Buffer.from('\r\n'), Buffer.alloc(2), Buffer.alloc(300), Buffer.from([0x30, 0x82])].map((end) => [`${end.length} bytes after the end`, Buffer.concat([good, end])]),
  ...[0, 1, 2, 4, 127, 128, 131, 255].map((version) => [`version ${version}`, withVersion(version)]),
  ...[['member', 'gateway'], ['member', 'gateway', 'good'], ['member', 'good', 'gateway'], ['gateway', 'member', 'gateway'], ['member', 'good'], []].flatMap((names) => [undefined, 0, 1, names.indexOf('gateway')]
    .map((ownId) => [`${names.join(', ')} with the ID at ${ownId}`, plainPfx(names, ownId)])),
].map(([name, data, passphrase = PASS]) => ({ name, files: { 'cert.pfx': base64(data), 'pfx-pass': base64(passphrase), 'cert.cer': base64(cer) } }));
// cert.cer has the DER form, and the PEM form also loads. The first part has the fault.
const cerFiles = [Buffer.alloc(0), cer.subarray(0, 1), cer.subarray(0, 100), cer.subarray(0, -1), Buffer.concat([cer, Buffer.from('more')]), GATEWAY.cert, GATEWAY.cert.slice(0, 200), GATEWAY.cert.replace('MII', 'M*I'), 'damaged',
  Buffer.from(cer.map((byte, at) => at === 8 ? byte ^ 1 : byte)), '-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n'].map((data, at) => ({ name: `cert.cer ${at}`, files: { 'cert.pfx': base64(good), 'pfx-pass': base64(PASS), 'cert.cer': base64(data) } }));
// The status of a phone with no token at the listener, or `refused` when the handshake fails, and the certificates that a Windows listener sends.
async function answerOf(make, isWindows) {
  const gateway = make([{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }]), port = await freePort();
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port });
  const answer = await new Promise((resolve) => { https.get({ port, host: '127.0.0.1', path: '/phone/v1/hello', rejectUnauthorized: false, agent: false }, (reply) => { reply.resume(); resolve(reply.statusCode); }).on('error', () => resolve('refused')); });
  const sent = isWindows && answer === 401 ? (await promisify(execFile)('sh', ['-c', `openssl s_client -connect 127.0.0.1:${port} -showcerts < /dev/null 2> /dev/null`])).stdout.match(/-----BEGIN CERTIFICATE-----[^-]*-----END CERTIFICATE-----/g) : null;
  await gateway.stop();
  return { answer, chain: sent && sent.map((cert) => sha256(new X509Certificate(cert).raw)) };
}
const identities = [];
for (const { name = '', files } of [...pems.map((files) => ({ files })), ...pfxFiles, ...cerFiles]) {
  const isWindows = 'cert.pfx' in files;
  const { config, options } = await store({ phone: JSON.stringify({ schema: 2, enabled: true, bindAddresses: ['192.0.2.1'], port: 4630, devices: [] }),
    tlsFiles: Object.fromEntries(Object.entries(files).map(([file, data]) => [file, Buffer.from(data, 'base64')])) });
  const make = (listed) => createPhoneGateway({ ...options, localPort: 4629, listAddresses: () => listed, platform: isWindows ? 'win32' : 'linux', execFile: async () => { throw new Error('No program runs.'); } });
  const gateway = make(LISTED);
  const started = await caught(() => gateway.start());
  // ring has no own fault for a damaged point in the key of a certificate: a later certificate loads (D-51), and the first one does not fit its key.
  if (started.message?.includes('decode error')) { await gateway.stop(); continue; }
  const status = await gateway.status();
  const key = await gateway.readerPositionsKey();
  const credentials = await gateway.credentials().then(() => null, (error) => error.message);
  const row = { name, isWindows, files, started: typeof started === 'string' ? null : started.message, error: status.error, fingerprint: status.fingerprint, credentials, identity: await gateway.identity(), readerKey: key?.toString('hex') ?? null };
  await gateway.stop();
  identities.push({ ...row, ...row.started === null && row.fingerprint ? await answerOf(make, isWindows) : { answer: null, chain: null } });
}

// ---- Addresses. ----
const octet = () => pick(['0', '1', '10', '16', '31', '32', '63', '64', '100', '127', '128', '168', '172', '192', '255', '256', '01', '', 'x']);
const ip = () => pick([`${pick(['10', '172', '192', '100', '127', '169'])}.${octet()}.${octet()}.${octet()}`, `192.168.${octet()}.1`, `172.${pick(['15', '16', '31', '32'])}.0.1`, `100.${pick(['63', '64', '127', '128'])}.0.1`, '::1', '127.0.0.1', 'fe80::1', '10.0.0.1 ', '10.0.0']);
const remotes = many(() => { const address = pick(['', '', '::ffff:', '::FFFF:', '::fff:', '::ffff:::ffff:']) + ip(); return [address, ...['lan', 'zerotier', 'tailscale'].map((kind) => isAllowedRemote(address, kind))]; }, 300);
const adapter = () => pick(['eth0', 'wlan0', 'lo', 'tailscale0', 'Tailscale', 'TAILSCALE 2', 'ztabc', 'ZTa', 'ZeroTier One [x]', 'zerotier', 'Wi-Fi', 'my tailscale', 'zebra', '']);
const kinds = many(() => { const name = adapter(), address = ip(); return [name, address, addressKind(name, address)]; }, 300);
const lists = many(() => {
  const given = Object.fromEntries(Array.from({ length: int(5) }, () => [adapter() || 'x', Array.from({ length: int(4) }, () => pick(['192.168.1.2', '10.1.2.3', '100.64.0.1', '8.8.8.8', '127.0.0.1', '172.16.0.1', 'fe80::1', 'fd00::1']))]));
  const interfaces = Object.fromEntries(Object.entries(given).map(([name, own]) => [name, own.map((address) => ({ address, family: address.includes(':') ? 'IPv6' : 'IPv4' }))]));
  return [Object.entries(given), listPhoneAddresses(interfaces)];
}, 100);

await fs.rm(root, { recursive: true, force: true });
const lines = (list) => `[\n${list.map((item) => JSON.stringify(item)).join(',\n')}\n]`;
const worldLines = worlds.map(({ cases, ...rest }) => `${JSON.stringify(rest).slice(0, -1)},"cases":${lines(cases)}}`);
process.stdout.write(`{"worlds":[\n${worldLines.join(',\n')}\n],\n"names":${lines(names)},\n"settings":${lines(settings)},\n"identities":${lines(identities)},\n"remotes":${JSON.stringify(remotes)},\n"kinds":${JSON.stringify(kinds)},\n"lists":${JSON.stringify(lists)}}\n`);
process.exit(0);
