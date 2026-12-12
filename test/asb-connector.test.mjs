import test from 'node:test';
import assert from 'node:assert/strict';
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { boardSummary, connectorPath, createConnector, DEVICE_NAME, gatewayRequest, main } from '../scripts/asb-connector.mjs';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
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
  let gateway;
  const engine = http.createServer(async (request, response) => {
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
    const code = await main(args, { env, platform: 'linux', print: (line) => out.push(line), printError: (line) => err.push(line) });
    return { code, out: out.join('\n'), err: err.join('\n') };
  };
  const config = async () => JSON.parse(await readFile(connectorPath(env, 'linux'), 'utf8'));
  // The connector as `asb connector run` makes it, on a free port.
  const serve = async (override = {}) => {
    const value = { ...await config(), ...override };
    const server = createConnector(value, { version: '1.21.0' });
    const port = await listen(server);
    t.after(() => close(server));
    const post = async (body, { headers = {}, route = `/mcp/${value.secret}`, method = 'POST' } = {}) => {
      const response = await fetch(`http://127.0.0.1:${port}${route}`, { method,
        headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', ...headers },
        ...(method === 'POST' ? { body: typeof body === 'string' ? body : JSON.stringify(body) } : {}) });
      const raw = await response.text();
      return { status: response.status, headers: response.headers, json: raw ? JSON.parse(raw) : null };
    };
    const call = async (name, args = {}) => {
      const reply = await post({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
      assert.equal(reply.status, 200);
      return { isError: reply.json.result.isError, text: reply.json.result.content[0].text };
    };
    return { post, call };
  };
  return { env, gateway, messages, cli, config, serve };
}

tlsTest('asb connector pair makes a device that can only read, and the board tool lists the rows', async (t) => {
  const { env, gateway, messages, cli, config, serve } = await fixture(t);
  const paired = await cli('pair');
  assert.equal(paired.code, 0, paired.err);
  const saved = await config();
  assert.match(paired.out, /Messages to sessions: off\./);
  assert.ok(paired.out.includes(`/mcp/${saved.secret}`));
  assert.equal(saved.port, 4631);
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
  assert.deepEqual(listed.json.result.tools.map((tool) => tool.name), ['board', 'send_message']);
  assert.equal(listed.json.result.tools[0].annotations.readOnlyHint, true);

  const board = await call('board');
  assert.equal(board.isError, false);
  const value = JSON.parse(board.text);
  assert.deepEqual({ needs: value.needs, working: value.working, total: value.total, shown: value.shown }, { needs: 4, working: 1, total: 6, shown: 6 });
  assert.deepEqual(value.sessions.map((row) => [row.id, row.needs]), [['row-approval', 'approval'], ['row-question', 'question'],
    ['row-failed', 'failed'], ['row-done', 'done'], ['row-working', null], ['row-quiet', null]]);
  assert.deepEqual(value.sessions[1], { id: 'row-question', title: 'Pick a colour', app: 'Claude Code', machine: 'laptop', state: 'waiting',
    needs: 'question', question: 'Blue or green?', updated_at: '1970-01-01T00:00:08.000Z', can_message: false });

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
  const { env, gateway, messages, cli, serve } = await fixture(t);
  assert.equal((await cli('pair', '--message', '--port', '4700')).code, 0);
  const [device] = (await gateway.status()).devices;
  assert.deepEqual([device.answer, device.approve, device.message], [false, false, true]);
  const { call } = await serve();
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
  const board = await call('board');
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
  assert.equal(discover.json.result.resultType, 'complete');
  assert.deepEqual(discover.json.result.supportedVersions, ['2026-07-28']);
  assert.equal(discover.json.result._meta['io.modelcontextprotocol/serverInfo'].name, 'asb-connector');
  const tools = await modern('tools/list');
  assert.equal(tools.json.result.resultType, 'complete');
  assert.equal(tools.json.result.tools.length, 2);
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
  const config = { secret: 'S'.repeat(43), addresses: ['127.0.0.1'], gatewayPort: 1, fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  let fail = Object.assign(new Error('ASB did not answer in time.'), { sent: true });
  let answer = null;
  const server = createConnector(config, { request: async () => { if (answer) return answer; throw fail; } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (name, args) => (await (await fetch(`http://127.0.0.1:${port}/mcp/${config.secret}`, { method: 'POST',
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
  const large = await fetch(`http://127.0.0.1:${port}/mcp/${config.secret}`, { method: 'POST', body: 'x'.repeat(300 * 1024) });
  assert.equal(large.status, 413);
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
