// Makes connector.json: what `asb connector` of the baseline does with made-up files, engines, gateways, services, and Tailscale replies (scripts/asb-connector.mjs
// and src/connector-events.mjs). `commands`: whole commands with their output, files, and engine requests. `servers`: requests to the MCP server with
// the bytes of its replies. `tunnels`: the commands that run Tailscale. The other tables: one function each.
// `inboxes` and `events` have random and damaged files. Use, on Linux: ASB_BASELINE=<baseline folder> [SEED=n] [COUNT=n] node make-connector.mjs > connector.json
// It uses only made-up data, temp folders, and random ports of 127.0.0.1. No program starts. In the texts, {HOME}, {SERVICE}, {PUBLIC}, {GATEWAY}, {CLOSED},
// and {PIN} stand for the folder, the ports, and the fingerprint of the run, and {SECRET} for a new URL secret.
import { createHash } from 'node:crypto';
import { promises as fs, readFileSync } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const load = (name) => import(pathToFileURL(path.resolve(process.env.ASB_BASELINE, name)));
const { boardSummary, createConnector, main, readConfig } = await load('scripts/asb-connector.mjs');
const { callbackAllowed, forgetConnectorEvents, signWebhook, validWebhookSecret } = await load('src/connector-events.mjs');
const { ackInbox, connectorInboxSummary, inboxTail, queueInboxMessage, readInbox } = await load('src/connector-inbox.mjs');

const { certificates } = JSON.parse(readFileSync(new URL('http.json', import.meta.url), 'utf8'));
const pem = (label, text) => `-----BEGIN ${label}-----\n${text.replace(/.{64}(?=.)/g, '$&\n')}\n-----END ${label}-----\n`;
const identity = (name) => ({ key: pem('PRIVATE KEY', certificates[name].key), cert: pem('CERTIFICATE', certificates[name].cert) });
const PIN = createHash('sha256').update(Buffer.from(certificates.gateway.cert, 'base64')).digest('hex');
const root = await fs.mkdtemp(path.join(os.tmpdir(), 'asb-connector-'));
let folders = 0;

const listen = (server) => new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', () => resolve(server.address().port)); });
const close = (server) => new Promise((resolve) => { server.closeAllConnections?.(); server.close(resolve); });
const readBody = async (request) => { const chunks = []; for await (const chunk of request) chunks.push(chunk); return Buffer.concat(chunks).toString('utf8'); };
const letters = (letter) => letter.toUpperCase().repeat(43);
const entry = (letter, extra) => ({ deviceId: letter.repeat(12), token: letter.repeat(43), secret: letters(letter), message: true, addresses: ['127.0.0.1'],
  gatewayPort: 1048, fingerprint: letter.repeat(64), ...extra });
const json = JSON.stringify;

// ---- Whole commands. ----
// A server that gives its replies in turn, and the last one again and again. `close` ends the connection with no reply.
function scripted(routes, seen, fill) {
  const left = Object.fromEntries(Object.entries(routes).map(([route, replies]) => [route, [...replies]]));
  return async (request, response) => {
    const body = await readBody(request);
    const route = `${request.method} ${request.url}`;
    seen.push([route, body]);
    const replies = left[route];
    const reply = !replies ? { status: 404, body: '{"error":"Route is not available in ASB."}' } : replies.length > 1 ? replies.shift() : replies[0];
    if (reply === 'close') { request.socket.destroy(); return; }
    response.writeHead(reply.status, { 'content-type': 'application/json' });
    response.end(fill(reply.body) + ' '.repeat(reply.spaces ?? 0));
  };
}

async function command({ name, files = {}, folders: made = [], engine = null, gateway = null, service = null, publicService = null, args, stdin = '', env: more = {} }) {
  const home = path.join(root, String(folders += 1));
  const env = { HOME: home, PATH: home, XDG_CONFIG_HOME: `${home}/config`, XDG_STATE_HOME: `${home}/state`, XDG_RUNTIME_DIR: `${home}/runtime`, ...more };
  const ports = {};
  const fill = (text) => Object.entries({ ...ports, PIN, HOME: home }).reduce((filled, [key, value]) => filled.replaceAll(`{${key}}`, value), text);
  const seen = [];
  const servers = [];
  const add = async (server) => { servers.push(server); return listen(server); };
  const start = (kind) => {
    if (kind === 'silent') return net.createServer((socket) => socket.on('error', () => {}).resume());
    if (kind === 'plain') return http.createServer((request, response) => response.end());
    const serve = async (request, response) => { await readBody(request); response.writeHead(kind.status); response.end(kind.body + ' '.repeat(kind.spaces ?? 0)); };
    return kind.certificate ? https.createServer(identity(kind.certificate), serve) : http.createServer(serve);
  };
  if (service) ports.SERVICE = await add(start(service));
  if (publicService) ports.PUBLIC = await add(start(publicService));
  if (gateway) ports.GATEWAY = await add(https.createServer({ ...identity('gateway'), minVersion: 'TLSv1.3' }, scripted(gateway, seen, fill)));
  const unused = net.createServer();
  ports.CLOSED = await listen(unused);
  await close(unused);
  for (const folder of made) await fs.mkdir(path.join(home, folder), { recursive: true });
  for (const [file, text] of Object.entries(files)) {
    await fs.mkdir(path.dirname(path.join(home, file)), { recursive: true });
    await fs.writeFile(path.join(home, file), fill(text));
  }
  if (engine) {
    const port = await add(http.createServer(scripted(engine, seen, fill)));
    await fs.mkdir(`${home}/runtime/asb`, { recursive: true, mode: 0o700 });
    await fs.writeFile(`${home}/runtime/asb/service.json`, json({ schema: 1, pid: process.pid, port, sourceToken: 'c'.repeat(64) }), { mode: 0o600 });
  }
  const before = Object.values(files).join('');
  const out = [];
  const err = [];
  const exec = async () => { throw Object.assign(new Error('not found'), { code: 'ENOENT' }); };
  const code = await main(args.map(fill), { env, platform: 'linux', exec, localCheckMs: 300, stdin: Readable.from([Buffer.from(stdin, 'latin1')]), print: (line) => out.push(line), printError: (line) => err.push(line) });
  const after = {};
  for (const part of ['config', 'state']) {
    for (const item of (await fs.readdir(path.join(home, part), { recursive: true, withFileTypes: true }).catch(() => [])).filter((file) => file.isFile())) {
      const file = path.join(item.parentPath, item.name);
      after[path.relative(home, file)] = await fs.readFile(file, 'utf8');
    }
  }
  await Promise.all(servers.map(close));
  let text = json({ code, out, err, seen, after: Object.fromEntries(Object.entries(after).sort(([a], [b]) => (a < b ? -1 : 1))) });
  for (const [, secret] of text.matchAll(/\\"secret\\": \\"([A-Za-z0-9_-]{43})\\"/g)) if (!before.includes(secret)) text = text.replaceAll(secret, '{SECRET}');
  for (const [key, value] of Object.entries({ ...ports, PIN, HOME: home })) text = text.replaceAll(String(value), `{${key}}`);
  text = text.replace(/\\"atMs\\":\d+/g, '\\"atMs\\":0');
  return { name, files, folders: made, engine, gateway, service, publicService, args, stdin, env: more, ...JSON.parse(text) };
}

const CONFIG = 'config/asb/connector.json';
const USAGE = 'state/asb/connector-usage.json';
const configText = (connectors, extra = {}) => json({ schema: 2, port: 1048, connectors, ...extra });
const service = (text) => text.replace('"port":1048', '"port":{SERVICE}');
const three = { work: entry('c', { app: 'chatgpt', title: 'GPT work' }), default: entry('a'), b: entry('b') };
const phone = (...devices) => ({ 'GET /api/phone': [{ status: 200, body: json({ devices }) }] });
const device = (letter, extra) => ({ id: letter.repeat(12), name: 'x', message: true, ...extra });
const link = (query) => ({ status: 200, body: json({ uri: `asb://pair?v=1&${query}` }) });
const GOOD_LINK = 'a=lo:127.0.0.1&p={GATEWAY}&f={PIN}&c=ABCD';
const paired = { status: 200, body: json({ deviceId: 'd'.repeat(12), token: 'd'.repeat(43) }) };
const pairEngine = (query = GOOD_LINK, lists = [[]]) => ({ 'POST /api/phone/pairing': [link(query)],
  'GET /api/phone': lists.map((devices) => ({ status: 200, body: json({ devices }) })),
  [`POST /api/phone/devices/${'d'.repeat(12)}/permissions`]: [{ status: 200, body: '{}' }], [`POST /api/phone/devices/${'d'.repeat(12)}/revoke`]: [{ status: 200, body: '{}' }] });
const pairGateway = (reply = paired) => ({ 'POST /phone/v1/pair': [reply] });
const TOOLS = '{"jsonrpc":"2.0","id":1,"result":{"tools":[{},{}]}}';
const pairs = (name, args, extra = {}) => ({ name: `pair: ${name}`, args: ['pair', ...args], engine: pairEngine(), gateway: pairGateway(), ...extra });
const checks = (name, extra = {}) => ({ name: `check: ${name}`, args: ['check', '--name', 'default', '--json'], files: { [CONFIG]: service(configText({ default: entry('a') })) },
  service: { status: 200, body: TOOLS }, engine: phone(device('a')), ...extra });
const publicOne = (kind, address = 'https://127.0.0.1:{PUBLIC}') => ({ publicService: kind, files: { [CONFIG]: service(configText({ default: entry('a') }, { publicUrl: address })) } });

const COMMANDS = [
  // pair
  pairs('a new file', []), pairs('--json', ['--json']), pairs('an app and a title that is not clean', ['--app', 'other', '--title', '  My   GPT ']),
  pairs('an app alone', ['--app', 'chatgpt', '--name', 'work']),
  pairs('the other keys of the file stay', ['--name', 'new'], { files: { [CONFIG]: json({ note: 'mine', schema: 2, publicUrl: 'https://saved.test', port: 4700, connectors: { b: entry('b') } }) } }),
  pairs('the public address of a file with no label stays, and the new port counts', ['--port', '4701'], { files: { [CONFIG]: configText({}, { publicUrl: 'https://saved.test' }) } }),
  pairs('a null public address', [], { files: { [CONFIG]: configText({}, { publicUrl: null }) } }),
  pairs('schema 1', ['--name', 'work'], { files: { [CONFIG]: json({ schema: 1, port: 4700, ...entry('a') }) } }),
  pairs('the old usage of the label goes', [], { files: { [USAGE]: json({ schema: 1, labels: { default: { requestCount: 3 }, z: { requestCount: 4 } } }) } }),
  pairs('the same label', [], { files: { [CONFIG]: configText({ default: entry('a') }) } }),
  pairs('another port', ['--name', 'x', '--port', '4700'], { files: { [CONFIG]: configText({ default: entry('a') }) } }),
  pairs('no engine', [], { engine: null }),
  pairs('the engine cannot list its devices', [], { engine: { ...pairEngine(), 'GET /api/phone': [{ status: 500, body: '{"error":"ASB cannot read phone settings."}' }] } }),
  pairs('the engine ends the connection', [], { engine: { 'POST /api/phone/pairing': ['close'] } }),
  pairs('the engine sends no JSON', [], { engine: { 'POST /api/phone/pairing': [{ status: 200, body: 'x' }] } }),
  pairs('no link', [], { engine: { ...pairEngine(), 'POST /api/phone/pairing': [{ status: 200, body: '{}' }] } }),
  pairs('a link that is no URL', [], { engine: { ...pairEngine(), 'POST /api/phone/pairing': [{ status: 200, body: '{"uri":"no url"}' }] } }),
  pairs('an address with no colon', [], { engine: pairEngine('a=127.0.0.1&p={GATEWAY}&f={PIN}&c=ABCD') }),
  pairs('the second address answers', [], { engine: pairEngine('a=lo:127.0.0.1:bad,,x:127.0.0.1&p={GATEWAY}&f={PIN}&c=ABCD') }),
  pairs('no address', [], { engine: pairEngine('a=&p={GATEWAY}&f={PIN}&c=ABCD') }),
  pairs('no code', [], { engine: pairEngine('a=lo:127.0.0.1&p={GATEWAY}&f={PIN}') }),
  pairs('a port that is too large', [], { engine: pairEngine('a=lo:127.0.0.1&p=70000&f={PIN}&c=ABCD') }),
  pairs('a negative port', [], { engine: pairEngine('a=lo:127.0.0.1&p=-5&f={PIN}&c=ABCD') }),
  pairs('a port with a fraction', [], { engine: pairEngine('a=lo:127.0.0.1&p=4630.5&f={PIN}&c=ABCD') }),
  pairs('a wrong port and no address', [], { engine: pairEngine('a=&p=70000&f={PIN}&c=ABCD') }),
  pairs('another certificate', [], { engine: pairEngine(`a=lo:127.0.0.1&p={GATEWAY}&f=${'0'.repeat(64)}&c=ABCD`) }),
  pairs('a refused code', [], { gateway: pairGateway({ status: 403, body: '{"error":"This code is over."}' }) }),
  pairs('a refusal with an empty text', [], { gateway: pairGateway({ status: 429, body: '{"error":""}' }) }),
  pairs('a refusal with no JSON', [], { gateway: pairGateway({ status: 502, body: '' }) }),
  pairs('a bad reply, and the new device goes', [], { gateway: pairGateway({ status: 200, body: '{"deviceId":"x"}' }),
    engine: pairEngine(GOOD_LINK, [[{ id: 'e'.repeat(12), name: 'Claude connector' }], [{ id: 'e'.repeat(12), name: 'Claude connector' }, { id: 'd'.repeat(12), name: 'Claude connector' }, { id: 'f'.repeat(12), name: 'My phone' }]]) }),
  pairs('a device ID that is a list', [], { gateway: pairGateway({ status: 200, body: json({ deviceId: ['d'.repeat(12)], token: 'd'.repeat(43) }) }) }),
  pairs('the engine refuses the rights', [], { engine: { ...pairEngine(), [`POST /api/phone/devices/${'d'.repeat(12)}/permissions`]: [{ status: 500, body: '{"error":""}' }] } }),
  pairs('a state folder that is a file', [], { files: { state: 'x' } }),
  // unpair
  { name: 'unpair: one label', args: ['unpair', '--name', 'b'], files: { [CONFIG]: configText(three), [USAGE]: json({ schema: 1, labels: { b: {}, work: {} } }),
    'state/asb/connector-inbox/b.json': '{}', 'state/asb/connector-inbox/work.json': '{}', 'state/asb/duet/b.json': '{}' }, engine: phone(device('a'), device('b')),
  },
  { name: 'unpair: all in the order of the file', args: ['unpair', '--all'], files: { [CONFIG]: configText({ ...three, 10: entry('d'), 9: entry('e') }) }, engine: { ...phone(device('c'), device('b')),
    [`POST /api/phone/devices/${'c'.repeat(12)}/revoke`]: [{ status: 200, body: '{}' }], [`POST /api/phone/devices/${'b'.repeat(12)}/revoke`]: [{ status: 200, body: '{}' }] } },
  { name: 'unpair: all --json', args: ['unpair', '--all', '--json'], files: { [CONFIG]: configText(three, { publicUrl: 'https://saved.test' }) }, engine: phone() },
  { name: 'unpair: the engine refuses one', args: ['unpair', '--all'], files: { [CONFIG]: configText(three) }, engine: { ...phone(device('c'), device('b')),
    [`POST /api/phone/devices/${'b'.repeat(12)}/revoke`]: [{ status: 200, body: '{}' }], [`POST /api/phone/devices/${'c'.repeat(12)}/revoke`]: [{ status: 500, body: '{"error":"ASB cannot save phone settings."}' }] } },
  { name: 'unpair: the inbox is a folder', args: ['unpair', '--name', 'work'], files: { [CONFIG]: configText(three), [USAGE]: json({ schema: 1, labels: { work: { requestCount: 1 } } }) },
    folders: ['state/asb/connector-inbox/work.json'], engine: phone() },
  { name: 'unpair: the old duet folder is a file', args: ['unpair', '--name', 'work', '--json'], files: { [CONFIG]: configText(three), 'state/asb/duet': 'x' }, engine: phone() },
  { name: 'unpair: a device ID that is a number, and one that is a list', args: ['unpair', '--all'], files: { [CONFIG]: configText({ n: entry('a', { deviceId: 123456789012 }), l: entry('b', { deviceId: ['b'.repeat(12)] }) }) },
    engine: { ...phone({ id: 123456789012 }, { id: 'b'.repeat(12) }), 'POST /api/phone/devices/123456789012/revoke': [{ status: 200, body: '{}' }] } },
  { name: 'unpair: an events file that is a folder', args: ['unpair', '--name', 'work'], files: { [CONFIG]: configText(three) }, folders: ['state/asb/connector-events.json'], engine: phone() },
  { name: 'unpair: no engine', args: ['unpair', '--all'], files: { [CONFIG]: configText(three) } },
  { name: 'unpair: no label', args: ['unpair', '--all'], files: { [CONFIG]: configText({}) } },
  { name: 'unpair: an unknown label', args: ['unpair', '--name', 'gone'], files: { [CONFIG]: configText(three) } },
  // list
  { name: 'list: sorted', args: ['list'], files: { [CONFIG]: configText(three) }, engine: phone(device('a', { message: false }), device('c'), device('c', { message: 'x' })) },
  { name: 'list: --json', args: ['list', '--json'], files: { [CONFIG]: service(configText(three)), [USAGE]: json({ schema: 1, labels: { work: { lastRequestAtMs: 5, requestCount: 2, lastClient: 'Claude \ud800' }, default: { lastClient: 'openai-mcp' } } }) },
    engine: phone(device('a', { message: undefined }), device('b')), service: { status: 404, body: '' } },
  { name: 'list: a device with no message right', args: ['list'], files: { [CONFIG]: configText({ default: entry('a') }) }, engine: phone(device('a', { message: undefined })) },
  { name: 'list: no engine, and nothing on the port', args: ['list', '--json'], files: { [CONFIG]: configText(three).replace('1048', '{CLOSED}') } },
  { name: 'list: the engine ends the connection', args: ['list'], files: { [CONFIG]: configText(three) }, engine: { 'GET /api/phone': ['close'] } },
  { name: 'list: devices that are no list', args: ['list'], files: { [CONFIG]: configText(three) }, engine: { 'GET /api/phone': [{ status: 200, body: '{"devices":7}' }] } },
  { name: 'list: values that are no text', args: ['list', '--json'], files: { [CONFIG]: configText({ n: entry('a', { deviceId: 123456789012 }), l: entry('b', { deviceId: ['b'.repeat(12)] }) }).replace('1048', '{CLOSED}') }, engine: phone({ id: 123456789012 }, { id: 'b'.repeat(12) }) },
  { name: 'list: a bad file', args: ['list', '--json'], files: { [CONFIG]: '{"schema":2' } },
  { name: 'list: a folder', args: ['list'], folders: [CONFIG] },
  { name: 'list: a value that no text can be', args: ['list'], files: { [CONFIG]: configText({ default: entry('a', { deviceId: { toString: 1 } }) }) } },
  // check
  checks('all is right on this PC'), checks('text', { args: ['check'], files: { [CONFIG]: service(configText({ default: entry('a') })), [USAGE]: json({ schema: 1, labels: { default: { lastRequestAtMs: 1_700_000_000_000 } } }) } }),
  checks('a time that is no date', { files: { [CONFIG]: service(configText({ default: entry('a') })), [USAGE]: json({ schema: 1, labels: { default: { lastRequestAtMs: 8.64e15 + 2 } } }) } }),
  checks('the last date', { files: { [CONFIG]: service(configText({ default: entry('a') })), [USAGE]: json({ schema: 1, labels: { default: { lastRequestAtMs: 8.64e15 } } }) } }),
  checks('no answer in time', { service: 'silent' }), checks('nothing listens', { service: null, files: { [CONFIG]: configText({ default: entry('a') }).replace('1048', '{CLOSED}') } }),
  checks('no tool list', { service: { status: 200, body: '{"result":{"tools":{}}}' } }), checks('another status', { service: { status: 500, body: '' } }),
  checks('a reply that is too long', { service: { status: 200, body: TOOLS, spaces: 400 * 1024 } }), checks('no engine', { engine: null }),
  checks('a removed device', { engine: phone() }), checks('a device with no message right', { engine: phone(device('a', { message: undefined })) }),
  checks('a secret in a list', { files: { [CONFIG]: service(configText({ default: entry('a', { secret: [letters('a')] }) })) } }),
  checks('a public address with an own certificate', publicOne({ certificate: 'self', status: 200, body: TOOLS })),
  checks('a public address with one certificate of a chain', publicOne({ certificate: 'good', status: 200, body: TOOLS }, 'https://localhost:{PUBLIC}')),
  checks('a public address with no TLS', publicOne('plain')), checks('a public address that nobody serves', publicOne(null, 'https://127.0.0.1:{CLOSED}')),
  { name: 'check: all labels', args: ['check', '--json'], files: { [CONFIG]: service(configText(three)) }, service: { status: 200, body: TOOLS }, engine: phone(device('a'), device('b')) },
  { name: 'check: no file', args: ['check'] }, { name: 'check: an unknown label', args: ['check', '--name', 'x'], files: { [CONFIG]: configText(three) } },
  // url, rotate, rename, public-url
  { name: 'url', args: ['url', '--name', 'b'], files: { [CONFIG]: configText(three) } },
  { name: 'url: a secret in a list, and a saved address', args: ['url', '--json'], files: { [CONFIG]: configText({ default: entry('a', { secret: [letters('a')] }) }, { publicUrl: 'https://saved.test:8443' }) } },
  { name: 'rotate', args: ['rotate', '--name', 'b', '--json'], files: { [CONFIG]: configText(three, { publicUrl: null }) } },
  { name: 'rotate: no name', args: ['rotate'] },
  { name: 'rename', args: ['rename', '--name', 'b', '--app', 'other', '--title', '  Two   words '], files: { [CONFIG]: configText(three) } },
  { name: 'rename: --json', args: ['rename', '--name', 'work', '--title', 'New', '--json'], files: { [CONFIG]: configText(three) } },
  { name: 'public-url: save', args: ['public-url', 'HTTPS://Saved.Test:443/'], files: { [CONFIG]: configText(three) } },
  { name: 'public-url: a null address goes', args: ['public-url', '--clear', '--json'], files: { [CONFIG]: configText(three, { publicUrl: null }) } },
  { name: 'public-url: the file with nothing in it goes', args: ['public-url', '--clear'], files: { [CONFIG]: configText({}, { publicUrl: 'https://saved.test' }) } },
  { name: 'public-url: no origin', args: ['public-url', 'https://saved.test/x'] },
  // send
  { name: 'send', args: ['send', '--name', 'b', '--from', '  My  session ', 'Hello'], files: { [CONFIG]: configText(three) } },
  { name: 'send: stdin with a byte order mark and a bad byte', args: ['send', '-'], stdin: '\xef\xbb\xbfOne\xff\r\ntwo\n', files: { [CONFIG]: configText(three) } },
  { name: 'send: an empty text', args: ['send', ' '], files: { [CONFIG]: configText(three) } }, { name: 'send: an unknown label', args: ['send', '--name', 'x', 'y'], files: { [CONFIG]: configText(three) } },
  { name: 'send: the inbox folder is a file', args: ['send', 'x'], files: { [CONFIG]: configText(three), 'state/asb/connector-inbox': 'x' } },
  // run stops before it listens
  { name: 'run: no file', args: ['run'], files: { 'state/asb/duet/a.json': '{}' } }, { name: 'run: the old duet folder is a file', args: ['run'], files: { 'state/asb/duet': 'x' } },
  // arguments
  ...[[], ['x'], ['--json'], ['list', 'x'], ['pair', '--name', 'A'], ['pair', '--app', 'x'], ['pair', '--title', 'a\tb', '--json'], ['pair', '--port', '80'], ['pair', '--port', '65536'], ['pair', '--name', 'a', '--name', 'b'],
    ['unpair', '--all', '--name', 'b'], ['public-url', '--clear', 'x'], ['tunnel'], ['tunnel', 'x', '--json'], ['send', 'a', 'b'], ['send', '--from'], ['rename'], ['pair', '--title', '--json']].map((args) => ({ name: `arguments: ${args.join(' ')}`, args })),
];

// ---- Requests to the MCP server. ----
const NOW = 1_766_000_000_000;
const VERSION = 'io.modelcontextprotocol/protocolVersion';
const rpc = (method, params, extra = {}) => json({ jsonrpc: '2.0', id: 1, method, ...(params === undefined ? {} : { params }), ...extra });
const legacy = (method, params, headers = {}) => ({ headers, body: rpc(method, params) });
const modern = (method, params = {}, headers = {}) => ({ headers: { 'mcp-protocol-version': '2026-07-28', 'mcp-method': method, ...headers }, body: rpc(method, { ...params, _meta: { [VERSION]: '2026-07-28' } }) });
const tool = (name, args) => legacy('tools/call', { name, arguments: args });
const CALLBACK = 'https://connectors.api.openai.com/cb';
const KEY = `whsec_${'A'.repeat(32)}`;
const subscribe = (delivery = {}, extra = {}) => legacy('events/subscribe', { name: 'inbox.message', delivery: { mode: 'webhook', url: CALLBACK, secret: KEY, ...delivery }, ...extra });
const ownerOf = (letter) => createHash('sha256').update(letters(letter)).digest('hex');
const saved = (url, letter = 'a', extra = {}) => ({ label: 'default', owner: ownerOf(letter), name: 'inbox.message', url, secret: KEY, refreshBeforeMs: NOW + 1000, ...extra });
const ID = (digit) => `sub_${digit.repeat(32)}`;
const board = (threads, extra = {}) => ({ '/phone/v1/dashboard': { status: 200, body: json({ threads }) }, '/phone/v1/hello': { status: 200, body: '{}' }, ...extra });

async function server({ name, config = configText(three), store, replies = board([]), requests }) {
  const home = path.join(root, String(folders += 1));
  await fs.mkdir(home, { recursive: true });
  const [eventsFile, usageFile] = [`${home}/events.json`, `${home}/usage.json`];
  if (store === 'folder') await fs.mkdir(eventsFile);
  else if (store !== undefined) await fs.writeFile(eventsFile, store);
  const asked = [];
  const logs = [];
  const value = JSON.parse(config);
  const made = createConnector(() => value, { version: '1.2.3', now: () => NOW, inboxDir: `${home}/inbox`, usageFile, eventsFile, onEventsLog: (line) => logs.push(line),
    onUsageError: () => logs.push('usage'),
    timers: { setTimeout: () => ({ unref() {} }), clearTimeout() {} },
    request: async (gateway, route, options = {}) => {
      asked.push([gateway.token, route, options.method ?? 'GET', options.body === undefined ? null : json(options.body).replace(/"messageId":"[0-9a-f]{32}"/, '"messageId":"{ID}"')]);
      const reply = replies[route] ?? { status: 404, body: '{"error":"No route."}' };
      if (reply.error) throw Object.assign(new Error(reply.error), { sent: reply.sent });
      let body = null;
      try { body = JSON.parse(reply.body); } catch {}
      return { status: reply.status, body };
    },
    eventsPost: async (url, { headers, body }) => {
      logs.push(`POST ${json(url)} ${Object.keys(headers)} ${headers['X-MCP-Subscription-Id']}`);
      return { status: 200, body: json({ challenge: JSON.parse(body).challenge }) };
    } });
  const port = await listen(made);
  const results = [];
  for (const { method = 'POST', path: target = `/mcp/${letters('a')}`, headers = {}, body: start = '', spaces = 0 } of requests) {
    const body = start + ' '.repeat(spaces);
    const head = [`${method} ${target} HTTP/1.1`, 'host: asb', 'connection: close', ...Object.entries(headers).map(([key, text]) => `${key}: ${text}`), `content-length: ${Buffer.byteLength(body)}`];
    const chunks = [];
    await new Promise((resolve, reject) => {
      const socket = net.connect(port, '127.0.0.1', () => socket.write(`${head.join('\r\n')}\r\n\r\n${body}`));
      socket.on('data', (chunk) => chunks.push(chunk)).on('error', reject).on('close', resolve);
    });
    results.push(Buffer.concat(chunks).toString('utf8').replace(/\r\nDate: [^\r]+/, '\r\nDate: {DATE}'));
  }
  await close(made);
  // The save at the close goes on after the callback, and nothing tells its end.
  await delay(100);
  const read = (file) => fs.readFile(file, 'utf8').catch((error) => error.code);
  return { name, config, store, replies, requests, results, asked, logs, eventsAfter: await read(eventsFile), usageAfter: await read(usageFile) };
}

const LONE = '\ud800';
const names = ['x', ['board'], [1, [2, null]], [], [null], { a: 1 }, { toString: 1 }, [{ toString: 1 }], null, undefined, `a${LONE}`, [`${LONE}`, LONE], 1e21, true, 'duet_sync', 'constructor'];
const SERVERS = [
  { name: 'paths, methods, and origins', requests: [{ path: '/' }, { path: `/mcp/${letters('z')}` }, { path: `/mcp/${letters('a')}?x=1`, body: rpc('ping') }, { path: `/mcp/${letters('a')}/`, body: rpc('ping') }, { method: 'GET' }, { method: 'DELETE' }, { method: 'HEAD' },
    { headers: { origin: 'https://example.com' }, body: rpc('ping') }, { headers: { origin: 'https://claude.ai' }, body: rpc('ping') }, { headers: { origin: '' }, body: rpc('ping') }] },
  { name: 'bodies', requests: [{ body: '' }, { body: '{' }, { body: '[]' }, { body: 'null' }, { body: '{"jsonrpc":"2.0"}' }, { body: '{"jsonrpc":"1.0","method":"ping","id":1}' }, { body: '{"jsonrpc":"2.0","method":"ping"}' },
    ...['null', '"a"', '1.50', '{"b":1,"1":2}', '"\\ud800"'].map((id) => ({ body: `{"jsonrpc":"2.0","method":"ping","id":${id}}` })), { body: rpc('ping', [1]) }, { body: rpc('none') }, { body: rpc('ping'), spaces: 256 * 1024 - rpc('ping').length },
    { body: '', spaces: 256 * 1024 + 1 }] },
  { name: '20 wrong paths', requests: [...Array.from({ length: 20 }, (_, number) => ({ path: `/mcp/${number}`, headers: { 'x-forwarded-for': '1.1.1.1, 2.2.2.2' } })), { headers: { 'x-forwarded-for': '2.2.2.2' }, body: rpc('ping') },
    { headers: { 'x-forwarded-for': '1.1.1.1' }, body: rpc('ping') }] },
  { name: 'the headers of the modern version', requests: [modern('ping'), modern('server/discover'), modern('initialize'), modern('tools/list'), modern('events/list'), modern('none'), modern('ping', {}, { 'mcp-method': 'x' }),
    { headers: { 'mcp-protocol-version': '2026-07-28' }, body: rpc('ping') }, { body: rpc('ping', { _meta: { [VERSION]: '' } }) }, { body: rpc('ping', { _meta: { [VERSION]: '2026-07-28' } }) },
    { headers: { 'mcp-protocol-version': '2026-07-28' }, body: rpc('', { _meta: { [VERSION]: '2026-07-28' } }) },
    { headers: { 'mcp-protocol-version': '2027-01-01' }, body: rpc('ping', { _meta: { [VERSION]: '2027-01-01' } }) },
    ...['board', 'x', '=?base64?Ym9hcmQ=?=', '=?base64?Ym9hcmQ?=', '=?base64?Ym9h cmQ=?=', '=?base64?Ym9h*cmQ====?=', '=?base64?Ym9hcmQ=Ym9h?=', '=?base64??=', '=?base64?='].map((header) => modern('tools/call', { name: 'board' }, { 'mcp-name': header })),
    modern('tools/call', { name: '' }), modern('tools/call', { name: '\u00ff\u00fe>' }, { 'mcp-name': '=?base64?w7_Dvj4?=' }), modern('tools/call', {}, {}), modern('tools/call', { name: 'none' }, { 'mcp-name': 'none' }), modern('tools/call', { name: 'inbox', arguments: {} }, { 'mcp-name': 'inbox' })] },
  { name: 'initialize, and the usage file', requests: [legacy('initialize', { protocolVersion: '2025-03-26', clientInfo: { name: ` a${LONE}  b ` } }), legacy('initialize', { protocolVersion: 'x' }, { 'x-asb-connector-check': '1' }),
    legacy('ping', {}, { 'x-asb-connector-check': '' }), { ...legacy('initialize'), path: `/mcp/${letters('c')}` }, { ...legacy('initialize', { clientInfo: { name: letters('c') } }), path: `/mcp/${letters('b')}` }] },
  { name: 'unknown tool names', requests: names.map((called) => legacy('tools/call', { name: called })) },
  { name: 'arguments that are a list', requests: [tool('inbox', [1]), tool('inbox', []), tool('inbox', null), tool('inbox', 'x'), tool('board', [1]), tool('ack_inbox', [1]), tool('message_account', ['x']), tool('send_message', [1]), tool('open_session', [1])] },
  { name: 'values of the file that are no text', config: configText({ default: entry('a', { token: ['a'.repeat(43)], secret: [letters('a')], fingerprint: ['a'.repeat(64)] }), n: entry('b', { deviceId: 123456789012 }) }, { publicUrl: null }),
    requests: [tool('board', {}), subscribe(), legacy('events/unsubscribe', { name: 'inbox.message', delivery: { url: CALLBACK } })] },
  { name: 'the board', replies: board([{ id: 'w', state: 'working', pending: true }, { id: 'v', state: 'working', updatedAtMs: 5 }, { id: 'a', title: `x${LONE}`, projectName: 'p', providerLabel: 'C', sourceLabel: `S${LONE}` }, { id: ['l', null, 2] }, { id: 'z', archived: true }, null]),
    requests: [tool('board', {}), { ...tool('board', {}), path: `/mcp/${letters('b')}` }] },
  { name: 'a board with a bad date', replies: board([{ id: 'w', updatedAtMs: 1e300 }]), requests: [tool('board', {})] },
  { name: 'a board with an ID that no text can be', replies: board([{ id: { toString: 1 } }]), requests: [tool('board', {}), tool('open_session', { session_id: 'x' })] },
  ...[{ status: 500, body: `{"error":"a${'\\ud800'}"}` }, { status: 401, body: '{"error":"x"}' }, { status: 503, body: '{"error":""}' }, { status: 200, body: 'null' }, { status: 200, body: '{"threads":7}' }, { error: 'connect ECONNREFUSED', sent: false }]
    .map((reply) => ({ name: `a board that answers ${json(reply)}`, replies: { '/phone/v1/dashboard': reply }, requests: [tool('board', {}), tool('open_session', { session_id: 'x' }), tool('send_message', { session_id: 'asb:x', text: 'y' }), tool('inbox', {})] })),
  { name: 'open_session', replies: board([{ id: 'a b/c', canOpen: true }, { id: `x${LONE}`, canResume: true, reference: 'asb:lone' }, { id: 'm:1', canOpen: true }, { id: 'far', remote: true, canOpen: true }, { id: 'no' }, { id: 'twin', reference: 'asb:t' }, { id: 'twin2', compactReference: 'asb:t' },
    { id: 7, canOpen: true }, { id: 'bad', canOpen: true }, { id: 'app', canOpen: true, canMessage: true, provider: 'claude-desktop-code', surface: 'app' }],
  { '/phone/v1/threads/a%20b%2Fc/open': { status: 200, body: '{"opened":true}' }, '/phone/v1/threads/7/open': { status: 200, body: '{}' }, '/phone/v1/threads/bad/open': { status: 500, body: '{"error":"e","detail":"d\\ud800"}' }, '/phone/v1/threads/app/open': { status: 200, body: '{"opened":true}' } }),
  requests: [...['a b/c', '7', 'bad', 'app', 'm:1', 'far', 'no', 'none', '', LONE, 'asb:lone', 'asb:t', 'asb:none', 'x'.repeat(512), 'x'.repeat(513)].map((session) => tool('open_session', { session_id: session })), tool('open_session', { session_id: 7 }),
    // 6 resumes an hour: an ID that cannot go into a path never uses a slot.
    ...Array.from({ length: 7 }, () => tool('open_session', { session_id: 'asb:lone' }))] },
  { name: 'send_message', replies: board([{ id: 'r 1', reference: 'asb:r' }, { id: 'app', provider: 'claude-desktop-code', surface: 'app' }], { '/phone/v1/threads/r%201/message': { status: 200, body: '{}' }, '/phone/v1/threads/app/message': { status: 409, body: '{"error":"Open the session on the PC to send a message."}' },
    '/phone/v1/threads/other/message': { status: 409, body: '{"error":"Open the session on the PC to send a message."}' }, '/phone/v1/threads/off/message': { status: 404, body: '{}' }, '/phone/v1/threads/no/message': { status: 403, body: '{"error":"No\\udc00"}' },
    '/phone/v1/threads/late/message': { error: 'late', sent: true }, '/phone/v1/threads/early/message': { error: 'early', sent: false }, '/phone/v1/threads/big/message': { status: 413, body: '{"error":"Too long."}' }, '/phone/v1/threads/down/message': { status: 502, body: 'null' } }),
  requests: ['r 1', 'asb:r', 'app', 'other', 'off', 'no', 'late', 'early', 'big', 'down', 'asb:none', LONE, ''].map((session) => tool('send_message', { session_id: session, text: ` t${LONE}\n` })).concat(tool('send_message', { session_id: 'app', text: ' \n' })) },
  { name: 'message_account', requests: [tool('message_account', { account: 'work', text: 'Hi' }), tool('message_account', { account: 'default', text: 'Hi' }), tool('message_account', { account: 'none', text: 'Hi' }), tool('message_account', { account: 'Work', text: 'Hi' }),
    tool('message_account', { account: 'work', text: `a${LONE}` }), tool('message_account', { account: 'work', text: 'a\u0007' }), tool('ack_inbox', { through: -1 }), tool('ack_inbox', { through: 1.5 })] },
  { name: 'callbacks', requests: [subscribe(), subscribe({ url: 'HTTPS://connectors.api.openai.com/cb' }), subscribe({ url: ` ${CALLBACK}\n` }), subscribe({ url: 'https:connectors.api.openai.com/cb' }), subscribe({ url: `${CALLBACK}?${LONE}` }),
    subscribe({ url: `${CALLBACK}#7`, secret: `${KEY}==` }), subscribe({ url: 7 }), subscribe({ url: 'https://connectors.api.openai.com:444/' }), subscribe({ secret: 'x' }), subscribe({ mode: 'poll' }), subscribe({}, { name: 'x' }), subscribe({}, { arguments: [] }), subscribe({}, { arguments: {}, ttlMs: 1.5 }),
    legacy('events/subscribe'), legacy('events/unsubscribe', { name: 'inbox.message', delivery: { url: `${CALLBACK}?${LONE}` } }), legacy('events/unsubscribe', { name: 'x' }), modern('events/subscribe', { name: 'x' })] },
  { name: 'five subscriptions', store: json({ schema: 1, subscriptions: Object.fromEntries(['1', '2', '3', '4', '5'].map((digit) => [ID(digit), saved(`${CALLBACK}${digit}`)])), notified: { default: 3 } }), requests: [subscribe(), { ...subscribe(), path: `/mcp/${letters('b')}` }] },
  { name: 'what is over goes', store: json({ schema: 1, subscriptions: { [ID('1')]: saved(CALLBACK, 'b'), [ID('2')]: saved('https://other.test/'), [ID('3')]: saved(CALLBACK, 'a', { refreshBeforeMs: NOW - 1 }), [ID('4')]: saved(CALLBACK, 'a', { label: 'gone' }), [ID('5')]: saved(CALLBACK, 'a', { refreshBeforeMs: NOW }),
    [ID('6')]: saved(CALLBACK, 'a', { secret: 'x' }), sub_x: saved(CALLBACK), [ID('A')]: saved(CALLBACK) }, notified: { gone: 1, default: 3, work: -1, b: 1.5, Bad: 1 } }), requests: [subscribe()] },
  ...[['a store that is a folder', 'folder'], ['a store that is no JSON', 'x'], ['a store with no marks', json({ schema: 1, subscriptions: { [ID('1')]: saved(CALLBACK) } })], ['a store whose marks are a list', json({ schema: 1, subscriptions: { [ID('1')]: saved(CALLBACK) }, notified: [] })],
    ['a store whose subscriptions are a list', json({ schema: 1, subscriptions: [], notified: { default: 7 } })], ['a store of another schema', json({ schema: 2, subscriptions: {}, notified: { default: 7 } })]]
    .map(([name, store]) => ({ name, store, requests: [legacy('events/unsubscribe', { name: 'inbox.message', delivery: { url: CALLBACK } }), subscribe()] })),
];

// ---- The commands that run Tailscale. ----
const FUNNEL = (host, port = 1048, more = {}) => ({ Web: { [host]: { Handlers: { '/': { Proxy: `http://127.0.0.1:${port}` } } } }, ...more });
const RUNNING = '{"BackendState":"Running"}';
const DEBIAN = 'ID=debian\nVERSION_CODENAME="trixie"\n';
const missing = { code: 'ENOENT' };
const failed = (stderr, stdout = '') => ({ message: 'Command failed', stderr, stdout });
const status = (data, ...more) => ['1.90.2\n  x', RUNNING, typeof data === 'string' ? data : json(data), ...more];
const LOGIN = 'https://login.tailscale.com';

async function tunnel({ name, args, config, osRelease = DEBIAN, user = 'owner', platform = 'linux', replies }) {
  const home = path.join(root, String(folders += 1));
  await fs.mkdir(`${home}/asb`, { recursive: true });
  await fs.writeFile(`${home}/asb/connector.json`, config ?? configText({}));
  const [calls, lines] = [[], []];
  // The order of the prints and the programs counts: the user sees the plan before a password prompt.
  const exec = async (file, list, { timeoutMs }) => {
    lines.push(`run ${file}`);
    const reply = replies[calls.length] ?? '';
    calls.push([file, ...list, timeoutMs]);
    if (typeof reply === 'string') return { stdout: reply, stderr: '' };
    throw Object.assign(new Error(reply.message ?? 'x'), { stdout: '', stderr: '', ...reply });
  };
  const code = await main(args, { env: { HOME: home, XDG_CONFIG_HOME: home, PATH: home }, platform, exec, osRelease, user, print: (line) => lines.push(`out ${line}`), printError: (line) => lines.push(`err ${line}`) });
  return { name, args, config: config ?? configText({}), osRelease, user, platform, replies, code, calls, lines: lines.map((line) => line.replace(home, '{HOME}')) };
}
const funnels = [{}, FUNNEL('pc.test:443'), FUNNEL('pc.test:8443'), FUNNEL('pc.test:10000'), FUNNEL('pc.test:444'), FUNNEL('PC.Test:443'), FUNNEL('bad host:443'), FUNNEL('pc.test:443', 1049), { ...FUNNEL('pc.test:443', 1048, { TCP: { 443: { HTTPS: true } } }) },
  FUNNEL('pc.test:443', 1048, { TCP: { 443: null } }), FUNNEL('pc.test:443', 1048, { TCP: { 443: {} } }), FUNNEL('pc.test:443', 1048, { TCP: { 443: { HTTPS: 1 }, 8443: false, 10000: 0 } }), { TCP: { 443: { HTTPS: true }, 8443: 1 } }, { TCP: null, Web: null, Foreground: null }, { TCP: [] }, { Web: 7 }, { Foreground: { a: null } },
  { Foreground: { a: { TCP: { 443: {} } }, b: { Web: { 'x:8443': {} } } } }, { Foreground: { a: { TCP: { 443: 0 }, Web: null }, b: 7 } }, { Web: { 'a:443': null, 'pc.test:443': { Handlers: { '/': { Proxy: 'http://127.0.0.1:1048' }, '/x': {} } } } }, { Web: { 'a:443': { Handlers: { '/': null } } } }];
const TUNNELS = [
  ...funnels.map((data) => ({ name: `status of ${json(data)}`, args: ['tunnel', 'status', '--json'], replies: status(data) })),
  ...['1.90.2', 'v1.90.2', '1.90', '1.90.2-dev', '1.90.2x', '1.90.2_1', '1.90.2é', ' 1.90.2', '', '01.2.3 x'].map((text) => ({ name: `version ${json(text)}`, args: ['tunnel', 'status', '--json'], replies: [text, '{"BackendState":"NeedsLogin"}'] })),
  ...['{}', 'x', '{"BackendState":""}', '{"BackendState":7}', '{"BackendState":["Running"]}', '{"BackendState":null}', 'null', '{"BackendState":"Stopped"}'].map((text) => ({ name: `state ${text}`, args: ['tunnel', 'status'], replies: ['1.2.3', text] })),
  { name: 'a state on stdout of an error', args: ['tunnel', 'status'], replies: ['1.2.3', failed('', '{"BackendState":"NeedsLogin"}')] }, { name: 'an error with no state', args: ['tunnel', 'status'], replies: ['1.2.3', failed('x')] },
  { name: 'a version that fails', args: ['tunnel', 'status'], replies: [failed('x')] },
  ...[failed('Access denied'), failed('x'), { message: 'use SUDO here' }, 'sudo: no', 'must be root', 'not JSON'].map((reply) => ({ name: `funnel status ${json(reply)}`, args: ['tunnel', 'status', '--json'], replies: ['1.2.3', RUNNING, reply] })),
  ...['  Candidate: 1.2', 'Candidate: (none)', 'Candidate:\n  1.2', 'Candidate:\n  (none)', '\u0085Candidate: 1', '\ufeffCandidate: 1', 'x Candidate: 1', 'x\u2028Candidate: 1', 'Candidate:'].map((text) => ({ name: `apt ${json(text)}`, args: ['tunnel', 'plan', '--json'], replies: [missing, text, missing, missing, ''] })),
  ...[DEBIAN, 'ID=ubuntu\nVERSION_CODENAME=noble', 'ID=debian', 'ID=fedora', 'ID=\'fedora\'', 'ID="fedora', 'ID=arch', '', 'ID=debian\r\nVERSION_CODENAME=trixie\r\n', 'ID=debian\u2028', 'ID=', 'ID=a b', 'ID=..', 'ID=debian\nID=fedora', 'XID=debian', 'ID=""'].map((osRelease) => ({ name: `release ${json(osRelease)}`, args: ['tunnel', 'plan', '--json'], osRelease,
    replies: [missing, missing, missing, missing, 'curl 8'] })),
  { name: 'dnf', args: ['tunnel', 'plan', '--json'], replies: [missing, missing, 'x'] }, { name: 'pacman', args: ['tunnel', 'plan'], replies: [missing, missing, missing, 'x'] }, { name: 'no curl', args: ['tunnel', 'plan'], replies: [missing, missing, missing, missing, missing] },
  { name: 'no curl for a setup', args: ['tunnel', 'setup'], replies: [missing, missing, missing, missing, missing] },
  { name: 'install in text', args: ['tunnel', 'setup'], replies: [missing, 'Candidate: 1', '', '1.2.3', failed('')] }, { name: 'install fails', args: ['tunnel', 'setup'], replies: [missing, 'Candidate: 1', failed('SECRET')] },
  { name: 'two install steps', args: ['tunnel', 'setup'], osRelease: 'ID=fedora', replies: [missing, missing, missing, missing, '', '', '1.2.3', failed('')] },
  ...[`Open ${LOGIN}/a/b\n`, `See ${LOGIN}/ or ${LOGIN}/a/1 now`, `${LOGIN}/a"b`, `${LOGIN}/`, `<${LOGIN}/x\u0085y>`, `${LOGIN}/x\ufeffy`, ''].map((text) => ({ name: `sign-in ${json(text)}`, args: ['tunnel', 'setup', '--json'], replies: ['1.2.3', '{"BackendState":"NeedsLogin"}', failed(text), '1.2.3', failed('')] })),
  { name: 'sign-in works', args: ['tunnel', 'setup'], replies: ['1.2.3', '{"BackendState":"NeedsLogin"}', '', '1.2.3', RUNNING, '{}'] }, { name: 'operator', args: ['tunnel', 'setup'], replies: ['1.2.3', RUNNING, failed('Access denied'), '', ...status({})] },
  { name: 'funnel', args: ['tunnel', 'setup'], replies: [...status(FUNNEL('pc.test:443', 9)), '', ...status(FUNNEL('pc.test:8443'))] }, { name: 'funnel needs a login', args: ['tunnel', 'setup'], replies: [...status({}), `x ${LOGIN}/f y`] },
  { name: 'no free port', args: ['tunnel', 'setup'], replies: status({ TCP: { 443: 1, 8443: 1, 10000: 1 } }) }, { name: 'done', args: ['tunnel', 'setup'], replies: status(FUNNEL('pc.test:10000')) }, { name: 'done with --json', args: ['tunnel', 'setup', '--json'], replies: status(FUNNEL('pc.test:10000')) },
  { name: 'stop', args: ['tunnel', 'stop'], replies: [...status(FUNNEL('pc.test:8443')), ''] }, { name: 'stop fails', args: ['tunnel', 'stop'], replies: [...status(FUNNEL('pc.test:8443')), failed('SECRET')] }, { name: 'stop of the first of two', args: ['tunnel', 'stop'], replies: [...status({ Web: { ...FUNNEL('pc.test:8443').Web, ...FUNNEL('pc.test:443').Web } }), ''] }, { name: 'nothing to stop', args: ['tunnel', 'stop'], replies: status({}) },
  { name: 'another mapping', args: ['tunnel', 'stop'], replies: status({ Web: { ...FUNNEL('a.test:443').Web, ...FUNNEL('b.test:443', 9).Web } }) },
  ...['a;b', '-a', 'A', '', '_a', 'a'.repeat(32), 'a'.repeat(33)].map((user) => ({ name: `user ${json(user)}`, args: ['tunnel', 'plan', '--json'], user, replies: ['1.2.3', '{"BackendState":"NeedsLogin"}'] })),
  ...['win32', 'darwin'].flatMap((platform) => ['status', 'plan', 'setup', 'stop'].map((action) => ({ name: `${platform} ${action}`, args: ['tunnel', action], platform, replies: [] }))),
  { name: 'the engine port', args: ['tunnel', 'status'], config: json({ schema: 2, port: 4629, connectors: {} }), replies: [] }, { name: 'a bad file', args: ['tunnel', 'status'], config: '{', replies: [] },
  ...[...funnels, 'x'].map((data) => ({ name: `address of ${json(data)}`, args: ['public-url', '--json'], replies: [typeof data === 'string' ? data : json(data)] })), { name: 'address with no Tailscale', args: ['public-url'], replies: [missing] },
  { name: 'address of the engine port', args: ['public-url'], config: json({ schema: 2, port: 4629, connectors: {} }), replies: [] },
];

// ---- One function each. ----
const CONFIGS = [
  ...[configText(three), configText({}), '{}', 'null', '[]', '7', '', '\ufeff{}', json({ schema: 1, port: 4700, ...entry('a') }), json({ schema: 1 }), json({ schema: 1, port: 80, ...entry('a') }), json({ schema: '2', port: 1048, connectors: {} })],
  '{"schema":2.0,"port":5000,"port":4.631e3,"connectors":{}}', `\ufeff${configText({})}`,
  ...[null, 'https://a.test', 'https://a.test/', 'http://a.test', 7, '', ['https://a.test'], 'https://a.test:443', 'https://a.test:8443', 'https://A.test', false].map((publicUrl) => configText({}, { publicUrl })),
  ...[1023, 1024, 65535, 65536, 1048.5, '1048', null].flatMap((port) => [json({ schema: 2, port, connectors: {} }), configText({ a: entry('a', { gatewayPort: port }) })]),
  ...[null, [], 'x', 7].map((connectors) => json({ schema: 2, port: 1048, connectors })), ...['A', 'a_b', '', 'a'.repeat(32), 'a'.repeat(33), '-', 'constructor', '__proto__'].map((label) => `{"schema":2,"port":1048,"connectors":{${json(label)}:${json(entry('a'))}}}`),
  ...[null, 'x', [], 7, {}].map((value) => configText({ a: value })),
  ...['deviceId', 'token', 'secret', 'fingerprint'].flatMap((key) => [undefined, null, '', 7, {}, { toString: 1 }, [], [entry('a')[key]], [[entry('a')[key]]], [entry('a')[key], 'x'], [null, entry('a')[key]], `${entry('a')[key]}a`, `${entry('a')[key]}\n`, entry('a')[key].toUpperCase(), entry('a')[key].slice(1)].map((value) => configText({ a: entry('a', { [key]: value }) }))),
  configText({ a: entry('a', { deviceId: 123456789012 }) }), configText({ a: entry('a', { deviceId: 123456789012 }), b: entry('b', { deviceId: '123456789012' }) }), configText({ a: entry('a', { deviceId: 123456789012 }), b: entry('b', { deviceId: 123456789012 }) }),
  configText({ a: entry('a'), b: entry('a', { secret: letters('b') }) }), configText({ a: entry('a'), b: entry('a', { deviceId: 'b'.repeat(12) }) }), configText({ a: entry('a', { secret: [letters('a')] }), b: entry('b', { secret: [letters('a')] }) }), configText({ a: entry('a'), b: entry('b', { secret: [letters('a')] }) }),
  ...[undefined, null, true, false, 0, 'x'].map((message) => configText({ a: entry('a', { message }) })), ...[undefined, null, [], ['x'], ['x', 1], 'x', ['']].map((addresses) => configText({ a: entry('a', { addresses }) })),
  ...[null, 'other', 'constructor', ['other'], 7].map((app) => configText({ a: entry('a', { app }) })), ...[null, '', ' x ', 'x'.repeat(40), 'x'.repeat(41), '😀'.repeat(40), 'a\u0000', 'a\u200b', ['x'], ' '].map((title) => configText({ a: entry('a', { title }) })),
];
async function config(text) {
  const file = `${root}/one/asb/connector.json`;
  await fs.mkdir(path.dirname(file), { recursive: true });
  await fs.writeFile(file, text);
  const read = await readConfig({ HOME: root, XDG_CONFIG_HOME: `${root}/one` }, 'linux').then((value) => ({ value: json(value) }), (error) => ({ error: error.message.replaceAll(root, '{HOME}') }));
  return [text, read];
}
const bytes = (size) => Buffer.alloc(size, 0xfb).toString('base64');
const SECRETS = [KEY, `${KEY}=`, `${KEY}==`, `${KEY}===`, `whsec_${'A'.repeat(31)}`, `whsec_${'A'.repeat(33)}`, `whsec_${'A'.repeat(34)}`, `whsec_${'A'.repeat(35)}=`, `whsec_${bytes(23)}`, `whsec_${bytes(24)}`, `whsec_${bytes(25)}`, `whsec_${bytes(64)}`, `whsec_${bytes(65)}`,
  `whsec_${bytes(32).replaceAll('+', '-')}`, `whsec_${bytes(32)}\n`, `Whsec_${bytes(32)}`, `whsec_=${bytes(32)}`, 'whsec_', '', `whsec_${'A'.repeat(20)}=${'A'.repeat(20)}`];
const CALLBACKS = [CALLBACK, 'https://connectors.api.openai.com', 'HTTPS://CONNECTORS.API.OPENAI.COM/x', ` ${CALLBACK} `, 'https:connectors.api.openai.com/x', 'https:/connectors.api.openai.com', 'https:\\\\connectors.api.openai.com\\x', 'https://connectors.api.openai.com:443/', 'https://connectors.api.openai.com:0443/', 'https://connectors.api.openai.com:8443/',
  'https://connectors.api.openai.com./', 'https://connectors.api.openai.com@evil.test/', 'https://evil.test#connectors.api.openai.com', 'https://@connectors.api.openai.com/', 'https://:@connectors.api.openai.com/', 'https://a@connectors.api.openai.com/', 'https://:b@connectors.api.openai.com/', 'http://connectors.api.openai.com/', 'wss://connectors.api.openai.com/',
  '//connectors.api.openai.com/', 'connectors.api.openai.com', '', 'https://connectors.api.openai.com/\n\tx', 'https://connectors%2eapi.openai.com/', 'https://ｃonnectors.api.openai.com/', 'https://x.connectors.api.openai.com/', `${CALLBACK}${'a'.repeat(2048 - CALLBACK.length)}`, `${CALLBACK}${'a'.repeat(2049 - CALLBACK.length)}`,
  `${CALLBACK}${'😀'.repeat((2048 - CALLBACK.length) / 2)}`, `${CALLBACK}?x=%zz`];
const BOARDS = [[{}, 200], [{ threads: null }, 200], [{ threads: [{ id: 1, state: 'working', pending: true }, { id: 2, state: 'working', pending: true, pendingSource: 'user-action' }, { id: 3, state: 'working' }, { id: 4, state: 'idle', pending: true, pendingSource: 'user-question' }, { id: 5, pending: true, alert: true }, { id: 6, pending: 1 }] }, 200],
  [{ threads: [...'edcba'].map((id) => ({ id, state: '', updatedAtMs: 5 })) }, 3], [{ threads: [{ id: 'x', updatedAtMs: -1 }, { id: 'y', updatedAtMs: '5' }, { id: 'z', updatedAtMs: 0.5 }, { id: '\ud83d', updatedAtMs: 0.5 }, { id: '\ue000', updatedAtMs: 0.5 }, { id: '😀', updatedAtMs: 0.5 }] }, 200],
  [{ threads: [{ id: null, title: '', projectName: 'p' }, { title: 7, projectName: '', provider: 'q' }, { id: true, providerLabel: 'a' }, { id: 1e21, sourceLabel: 'b', providerLabel: 'b' }, { id: [], reference: 'r', compactReference: '' }, { id: { a: 1 }, machineName: 'm', questionText: 'q' }] }, 200],
  [{ threads: [{ id: 'a', messageReason: 'not-live', provider: 'claude-desktop-code', surface: 'app' }, { id: 'b', messageReason: '', canOpen: true, remote: true, canResume: true }, { id: 'm:b', canOpen: true, canResume: true, canMessage: true }] }, 200], [{ threads: [{ id: 'a', updatedAtMs: 8.64e15 }] }, 200], [{ threads: [{ id: 'a', updatedAtMs: 8.64e15 + 2 }] }, 200]];
const summary = ([dashboard, limit]) => { try { return { value: json(boardSummary(dashboard, { limit })) }; } catch (error) { return { error: error.message }; } };

const each = async (list, run) => { const results = []; for (const item of list) results.push(await run(item)); return results; };
// ---- Random and damaged files of the inboxes and the subscriptions. ----
let state = Number(process.env.SEED ?? 1);
const random = () => { state = (state + 0x6D2B79F5) | 0; let t = Math.imul(state ^ (state >>> 15), 1 | state); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32; };
const chance = (part) => random() < part;
const pick = (items) => items[Math.floor(random() * items.length)];
const several = (size, make) => Array.from({ length: Math.floor(random() * (size + 1)) }, make);
const COUNT = Number(process.env.COUNT ?? 80);
const MOMENT = 1766052000000;
const WEEK = 7 * 24 * 60 * 60 * 1000;
const PIECES = ['a', 'b c', ' ', '\t', '\n', '\r\n', '\r', '\u0085', '\ufeff', '\u00a0', '\u2028', '\u200b', '\ud800', '\udc00', '\ud83d\ude00', 'é', '\u0000', '\u3000', '0', '"', '\\'];
const words = () => chance(0.7) ? pick(['PC session', 'two words', 'x', 'ünï']) : chance(0.03) ? pick(['y', '😀']).repeat(pick([99, 100, 101, 7999, 8000, 8001])) : several(5, () => pick(PIECES)).join('');
const ODD = [null, true, 0, -1, 1.5, 2 ** 53, -0, '', '1', [], {}, 8.64e15, 8.64e15 + 1];
// One change of a value: a key goes, comes, moves to the end, or gets another value.
function change(value) {
  if (value === null || typeof value !== 'object') return pick(ODD);
  const keys = Object.keys(value);
  const key = pick(keys);
  if (key === undefined) return pick(ODD);
  if (value[key] !== null && typeof value[key] === 'object' && chance(0.6)) { value[key] = change(value[key]); return value; }
  if (Array.isArray(value)) { value[key] = pick(ODD); return value; }
  const old = value[key];
  if (chance(0.6)) { value[key] = pick(ODD); return value; }
  delete value[key];
  if (chance(0.5)) value[chance(0.5) ? key : 'other'] = old;
  return value;
}
const damaged = (value) => {
  let changed = value;
  for (const part of [0.4, 0.3]) if (chance(part)) changed = change(changed);
  const made = json(changed) ?? 'null';
  return chance(0.05) ? made.slice(0, -1) : chance(0.05) ? `\ufeff${made}` : chance(0.05) ? `${made}\n\n` : made;
};
function inboxText() {
  if (chance(0.1)) return null;
  if (chance(0.05)) return json({ schema: 1, nextId: 201, messages: Array.from({ length: pick([99, 100, 101]) }, (_, index) => ({ id: index + 1, atMs: MOMENT, from: 'a', text: 'b' })) });
  let id = 0;
  const messages = several(24, () => ({ id: id += pick([1, 1, 3]), atMs: MOMENT - pick([0, 1, 5000, WEEK - 1, WEEK, WEEK + 1, -5000]), from: chance(0.9) ? pick(['PC session', 'x', 'ünï', '\ud800']) : words(), text: chance(0.9) ? 'one\ntwo' : words() }));
  return damaged({ schema: 1, nextId: id + 1, messages });
}
const inOrder = (message) => message && { id: message.id, atMs: message.atMs, from: message.from, text: message.text };
const outcome = async (run) => { try { return { value: await run() }; } catch (error) { return { error: error.message }; } };
const readBack = (file) => fs.readFile(file, 'utf8').catch(() => null);
// Each text is in its JSON form, because a lone surrogate is not valid in the file of this oracle.
async function inboxRow() {
  const home = path.join(root, String(folders += 1));
  const env = { HOME: home, XDG_CONFIG_HOME: `${home}/config`, XDG_STATE_HOME: `${home}/state` };
  const folder = `${home}/state/asb/connector-inbox`;
  await fs.mkdir(folder, { recursive: true });
  await fs.mkdir(`${home}/config/asb`, { recursive: true });
  const before = inboxText();
  if (before !== null) await fs.writeFile(`${folder}/work.json`, before);
  const config = damaged({ schema: pick([1, 2, 2, 2, 2]), connectors: { work: { app: pick(['chatgpt', 'other', 'x', undefined]), title: chance(0.5) ? words().toWellFormed() : undefined }, 10: {}, 9: { title: 'Nine' }, Bad: {}, none: null } });
  await fs.writeFile(`${home}/config/asb/connector.json`, config);
  const from = chance(0.2) ? undefined : chance(0.1) ? 5 : words();
  const message = chance(0.05) ? null : words();
  const through = pick([0, 1, 2, 3, 5, 100, -1, 1.5, -0]);
  const [read, tail, summary] = [await outcome(async () => { const { messages, more } = await readInbox(folder, 'work', { nowMs: MOMENT }); return { messages: messages.map(inOrder), more }; }),
    await outcome(async () => { const { newest, waiting } = await inboxTail(folder, 'work', { nowMs: MOMENT }); return { newest: inOrder(newest), waiting }; }), await connectorInboxSummary(env, 'linux', MOMENT)];
  const queued = await outcome(() => queueInboxMessage(folder, 'work', { from, text: message }, MOMENT));
  const afterQueue = await readBack(`${folder}/work.json`);
  const acked = await outcome(() => ackInbox(folder, 'work', through, { nowMs: MOMENT }));
  return { before: json(before), config: json(config), from: json(from) ?? null, message: json(message), through, read: json(read), tail: json(tail), summary: json(summary), queued: json(queued), afterQueue: json(afterQueue), acked: json(acked), after: json(await readBack(`${folder}/work.json`)) };
}
async function eventsRow() {
  const file = path.join(root, `${folders += 1}.json`);
  const subscription = () => ({ label: pick(['work', 'two', '10']), owner: 'a'.repeat(64), name: 'inbox.message', url: pick(['https://connectors.api.openai.com/x', '\ud800']), secret: `whsec_${Buffer.alloc(pick([23, 24, 64, 65])).toString('base64')}`, refreshBeforeMs: MOMENT });
  const subscriptions = Object.fromEntries(several(4, () => [`sub_${pick(['0', 'a', 'f', 'A', 'g']).repeat(32)}`, subscription()]));
  const before = damaged({ schema: 1, subscriptions, notified: Object.fromEntries(several(3, () => [pick(['work', 'two', '10', '9', 'Bad']), pick([0, 5, 5, -1, 1.5])])) });
  await fs.writeFile(file, before);
  const labels = several(2, () => pick(['work', 'two', '10', 'gone']));
  const forgot = await outcome(() => forgetConnectorEvents(file, labels));
  return { before: json(before), labels, forgot: json(forgot), after: json(await readBack(file)) };
}
const many = async (make) => { const rows = []; for (let index = 0; index < COUNT; index += 1) rows.push(await make()); return rows; };

const tables = {
  commands: await each(COMMANDS, command),
  servers: await each(SERVERS, server),
  tunnels: await each(TUNNELS, tunnel),
  configs: await each(CONFIGS, config),
  secrets: SECRETS.map((secret) => [secret, validWebhookSecret(secret), signWebhook(secret, 'evt_1', '1766052000', '{"a":"é"}')]),
  callbacks: CALLBACKS.map((url) => [url, callbackAllowed(url)]),
  boards: BOARDS.map((row) => [json(row[0]), row[1], summary(row)]),
  inboxes: await many(inboxRow),
  events: await many(eventsRow),
};
await fs.rm(root, { recursive: true, force: true });
process.stdout.write(`{\n${Object.entries(tables).map(([name, rows]) => `"${name}": [\n${rows.map((row) => json(row)).join(',\n')}\n]`).join(',\n')}\n}\n`);
