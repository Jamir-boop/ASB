import { Readable } from 'node:stream';
import { connectorInboxDir } from '../src/connector-inbox.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { boardSummary, configLoader, connectorPath, createConnector, DEVICE_NAME, gatewayRequest, main, readConfig, upgradeConfig } from '../scripts/asb-connector.mjs';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { duetRowsDir, loadDuetRows } from '../src/duet-rows.mjs';
import { createPhoneGateway, phoneSettingsPath, phoneTlsDir } from '../src/phone-gateway.mjs';
import { listen, close, freePort, tlsTest } from './helpers.mjs';

// Synthetic board rows: one of each need, one working, one archived.
const dashboard = { threads: [
  { id: 'row-done', title: 'Fix the parser', projectName: 'alpha', sourceLabel: 'Codex', provider: 'codex', state: 'idle', pending: true,
    updatedAtMs: 5_000, machineName: 'desk', canMessage: true },
  { id: 'row-approval', title: 'Write the report', projectName: 'beta', sourceLabel: 'Claude Code', provider: 'claude-desktop-code', state: 'waiting',
    pending: true, pendingSource: 'user-action', updatedAtMs: 9_000, machineName: 'desk', canMessage: true },
  { id: 'row-question', title: 'Pick a colour', sourceLabel: 'Claude Code', state: 'waiting', pending: true, pendingSource: 'user-question',
    questionText: 'Blue or green?', updatedAtMs: 8_000, machineName: 'laptop', remote: true, canMessage: false },
  { id: 'row-failed', title: 'Run the build', sourceLabel: 'OpenCode', state: 'idle', pending: true, alert: true, updatedAtMs: 7_000 },
  { id: 'row-working', title: 'Sort the files', sourceLabel: 'Codex', state: 'working', pending: false, updatedAtMs: 6_000, canMessage: true },
  { id: 'row-quiet', title: 'Old notes', sourceLabel: 'Codex', state: 'idle', pending: false, updatedAtMs: 1_000 },
  { id: 'row-archived', title: 'Archived', sourceLabel: 'Codex', state: 'idle', pending: true, archived: true, updatedAtMs: 9_999 },
] };

// A real phone gateway on 127.0.0.1 in front of a fake engine. The fake engine also has the phone settings routes of the CLI.
async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  const messages = [];
  const requests = [];
  let gateway;
  const engine = http.createServer(async (request, response) => {
    requests.push(request.url);
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : undefined;
    const send = (status, value) => { response.writeHead(status, { 'content-type': 'application/json' }); response.end(JSON.stringify(value)); };
    const url = new URL(request.url, 'http://asb');
    const device = url.pathname.match(/^\/api\/phone\/devices\/([a-f0-9]{12})\/(permissions|revoke)$/);
    const message = url.pathname.match(/^\/api\/threads\/([^/]+)\/message$/);
    try {
      if (request.method === 'GET' && url.pathname === '/api/dashboard') send(200, dashboard);
      else if (request.method === 'GET' && url.pathname === '/api/phone') send(200, await gateway.status());
      else if (request.method === 'POST' && url.pathname === '/api/phone/pairing') send(200, await gateway.createPairing());
      else if (request.method === 'POST' && device?.[2] === 'permissions') send(200, await gateway.updateDevicePermissions(device[1], body));
      else if (request.method === 'POST' && device?.[2] === 'revoke') send(200, await gateway.revokeDevice(device[1]));
      else if (request.method === 'POST' && message) {
        messages.push({ id: decodeURIComponent(message[1]), body, device: request.headers['x-asb-phone-device-name'] });
        send(200, { sent: true });
      } else send(404, { error: 'Route is not available in ASB.' });
    } catch (error) { send(error.statusCode || 500, { error: error.message }); }
  });
  const localPort = await listen(engine);
  t.after(async () => {
    try { await gateway?.stop(); }
    finally {
      try { await close(engine); }
      finally { await rm(home, { recursive: true, force: true }); }
    }
  });
  gateway = createPhoneGateway({ localPort, asbVersion: '1.21.0', settingsPath: phoneSettingsPath(env), tlsDir: phoneTlsDir(env),
    hostName: 'Test PC', listAddresses: () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }] });
  await gateway.start();
  const on = (port) => gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true, message: true });
  let status = await on(await freePort());
  for (let tries = 0; !status.running && /is in use\.$/.test(status.error) && tries < 5; tries += 1) status = await on(await freePort());
  assert.equal(status.running, true, status.error);
  const runtime = path.join(env.XDG_RUNTIME_DIR, 'asb/service.json');
  await mkdir(path.dirname(runtime), { recursive: true, mode: 0o700 });
  await chmod(path.dirname(runtime), 0o700);
  await writeFile(runtime, JSON.stringify({ schema: 1, pid: process.pid, port: localPort, sourceToken: 'c'.repeat(64) }), { mode: 0o600 });
  const cli = async (...args) => {
    const out = [];
    const err = [];
    const code = await main(args, { env, platform: 'linux', stdin: Readable.from(['from stdin']), print: (line) => out.push(line), printError: (line) => err.push(line) });
    return { code, out: out.join('\n'), err: err.join('\n') };
  };
  const config = async () => JSON.parse(await readFile(connectorPath(env, 'linux'), 'utf8'));
  const secretOf = async (label = 'default') => upgradeConfig(await config()).connectors[label].secret;
  // The connector as `asb connector run` makes it, on a free port: it reads the file again when it changes. A config object in
  // place of the loader serves that fixed config (for example an old copy).
  const serve = async (source = configLoader(env, 'linux')) => {
    const server = createConnector(source, { version: '1.21.0', duetDir: duetRowsDir(env, 'linux'), inboxDir: connectorInboxDir(env, 'linux') });
    const port = await listen(server);
    t.after(() => close(server));
    let paths = {};
    const pathOf = async (label) => paths[label] ??= `/mcp/${typeof source === 'function' ? await secretOf(label) : source.connectors[label].secret}`;
    const post = async (body, { headers = {}, label = 'default', route, method = 'POST' } = {}) => {
      route ??= await pathOf(label);
      const response = await fetch(`http://127.0.0.1:${port}${route}`, { method,
        headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', ...headers },
        ...(method === 'POST' ? { body: typeof body === 'string' ? body : JSON.stringify(body) } : {}) });
      const raw = await response.text();
      return { status: response.status, headers: response.headers, json: raw ? JSON.parse(raw) : null };
    };
    const call = async (name, args = {}, label = 'default') => {
      const reply = await post({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }, { label });
      assert.equal(reply.status, 200);
      return { isError: reply.json.result.isError, text: reply.json.result.content[0].text };
    };
    return { post, call, forget: () => { paths = {}; } };
  };
  return { env, gateway, messages, requests, cli, config, secretOf, serve };
}

tlsTest('asb connector pair makes a device that can only read, and the board tool lists the rows', async (t) => {
  const { env, gateway, messages, cli, config, serve } = await fixture(t);
  const paired = await cli('pair');
  assert.equal(paired.code, 0, paired.err);
  const file = await config();
  const saved = file.connectors.default;
  assert.deepEqual([file.schema, Object.keys(file.connectors), saved.message], [2, ['default'], false]);
  assert.match(paired.out, /Messages to sessions: off\./);
  assert.ok(paired.out.includes(`/mcp/${saved.secret}`));
  assert.equal(file.port, 4631);
  assert.equal((await stat(connectorPath(env, 'linux'))).mode & 0o777, 0o600);
  // A new phone may answer, approve, and message; the connector may not.
  const [device] = (await gateway.status()).devices;
  assert.deepEqual({ id: device.id, name: device.name, answer: device.answer, approve: device.approve, message: device.message },
    { id: saved.deviceId, name: DEVICE_NAME, answer: false, approve: false, message: false });
  assert.match((await cli('pair')).err, /paired already/);

  const { post, call } = await serve();
  const hello = await post({ jsonrpc: '2.0', id: 0, method: 'initialize',
    params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } } });
  assert.equal(hello.status, 200);
  assert.equal(hello.json.result.protocolVersion, '2025-06-18');
  assert.deepEqual(hello.json.result.capabilities, { tools: {} });
  assert.equal(hello.json.result.serverInfo.name, 'asb-connector');
  assert.equal((await post({ jsonrpc: '2.0', method: 'notifications/initialized' })).status, 202);
  const listed = await post({ jsonrpc: '2.0', id: 2, method: 'tools/list' }, { headers: { 'mcp-protocol-version': '2025-06-18' } });
  assert.deepEqual(listed.json.result.tools.map((tool) => tool.name), ['board', 'send_message', 'duet_sync', 'inbox']);
  assert.equal(listed.json.result.tools[0].annotations.readOnlyHint, true);

  const board = await call('board');
  assert.equal(board.isError, false);
  const value = JSON.parse(board.text);
  assert.deepEqual({ needs: value.needs, working: value.working, total: value.total, shown: value.shown }, { needs: 4, working: 1, total: 6, shown: 6 });
  assert.deepEqual(value.sessions.map((row) => [row.id, row.needs]), [['row-approval', 'approval'], ['row-question', 'question'],
    ['row-failed', 'failed'], ['row-done', 'done'], ['row-working', null], ['row-quiet', null]]);
  assert.deepEqual(value.sessions[1], { id: 'row-question', title: 'Pick a colour', app: 'Claude Code', machine: 'laptop', state: 'waiting',
    needs: 'question', question: 'Blue or green?', updated_at: '1970-01-01T00:00:08.000Z', can_message: false });
  // A row with an app name and its own profile or account name shows both, as the board card does.
  const named = boardSummary({ threads: [{ id: 'duet:default:task:a', title: 'T', providerLabel: 'Claude Duet', sourceLabel: 'Duet 1', state: 'idle' },
    { id: 'same', title: 'S', providerLabel: 'Codex', sourceLabel: 'Codex', state: 'idle' }] });
  assert.deepEqual(named.sessions.map((row) => row.app), ['Claude Duet · Duet 1', 'Codex']);

  // Without --message the PC refuses the message, and the engine never sees it.
  const refused = await call('send_message', { session_id: 'row-working', text: 'Hello' });
  assert.equal(refused.isError, true);
  assert.match(refused.text, /may not send messages.*Preferences > Phone/);
  assert.equal((await call('send_message', { session_id: 'row-working', text: ' ' })).isError, true);
  assert.equal(messages.length, 0);
  const unknown = await post({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'approve', arguments: {} } });
  assert.equal(unknown.json.error.code, -32602);
  assert.equal((await post({ jsonrpc: '2.0', id: 4, method: 'resources/list' })).json.error.code, -32601);
});

tlsTest('asb connector pair --message lets send_message reach a session through the phone gateway', async (t) => {
  const { env, gateway, messages, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair', '--message', '--port', '4700')).code, 0);
  const old = await config();
  assert.equal(old.port, 4700);
  const [device] = (await gateway.status()).devices;
  assert.deepEqual([device.answer, device.approve, device.message], [false, false, true]);
  const { post, call } = await serve();
  const sent = await call('send_message', { session_id: 'row working/1', text: 'Run the tests again.' });
  assert.deepEqual(sent, { isError: false, text: 'Sent. The session gets it the way it gets a message from a phone.' });
  assert.equal(messages.length, 1);
  assert.equal(messages[0].id, 'row working/1');
  assert.equal(messages[0].device, encodeURIComponent(DEVICE_NAME));
  assert.equal(messages[0].body.text, 'Run the tests again.');
  assert.match(messages[0].body.messageId, /^[0-9a-f]{32}$/);
  assert.deepEqual(Object.keys(messages[0].body).sort(), ['messageId', 'text']);

  // The PC owner turns messages from phones off: the tool says who can change it.
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: (await gateway.status()).port, sendText: true, message: false });
  const off = await call('send_message', { session_id: 'row-working', text: 'Hello' });
  assert.equal(off.isError, true);
  assert.match(off.text, /Send messages from phones/);

  // After unpair the device is gone, the file is gone, and an old copy of the token gets nothing.
  const unpaired = await cli('unpair');
  assert.equal(unpaired.code, 0, unpaired.err);
  assert.equal((await gateway.status()).devices.length, 0);
  await assert.rejects(stat(connectorPath(env, 'linux')), { code: 'ENOENT' });
  // The running connector sees the file go, so the URL is gone.
  assert.equal((await post({ jsonrpc: '2.0', id: 1, method: 'tools/list' })).status, 404);
  const board = await (await serve(old)).call('board');
  assert.equal(board.isError, true);
  assert.match(board.text, /not paired/);
  assert.equal(messages.length, 1);
  assert.equal((await cli('run')).err, 'asb connector: The connector is not paired. Run: asb connector pair');
});

tlsTest('the connector endpoint answers only its secret path, POST, and matching MCP headers', async (t) => {
  const { cli, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  const { post } = await serve();
  const list = { jsonrpc: '2.0', id: 1, method: 'tools/list' };
  assert.equal((await post(list, { route: `/mcp/${'A'.repeat(43)}` })).status, 404);
  assert.equal((await post(list, { route: '/mcp' })).status, 404);
  assert.equal((await post(list, { route: '/' })).status, 404);
  const get = await post(null, { method: 'GET' });
  assert.equal(get.status, 405);
  assert.equal(get.headers.get('allow'), 'POST');
  assert.equal((await post(list, { headers: { origin: 'https://example.com' } })).status, 403);
  assert.equal((await post(list, { headers: { origin: 'https://claude.ai' } })).status, 200);
  assert.equal((await post('{').then((reply) => reply.json.error.code)), -32700);
  assert.equal((await post([list])).status, 400);

  // Protocol 2026-07-28: no handshake; the version, the method, and the tool name are in the body and in the headers.
  const meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientInfo': { name: 'test', version: '1' },
    'io.modelcontextprotocol/clientCapabilities': {} };
  const modern = (method, params = {}, headers = {}) => post({ jsonrpc: '2.0', id: 7, method, params: { ...params, _meta: meta } },
    { headers: { 'mcp-protocol-version': '2026-07-28', 'mcp-method': method, ...headers } });
  const discover = await modern('server/discover');
  assert.equal(discover.status, 200);
  assert.ok(discover.json.result.instructions.endsWith('This connector is default (app Claude Duet, label default).'));
  assert.equal(discover.json.result.resultType, 'complete');
  assert.deepEqual(discover.json.result.supportedVersions, ['2026-07-28']);
  assert.equal(discover.json.result._meta['io.modelcontextprotocol/serverInfo'].name, 'asb-connector');
  const tools = await modern('tools/list');
  assert.equal(tools.json.result.resultType, 'complete');
  assert.equal(tools.json.result.tools.length, 4);
  const board = await modern('tools/call', { name: 'board', arguments: {} }, { 'mcp-name': 'board' });
  assert.equal(board.json.result.resultType, 'complete');
  assert.equal(JSON.parse(board.json.result.content[0].text).total, 6);
  const encoded = await modern('tools/call', { name: 'board', arguments: {} }, { 'mcp-name': `=?base64?${Buffer.from('board').toString('base64')}?=` });
  assert.equal(encoded.status, 200);
  for (const reply of [await modern('tools/call', { name: 'board', arguments: {} }, { 'mcp-name': 'send_message' }),
    await modern('tools/call', { name: 'board', arguments: {} }), await modern('tools/list', {}, { 'mcp-method': 'tools/call' }),
    await modern('tools/list', {}, { 'mcp-protocol-version': '2025-06-18' })]) {
    assert.equal(reply.status, 400);
    assert.equal(reply.json.error.code, -32020);
  }
  const future = await post({ jsonrpc: '2.0', id: 8, method: 'tools/list', params: { _meta: { ...meta, 'io.modelcontextprotocol/protocolVersion': '2027-01-01' } } },
    { headers: { 'mcp-protocol-version': '2027-01-01', 'mcp-method': 'tools/list' } });
  assert.equal(future.status, 400);
  assert.equal(future.json.error.code, -32022);
  assert.ok(future.json.error.data.supported.includes('2026-07-28'));
  const missing = await modern('initialize');
  assert.equal(missing.status, 404);
  assert.equal(missing.json.error.code, -32601);
});

tlsTest('the connector sends its token only to the certificate of the pairing', async (t) => {
  const { gateway } = await fixture(t);
  const { port, fingerprint } = await gateway.status();
  // No device has this token, so the gateway answers 401 when the request arrives. With another fingerprint it does not arrive.
  const base = { addresses: ['127.0.0.1'], port, token: 'T'.repeat(43) };
  await assert.rejects(gatewayRequest({ ...base, fingerprint: 'a'.repeat(64) }, '/phone/v1/dashboard'), { code: 'pin-mismatch', sent: false });
  assert.equal((await gatewayRequest({ ...base, fingerprint }, '/phone/v1/dashboard')).status, 401);
});

tlsTest('a pairing that fails after the gateway made the device leaves no device', async (t) => {
  const { env, gateway } = await fixture(t);
  // The config folder of this run is a file, so the save after the pairing fails.
  const blocked = path.join(env.HOME, 'blocked');
  await writeFile(blocked, 'not a folder');
  const err = [];
  const code = await main(['pair', '--message'], { env: { ...env, XDG_CONFIG_HOME: blocked }, platform: 'linux', print: () => {},
    printError: (line) => err.push(line) });
  assert.equal(code, 1);
  assert.match(err.join('\n'), /^asb connector: /);
  assert.equal((await gateway.status()).devices.length, 0);
});

test('a send that ASB did not confirm is not reported as not sent', async (t) => {
  const entry = { deviceId: 'a'.repeat(12), secret: 'S'.repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  const config = { schema: 2, port: 4631, connectors: { default: entry } };
  let fail = Object.assign(new Error('ASB did not answer in time.'), { sent: true });
  let answer = null;
  const server = createConnector(config, { request: async () => { if (answer) return answer; throw fail; } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (name, args) => (await (await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST',
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) })).json()).result;
  const unsure = await call('send_message', { session_id: 'row', text: 'Hello' });
  assert.equal(unsure.isError, true);
  assert.match(unsure.content[0].text, /may have arrived/);
  // The engine asks for a second try with the same message ID, which this tool cannot give.
  answer = { status: 503, body: { error: 'Not confirmed. Try again: the session gets it only once.' } };
  assert.match((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, /may have arrived/);
  answer = { status: 409, body: { error: 'Open the session on the PC to send a message.' } };
  assert.equal((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, 'Open the session on the PC to send a message.');
  answer = null;
  fail = Object.assign(new Error('connect ECONNREFUSED'), { sent: false });
  assert.match((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, /^Cannot reach ASB on the PC/);
  assert.match((await call('send_message', { session_id: 'é'.repeat(200), text: 'Hello' })).content[0].text, /^Give session_id/);
  const large = await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST', body: 'x'.repeat(300 * 1024) });
  assert.equal(large.status, 413);
});

tlsTest('a schema 1 connector file loads as the label default and keeps its secret', async (t) => {
  const { env, gateway, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  // The file as the first release of the connector wrote it.
  const { port, connectors: { default: entry } } = await config();
  const { message, app, title, ...rest } = entry;
  assert.deepEqual([app, title], ['claude-duet', 'default']);
  assert.equal(message, false);
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 1, ...rest, port }), { mode: 0o600 });
  const { call, post } = await serve();
  assert.equal(JSON.parse((await call('board')).text).total, 6);
  const hello = await post({ jsonrpc: '2.0', id: 1, method: 'initialize' });
  assert.ok(hello.json.result.instructions.endsWith('This connector is default (app Claude Duet, label default).'));
  // The message switch was not saved in schema 1: `list` asks the engine.
  assert.equal((await cli('list')).out, `default  Claude Duet · default  messages off  device ${entry.deviceId}`);
  assert.equal((await cli('url')).out, `/mcp/${entry.secret}`);
  // The next write saves schema 2 with the old secret and token.
  assert.equal((await cli('pair', '--name', 'work')).code, 0);
  const saved = await config();
  assert.equal(saved.schema, 2);
  assert.deepEqual(saved.connectors.default, { ...rest, message: null });
  assert.equal((await stat(connectorPath(env, 'linux'))).mode & 0o777, 0o600);
  assert.equal(JSON.parse((await call('board')).text).total, 6);
  assert.equal(JSON.parse((await call('board', {}, 'work')).text).total, 6);
  assert.equal((await gateway.status()).devices.length, 2);
});

tlsTest('two labels share one port, each with its own device, token, and message switch', async (t) => {
  const { gateway, messages, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  const second = await cli('pair', '--name', 'work-2', '--message');
  assert.equal(second.code, 0, second.err);
  assert.match(second.out, /as "Claude connector \(work-2\)"\. .*Messages to sessions: on\./);
  assert.match((await cli('pair', '--name', 'work-2')).err, /"work-2" is paired already/);
  assert.match((await cli('pair', '--name', 'other', '--port', '4700')).err, /uses port 4631 for every label/);
  assert.equal((await cli('pair', '--name', 'Work')).code, 2);
  assert.equal((await cli('pair', '--name', 'x'.repeat(33))).code, 2);
  const { port, connectors } = await config();
  assert.equal(port, 4631);
  assert.deepEqual(Object.keys(connectors).sort(), ['default', 'work-2']);
  assert.notEqual(connectors.default.token, connectors['work-2'].token);
  assert.notEqual(connectors.default.secret, connectors['work-2'].secret);
  const devices = new Map((await gateway.status()).devices.map((device) => [device.id, device]));
  assert.deepEqual([devices.get(connectors.default.deviceId).name, devices.get(connectors['work-2'].deviceId).name],
    [DEVICE_NAME, 'Claude connector (work-2)']);

  const { post, call } = await serve();
  // Each label sends with its own device: work-2 may send, default may not, and its refusal names its own device.
  const sent = await call('send_message', { session_id: 'row-working', text: 'From work.' }, 'work-2');
  assert.equal(sent.isError, false);
  assert.equal(messages.length, 1);
  assert.equal(messages[0].device, encodeURIComponent('Claude connector (work-2)'));
  assert.equal(messages[0].body.text, 'From work.');
  const refused = await call('send_message', { session_id: 'row-working', text: 'From default.' });
  assert.equal(refused.isError, true);
  assert.match(refused.text, /may not send messages.*allow messages for "Claude connector" in ASB Preferences > Phone/);
  assert.equal(messages.length, 1);
  // The PC owner turns messages on for default only, at once.
  await gateway.updateDevicePermissions(connectors.default.deviceId, { answer: false, approve: false, message: true });
  await gateway.updateDevicePermissions(connectors['work-2'].deviceId, { answer: false, approve: false, message: false });
  assert.equal((await call('send_message', { session_id: 'row-working', text: 'Now default.' })).isError, false);
  assert.match((await call('send_message', { session_id: 'row-working', text: 'Now work.' }, 'work-2')).text, /"Claude connector \(work-2\)"/);
  assert.deepEqual(messages.map((item) => item.device), [encodeURIComponent('Claude connector (work-2)'), encodeURIComponent(DEVICE_NAME)]);

  // A wrong secret is no server at all, also with two labels.
  const list = { jsonrpc: '2.0', id: 1, method: 'tools/list' };
  assert.equal((await post(list, { route: `/mcp/${'A'.repeat(43)}` })).status, 404);
  assert.equal((await post(list, { route: `/mcp/${connectors.default.secret}x` })).status, 404);
  assert.equal((await post(list, { route: `/mcp/${connectors.default.token}` })).status, 404);
});

tlsTest('unpair removes one label by its device ID, and unpair --all removes the rest', async (t) => {
  const { env, gateway, cli, config, serve } = await fixture(t);
  for (const label of ['default', 'a', 'b']) assert.equal((await cli('pair', '--name', label)).code, 0);
  const { connectors } = await config();
  const { post, call } = await serve();
  for (const label of ['default', 'a', 'b']) assert.equal((await call('board', {}, label)).isError, false);
  const removed = await cli('unpair', '--name', 'a');
  assert.equal(removed.code, 0, removed.err);
  assert.equal(removed.out, 'Removed the connector "a". Its URL no longer works.');
  assert.deepEqual(Object.keys((await config()).connectors).sort(), ['b', 'default']);
  assert.deepEqual((await gateway.status()).devices.map((device) => device.id).sort(), [connectors.b.deviceId, connectors.default.deviceId].sort());
  assert.equal((await post({ jsonrpc: '2.0', id: 1, method: 'tools/list' }, { label: 'a' })).status, 404);
  assert.equal(JSON.parse((await call('board')).text).total, 6);
  assert.equal(JSON.parse((await call('board', {}, 'b')).text).total, 6);
  assert.match((await cli('unpair', '--name', 'a')).err, /No connector has the label "a"/);
  assert.equal((await cli('unpair', '--all', '--name', 'b')).code, 2);
  // A device that the owner removed in Preferences > Phone still leaves the file cleanly.
  await gateway.revokeDevice(connectors.b.deviceId);
  assert.match((await cli('list')).out, /^b {2}Claude Duet · b {2}messages off {2}device [a-f0-9]{12} {2}\(removed in ASB\)$/m);
  const all = await cli('unpair', '--all');
  assert.equal(all.code, 0, all.err);
  assert.equal((await gateway.status()).devices.length, 0);
  await assert.rejects(stat(connectorPath(env, 'linux')), { code: 'ENOENT' });
  assert.equal((await post({ jsonrpc: '2.0', id: 1, method: 'tools/list' })).status, 404);
  assert.equal((await cli('list')).out, 'The connector is not paired.');
  assert.equal((await cli('unpair', '--all')).out, 'The connector is not paired.');
});

tlsTest('list and url never print a token, and list prints no secret', async (t) => {
  const { cli, config } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await cli('pair', '--name', 'phone-2', '--app', 'other', '--title', 'Second', '--message')).code, 0);
  const { connectors } = await config();
  const listed = await cli('list');
  assert.equal(listed.code, 0);
  assert.equal(listed.out, [`default  Claude Duet · default  messages off  device ${connectors.default.deviceId}`,
    `phone-2  AI account · Second  messages on  device ${connectors['phone-2'].deviceId}`].join('\n'));
  for (const entry of Object.values(connectors)) {
    for (const value of [entry.secret, entry.token]) assert.ok(!listed.out.includes(value) && !listed.err.includes(value));
  }
  const printed = await cli('url', '--name', 'phone-2');
  assert.deepEqual([printed.code, printed.out, printed.err], [0, `/mcp/${connectors['phone-2'].secret}`, '']);
  assert.ok(!printed.out.includes(connectors['phone-2'].token));
  assert.match((await cli('url', '--name', 'none')).err, /No connector has the label "none"/);
  assert.equal((await cli('url', '--name', 'a/b')).code, 2);
});

tlsTest('a running connector serves a label that was paired after it started', async (t) => {
  const { env, gateway, cli, secretOf, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  // As `asb connector run` does it: the gateway addresses are asked again at each reload.
  const live = async (value) => {
    const { port, listening } = await gateway.status();
    return { ...value, connectors: Object.fromEntries(Object.entries(value.connectors).map(([label, entry]) =>
      [label, { ...entry, addresses: listening.map((item) => item.address), gatewayPort: port }])) };
  };
  const { post, call } = await serve(configLoader(env, 'linux', { adjust: live }));
  assert.equal((await call('board')).isError, false);
  // The gateway moves to another port while the connector runs; the new label must not get the old port.
  let moved = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: await freePort(), sendText: true, message: true });
  for (let tries = 0; !moved.running && tries < 5; tries += 1) {
    moved = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: await freePort(), sendText: true, message: true });
  }
  assert.equal(moved.running, true, moved.error);
  assert.equal((await cli('pair', '--name', 'later')).code, 0);
  // A label that is a name of Object.prototype is a label like any other.
  assert.equal((await cli('pair', '--name', 'constructor')).code, 0);
  assert.match((await cli('url', '--name', 'constructor')).out, /^\/mcp\/[A-Za-z0-9_-]{43}$/);
  const route = `/mcp/${await secretOf('later')}`;
  const reply = await post({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'board', arguments: {} } }, { route });
  assert.equal(reply.status, 200);
  assert.equal(JSON.parse(reply.json.result.content[0].text).total, 6);
  assert.equal((await call('board')).isError, false);
});

test('a connector file that is not valid stops pair and keeps its secrets', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  await mkdir(path.dirname(connectorPath(env, 'linux')), { recursive: true });
  await writeFile(connectorPath(env, 'linux'), '{"schema":2,"port":4631,"connectors":{"Bad Label":{}}}');
  const err = [];
  assert.equal(await main(['pair'], { env, platform: 'linux', print: () => {}, printError: (line) => err.push(line) }), 1);
  assert.match(err.join('\n'), /is not a valid connector file/);
  assert.equal(await readFile(connectorPath(env, 'linux'), 'utf8'), '{"schema":2,"port":4631,"connectors":{"Bad Label":{}}}');
});

test('boardSummary caps the rows and survives a dashboard without rows', () => {
  assert.deepEqual(boardSummary({}), { needs: 0, working: 0, total: 0, shown: 0, sessions: [] });
  const many = { threads: Array.from({ length: 5 }, (_, index) => ({ id: `row-${index}`, state: 'working', updatedAtMs: index + 1 })) };
  const summary = boardSummary(many, { limit: 2 });
  assert.deepEqual([summary.total, summary.shown, summary.sessions.map((row) => row.id)], [5, 2, ['row-4', 'row-3']]);
  // A row without a time comes after the rows with one.
  assert.deepEqual(boardSummary({ threads: [{ id: 'none', state: 'idle' }, { id: 'old', state: 'idle', updatedAtMs: 10 }] }).sessions.map((row) => row.id), ['old', 'none']);
  assert.equal(summary.sessions[0].title, 'Untitled session');
});

test('the package has the connector script', () => {
  assert.ok(RUNTIME_FILES.includes('scripts/asb-connector.mjs'));
});

tlsTest('duet_sync saves the list of its own label for the board, and unpair removes it', async (t) => {
  const { env, cli, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await cli('pair', '--name', 'work')).code, 0);
  const { call } = await serve();
  const dir = duetRowsDir(env, 'linux');
  const item = { id: 'cmsg_1', kind: 'thread', title: 'Fix the parser', status: 'needs_you', detail: 'Pick a fix' };
  const saved = await call('duet_sync', { items: [item] });
  assert.deepEqual(saved, { isError: false, text: 'Saved 1 item(s). They show on the board at its next scan.' });
  assert.equal((await call('duet_sync', { items: [{ ...item, id: 'task-9', kind: 'task', status: 'working' }] }, 'work')).isError, false);
  // A bad list changes nothing.
  const bad = await call('duet_sync', { items: [{ ...item, link: 'https://example.com' }] });
  assert.deepEqual(bad, { isError: true, text: 'Unknown item field: link.' });
  assert.equal((await call('duet_sync', {})).isError, true);
  const rows = await loadDuetRows({ dir });
  assert.deepEqual(rows.map((row) => [row.id, row.state, row.sourceLabel]).sort(),
    [['duet:default:thread:cmsg_1', 'waiting', 'default'], ['duet:work:task:task-9', 'working', 'work']]);
  assert.equal((await stat(path.join(dir, 'default.json'))).mode & 0o777, 0o600);
  // An empty list keeps the needs_you item as removed for 1 hour; unpair removes the file at once all the same.
  assert.equal((await call('duet_sync', { items: [] }, 'work')).isError, false);
  assert.deepEqual((await loadDuetRows({ dir })).map((row) => [row.id, row.state, row.reason]).sort(),
    [['duet:default:thread:cmsg_1', 'waiting', 'Pick a fix'], ['duet:work:task:task-9', 'idle', 'Removed from the Claude Duet list.']]);
  assert.equal((await cli('unpair', '--name', 'work')).code, 0);
  assert.deepEqual((await loadDuetRows({ dir })).map((row) => row.id), ['duet:default:thread:cmsg_1']);
  assert.equal((await call('duet_sync', { items: [] })).isError, false);
  assert.equal((await loadDuetRows({ dir }))[0].reason, 'Removed from the Claude Duet list.');
  assert.equal((await cli('unpair', '--all')).code, 0);
  assert.deepEqual(await loadDuetRows({ dir }), []);
});

tlsTest('pair checks the account before any request, and readConfig rejects bad account fields', async (t) => {
  const { env, cli, requests, config } = await fixture(t);
  for (const args of [['--app', 'constructor'], ['--title', '  '], ['--title', 'a\nb']]) {
    const bad = await cli('pair', ...args);
    assert.equal(bad.code, 2);
    assert.match(bad.err, /claude-duet, chatgpt, other/);
  }
  assert.deepEqual(requests, []);
  assert.equal((await cli('pair', '--app', 'chatgpt', '--title', 'GPT personal')).code, 0);
  const file = await config();
  const entry = file.connectors.default;
  assert.deepEqual([entry.app, entry.title], ['chatgpt', 'GPT personal']);
  assert.deepEqual(await readConfig(env, 'linux'), file);
  for (const fields of [{ app: 'bad' }, { app: ['other'] }, { title: 'x'.repeat(41) }, { title: 'a\u0000b' }]) {
    file.connectors.default = { ...entry, ...fields };
    await writeFile(connectorPath(env, 'linux'), JSON.stringify(file));
    await assert.rejects(readConfig(env, 'linux'), /not a valid connector file/);
  }
});

tlsTest('rename keeps the pairing and the list time and items, without an engine request', async (t) => {
  const { env, cli, requests, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await cli('pair', '--name', 'duet-2')).code, 0);
  const before = await config();
  const count = requests.length;
  const { post, call } = await serve();
  const file = path.join(duetRowsDir(env, 'linux'), 'duet-2.json');
  for (const args of [['--name', 'x'], ['--title']]) assert.equal((await cli('rename', ...args)).code, 2);
  assert.match((await cli('rename', '--name', 'x', '--title', 'X')).err, /No connector has the label "x"/);
  const renamed = await cli('rename', '--name', 'duet-2', '--title', '  Duet   2 ');
  assert.equal(renamed.out, 'Renamed "duet-2": Claude Duet · Duet 2.');
  await assert.rejects(stat(file), { code: 'ENOENT' });
  const hello = await post({ jsonrpc: '2.0', id: 1, method: 'initialize' }, { label: 'duet-2' });
  assert.ok(hello.json.result.instructions.endsWith('This connector is Duet 2 (app Claude Duet, label duet-2).'));
  const items = [{ id: 'one', kind: 'task', title: 'Check', status: 'working' }];
  assert.equal((await call('duet_sync', { items }, 'duet-2')).isError, false);
  const list = JSON.parse(await readFile(file, 'utf8'));
  assert.deepEqual([list.app, list.title, list.items], ['claude-duet', 'Duet 2', items]);
  const changes = { app: 'chatgpt', title: 'GPT personal' };
  assert.equal((await cli('rename', '--name', 'duet-2', '--app', changes.app, '--title', changes.title)).code, 0);
  Object.assign(before.connectors['duet-2'], changes);
  assert.deepEqual(await config(), before);
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { ...list, ...changes });
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  const [row] = await loadDuetRows({ dir: path.dirname(file) });
  assert.deepEqual([row.providerLabel, row.sourceLabel, row.machineName], ['ChatGPT', 'GPT personal', 'ChatGPT · GPT personal']);
  assert.equal((await call('inbox', {}, 'duet-2')).text, 'Inbox of GPT personal (label duet-2).\n\nNo messages.');
  assert.equal(requests.length, count);
});

tlsTest('send and inbox use only the paired label, and unpair removes only its queue', async (t) => {
  const { env, cli, serve } = await fixture(t);
  assert.ok(RUNTIME_FILES.includes('src/connector-inbox.mjs'));
  for (const args of [['send'], ['send', 'one', 'two'], ['run', 'hello']]) assert.equal((await cli(...args)).code, 2);
  assert.equal((await cli('pair')).code, 0);
  assert.match((await cli('send', '--name', 'work', 'hello')).err, /No connector has the label "work"/);
  assert.equal((await cli('pair', '--name', 'work')).code, 0);
  const { call } = await serve();
  assert.equal((await call('inbox')).text, 'Inbox of default (label default).\n\nNo messages.');
  assert.equal((await cli('send', 'hello')).out, 'Queued message 1 for "default". The account reads it with the inbox tool.');
  assert.equal((await call('inbox', {}, 'work')).text, 'Inbox of work (label work).\n\nNo messages.');
  assert.equal((await cli('send', '--name', 'work', '--from', 'my session', 'hello')).code, 0);
  assert.match((await call('inbox', {}, 'work')).text, /^Inbox of work \(label work\)\.\n\n#1 \S+Z from my session:\nhello$/);
  assert.equal((await cli('send', '-')).code, 0);
  assert.equal((await call('inbox', { ack_through: '1' })).isError, true);
  assert.match((await call('inbox')).text, /^Inbox of default \(label default\)\.\n\n#1 \S+Z from PC session:\nhello\n\n#2 \S+Z from PC session:\nfrom stdin$/);
  assert.match((await call('inbox', { ack_through: 1 })).text, /^Inbox of default \(label default\)\.\n\n#2 \S+Z from PC session:\nfrom stdin$/);
  assert.equal((await cli('unpair', '--name', 'work')).code, 0);
  const dir = connectorInboxDir(env, 'linux');
  await assert.rejects(stat(path.join(dir, 'work.json')), { code: 'ENOENT' });
  assert.match((await call('inbox')).text, /^Inbox of default \(label default\)\.\n\n#2 /);
});
