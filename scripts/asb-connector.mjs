// asb connector: a small MCP server (Streamable HTTP) for a Claude custom connector. It is a paired device on the phone gateway of
// this PC, so it gets only what a phone gets, and the PC owner can limit or remove it in Preferences > Phone. It listens only on
// 127.0.0.1, at one path with a secret; the owner gives that port a public HTTPS address (for example with Tailscale Funnel).
// Two tools: `board` (read the session rows) and `send_message` (the phone message route, which goes through ASB Bridge).
import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { chmod, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { configDir } from '../src/platform-paths.mjs';
import { api } from './asb-group.mjs';
import { readServiceRuntime } from './asb-instance.mjs';

export const DEVICE_NAME = 'Claude connector';
export const DEFAULT_CONNECTOR_PORT = 4631;
// Versions with the `initialize` handshake (legacy) and with per-request `_meta` (modern, 2026-07-28). The server answers both.
const LEGACY_VERSIONS = ['2025-11-25', '2025-06-18', '2025-03-26'];
const MODERN_VERSIONS = ['2026-07-28'];
const META_VERSION = 'io.modelcontextprotocol/protocolVersion';
// A browser has no reason to call this server; Claude's own pages are the only origins that pass.
const ORIGINS = ['https://claude.ai', 'https://claude.com'];
const INSTRUCTIONS = 'ASB (Agent Switch Board) lists the coding agent sessions on the user\'s PCs. Use board to see them and what '
  + 'needs the user. send_message gives a live session a message that its agent acts on, so send only what the user asked for.';
const usage = 'Usage: asb connector pair [--message] [--port <port>] | run | status | unpair';
const failure = (message, code = 1) => Object.assign(new Error(message), { exitCode: code });
const validPort = (port) => Number.isInteger(port) && port >= 1024 && port <= 65535;

export const connectorPath = (env = process.env, platform = process.platform) => path.join(configDir(env, platform), 'connector.json');

const validConfig = (value) => value?.schema === 1 && /^[a-f0-9]{12}$/.test(value.deviceId) && /^[A-Za-z0-9_-]{43}$/.test(value.token)
  && /^[A-Za-z0-9_-]{43}$/.test(value.secret) && /^[a-f0-9]{64}$/.test(value.fingerprint) && validPort(value.port) && validPort(value.gatewayPort)
  && Array.isArray(value.addresses) && value.addresses.length >= 1 && value.addresses.every((address) => typeof address === 'string');

async function readConfig(env, platform) {
  try {
    const value = JSON.parse(await readFile(connectorPath(env, platform), 'utf8'));
    return validConfig(value) ? value : null;
  } catch { return null; }
}

// The file holds the device token and the URL secret: owner-only, written whole.
async function writeConfig(env, platform, value) {
  const file = connectorPath(env, platform);
  const temporary = `${file}.tmp`;
  await mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  await rm(temporary, { force: true });
  try {
    await writeFile(temporary, JSON.stringify(value, null, 2) + '\n', { flag: 'wx', mode: 0o600 });
    await rename(temporary, file);
    await chmod(file, 0o600);
  } finally { await rm(temporary, { force: true }); }
}

// One request to the phone gateway. It goes out only after the server certificate matches the fingerprint of the pairing link, so
// the pairing code and the token never reach another server. `sent` on an error says that the gateway can have the request.
function gatewayOnce({ address, port, fingerprint, token }, route, { method = 'GET', body, timeoutMs = 20_000, maxBytes = 8 * 1024 * 1024 } = {}) {
  return new Promise((resolve, reject) => {
    let sent = false;
    const fail = (error) => reject(Object.assign(error, { sent }));
    const bytes = body === undefined ? undefined : Buffer.from(JSON.stringify(body));
    const request = https.request({ host: address, port, path: route, method, agent: false, minVersion: 'TLSv1.3', rejectUnauthorized: false,
      headers: { ...(token ? { authorization: `Bearer ${token}` } : {}),
        ...(bytes ? { 'content-type': 'application/json', 'content-length': bytes.length } : {}) } }, (response) => {
      const chunks = [];
      let size = 0;
      response.on('data', (chunk) => {
        size += chunk.length;
        if (size > maxBytes) request.destroy(Object.assign(new Error('The ASB reply is too large.'), { code: 'too-large' }));
        else chunks.push(chunk);
      });
      response.on('error', fail);
      response.on('end', () => {
        let value = null;
        try { value = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch {}
        resolve({ status: response.statusCode, body: value });
      });
    });
    request.setTimeout(timeoutMs, () => request.destroy(Object.assign(new Error('ASB did not answer in time.'), { code: 'timeout' })));
    request.on('error', fail);
    request.on('socket', (socket) => socket.once('secureConnect', () => {
      const raw = socket.getPeerCertificate(true)?.raw;
      if (!raw || createHash('sha256').update(raw).digest('hex') !== fingerprint) {
        request.destroy(Object.assign(new Error('The certificate of this address is not the certificate of ASB.'), { code: 'pin-mismatch' }));
        return;
      }
      sent = true;
      request.end(bytes);
    }));
  });
}

// Tries the gateway addresses in order. A request that went out is never sent again on another address.
export async function gatewayRequest(gateway, route, options) {
  let last = new Error('ASB has no phone address.');
  for (const address of gateway.addresses) {
    try { return await gatewayOnce({ ...gateway, address }, route, options); }
    catch (error) {
      last = error;
      if (error.sent) break;
    }
  }
  throw last;
}

const TOOLS = [
  { name: 'board', title: 'ASB board',
    description: 'List the sessions on the user\'s Agent Switch Board: coding agent sessions (Codex, Claude Code, OpenCode, Antigravity) '
      + 'on this PC and the other machines of its group. Each row has its id, title, app, machine, state, what it needs from the user '
      + '(approval, question, failed, or done), and can_message. Sessions that need the user come first.',
    inputSchema: { type: 'object', properties: { needs_only: { type: 'boolean', description: 'Only the sessions that need the user.' } },
      additionalProperties: false },
    annotations: { readOnlyHint: true, openWorldHint: false } },
  { name: 'send_message', title: 'Message a session',
    description: 'Send a message to one live session on the board, through ASB Bridge. The agent in that session reads it as a message '
      + `from the device "${DEVICE_NAME}" and acts on it. Works only for a row with can_message true, and only while the PC owner `
      + 'allows messages for this connector. At most 6 messages a minute.',
    inputSchema: { type: 'object', properties: { session_id: { type: 'string', description: 'The id of a board row with can_message true.' },
      text: { type: 'string', description: 'The message text, at most 4000 characters.' } }, required: ['session_id', 'text'],
    additionalProperties: false },
    annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false } },
];

const text = (value) => typeof value === 'string' && value.length > 0;
// What a row needs from the user, with the words of the top-bar panel (panelSummary in src/asb-server.mjs).
const needOf = (row) => row.pending !== true ? null : row.pendingSource === 'user-action' ? 'approval'
  : row.pendingSource === 'user-question' ? 'question' : row.alert === true ? 'failed' : 'done';

export function boardSummary(dashboard, { needsOnly = false, limit = 200 } = {}) {
  const rows = (Array.isArray(dashboard?.threads) ? dashboard.threads : []).filter((row) => row && row.archived !== true);
  const sessions = rows.map((row) => ({ id: String(row.id), title: text(row.title) ? row.title : text(row.projectName) ? row.projectName : 'Untitled session',
    ...(text(row.projectName) ? { project: row.projectName } : {}),
    app: text(row.sourceLabel) ? row.sourceLabel : text(row.providerLabel) ? row.providerLabel : text(row.provider) ? row.provider : '',
    ...(text(row.machineName) ? { machine: row.machineName } : {}), state: text(row.state) ? row.state : 'unknown', needs: needOf(row),
    ...(text(row.questionText) ? { question: row.questionText } : {}),
    updated_at: Number.isFinite(row.updatedAtMs) && row.updatedAtMs > 0 ? new Date(row.updatedAtMs).toISOString() : null,
    can_message: row.canMessage === true }));
  const rank = (row) => row.needs ? 0 : row.state === 'working' ? 1 : 2;
  const time = (row) => row.updated_at ? Date.parse(row.updated_at) : 0;
  const shown = sessions.filter((row) => !needsOnly || row.needs)
    .sort((a, b) => rank(a) - rank(b) || time(b) - time(a) || (a.id < b.id ? -1 : 1));
  return { needs: sessions.filter((row) => row.needs).length, working: sessions.filter((row) => row.state === 'working').length,
    total: sessions.length, shown: Math.min(shown.length, limit), sessions: shown.slice(0, limit) };
}

const result = (value, isError = false) => ({ content: [{ type: 'text', text: typeof value === 'string' ? value : JSON.stringify(value) }], isError });
const NOT_PAIRED = `This connector is not paired with ASB now. On the PC, run: asb connector unpair, then asb connector pair.`;

async function callTool(name, input, gateway, request) {
  const refused = (reply) => reply.status === 401 ? NOT_PAIRED : text(reply.body?.error) ? reply.body.error : `ASB returned HTTP ${reply.status}.`;
  try {
    if (name === 'board') {
      const reply = await request(gateway, '/phone/v1/dashboard');
      return reply.status === 200 ? result(boardSummary(reply.body, { needsOnly: input.needs_only === true })) : result(refused(reply), true);
    }
    const id = typeof input.session_id === 'string' ? encodeURIComponent(input.session_id) : '';
    if (!id || id.length > 512 || typeof input.text !== 'string' || !input.text.trim()) return result('Give session_id (a board row id) and text.', true);
    const reply = await request(gateway, `/phone/v1/threads/${id}/message`,
      { method: 'POST', body: { messageId: randomBytes(16).toString('hex'), text: input.text } });
    if (reply.status === 200) return result('Sent. The session gets it as a message through ASB Bridge.');
    // The two refusals that only the PC owner can change.
    if (reply.status === 403) return result(`${refused(reply)} The PC owner can allow messages for "${DEVICE_NAME}" in ASB Preferences > Phone.`, true);
    if (reply.status === 404) return result('Messages from phones are off in ASB on the PC. The PC owner turns on "Send message text to phones" and "Send messages from phones" in Preferences > Phone.', true);
    return result(refused(reply), true);
  } catch (error) {
    // After the request went out, ASB can have the message. A second send would be a second message.
    if (name === 'send_message' && error.sent) return result('ASB did not confirm this message. It may have arrived: look at the board before you send it again.', true);
    return result(`Cannot reach ASB on the PC: ${error.message}`, true);
  }
}

const decodeName = (value) => /^=\?base64\?.*\?=$/.test(value) ? Buffer.from(value.slice(9, -2), 'base64').toString('utf8') : value;

// The MCP endpoint: POST only, one JSON-RPC message per request, a JSON reply. No sessions and no streams.
export function createConnector(config, { request = gatewayRequest, version = '0' } = {}) {
  const gateway = { addresses: config.addresses, port: config.gatewayPort, fingerprint: config.fingerprint, token: config.token };
  const endpoint = Buffer.from(`/mcp/${config.secret}`);
  const serverInfo = { name: 'asb-connector', title: 'Agent Switch Board', version };
  const handle = async (incoming, response) => {
    const send = (status, value) => {
      const bytes = value === undefined ? '' : JSON.stringify(value);
      response.writeHead(status, { 'cache-control': 'no-store', ...(bytes ? { 'content-type': 'application/json' } : {}) });
      response.end(bytes);
    };
    const rpcError = (status, id, code, message, data) => send(status, { jsonrpc: '2.0', id, error: { code, message, ...(data ? { data } : {}) } });
    let pathname = '';
    try { pathname = Buffer.from(new URL(incoming.url, 'http://asb').pathname); } catch {}
    // Every other path looks like no server at all.
    if (pathname.length !== endpoint.length || !timingSafeEqual(pathname, endpoint)) { incoming.resume(); send(404); return; }
    if (incoming.headers.origin && !ORIGINS.includes(incoming.headers.origin)) { incoming.resume(); rpcError(403, null, -32600, 'This origin may not use the ASB connector.'); return; }
    if (incoming.method !== 'POST') { incoming.resume(); response.setHeader('allow', 'POST'); send(405); return; }
    let message;
    try {
      const chunks = [];
      let size = 0;
      for await (const chunk of incoming) {
        size += chunk.length;
        if (size > 256 * 1024) {
          response.setHeader('connection', 'close');
          response.once('finish', () => incoming.destroy());
          rpcError(413, null, -32600, 'The request is too large.');
          return;
        }
        chunks.push(chunk);
      }
      message = JSON.parse(Buffer.concat(chunks).toString('utf8'));
    } catch { rpcError(400, null, -32700, 'Parse error'); return; }
    if (message === null || typeof message !== 'object' || Array.isArray(message) || message.jsonrpc !== '2.0' || typeof message.method !== 'string') {
      rpcError(400, null, -32600, 'Send one JSON-RPC request per POST.'); return;
    }
    // A notification (for example notifications/initialized) needs no work here.
    if (!Object.hasOwn(message, 'id')) { send(202); return; }
    const { id, method } = message;
    const params = message.params !== null && typeof message.params === 'object' ? message.params : {};
    const header = incoming.headers['mcp-protocol-version'];
    const requested = params._meta?.[META_VERSION];
    const modern = typeof requested === 'string' || MODERN_VERSIONS.includes(header);
    const supported = [...MODERN_VERSIONS, ...LEGACY_VERSIONS];
    if (modern) {
      // 2026-07-28: each request names its version in `_meta`, and the headers mirror the body.
      if (typeof requested !== 'string' || header !== requested) { rpcError(400, id, -32020, 'Header mismatch: MCP-Protocol-Version does not match the request metadata.'); return; }
      if (!MODERN_VERSIONS.includes(requested)) { rpcError(400, id, -32022, 'Unsupported protocol version', { supported, requested }); return; }
      if (incoming.headers['mcp-method'] !== method) { rpcError(400, id, -32020, 'Header mismatch: Mcp-Method does not match the request method.'); return; }
      if (method === 'tools/call' && decodeName(String(incoming.headers['mcp-name'] ?? '')) !== params.name) {
        rpcError(400, id, -32020, 'Header mismatch: Mcp-Name does not match the tool name.'); return;
      }
    } else if (header !== undefined && !LEGACY_VERSIONS.includes(header)) {
      rpcError(400, id, -32022, 'Unsupported protocol version', { supported, requested: String(header) }); return;
    }
    const complete = (value) => send(200, { jsonrpc: '2.0', id, result: { ...(modern ? { resultType: 'complete' } : {}), ...value } });
    if (method === 'initialize' && !modern) {
      complete({ protocolVersion: LEGACY_VERSIONS.includes(params.protocolVersion) ? params.protocolVersion : LEGACY_VERSIONS[0],
        capabilities: { tools: {} }, serverInfo, instructions: INSTRUCTIONS });
    } else if (method === 'server/discover' && modern) {
      complete({ supportedVersions: MODERN_VERSIONS, capabilities: { tools: {} }, instructions: INSTRUCTIONS,
        _meta: { 'io.modelcontextprotocol/serverInfo': serverInfo }, ttlMs: 3_600_000, cacheScope: 'public' });
    } else if (method === 'ping') complete({});
    else if (method === 'tools/list') complete({ tools: TOOLS, ...(modern ? { ttlMs: 3_600_000, cacheScope: 'public' } : {}) });
    else if (method === 'tools/call') {
      if (!TOOLS.some((tool) => tool.name === params.name)) { rpcError(modern ? 400 : 200, id, -32602, `Unknown tool: ${String(params.name)}`); return; }
      const input = params.arguments !== null && typeof params.arguments === 'object' ? params.arguments : {};
      complete(await callTool(params.name, input, gateway, request));
    } else rpcError(modern ? 404 : 200, id, -32601, 'Method not found');
  };
  // A fault in one request must not stop the connector.
  return http.createServer((incoming, response) => handle(incoming, response).catch(() => {
    if (!response.headersSent) response.writeHead(500);
    response.end();
  }));
}

function parseArgs(args) {
  const [command, ...rest] = args;
  if (['run', 'status', 'unpair'].includes(command) && rest.length === 0) return { command };
  if (command !== 'pair') return null;
  const parsed = { command, message: false, port: DEFAULT_CONNECTOR_PORT };
  for (let index = 0; index < rest.length; index += 1) {
    if (rest[index] === '--message' && !parsed.message) parsed.message = true;
    else if (rest[index] === '--port' && /^[0-9]{4,5}$/.test(rest[index + 1] ?? '')) parsed.port = Number(rest[++index]);
    else return null;
  }
  return validPort(parsed.port) ? parsed : null;
}

const engine = async (env, platform) => {
  const runtime = await readServiceRuntime(env, platform);
  if (!runtime) throw failure('ASB is not running. Start it: asb engine start.');
  return runtime;
};

async function pair(parsed, { env, platform, print }) {
  if (await readConfig(env, platform)) throw failure('The connector is paired already. To pair it again, first run: asb connector unpair');
  const runtime = await engine(env, platform);
  // The same one-time link that a phone scans: the addresses, the port, the certificate fingerprint, and the code.
  const link = new URL((await api(runtime, '/api/phone/pairing', { method: 'POST', body: {} })).uri).searchParams;
  const gateway = { addresses: (link.get('a') || '').split(',').map((item) => item.slice(item.indexOf(':') + 1)).filter(Boolean),
    port: Number(link.get('p')), fingerprint: link.get('f') || '' };
  const devices = async () => (await api(runtime, '/api/phone')).devices?.filter((device) => device.name === DEVICE_NAME).map((device) => device.id) ?? [];
  const before = await devices();
  let config;
  try {
    let reply;
    try { reply = await gatewayRequest(gateway, '/phone/v1/pair', { method: 'POST', body: { code: link.get('c'), deviceName: DEVICE_NAME } }); }
    catch (error) { throw failure(`Cannot reach the ASB phone gateway: ${error.message}`); }
    if (reply.status !== 200) throw failure(text(reply.body?.error) ? reply.body.error : `ASB returned HTTP ${reply.status}.`);
    config = { schema: 1, deviceId: reply.body?.deviceId, token: reply.body?.token, addresses: gateway.addresses, gatewayPort: gateway.port,
      fingerprint: gateway.fingerprint, secret: randomBytes(32).toString('base64url'), port: parsed.port };
    if (!validConfig(config)) throw failure('ASB sent an invalid pairing reply.');
    // A new device may answer, approve, and message. The connector never answers or approves, and messages only with --message.
    await api(runtime, `/api/phone/devices/${config.deviceId}/permissions`, { method: 'POST', body: { answer: false, approve: false, message: parsed.message } });
    await writeConfig(env, platform, config);
  } catch (error) {
    // The gateway can have made the device though this command failed (a lost reply too). Such a device has the permissions
    // of a new phone, so remove each connector device that was not there before.
    for (const id of (await devices().catch(() => [])).filter((id) => !before.includes(id))) {
      await api(runtime, `/api/phone/devices/${id}/revoke`, { method: 'POST', body: {} }).catch(() => {});
    }
    throw error;
  }
  print([`Paired with ASB as "${DEVICE_NAME}". It can read the board. Messages to sessions: ${parsed.message ? 'on' : 'off'}.`,
    '1. Start it: asb connector run',
    `2. Give http://127.0.0.1:${config.port} a public HTTPS address on port 443, for example with Tailscale Funnel.`,
    '3. In Claude, add a custom connector with no sign-in and this URL:',
    `   https://<your public address>/mcp/${config.secret}`,
    'Anyone who has this URL can use the connector, so keep it private. To cut it off, run: asb connector unpair'].join('\n'));
}

async function run({ env, platform, print }) {
  let config = await readConfig(env, platform);
  if (!config) throw failure('The connector is not paired. Run: asb connector pair');
  // The PC can have new addresses since the pairing; the fingerprint stays the pin.
  try {
    const phone = await api(await engine(env, platform), '/api/phone');
    if (phone.listening?.length && phone.fingerprint === config.fingerprint) {
      config = { ...config, addresses: phone.listening.map((item) => item.address), gatewayPort: phone.port };
    }
  } catch {}
  const version = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version;
  const server = createConnector(config, { version });
  await new Promise((resolve, reject) => {
    server.once('error', (error) => reject(failure(error.code === 'EADDRINUSE' ? `Port ${config.port} is in use.` : `Cannot start the connector: ${error.message}`)));
    server.listen(config.port, '127.0.0.1', resolve);
  });
  print(`ASB connector: listening on http://127.0.0.1:${config.port}. Stop it with Ctrl+C.`);
  await new Promise((resolve) => { for (const signal of ['SIGINT', 'SIGTERM']) process.once(signal, resolve); });
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
}

async function status({ env, platform, print }) {
  const config = await readConfig(env, platform);
  if (!config) { print('The connector is not paired. Run: asb connector pair'); return; }
  let device = null;
  let known = false;
  try {
    device = (await api(await engine(env, platform), '/api/phone')).devices?.find((item) => item.id === config.deviceId) ?? null;
    known = true;
  } catch {}
  print([known && !device ? 'The connector was removed in ASB. Run: asb connector unpair, then asb connector pair'
    : `Paired with ASB as "${DEVICE_NAME}" (${config.deviceId}).${device ? ` Messages to sessions: ${device.message === true ? 'on' : 'off'}.` : ''}`,
  `Local endpoint: http://127.0.0.1:${config.port}/mcp/${config.secret}`].join('\n'));
}

async function unpair({ env, platform, print }) {
  const config = await readConfig(env, platform);
  if (!config) { print('The connector is not paired.'); return; }
  await api(await engine(env, platform), `/api/phone/devices/${config.deviceId}/revoke`, { method: 'POST', body: {} });
  await rm(connectorPath(env, platform), { force: true });
  print('The connector was removed. Its URL no longer works.');
}

export async function main(args = process.argv.slice(2), { env = process.env, platform = process.platform,
  print = (line) => process.stdout.write(`${line}\n`), printError = (line) => process.stderr.write(`${line}\n`) } = {}) {
  const parsed = parseArgs(args);
  if (!parsed) { printError(usage); return 2; }
  try {
    await { pair, run, status, unpair }[parsed.command](parsed.command === 'pair' ? parsed : { env, platform, print }, { env, platform, print });
    return 0;
  } catch (error) { printError(`asb connector: ${error.message}`); return error.exitCode || 1; }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) process.exitCode = await main();
