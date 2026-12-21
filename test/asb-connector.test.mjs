import { Readable } from 'node:stream';
import { connectorInboxDir } from '../src/connector-inbox.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { boardSummary, configLoader, connectorPath, createConnector, DEVICE_NAME, gatewayRequest, labelFromTitle, LOCAL_CHECK_MS, main, readConfig, upgradeConfig,
  usagePath } from '../scripts/asb-connector.mjs';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { checkConnectorTitle } from '../src/connector-accounts.mjs';
import { connectorEventsPath } from '../src/connector-events.mjs';
import { createPhoneGateway, phoneSettingsPath, phoneTlsDir } from '../src/phone-gateway.mjs';
import { close, fakeTimers, freePort, listen, tlsTest } from './helpers.mjs';

// Synthetic board rows: one of each need, one working, one archived.
const dashboard = { threads: [
  { id: 'row-done', title: 'Fix the parser', projectName: 'alpha', sourceLabel: 'Codex', provider: 'codex', state: 'idle', pending: true,
    updatedAtMs: 5_000, machineName: 'desk', canMessage: true, canOpen: true, reference: 'asb:1/x/codex/y/codex:done', compactReference: 'asb:a211/done0000' },
  { id: 'row-approval', title: 'Write the report', projectName: 'beta', sourceLabel: 'Claude Code', provider: 'claude-desktop-code', surface: 'app',
    state: 'waiting', pending: true, pendingSource: 'user-action', updatedAtMs: 9_000, machineName: 'desk', canMessage: true, canOpen: true },
  { id: 'row-question', title: 'Pick a colour', sourceLabel: 'Claude Code', state: 'waiting', pending: true, pendingSource: 'user-question',
    questionText: 'Blue or green?', updatedAtMs: 8_000, machineName: 'laptop', remote: true, canMessage: false, canOpen: true, messageReason: 'relay' },
  { id: 'row-failed', title: 'Run the build', sourceLabel: 'OpenCode', state: 'idle', pending: true, alert: true, updatedAtMs: 7_000 },
  { id: 'row-working', title: 'Sort the files', sourceLabel: 'Codex', state: 'working', pending: false, updatedAtMs: 6_000, canMessage: true },
  { id: 'row-quiet', title: 'Old notes', sourceLabel: 'Codex', state: 'idle', pending: false, updatedAtMs: 1_000, messageReason: 'not-live' },
  { id: 'row-archived', title: 'Archived', sourceLabel: 'Codex', state: 'idle', pending: true, archived: true, updatedAtMs: 9_999 },
] };

// A real phone gateway on 127.0.0.1 in front of a fake engine. The fake engine also has the phone settings routes of the CLI.
async function fixture(t, localCheckMs) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  const env = { PATH: home, HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  const messages = [];
  const opens = [];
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
    const open = url.pathname.match(/^\/api\/threads\/([^/]+)\/open$/);
    try {
      if (request.method === 'GET' && url.pathname === '/api/dashboard') send(200, dashboard);
      else if (request.method === 'GET' && url.pathname === '/api/phone') send(200, await gateway.status());
      else if (request.method === 'POST' && url.pathname === '/api/phone/pairing') send(200, await gateway.createPairing());
      else if (request.method === 'POST' && device?.[2] === 'permissions') send(200, await gateway.updateDevicePermissions(device[1], body));
      else if (request.method === 'POST' && device?.[2] === 'revoke') send(200, await gateway.revokeDevice(device[1]));
      else if (request.method === 'POST' && message) {
        messages.push({ id: decodeURIComponent(message[1]), body, device: request.headers['x-asb-phone-device-name'] });
        send(200, { sent: true });
      } else if (request.method === 'POST' && open) {
        opens.push({ id: decodeURIComponent(open[1]), body });
        send(200, { opened: true, method: 'mock', threadId: decodeURIComponent(open[1]) });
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
    const code = await main(args, { env, platform: 'linux', localCheckMs, stdin: Readable.from(['from stdin']), print: (line) => out.push(line), printError: (line) => err.push(line) });
    return { code, out: out.join('\n'), err: err.join('\n') };
  };
  const config = async () => JSON.parse(await readFile(connectorPath(env, 'linux'), 'utf8'));
  const secretOf = async (label = 'default') => upgradeConfig(await config()).connectors[label].secret;
  // The connector as `asb connector run` makes it, on a free port: it reads the file again when it changes. A config object in
  // place of the loader serves that fixed config (for example an old copy).
  const serve = async (source = configLoader(env, 'linux'), options = {}) => {
    const server = createConnector(source, { version: '1.21.0', inboxDir: connectorInboxDir(env, 'linux'), ...options });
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
    return { server, port, post, call, forget: () => { paths = {}; } };
  };
  return { env, gateway, messages, opens, requests, cli, config, secretOf, serve };
}

tlsTest('asb connector pair makes a device that can read and send messages but not answer or approve, and the board tool lists the rows', async (t) => {
  const { env, gateway, messages, cli, config, serve } = await fixture(t);
  const paired = await cli('pair');
  assert.equal(paired.code, 0, paired.err);
  const file = await config();
  const saved = file.connectors.default;
  assert.deepEqual([file.schema, Object.keys(file.connectors), saved.message], [2, ['default'], true]);
  assert.match(paired.out, /It can read the board and send messages to sessions\./);
  assert.ok(paired.out.includes(`/mcp/${saved.secret}`));
  assert.equal(file.port, 4631);
  assert.equal((await stat(connectorPath(env, 'linux'))).mode & 0o777, 0o600);
  // A new phone may answer, approve, and message; the connector may only message.
  const [device] = (await gateway.status()).devices;
  assert.deepEqual({ id: device.id, name: device.name, answer: device.answer, approve: device.approve, message: device.message },
    { id: saved.deviceId, name: DEVICE_NAME, answer: false, approve: false, message: true });
  assert.match((await cli('pair')).err, /paired already/);

  const { post, call } = await serve();
  const hello = await post({ jsonrpc: '2.0', id: 0, method: 'initialize',
    params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'test', version: '1' } } });
  assert.equal(hello.status, 200);
  assert.equal(hello.json.result.protocolVersion, '2025-06-18');
  assert.deepEqual(hello.json.result.capabilities, { tools: {}, events: {} });
  assert.equal(hello.json.result.serverInfo.name, 'asb-connector');
  assert.equal((await post({ jsonrpc: '2.0', method: 'notifications/initialized' })).status, 202);
  const listed = await post({ jsonrpc: '2.0', id: 2, method: 'tools/list' }, { headers: { 'mcp-protocol-version': '2025-06-18' } });
  assert.deepEqual(listed.json.result.tools.map((tool) => tool.name), ['board', 'send_message', 'open_session', 'message_account', 'inbox', 'ack_inbox']);
  // The owner asked that each inbox tool says when to call it.
  const described = Object.fromEntries(listed.json.result.tools.map((tool) => [tool.name, tool.description]));
  assert.match(described.inbox, /Call inbox at the start of each turn and after you act\./);
  assert.match(described.ack_inbox, /Call it after you read and handled the messages/);
  assert.doesNotMatch(hello.json.result.instructions, /duet_sync|threads and tasks/i);
  assert.deepEqual(listed.json.result.tools[2].inputSchema, { type: 'object', properties: { session_id: { type: 'string',
    description: 'The id of a board row, or the asb: reference of that session.' } }, required: ['session_id'], additionalProperties: false });
  assert.deepEqual(listed.json.result.tools[2].annotations,
    { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: false });
  assert.match(described.open_session, /open_session cannot make it take messages/);
  assert.match(hello.json.result.instructions, /open_session opens or wakes a session that is not live/);
  assert.deepEqual(listed.json.result.tools[3].annotations,
    { readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false });
  assert.deepEqual(listed.json.result.tools[4].annotations,
    { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false });
  assert.deepEqual(listed.json.result.tools[5].annotations,
    { readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false });
  assert.equal(listed.json.result.tools[0].annotations.readOnlyHint, true);

  const board = await call('board');
  assert.equal(board.isError, false);
  const value = JSON.parse(board.text);
  assert.deepEqual({ needs: value.needs, working: value.working, total: value.total, shown: value.shown }, { needs: 4, working: 1, total: 6, shown: 6 });
  assert.deepEqual(value.sessions.map((row) => [row.id, row.needs]), [['row-approval', 'approval'], ['row-question', 'question'],
    ['row-failed', 'failed'], ['row-done', 'done'], ['row-working', null], ['row-quiet', null]]);
  assert.deepEqual(value.sessions[1], { id: 'row-question', title: 'Pick a colour', app: 'Claude Code', machine: 'laptop', state: 'waiting',
    needs: 'question', question: 'Blue or green?', updated_at: '1970-01-01T00:00:08.000Z', can_message: false, can_open: false, can_resume: false,
    message_reason: 'relay' });
  assert.deepEqual(value.sessions.map((row) => [row.id, row.can_open, row.message_reason]), [['row-approval', true, undefined],
    ['row-question', false, 'relay'], ['row-failed', false, undefined], ['row-done', true, undefined], ['row-working', false, undefined],
    ['row-quiet', false, 'not-live']]);
  // A member row (m:) opens only on its own machine.
  assert.equal(boardSummary({ threads: [{ id: 'm:abc:row', canOpen: true }] }).sessions[0].can_open, false);
  assert.deepEqual(boardSummary({ threads: [{ id: 'closed', canResume: true }, { id: 'm:abc:closed', canResume: true },
    { id: 'far', canResume: true, remote: true }] }).sessions.map((row) => [row.id, row.can_resume]),
  [['closed', true], ['far', false], ['m:abc:closed', false]]);
  // A row with an app name and its own profile or account name shows both, as the board card does.
  const named = boardSummary({ threads: [{ id: 'profile', title: 'T', providerLabel: 'Codex', sourceLabel: 'Personal', state: 'idle' },
    { id: 'same', title: 'S', providerLabel: 'Codex', sourceLabel: 'Codex', state: 'idle' }] });
  assert.deepEqual(named.sessions.map((row) => row.app), ['Codex · Personal', 'Codex']);

  // A blank text never reaches the engine.
  assert.equal((await call('send_message', { session_id: 'row-working', text: ' ' })).isError, true);
  assert.equal(messages.length, 0);
  const unknown = await post({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'approve', arguments: {} } });
  assert.equal(unknown.json.error.code, -32602);
  assert.equal((await post({ jsonrpc: '2.0', id: 4, method: 'resources/list' })).json.error.code, -32601);
});

tlsTest('asb connector pair lets send_message reach a session through the phone gateway', async (t) => {
  const { env, gateway, messages, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair', '--port', '4700')).code, 0);
  assert.equal((await cli('pair', '--message')).code, 2);
  const old = await config();
  assert.equal(old.port, 4700);
  const [device] = (await gateway.status()).devices;
  assert.deepEqual([device.answer, device.approve, device.message], [false, false, true]);
  const { post, call } = await serve();
  const sent = await call('send_message', { session_id: 'row working/1', text: 'Run the tests again.' });
  assert.deepEqual(sent, { isError: false, text: 'Sent. The session gets it with a first line that names this account as an AI account.' });
  assert.equal(messages.length, 1);
  assert.equal(messages[0].id, 'row working/1');
  assert.equal(messages[0].device, encodeURIComponent(DEVICE_NAME));
  // The session must not take a cloud account's text for the owner's own words.
  assert.equal(messages[0].body.text,
    '[Sent from the connector account default (Claude Duet) through ASB. It is an AI account, not the owner.]\nRun the tests again.');
  assert.match(messages[0].body.messageId, /^[0-9a-f]{32}$/);
  assert.deepEqual(Object.keys(messages[0].body).sort(), ['messageId', 'text']);
  // A saved message: false permission (from an older ASB) does not block a connector device.
  await gateway.updateDevicePermissions(device.id, { answer: false, approve: false, message: false });
  assert.equal((await gateway.status()).devices[0].message, true);
  assert.equal((await call('send_message', { session_id: 'row-working', text: 'Again.' })).isError, false);
  assert.equal(messages.length, 2);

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
  assert.equal(messages.length, 2);
  assert.equal((await cli('run')).err, 'asb connector: The connector is not paired. Run: asb connector pair');
});

tlsTest('open_session opens a board row on the PC through the phone open route, and refuses rows that it cannot open', async (t) => {
  const { messages, opens, requests, cli, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  const { call } = await serve();
  const opened = 'Opened on the PC. Call board until can_message is true, then send_message.';
  // By row id and by asb: reference (full or short): the engine gets the open of that row with an empty body.
  for (const session_id of ['row-done', 'asb:a211/done0000', 'asb:1/x/codex/y/codex:done']) {
    assert.deepEqual(await call('open_session', { session_id }), { isError: false, text: opened });
  }
  assert.deepEqual(opens, Array.from({ length: 3 }, () => ({ id: 'row-done', body: undefined })));
  assert.deepEqual(await call('open_session', { session_id: 'row-approval' }),
    { isError: false, text: 'Opened on the PC. The session is live; send_message can reach it.' });
  assert.equal(opens.length, 4);
  // A row of another machine, a row with no way to open, and an unknown id never reach the open route.
  requests.length = 0;
  assert.deepEqual(await call('open_session', { session_id: 'row-question' }),
    { isError: true, text: 'This session cannot be opened from here. It is on another machine; open it there.' });
  assert.deepEqual(await call('open_session', { session_id: 'row-quiet' }),
    { isError: true, text: 'This session cannot be opened from here. ASB has no way to open it on this PC.' });
  assert.deepEqual(await call('open_session', { session_id: 'row-nothing' }),
    { isError: true, text: 'No session on the board has the id row-nothing. Call board.' });
  assert.match((await call('open_session', { session_id: 'asb:a211/zzzzzzzz' })).text,
    /^No session on the board has the reference asb:a211\/zzzzzzzz\. Call board and use the id of a row with can_open or can_resume true\.$/);
  assert.equal((await call('open_session', {})).isError, true);
  assert.ok(requests.every((url) => !url.endsWith('/open')), requests.join(' '));
  assert.equal(opens.length, 4);
  assert.equal(messages.length, 0);
});

test('open_session reports the open replies of ASB', async (t) => {
  const entry = { deviceId: 'a'.repeat(12), secret: 'S'.repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  let answer;
  const routes = [];
  const server = createConnector({ schema: 2, port: 4631, connectors: { default: entry } }, { request: async (gateway, route, options) => {
    routes.push([route, options?.body]);
    if (route === '/phone/v1/dashboard') return { status: 200, body: { threads: [{ id: 'row', canOpen: true, provider: 'claude-desktop-code', surface: 'app' }] } };
    if (answer instanceof Error) throw answer;
    return answer;
  } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async () => (await (await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST',
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'open_session', arguments: { session_id: 'row' } } }) })).json()).result;
  answer = { status: 200, body: { opened: true } };
  const opened = await call();
  assert.equal(opened.isError, false);
  assert.equal(opened.content[0].text, 'Opened in the app on the PC. The app shows this Claude Desktop session but starts it only when the owner sends a message in it there, '
    + 'so send_message cannot reach it until then. Do not poll board for it; ask the owner to send a message in the app.');
  routes.length = 0;
  const replies = [[{ status: 200, body: { opened: false } }, 'ASB did not open the session.'],
    [{ status: 500, body: { error: 'Failed to open thread', detail: 'busy' } }, 'busy'],
    [{ status: 404, body: { error: 'Thread not found.' } }, 'Thread not found.'], [{ status: 502, body: null }, 'ASB returned HTTP 502.'],
    [{ status: 401, body: { error: 'Unknown device.', detail: 'x' } }, /^This connector is not paired with ASB now\./],
    [Object.assign(new Error('connect ECONNREFUSED'), { sent: false }), 'Cannot reach ASB on the PC: connect ECONNREFUSED']];
  for (const [reply, expected] of replies) {
    answer = reply;
    const { isError, content: [{ text }] } = await call();
    assert.equal(isError, true);
    if (expected instanceof RegExp) assert.match(text, expected); else assert.equal(text, expected);
  }
  assert.deepEqual(routes.filter(([route]) => route !== '/phone/v1/dashboard'), replies.map(() => ['/phone/v1/threads/row/open', {}]));
});

test('open_session resumes a closed CLI row with via resume, at most 6 an hour for each account', async (t) => {
  const entry = { deviceId: 'a'.repeat(12), secret: 'S'.repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  let clock = 10_000_000;
  let answer = { status: 200, body: { opened: true, method: 'cli-resume' } };
  const opens = [];
  const threads = [{ id: 'closed', canOpen: false, canResume: true, reference: 'asb:1/x/y/z/w', compactReference: 'asb:a211/closed00' },
    { id: 'app', canOpen: true, canResume: true }];
  const server = createConnector({ schema: 2, port: 4631, connectors: { default: entry } }, { now: () => clock,
    request: async (gateway, route, options) => {
      if (route === '/phone/v1/dashboard') return { status: 200, body: { threads } };
      opens.push([route, options?.body]);
      if (answer instanceof Error) throw answer;
      return answer;
    } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (session_id) => (await (await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST',
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'open_session', arguments: { session_id } } }) })).json()).result;
  const started = 'Started the session in a new terminal window on the PC. Do not call open_session for it again for 30 s. '
    + 'Call board until can_message is true, then send_message.';
  assert.deepEqual(await call('asb:a211/closed00'), { content: [{ type: 'text', text: started }], isError: false });
  assert.deepEqual(opens, [['/phone/v1/threads/closed/open', { via: 'resume' }]]);
  // A row that can open opens plainly and never counts as a resume.
  assert.equal((await call('app')).isError, false);
  assert.deepEqual(opens.at(-1), ['/phone/v1/threads/app/open', {}]);
  // A failed resume gives its slot back.
  for (const failed of [{ status: 500, body: { error: 'Failed to open thread', detail: 'busy' } }, { status: 200, body: { opened: false } },
    Object.assign(new Error('connect ECONNREFUSED'), { sent: false })]) {
    answer = failed;
    const reply = await call('closed');
    assert.equal(reply.isError, true);
    // A network error is a tool result, not an RPC error.
    if (failed instanceof Error) assert.equal(reply.content[0].text, 'Cannot reach ASB on the PC: connect ECONNREFUSED');
  }
  answer = { status: 200, body: { opened: true } };
  for (let index = 0; index < 5; index += 1) assert.equal((await call('closed')).content[0].text, started);
  opens.length = 0;
  const refused = await call('closed');
  assert.deepEqual([refused.isError, refused.content[0].text],
    [true, 'This account started 6 sessions on the PC in the last hour. Wait before you start more.']);
  assert.deepEqual(opens, []);
  // Plain opens have no connector limit.
  assert.equal((await call('app')).isError, false);
  clock += 3_600_000;
  assert.equal((await call('closed')).content[0].text, started);
});

test('open_session wakes a closed Claude Desktop row with the wake config as a resume, inside the same hourly limit', async (t) => {
  const entry = { deviceId: 'a'.repeat(12), secret: 'S'.repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  const opens = [];
  const desktop = { provider: 'claude-desktop-code', surface: 'app', canOpen: true };
  const threads = [{ id: 'wake', ...desktop, canWake: true }, { id: 'plain', ...desktop }, { id: 'live', ...desktop, canWake: true, canMessage: true }];
  assert.deepEqual(boardSummary({ threads }).sessions.map((row) => [row.id, row.can_resume]).sort(), [['live', false], ['plain', false], ['wake', true]]);
  const server = createConnector({ schema: 2, port: 4631, connectors: { default: entry } }, {
    request: async (gateway, route, options) => {
      if (route === '/phone/v1/dashboard') return { status: 200, body: { threads } };
      opens.push([route, options?.body]);
      return { status: 200, body: { opened: true, method: 'wake' } };
    } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (session_id) => (await (await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST',
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'open_session', arguments: { session_id } } }) })).json()).result;
  const woken = await call('wake');
  assert.equal(woken.isError, false);
  assert.match(woken.content[0].text, /^Started the Claude Desktop session with no window on the PC\./);
  assert.deepEqual(opens, [['/phone/v1/threads/wake/open', { via: 'resume' }]]);
  assert.match((await call('plain')).content[0].text, /starts it only when the owner sends a message in it there/);
  assert.deepEqual(opens.at(-1), ['/phone/v1/threads/plain/open', {}]);
  for (let index = 0; index < 5; index += 1) assert.equal((await call('wake')).isError, false);
  assert.equal((await call('wake')).content[0].text, 'This account started 6 sessions on the PC in the last hour. Wait before you start more.');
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
  const retired = await modern('tools/call', { name: 'duet_sync' }, { 'mcp-name': 'duet_sync' });
  assert.equal(retired.status, 200);
  assert.deepEqual(retired.json.result, { resultType: 'complete', isError: true,
    content: [{ type: 'text', text: 'Unknown tool: duet_sync. ASB no longer has this tool.' }] });
  const discover = await modern('server/discover');
  assert.equal(discover.status, 200);
  assert.ok(discover.json.result.instructions.endsWith('This connector is default (app Claude Duet, label default).'));
  assert.equal(discover.json.result.resultType, 'complete');
  assert.deepEqual(discover.json.result.supportedVersions, ['2026-07-28']);
  assert.equal(discover.json.result._meta['io.modelcontextprotocol/serverInfo'].name, 'asb-connector');
  const tools = await modern('tools/list');
  assert.equal(tools.json.result.resultType, 'complete');
  assert.equal(tools.json.result.tools.length, 6);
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
  const code = await main(['pair'], { env: { ...env, XDG_CONFIG_HOME: blocked }, platform: 'linux', print: () => {},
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
  const routes = [];
  let threads = [{ id: 'row', provider: 'codex' }, { id: 'app', provider: 'claude-desktop-code', surface: 'app', compactReference: 'asb:a211/app00000' }];
  const server = createConnector(config, { request: async (gateway, route) => {
    routes.push(route);
    if (route === '/phone/v1/dashboard') {
      if (!threads) throw fail;
      return { status: 200, body: { threads } };
    }
    if (answer) return answer;
    throw fail;
  } });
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
  const board = '/phone/v1/dashboard';
  assert.ok(!routes.includes(board));
  answer = { status: 409, body: { error: 'Open the session on the PC to send a message.' } };
  const hint = 'Open the session on the PC to send a message. Call open_session with this session_id, then call board until can_message is true.';
  const notStarted = 'This Claude Desktop session is not started. The app starts it only when the owner sends a message in it on the PC. open_session cannot start it.';
  const appMessage = '/phone/v1/threads/app/message';
  for (const [session_id, expected, requests] of [['row', hint, ['/phone/v1/threads/row/message', board]],
    ['app', notStarted, [appMessage, board]], ['asb:a211/app00000', notStarted, [board, appMessage]]]) {
    routes.length = 0;
    const reply = await call('send_message', { session_id, text: 'Hello' });
    assert.equal(reply.isError, true);
    assert.equal(reply.content[0].text, expected);
    assert.deepEqual(routes, requests);
  }
  threads = null;
  assert.equal((await call('send_message', { session_id: 'app', text: 'Hello' })).content[0].text, hint);
  answer = { status: 409, body: { error: 'Two session lists on this PC name this session. ASB cannot tell which one gets the message.' } };
  assert.equal((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, answer.body.error);
  answer = { status: 409, body: { error: 'This session cannot take typing from the phone. Send it on the PC. Run the session in kitty or tmux to send from the phone.' } };
  assert.equal((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, answer.body.error);
  answer = null;
  fail = Object.assign(new Error('connect ECONNREFUSED'), { sent: false });
  assert.match((await call('send_message', { session_id: 'row', text: 'Hello' })).content[0].text, /^Cannot reach ASB on the PC/);
  assert.match((await call('send_message', { session_id: 'é'.repeat(200), text: 'Hello' })).content[0].text, /^Give session_id/);
  const large = await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST', body: 'x'.repeat(300 * 1024) });
  assert.equal(large.status, 413);
});

test('send_message takes the asb: reference of a session and sends to its board row', async (t) => {
  const entry = { deviceId: 'a'.repeat(12), secret: 'S'.repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  const config = { schema: 2, port: 4631, connectors: { default: entry } };
  const full = 'asb:1/a211dbd7c4d59f96/source-1/0123456789abcdef0123456789abcdef/claude-local:local_1';
  let threads = [{ id: 'source-1:claude-desktop-code:local_1', reference: full, compactReference: 'asb:a211/tpc6jec2', canMessage: true },
    { id: 'other-row', reference: 'asb:1/x/y/z/w', compactReference: 'asb:a211/other00', canMessage: true }];
  const routes = [];
  const server = createConnector(config, { request: async (gateway, route) => {
    routes.push(route);
    return route === '/phone/v1/dashboard' ? { status: 200, body: { threads } } : { status: 200, body: { sent: true } };
  } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (args) => (await (await fetch(`http://127.0.0.1:${port}/mcp/${entry.secret}`, { method: 'POST',
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'send_message', arguments: args } }) })).json()).result;
  const target = `/phone/v1/threads/${encodeURIComponent(threads[0].id)}/message`;
  for (const session_id of ['asb:a211/tpc6jec2', full]) {
    routes.length = 0;
    assert.equal((await call({ session_id, text: 'Hello' })).isError, false);
    assert.deepEqual(routes, ['/phone/v1/dashboard', target]);
  }
  // An unknown reference never reaches the message route, and the text does not say that the session cannot get messages.
  routes.length = 0;
  const unknown = await call({ session_id: 'asb:a211/zzzzzzzz', text: 'Hello' });
  assert.equal(unknown.isError, true);
  assert.match(unknown.content[0].text, /^No session on the board has the reference asb:a211\/zzzzzzzz\./);
  assert.deepEqual(routes, ['/phone/v1/dashboard']);
  threads = [...threads, { ...threads[0], id: 'twin' }];
  assert.match((await call({ session_id: 'asb:a211/tpc6jec2', text: 'Hello' })).content[0].text, /^More than one session/);
  // A board row id goes straight to the message route.
  routes.length = 0;
  assert.equal((await call({ session_id: 'other-row', text: 'Hello' })).isError, false);
  assert.deepEqual(routes, ['/phone/v1/threads/other-row/message']);
});

tlsTest('a schema 1 connector file loads as the label default and keeps its secret', async (t) => {
  const { env, gateway, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  // The file as the first release of the connector wrote it.
  const { port, connectors: { default: entry } } = await config();
  const { message, app, title, ...rest } = entry;
  assert.deepEqual([app, title], ['claude-duet', 'default']);
  assert.equal(message, true);
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 1, ...rest, port }), { mode: 0o600 });
  const { call, post } = await serve();
  assert.equal(JSON.parse((await call('board')).text).total, 6);
  const hello = await post({ jsonrpc: '2.0', id: 1, method: 'initialize' });
  assert.ok(hello.json.result.instructions.endsWith('This connector is default (app Claude Duet, label default).'));
  // The message right was not saved in schema 1: `list` asks the engine.
  assert.equal((await cli('list')).out, `default  Claude Duet · default  messages on  device ${entry.deviceId}`);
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

tlsTest('two labels share one port, each with its own device and token', async (t) => {
  const { gateway, messages, cli, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  const second = await cli('pair', '--name', 'work-2');
  assert.equal(second.code, 0, second.err);
  assert.match(second.out, /as "Claude connector \(work-2\)"\. It can read the board and send messages to sessions\./);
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
  // Each label sends with its own device, also with a saved message: false permission.
  await gateway.updateDevicePermissions(connectors['work-2'].deviceId, { answer: false, approve: false, message: false });
  const sent = await call('send_message', { session_id: 'row-working', text: 'From work.' }, 'work-2');
  assert.equal(sent.isError, false);
  assert.equal(messages.length, 1);
  assert.equal(messages[0].device, encodeURIComponent('Claude connector (work-2)'));
  assert.equal(messages[0].body.text, '[Sent from the connector account work-2 (Claude Duet) through ASB. It is an AI account, not the owner.]\nFrom work.');
  assert.equal((await call('send_message', { session_id: 'row-working', text: 'From default.' })).isError, false);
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
  // Event subscriptions of a label go with it.
  const eventsFile = connectorEventsPath(env, 'linux');
  const subscription = (label) => ({ label, owner: 'f'.repeat(64), name: 'inbox.message', url: 'https://connectors.api.openai.com/x',
    secret: `whsec_${'A'.repeat(32)}`, refreshBeforeMs: 1 });
  await mkdir(path.dirname(eventsFile), { recursive: true });
  await writeFile(eventsFile, JSON.stringify({ schema: 1, subscriptions: { [`sub_${'1'.repeat(32)}`]: subscription('a'),
    [`sub_${'2'.repeat(32)}`]: subscription('b') }, notified: { a: 1, b: 2 } }));
  const subscribed = async () => { const { subscriptions, notified } = JSON.parse(await readFile(eventsFile, 'utf8'));
    return [Object.values(subscriptions).map((item) => item.label), Object.keys(notified)]; };
  const removed = await cli('unpair', '--name', 'a');
  assert.deepEqual(await subscribed(), [['b'], ['b']]);
  assert.equal(removed.code, 0, removed.err);
  assert.equal(removed.out, 'Removed the connector "a". Its URL no longer works.');
  assert.deepEqual(Object.keys((await config()).connectors).sort(), ['b', 'default']);
  assert.deepEqual((await gateway.status()).devices.map((device) => device.id).sort(), [connectors.b.deviceId, connectors.default.deviceId].sort());
  assert.equal((await post({ jsonrpc: '2.0', id: 1, method: 'tools/list' }, { label: 'a' })).status, 404);
  assert.equal(JSON.parse((await call('board')).text).total, 6);
  assert.equal(JSON.parse((await call('board', {}, 'b')).text).total, 6);
  assert.match((await cli('unpair', '--name', 'a')).err, /No connector has the label "a"/);
  assert.equal((await cli('unpair', '--all', '--name', 'b')).code, 2);
  // A device that the owner revoked separately still leaves the file cleanly.
  await gateway.revokeDevice(connectors.b.deviceId);
  assert.match((await cli('list')).out, /^b {2}Claude Duet · b {2}messages on {2}device [a-f0-9]{12} {2}\(removed in ASB\)$/m);
  const all = await cli('unpair', '--all');
  assert.equal(all.code, 0, all.err);
  assert.deepEqual(await subscribed(), [[], []]);
  assert.equal((await gateway.status()).devices.length, 0);
  await assert.rejects(stat(connectorPath(env, 'linux')), { code: 'ENOENT' });
  assert.equal((await post({ jsonrpc: '2.0', id: 1, method: 'tools/list' })).status, 404);
  assert.equal((await cli('list')).out, 'The connector is not paired.');
  assert.equal((await cli('unpair', '--all')).out, 'The connector is not paired.');
});

tlsTest('list and url never print a token, and list prints no secret', async (t) => {
  const { cli, config } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await cli('pair', '--name', 'phone-2', '--app', 'other', '--title', 'Second')).code, 0);
  const { connectors } = await config();
  const listed = await cli('list');
  assert.equal(listed.code, 0);
  assert.equal(listed.out, [`default  Claude Duet · default  messages on  device ${connectors.default.deviceId}`,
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
  const env = { PATH: home, HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  await mkdir(path.dirname(connectorPath(env, 'linux')), { recursive: true });
  await writeFile(connectorPath(env, 'linux'), '{"schema":2,"port":4631,"connectors":{"Bad Label":{}}}');
  const err = [];
  assert.equal(await main(['pair'], { env, platform: 'linux', print: () => {}, printError: (line) => err.push(line) }), 1);
  assert.match(err.join('\n'), /is not a valid connector file/);
  assert.equal(await readFile(connectorPath(env, 'linux'), 'utf8'), '{"schema":2,"port":4631,"connectors":{"Bad Label":{}}}');
});

test('boardSummary gives only a closed Claude Desktop app row the app-not-started reason', () => {
  const app = { id: 'app', provider: 'claude-desktop-code', surface: 'app', messageReason: 'not-live' };
  const { sessions } = boardSummary({ threads: [app, { ...app, id: 'cli', provider: 'claude-code-cli', surface: 'cli' },
    { ...app, id: 'desktop-cli', surface: 'cli' }, { ...app, id: 'live', canMessage: true }, { ...app, id: 'relay', messageReason: 'relay' }] });
  assert.deepEqual(sessions.map((row) => row.message_reason), ['app-not-started', 'not-live', 'not-live', 'not-live', 'relay']);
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

test('boardSummary gives each row its short asb: reference, else the full one, so an AI account can match the name the owner uses', () => {
  const rows = boardSummary({ threads: [
    { id: 'a', state: 'idle', updatedAtMs: 3, reference: 'asb:1/full-a', compactReference: 'asb:1a2b/aaaa1111' },
    { id: 'b', state: 'idle', updatedAtMs: 2, reference: 'asb:1/full-b' },
    { id: 'c', state: 'idle', updatedAtMs: 1 }] }).sessions;
  assert.deepEqual(rows.map((row) => row.reference), ['asb:1a2b/aaaa1111', 'asb:1/full-b', undefined]);
});

test('the package has the connector script', () => {
  assert.ok(RUNTIME_FILES.includes('scripts/asb-connector.mjs'));
});

test('connector titles count code points and reject controls and format characters', () => {
  const title = '𐐀'.repeat(40);
  assert.equal(checkConnectorTitle(title), title);
  assert.equal(checkConnectorTitle(' One   two '), 'One two');
  for (const bad of [null, '', title + 'x', 'a\tb', 'a b', 'a b', 'a​b']) assert.equal(checkConnectorTitle(bad), null);
});

tlsTest('duet_sync is unknown; run and unpair delete old lists', async (t) => {
  const { env, cli, serve } = await fixture(t);
  const dir = path.join(env.XDG_STATE_HOME, 'asb', 'duet');
  const seed = async () => {
    await mkdir(dir, { recursive: true });
    await writeFile(path.join(dir, 'default.json'), '{}');
  };
  await seed();
  assert.match((await cli('run')).err, /not paired/);
  await assert.rejects(stat(dir), { code: 'ENOENT' });
  assert.equal((await cli('pair')).code, 0);
  const { post } = await serve();
  const reply = await post({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'duet_sync' } });
  assert.equal(reply.status, 200);
  assert.deepEqual(reply.json.result, { isError: true,
    content: [{ type: 'text', text: 'Unknown tool: duet_sync. ASB no longer has this tool.' }] });
  const unknown = await post({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'missing' } });
  assert.deepEqual(unknown.json.error, { code: -32602, message: 'Unknown tool: missing' });
  await seed();
  assert.equal((await cli('unpair')).code, 0);
  await assert.rejects(stat(dir), { code: 'ENOENT' });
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
  const entry = file.connectors['gpt-personal'];
  assert.deepEqual([Object.keys(file.connectors), entry.app, entry.title], [['gpt-personal'], 'chatgpt', 'GPT personal']);
  assert.deepEqual(await readConfig(env, 'linux'), file);
  for (const fields of [{ app: 'bad' }, { app: ['other'] }, { title: 'x'.repeat(41) }, { title: 'a\u0000b' }]) {
    file.connectors['gpt-personal'] = { ...entry, ...fields };
    await writeFile(connectorPath(env, 'linux'), JSON.stringify(file));
    await assert.rejects(readConfig(env, 'linux'), /not a valid connector file/);
  }
});

tlsTest('rename keeps the pairing, without an engine request', async (t) => {
  const { cli, requests, config, serve } = await fixture(t);
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await cli('pair', '--name', 'duet-2')).code, 0);
  const before = await config();
  const count = requests.length;
  const { post, call } = await serve();
  for (const args of [['--name', 'x'], ['--title']]) assert.equal((await cli('rename', ...args)).code, 2);
  assert.match((await cli('rename', '--name', 'x', '--title', 'X')).err, /No connector has the label "x"/);
  const renamed = await cli('rename', '--name', 'duet-2', '--title', '  Duet   2 ');
  assert.equal(renamed.out, 'Renamed "duet-2": Claude Duet · Duet 2.');
  const hello = await post({ jsonrpc: '2.0', id: 1, method: 'initialize' }, { label: 'duet-2' });
  assert.ok(hello.json.result.instructions.endsWith('This connector is Duet 2 (app Claude Duet, label duet-2).'));
  const changes = { app: 'chatgpt', title: 'GPT personal' };
  assert.equal((await cli('rename', '--name', 'duet-2', '--app', changes.app, '--title', changes.title)).code, 0);
  Object.assign(before.connectors['duet-2'], changes);
  assert.deepEqual(await config(), before);
  assert.equal((await call('inbox', {}, 'duet-2')).text, 'Inbox of GPT personal (label duet-2).\n\nNo messages.');
  assert.equal(requests.length, count);
});

tlsTest('send and inbox use only the paired label, and unpair removes only its queue', async (t) => {
  const { env, cli, serve } = await fixture(t);
  assert.ok(RUNTIME_FILES.includes('src/connector-inbox.mjs'));
  assert.ok(RUNTIME_FILES.includes('src/connector-events.mjs'));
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
  const file = path.join(connectorInboxDir(env, 'linux'), 'default.json');
  const before = await readFile(file);
  assert.deepEqual(await call('inbox', { ack_through: 1 }), { isError: true,
    text: 'inbox takes no arguments. To remove messages that you read, call ack_inbox with through set to the highest id.' });
  assert.deepEqual(await call('ack_inbox', { through: '1' }), { isError: true, text: 'through must be a safe integer of 0 or more.' });
  assert.match((await call('inbox')).text, /^Inbox of default \(label default\)\.\n\n#1 \S+Z from PC session:\nhello\n\n#2 \S+Z from PC session:\nfrom stdin$/);
  assert.deepEqual(await readFile(file), before);
  assert.deepEqual(await call('ack_inbox', { through: 1 }), { isError: false, text: 'Removed 1 message(s). 1 message(s) wait.' });
  assert.match((await call('inbox')).text, /^Inbox of default \(label default\)\.\n\n#2 \S+Z from PC session:\nfrom stdin$/);
  assert.equal((await cli('unpair', '--name', 'work')).code, 0);
  const dir = connectorInboxDir(env, 'linux');
  await assert.rejects(stat(path.join(dir, 'work.json')), { code: 'ENOENT' });
  assert.match((await call('inbox')).text, /^Inbox of default \(label default\)\.\n\n#2 /);
});

// The one JSON line of a --json command. A command that works prints nothing on stderr.
async function json(cli, ...args) {
  const reply = await cli(...args, '--json');
  assert.equal(reply.code, 0, reply.err);
  assert.equal(reply.err, '');
  assert.match(reply.out, /^[^\n]+$/);
  return JSON.parse(reply.out);
}

// A --json command that fails prints nothing on stdout and one line on stderr.
async function jsonFails(cli, code, ...args) {
  const reply = await cli(...args, '--json');
  assert.deepEqual([reply.code, reply.out], [code, '']);
  assert.match(reply.err, /^asb connector: [^\n]+$/);
  return reply.err;
}

// Polls until `read` gives a value that is not false, then gives that value.
async function until(read) {
  for (let tries = 0; tries < 150; tries += 1) {
    const value = await read();
    if (value) return value;
    await delay(20);
  }
  assert.fail('The wait ended without the expected state.');
}

test('labelFromTitle makes a kebab-case label of at most 32 characters that no other label has', () => {
  assert.equal(labelFromTitle('GPT Personal', []), 'gpt-personal');
  assert.equal(labelFromTitle('GPT Personal', ['gpt-personal']), 'gpt-personal-2');
  assert.equal(labelFromTitle('GPT Personal', ['gpt-personal', 'gpt-personal-2']), 'gpt-personal-3');
  // Other characters are dropped, not turned into letters. Spaces and hyphens in a row are one hyphen.
  assert.equal(labelFromTitle('Ünïcode!!', []), 'ncode');
  assert.equal(labelFromTitle('  Duet -- 2 / work  ', []), 'duet-2-work');
  for (const title of ['!!', 'Ü', '---', ' ']) assert.equal(labelFromTitle(title, []), 'account');
  assert.equal(labelFromTitle('!!', ['account']), 'account-2');
  // A cut at 32 characters never leaves a hyphen at the end, with or without a number.
  assert.equal(labelFromTitle(`${'a'.repeat(31)} ${'b'.repeat(8)}`, []), 'a'.repeat(31));
  assert.equal(labelFromTitle('x'.repeat(40), []), 'x'.repeat(32));
  assert.equal(labelFromTitle('x'.repeat(40), ['x'.repeat(32)]), `${'x'.repeat(30)}-2`);
  const taken = `${'a'.repeat(29)}-bb`;
  assert.equal(taken.length, 32);
  assert.equal(labelFromTitle(`${'a'.repeat(29)} bb`, [taken]), `${'a'.repeat(29)}-2`);
});

test('the server gives a client 10 s for the headers and 30 s for the whole request', () => {
  const server = createConnector({ schema: 2, port: 4631, connectors: {} });
  assert.deepEqual([server.headersTimeout, server.requestTimeout], [10_000, 30_000]);
});

tlsTest('every --json command prints one JSON line as the contract says, and no secret leaves except in pair, url, and rotate', async (t) => {
  const { env, cli, config, gateway, serve } = await fixture(t);
  const { port } = await serve();
  // A file with a port and no label gives the empty list.
  const unused = await freePort();
  await mkdir(path.dirname(connectorPath(env, 'linux')), { recursive: true });
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 2, port: unused, connectors: {} }));
  assert.deepEqual(await json(cli, 'list'), { publicUrl: null, publicUrlSource: null, port: unused, running: false, accounts: [] });
  assert.deepEqual(await json(cli, 'check'), { accounts: [] });
  await rm(connectorPath(env, 'linux'));
  assert.deepEqual(await json(cli, 'unpair', '--all'), { removed: [] });

  const paired = await json(cli, 'pair', '--app', 'chatgpt', '--title', 'GPT Personal', '--port', String(port));
  const { secret, token, deviceId } = (await config()).connectors['gpt-personal'];
  assert.deepEqual(paired, { label: 'gpt-personal', url: null, path: `/mcp/${secret}` });
  assert.deepEqual(await json(cli, 'url', '--name', 'gpt-personal'), paired);
  const account = { label: 'gpt-personal', app: 'chatgpt', appName: 'ChatGPT', title: 'GPT Personal', message: true, deviceId, deviceMissing: false,
    lastRequestAtMs: 0, requestCount: 0, lastClient: null, clientMismatch: false };
  const listed = await json(cli, 'list');
  assert.deepEqual(listed, { publicUrl: null, publicUrlSource: null, port, running: true, accounts: [account] });
  const checked = await json(cli, 'check');
  assert.deepEqual(checked.accounts.map((item) => [item.label, item.steps.map((step) => step.step)]), [['gpt-personal', ['local', 'public', 'device', 'messages']]]);
  for (const output of [JSON.stringify(listed), JSON.stringify(checked)]) {
    for (const value of [secret, token, '/mcp/']) assert.ok(!output.includes(value));
  }

  // The message right comes from the engine, which keeps it on for a connector device. A device revoked separately shows as missing.
  await gateway.updateDevicePermissions(deviceId, { answer: false, approve: false, message: false });
  assert.equal((await json(cli, 'list')).accounts[0].message, true);
  assert.deepEqual(await json(cli, 'rename', '--name', 'gpt-personal', '--app', 'other', '--title', 'Work'),
    { label: 'gpt-personal', app: 'other', appName: 'AI account', title: 'Work' });
  await gateway.revokeDevice(deviceId);
  const [missing] = (await json(cli, 'list')).accounts;
  assert.deepEqual([missing.app, missing.title, missing.deviceMissing], ['other', 'Work', true]);
  const rotated = await json(cli, 'rotate', '--name', 'gpt-personal');
  assert.deepEqual(Object.keys(rotated), ['label', 'url', 'path']);
  assert.match(rotated.path, /^\/mcp\/[A-Za-z0-9_-]{43}$/);
  assert.notEqual(rotated.path, paired.path);

  await json(cli, 'pair', '--name', 'plain');
  assert.deepEqual(await json(cli, 'unpair', '--name', 'plain'), { removed: ['plain'] });

  // A failure prints nothing on stdout and one line on stderr, and the line has no secret, token, or URL path.
  const lines = [
    await jsonFails(cli, 1, 'url', '--name', 'gone'),
    await jsonFails(cli, 1, 'rotate', '--name', 'gone'),
    await jsonFails(cli, 1, 'rename', '--name', 'gone', '--title', 'X'),
    await jsonFails(cli, 1, 'check', '--name', 'gone'),
    await jsonFails(cli, 1, 'unpair', '--name', 'gone'),
    await jsonFails(cli, 1, 'public-url', `https://example.org${rotated.path}`),
    await jsonFails(cli, 2, 'pair', '--app', 'nope'),
    await jsonFails(cli, 2, 'rotate'),
    await jsonFails(cli, 2, 'list', 'extra'),
  ];
  assert.equal(lines[0], 'asb connector: No connector has the label "gone". See: asb connector list');
  for (const line of lines) for (const value of [secret, token, rotated.path.slice(5), 'example.org']) assert.ok(!line.includes(value), line);
  await rm(path.join(env.XDG_RUNTIME_DIR, 'asb/service.json'));
  assert.equal(await jsonFails(cli, 1, 'pair'), 'asb connector: ASB is not running. Start it: asb engine start.');
  // Without the engine, list still works: the saved switch, and no device is missing.
  const [offline] = (await json(cli, 'list')).accounts;
  assert.deepEqual([offline.message, offline.deviceMissing], [true, false]);
});

tlsTest('public-url saves, prints, and clears an https origin; Funnel gives one only for the connector port', async (t) => {
  const { env, cli, config, secretOf } = await fixture(t);
  const log = path.join(env.HOME, 'tailscale.log');
  // A fake tailscale on PATH. It logs its arguments and knows only `funnel status --json`.
  const fake = (output, exit = 0) => writeFile(path.join(env.PATH, 'tailscale'), `#!/bin/sh
echo "$*" >> '${log}'
[ "$*" = 'funnel status --json' ] || exit 2
echo '${typeof output === 'string' ? output : JSON.stringify(output)}'
exit ${exit}
`, { mode: 0o700 });
  const funnel = (key, proxy, mount = '/') => ({ TCP: { 443: { HTTPS: true } }, Web: { [key]: { Handlers: { [mount]: { Proxy: proxy } } } }, AllowFunnel: { [key]: true } });
  const address = (...args) => json(cli, 'public-url', ...args);
  const none = { publicUrl: null, source: null };
  const detected = { publicUrl: 'https://host.test', source: 'detected' };

  // No tailscale at all is no error.
  assert.deepEqual(await address(), none);
  assert.equal((await cli('public-url')).out, 'No public address is set or detected.');
  for (const output of [funnel('host.test:443', 'http://127.0.0.1:4630'), funnel('host.test:8444', 'http://127.0.0.1:4631'),
    funnel('host.test:443', 'http://localhost:4631'), funnel('host.test:443', 'http://127.0.0.1:4631', '/other'), {}, 'not json', 'null']) {
    await fake(output);
    assert.deepEqual(await address(), none, JSON.stringify(output));
  }
  await fake(funnel('host.test:443', 'http://127.0.0.1:4631'), 1);
  assert.deepEqual(await address(), none);
  await fake(funnel('host.test:443', 'http://127.0.0.1:4631'));
  assert.deepEqual(await address(), detected);
  assert.equal((await cli('public-url')).out, 'https://host.test (detected from Tailscale Funnel, not saved)');
  await fake({ Web: { ...funnel('a.test:443', 'http://127.0.0.1:9').Web, ...funnel('b.test:443', 'http://127.0.0.1:4631').Web } });
  assert.deepEqual(await address(), { publicUrl: 'https://b.test', source: 'detected' });
  // The connector port of the file is the port that counts.
  await mkdir(path.dirname(connectorPath(env, 'linux')), { recursive: true });
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 2, port: 4700, connectors: {} }));
  assert.deepEqual(await address(), none);
  await fake(funnel('port.test:443', 'http://127.0.0.1:4700'));
  assert.deepEqual(await address(), { publicUrl: 'https://port.test', source: 'detected' });
  await rm(connectorPath(env, 'linux'));
  // Only that one command ran, and a detected origin is never saved.
  const ran = (await readFile(log, 'utf8')).trim().split('\n');
  assert.equal(ran.length, 13);
  assert.deepEqual([...new Set(ran)], ['funnel status --json']);
  await fake(funnel('host.test:443', 'http://127.0.0.1:4631'));
  const paired = await cli('pair');
  assert.equal(paired.code, 0, paired.err);
  assert.ok(paired.out.includes(`https://host.test/mcp/${await secretOf()}`));
  assert.equal((await config()).publicUrl, undefined);

  // A saved origin is an https origin and takes the place of the detected one. A trailing slash is the same origin.
  const saved = { publicUrl: 'https://saved.test', source: 'saved' };
  assert.deepEqual(await address('https://saved.test/'), saved);
  assert.equal((await config()).publicUrl, 'https://saved.test');
  assert.deepEqual(await address(), saved);
  assert.equal((await cli('public-url')).out, 'https://saved.test (saved)');
  assert.deepEqual(await address('HTTPS://Saved.Test:443'), saved);
  const { secret } = (await config()).connectors.default;
  assert.equal((await cli('url')).out, `https://saved.test/mcp/${secret}`);
  assert.deepEqual(await json(cli, 'url', '--name', 'default'), { label: 'default', url: `https://saved.test/mcp/${secret}`, path: `/mcp/${secret}` });
  assert.equal((await json(cli, 'list')).publicUrlSource, 'saved');
  // unpair of the last label keeps the saved origin, and pair keeps it too.
  assert.deepEqual(await json(cli, 'unpair', '--all'), { removed: ['default'] });
  assert.deepEqual(await config(), { schema: 2, port: 4631, connectors: {}, publicUrl: 'https://saved.test' });
  assert.equal((await cli('pair')).code, 0);
  assert.equal((await config()).publicUrl, 'https://saved.test');
  assert.deepEqual(await address('--clear'), detected);
  assert.equal((await config()).publicUrl, undefined);
  assert.deepEqual(Object.keys((await config()).connectors), ['default']);
  assert.equal((await cli('unpair', '--all')).code, 0);
  assert.deepEqual(await address('https://saved.test'), saved);
  assert.deepEqual(await address('--clear'), detected);
  // With no label and no origin the file is gone.
  await assert.rejects(stat(connectorPath(env, 'linux')), { code: 'ENOENT' });

  // Anything else than an https origin is refused, and the error text does not repeat it.
  for (const bad of ['http://example.org', 'https://example.org/path', 'https://example.org/?q=1', 'https://example.org/#x', 'https://user@example.org',
    'https://user:pw@example.org', 'https://example.org/..', 'ftp://example.org', 'example.org', 'https://', 'https://example.org:99999', '']) {
    const err = await jsonFails(cli, 1, 'public-url', bad);
    assert.ok(!bad.includes('example.org') || !err.includes('example.org'), err);
  }
  assert.equal((await cli('public-url', '--clear', 'https://example.org')).code, 2);
  await assert.rejects(stat(connectorPath(env, 'linux')), { code: 'ENOENT' });
  // A file with a bad origin is not a valid connector file.
  for (const publicUrl of ['http://saved.test', 'https://saved.test/', 'https://saved.test/path', 7]) {
    await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 2, port: 4631, connectors: {}, publicUrl }));
    assert.match(await jsonFails(cli, 1, 'list'), /is not a valid connector file/);
  }
});

tlsTest('pair makes the label from the title, keeps it unique, and lets --name win', async (t) => {
  const { cli, config } = await fixture(t);
  const pairs = async (...args) => (await json(cli, 'pair', ...args)).label;
  assert.equal(await pairs('--title', 'GPT Personal'), 'gpt-personal');
  assert.equal(await pairs('--title', 'GPT Personal'), 'gpt-personal-2');
  assert.equal(await pairs('--title', 'Ünïcode!!'), 'ncode');
  assert.equal(await pairs('--title', '!!'), 'account');
  assert.equal(await pairs('--name', 'chosen', '--title', 'GPT Personal'), 'chosen');
  assert.equal(await pairs(), 'default');
  const { connectors } = await config();
  assert.deepEqual(Object.keys(connectors).sort(), ['account', 'chosen', 'default', 'gpt-personal', 'gpt-personal-2', 'ncode']);
  assert.deepEqual([connectors['gpt-personal-2'].title, connectors.chosen.title, connectors.default.title], ['GPT Personal', 'GPT Personal', 'default']);
  // The title that makes the label is checked first, and a title is needed to make one.
  assert.match(await jsonFails(cli, 2, 'pair', '--title', 'a\nb'), /A title has 1 to 40 characters/);
  assert.equal(Object.keys((await config()).connectors).length, 6);
});

tlsTest('rotate gives a new secret, ends the old URL at once like a wrong path, and keeps the rest of the pairing', async (t) => {
  const { env, cli, config, gateway, serve } = await fixture(t);
  const { post, call } = await serve();
  assert.equal((await cli('pair', '--name', 'duet-2', '--app', 'claude-duet', '--title', 'Duet 2')).code, 0);
  assert.equal((await cli('pair', '--name', 'other')).code, 0);
  const before = await config();
  const old = `/mcp/${before.connectors['duet-2'].secret}`;
  const list = { jsonrpc: '2.0', id: 1, method: 'tools/list' };
  assert.equal((await post(list, { route: old })).status, 200);

  assert.equal((await cli('rotate')).code, 2);
  assert.match((await cli('rotate', '--name', 'none')).err, /No connector has the label "none"/);
  const rotated = await json(cli, 'rotate', '--name', 'duet-2');
  const after = await config();
  const fresh = after.connectors['duet-2'].secret;
  assert.match(fresh, /^[A-Za-z0-9_-]{43}$/);
  assert.notEqual(fresh, before.connectors['duet-2'].secret);
  assert.deepEqual(rotated, { label: 'duet-2', url: null, path: `/mcp/${fresh}` });
  // The device, the token, the app, the title, the switch, and the other label are the same.
  before.connectors['duet-2'].secret = fresh;
  assert.deepEqual(after, before);
  assert.equal((await stat(connectorPath(env, 'linux'))).mode & 0o777, 0o600);
  const [device] = (await gateway.status()).devices.filter((item) => item.id === before.connectors['duet-2'].deviceId);
  assert.equal(device.message, true);

  // The running service has the new file at once: the old URL is the same empty 404 as any wrong path.
  const wrong = await post(list, { route: `/mcp/${'A'.repeat(43)}` });
  const ended = await post(list, { route: old });
  assert.deepEqual([ended.status, ended.json, ended.headers.get('cache-control')], [wrong.status, wrong.json, wrong.headers.get('cache-control')]);
  assert.deepEqual([ended.status, ended.json], [404, null]);
  assert.equal((await post(list, { route: rotated.path })).status, 200);
  // The token is the old one: the new URL still reaches the gateway as the same device.
  assert.equal(JSON.parse((await call('board', {}, 'duet-2')).text).total, 6);
  assert.equal((await post(list, { label: 'other' })).status, 200);
  // The text output is the new path, as url prints it.
  const text = await cli('rotate', '--name', 'duet-2');
  assert.deepEqual([text.code, text.err, text.out], [0, '', `/mcp/${(await config()).connectors['duet-2'].secret}`]);
  assert.notEqual(text.out, rotated.path);
});

tlsTest('usage counts every request of a label, keeps the client of the last initialize, saves every 5 s, and unpair removes it', async (t) => {
  const { env, cli, config, serve } = await fixture(t);
  const file = usagePath(env, 'linux');
  const read = async () => JSON.parse(await readFile(file, 'utf8'));
  const saved = (check) => until(async () => { try { const value = await read(); return check(value) && value; } catch { return false; } });
  let time = 1_000;
  const timers = fakeTimers();
  const { port, post } = await serve(undefined, { usageFile: file, now: () => time, timers });
  await json(cli, 'pair', '--port', String(port));
  await json(cli, 'pair', '--name', 'work', '--app', 'chatgpt');
  const { connectors } = await config();
  const list = { jsonrpc: '2.0', id: 1, method: 'tools/list' };
  const hello = (name, label = 'default') => post({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18',
    clientInfo: { name } } }, { label });
  const accounts = async () => Object.fromEntries((await json(cli, 'list')).accounts.map((account) => [account.label, account]));

  // The requests of `asb connector check` are no use of the account: nothing is counted and no timer starts.
  assert.equal((await json(cli, 'check', '--name', 'default')).accounts[0].steps[0].ok, true);
  assert.deepEqual(timers.pending, []);
  // Any method on the path counts; a wrong path and a request with the header of `check` do not. One timer of 5 s holds them all.
  time = 2_000;
  assert.equal((await post(null, { method: 'GET' })).status, 405);
  time = 3_000;
  assert.equal((await post(list)).status, 200);
  assert.equal((await post(list, { route: `/mcp/${'A'.repeat(43)}` })).status, 404);
  assert.equal((await post(list, { headers: { 'x-asb-connector-check': '1' } })).status, 200);
  assert.deepEqual(timers.pending.map((timer) => timer.ms), [5000]);
  await assert.rejects(stat(file), { code: 'ENOENT' });
  timers.pending[0].run();
  assert.deepEqual(await saved((value) => value.labels.default), { schema: 1, labels: { default: { lastRequestAtMs: 3_000, requestCount: 2, lastClient: null } } });
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  assert.deepEqual(timers.pending, []);

  // An initialize saves at once, with its client name (spaces collapsed).
  time = 4_000;
  await hello('  OpenAI   client ');
  assert.deepEqual((await read()).labels.default, { lastRequestAtMs: 4_000, requestCount: 3, lastClient: 'OpenAI client' });
  assert.deepEqual(timers.pending, []);
  // Another name that is not a short plain string keeps the old one: it is not a string, it is empty, it is 65 characters, it has a
  // control or format character, or it is a URL secret. The requests still count.
  const secret = connectors.default.secret;
  for (const bad of [undefined, null, 7, '', '   ', '😀'.repeat(65), 'a\u200bb', 'a\u0000b', 'a\nb', secret, `via /mcp/${secret}`]) await hello(bad);
  assert.deepEqual((await read()).labels.default, { lastRequestAtMs: 4_000, requestCount: 14, lastClient: 'OpenAI client' });
  assert.ok(!(await readFile(file, 'utf8')).includes(secret));
  await hello('😀'.repeat(64));
  assert.equal((await read()).labels.default.lastClient, '😀'.repeat(64));

  // clientMismatch: Claude Duet with an OpenAI client, and ChatGPT with a Claude client. Other pairs and other apps are fine.
  await hello('OpenAI client');
  assert.deepEqual((({ requestCount, lastClient, clientMismatch }) => ({ requestCount, lastClient, clientMismatch }))((await accounts()).default),
    { requestCount: 16, lastClient: 'OpenAI client', clientMismatch: true });
  await hello('my-chatgpt-app');
  assert.equal((await accounts()).default.clientMismatch, true);
  await hello('claude-ai');
  assert.equal((await accounts()).default.clientMismatch, false);
  await hello('Anthropic Claude', 'work');
  assert.deepEqual([(await accounts()).work.lastClient, (await accounts()).work.clientMismatch], ['Anthropic Claude', true]);
  await hello('CLAUDE', 'work');
  assert.equal((await accounts()).work.clientMismatch, true);
  await hello('openai-mcp', 'work');
  assert.equal((await accounts()).work.clientMismatch, false);
  assert.equal((await json(cli, 'rename', '--name', 'work', '--app', 'other')).app, 'other');
  await hello('claude-ai', 'work');
  assert.equal((await accounts()).work.clientMismatch, false);
  assert.equal((await accounts()).work.requestCount, 4);

  // Later requests wait for the timer, then add to the file. The label that was not used keeps its own numbers.
  time = 9_000;
  for (let index = 0; index < 3; index += 1) await post(list);
  assert.equal((await read()).labels.default.requestCount, 18);
  assert.deepEqual(timers.pending.map((timer) => timer.ms), [5000]);
  timers.pending[0].run();
  assert.deepEqual((await saved((value) => value.labels.default.requestCount === 21)).labels.default.lastRequestAtMs, 9_000);

  // unpair removes the entry of its label. A save that was waiting does not bring it back.
  time = 10_000;
  await post(list, { label: 'work' });
  assert.equal(timers.pending.length, 1);
  await json(cli, 'unpair', '--name', 'work');
  assert.deepEqual(Object.keys((await read()).labels), ['default']);
  timers.pending[0].run();
  await delay(100);
  assert.deepEqual(Object.keys((await read()).labels), ['default']);
  // A new pairing of that label starts at zero, also when an old entry was left in the file.
  await writeFile(file, JSON.stringify({ schema: 1, labels: { default: { lastRequestAtMs: 1, requestCount: 1, lastClient: 'x' },
    work: { lastRequestAtMs: 5, requestCount: 5, lastClient: 'ChatGPT' } } }));
  await json(cli, 'pair', '--name', 'work');
  assert.deepEqual(Object.keys((await read()).labels), ['default']);
  const fresh = (await accounts()).work;
  assert.deepEqual([fresh.lastRequestAtMs, fresh.requestCount, fresh.lastClient], [0, 0, null]);
  // A bad file is a missing statistic.
  await writeFile(file, '{"schema":1,"labels":{"default":{"requestCount":-4,"lastRequestAtMs":"x","lastClient":5}}}');
  const [bad] = (await json(cli, 'list')).accounts;
  assert.deepEqual([bad.lastRequestAtMs, bad.requestCount, bad.lastClient], [0, 0, null]);
  await writeFile(file, 'not json');
  assert.equal((await json(cli, 'list')).accounts[0].requestCount, 0);
  // Nothing waits to be saved, so the closing server writes no file into the folder that the test removes.
  assert.deepEqual(timers.pending, []);
});

// Three paired accounts with made-up secrets and tokens, behind a fake gateway.
async function accountsFixture(t, { answer = async () => ({ status: 200, body: { threads: [] } }) } = {}) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const entry = (letter, extra) => ({ deviceId: letter.repeat(12), secret: letter.toUpperCase().repeat(43), message: true, addresses: ['127.0.0.1'],
    gatewayPort: 1048, fingerprint: letter.repeat(64), token: letter.repeat(43), ...extra });
  const config = { schema: 2, port: 4631, connectors: { work: entry('c', { app: 'chatgpt', title: 'GPT work' }), default: entry('a'),
    home: entry('b', { app: 'other', title: 'Home bot' }) } };
  const state = { time: 0, answer, asked: [] };
  const server = createConnector(config, { now: () => state.time, inboxDir: path.join(dir, 'inbox'),
    request: async (gateway, route) => { state.asked.push([gateway.token[0], route]); return state.answer(); } });
  const port = await listen(server);
  t.after(() => close(server));
  const post = async (body, { label = 'default', headers = {} } = {}) => {
    const response = await fetch(`http://127.0.0.1:${port}/mcp/${config.connectors[label].secret}`, { method: 'POST', headers, body: JSON.stringify(body) });
    return { status: response.status, json: await response.json() };
  };
  const call = async (name, args = {}, label = 'default') => {
    const { result } = (await post({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }, { label })).json;
    return { isError: result.isError, text: result.content[0].text };
  };
  return { config, state, post, call };
}

test('board lists the other paired accounts by label, with title and app name and no secret', async (t) => {
  const { config, call } = await accountsFixture(t);
  const board = JSON.parse((await call('board')).text);
  assert.deepEqual(board.accounts, [{ label: 'home', title: 'Home bot', app: 'AI account' }, { label: 'work', title: 'GPT work', app: 'ChatGPT' }]);
  assert.deepEqual(JSON.parse((await call('board', {}, 'work')).text).accounts.map((account) => account.label), ['default', 'home']);
  const text = JSON.stringify(board);
  for (const entry of Object.values(config.connectors)) {
    for (const value of [entry.secret, entry.token, entry.deviceId, entry.fingerprint]) assert.ok(!text.includes(value));
  }
  assert.doesNotMatch(text, /secret|token|device|fingerprint|address|port/i);
});

test('message_account leaves a message in the inbox of another account, at most 10 an hour to each', async (t) => {
  const { state, call } = await accountsFixture(t);
  const sent = await call('message_account', { account: 'work', text: 'Please review the plan.' });
  assert.deepEqual(sent, { isError: false, text: 'Left message 1 in the inbox of GPT work (label work). It reads it at its next turn.' });
  assert.match((await call('inbox', {}, 'work')).text,
    /^Inbox of GPT work \(label work\)\.\n\n#1 \S+Z from default \(Claude Duet account\):\nPlease review the plan\.$/);
  assert.equal((await call('inbox')).text, 'Inbox of default (label default).\n\nNo messages.');

  const bad = 'Give account (a label from accounts in board) and text.';
  for (const args of [{}, { account: 'work' }, { text: 'Hi' }, { account: 'work', text: ' ' }, { account: 7, text: 'Hi' }, { account: 'Work!', text: 'Hi' }]) {
    assert.deepEqual(await call('message_account', args), { isError: true, text: bad });
  }
  assert.deepEqual(await call('message_account', { account: 'nobody', text: 'Hi' }),
    { isError: true, text: 'No AI account has the label "nobody". Call board and use a label from accounts.' });
  assert.deepEqual(await call('message_account', { account: 'default', text: 'Hi' }),
    { isError: true, text: 'This is your own account. Use the label of another account.' });
  // The inbox checks the text: an error there is the tool error, and it does not use a slot of the limit.
  assert.match((await call('message_account', { account: 'work', text: 'x'.repeat(8001) })).text, /^Message text needs 1 to 8000 characters/);

  // 10 in any 60 minutes to one account; other pairs have their own count.
  for (let index = 2; index <= 10; index += 1) {
    state.time = index * 60_000;
    assert.equal((await call('message_account', { account: 'work', text: `Note ${index}` })).isError, false);
  }
  assert.deepEqual(await call('message_account', { account: 'work', text: 'Eleven' }),
    { isError: true, text: 'You sent 10 messages to work in the last hour. Wait before you send more.' });
  assert.equal((await call('message_account', { account: 'home', text: 'Hi' })).isError, false);
  assert.equal((await call('message_account', { account: 'work', text: 'Hi' }, 'home')).isError, false);
  // The first send was at time 0: 60 minutes later its slot is free, and one send works again.
  state.time = 3_600_000;
  assert.equal((await call('message_account', { account: 'work', text: 'Eleven' })).isError, false);
  assert.equal((await call('message_account', { account: 'work', text: 'Twelve' })).isError, true);

  // A device that the owner revoked is refused before any queue.
  state.time = 10_000_000;
  state.answer = async () => ({ status: 401, body: null });
  state.asked.length = 0;
  const refused = await call('message_account', { account: 'home', text: 'Late' });
  assert.equal(refused.isError, true);
  assert.match(refused.text, /^This connector is not paired with ASB now\./);
  assert.deepEqual(state.asked, [['a', '/phone/v1/hello']]);
  state.answer = async () => ({ status: 200, body: {} });
  assert.doesNotMatch((await call('inbox', {}, 'home')).text, /Late/);
});

test('the connector lists one MCP event, and without an events file it refuses a subscription', async (t) => {
  const { post } = await accountsFixture(t);
  const hello = await post({ jsonrpc: '2.0', id: 0, method: 'initialize', params: { protocolVersion: '2025-06-18', clientInfo: { name: 'openai-mcp', version: '1' } } });
  assert.deepEqual(hello.json.result.capabilities, { tools: {}, events: {} });
  const listed = await post({ jsonrpc: '2.0', id: 1, method: 'events/list' });
  assert.equal(listed.status, 200);
  assert.deepEqual(listed.json.result.events.map((event) => [event.name, event.delivery]), [['inbox.message', ['webhook']]]);
  assert.deepEqual(listed.json.result.events[0].payloadSchema.required, ['from', 'waiting']);

  const meta = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28' };
  const modern = (method, params = {}) => post({ jsonrpc: '2.0', id: 2, method, params: { ...params, _meta: meta } },
    { headers: { 'mcp-protocol-version': '2026-07-28', 'mcp-method': method } });
  const discover = await modern('server/discover');
  assert.deepEqual(discover.json.result.capabilities, { tools: {}, events: {} });
  const modernList = await modern('events/list');
  assert.deepEqual([modernList.status, modernList.json.result.resultType, modernList.json.result.ttlMs, modernList.json.result.cacheScope],
    [200, 'complete', 3_600_000, 'public']);
  assert.deepEqual(modernList.json.result.events, listed.json.result.events);

  const delivery = { mode: 'webhook', url: 'https://connectors.api.openai.com/webhook/mcp-events/abc', secret: `whsec_${'A'.repeat(32)}` };
  const subscribe = await post({ jsonrpc: '2.0', id: 3, method: 'events/subscribe', params: { name: 'inbox.message', delivery } });
  assert.deepEqual([subscribe.status, subscribe.json.error], [200, { code: -32603, message: 'This connector does not deliver events.' }]);
  const modernSubscribe = await modern('events/subscribe', { name: 'inbox.message', delivery });
  assert.deepEqual([modernSubscribe.status, modernSubscribe.json.error.code], [500, -32603]);
});

test('inbox asks the gateway first: a 2xx lets it through for 10 s, a 401 says not paired, anything else says ASB cannot check', async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const entry = (letter) => ({ deviceId: letter.repeat(12), secret: letter.toUpperCase().repeat(43), message: true, addresses: ['127.0.0.1'], gatewayPort: 1048,
    fingerprint: letter.repeat(64), token: letter.repeat(43) });
  const config = { schema: 2, port: 4631, connectors: { default: entry('a'), other: entry('b') } };
  let time = 0;
  let answer;
  const asked = [];
  const server = createConnector(config, { now: () => time, inboxDir: path.join(dir, 'inbox'),
    request: async (gateway, route) => { asked.push([gateway.token[0], route]); return answer(); } });
  const port = await listen(server);
  t.after(() => close(server));
  const call = async (name, args = {}, label = 'default') => (await (await fetch(`http://127.0.0.1:${port}/mcp/${config.connectors[label].secret}`, {
    method: 'POST', body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) })).json()).result;
  const refused = async (text, label) => {
    assert.deepEqual(await call('inbox', {}, label), { content: [{ type: 'text', text }], isError: true });
  };
  const works = async (label) => {
    assert.equal((await call('inbox', {}, label)).isError, false);
  };
  const cannotCheck = 'ASB is not running or cannot check this connector now. Try again.';
  const notPaired = (label) => `This connector is not paired with ASB now. On the PC, run: asb connector unpair --name ${label}, then asb connector pair --name ${label}.`;

  // Anything but a 2xx or a 401 is "cannot check": an error reply, a throw, a bad status. A failure is never kept: a 2xx counts at once.
  for (const status of [500, 503, 429, 404, 403, 301, 199]) {
    answer = async () => ({ status, body: null });
    await refused(cannotCheck);
  }
  answer = async () => { throw Object.assign(new Error('connect ECONNREFUSED'), { sent: false }); };
  await refused(cannotCheck);
  answer = async () => { throw Object.assign(new Error('ASB did not answer in time.'), { sent: true }); };
  await refused(cannotCheck);
  answer = async () => ({ status: 401, body: { error: 'This phone is not paired with ASB.' } });
  await refused(notPaired('default'));
  assert.deepEqual(await call('ack_inbox'), { content: [{ type: 'text', text: notPaired('default') }], isError: true });
  asked.length = 0;
  answer = async () => ({ status: 204, body: null });
  await works();
  // The check uses the lightest authenticated route with the token of the label.
  assert.deepEqual(asked, [['a', '/phone/v1/hello']]);

  // 10 s from the check (here from time 0): the next call asks again, and then a 401 is the answer.
  answer = async () => ({ status: 401, body: null });
  time = 9_999;
  await works();
  assert.equal(asked.length, 1);
  time = 10_000;
  await refused(notPaired('default'));
  // The other label has its own check and its own token.
  await refused(notPaired('other'), 'other');
  assert.deepEqual(asked.slice(1).map(([token]) => token), ['a', 'b']);
  answer = async () => ({ status: 200, body: {} });
  await works('other');
  answer = async () => { throw new Error('connect ECONNREFUSED'); };
  time = 19_999;
  await works('other');
  await refused(cannotCheck);
  time = 20_000;
  await refused(cannotCheck, 'other');
  // The other tools use the gateway themselves and are not asked first.
  asked.length = 0;
  answer = async () => ({ status: 200, body: { threads: [] } });
  assert.equal((await call('board')).isError, false);
  assert.deepEqual(asked, [['a', '/phone/v1/dashboard']]);
});

tlsTest('inbox stops when the owner revokes the device separately, or when ASB is not running', async (t) => {
  const { cli, config, gateway, serve } = await fixture(t);
  await json(cli, 'pair');
  await json(cli, 'pair', '--name', 'work');
  await json(cli, 'pair', '--name', 'late');
  const { connectors } = await config();
  let time = 0;
  const { call } = await serve(undefined, { now: () => time });
  const notPaired = /^This connector is not paired with ASB now\. On the PC, run: asb connector unpair --name default, then asb connector pair --name default\.$/;

  // The gateway counts a good check for 10 s. The owner removes the device: nothing changes in that time, then inbox refuses.
  assert.equal((await call('inbox')).isError, false);
  await gateway.revokeDevice(connectors.default.deviceId);
  time = 9_999;
  assert.equal((await call('inbox')).isError, false);
  time = 10_000;
  const gone = await call('inbox');
  assert.equal(gone.isError, true);
  assert.match(gone.text, notPaired);
  // The same words as the board tool gives for a removed device. Another label is not touched.
  assert.match((await call('board')).text, notPaired);
  assert.equal((await call('inbox', {}, 'work')).isError, false);

  // ASB stops (the gateway is part of the engine). A label that was checked less than 10 s ago still works. Then each call refuses
  // with the same words, also for the removed device and for a label that was never checked.
  await gateway.stop();
  time = 10_001;
  assert.equal((await call('inbox', {}, 'work')).isError, false);
  time = 20_000;
  const cannotCheck = { isError: true, text: 'ASB is not running or cannot check this connector now. Try again.' };
  for (const label of ['work', 'default', 'late']) {
    assert.deepEqual(await call('inbox', {}, label), cannotCheck);
  }
});

tlsTest('check tests the service, the public address, the device, and the switch, and no step holds a URL or a path', async (t) => {
  const { env, cli, config, gateway, serve } = await fixture(t);
  const { server, port } = await serve();
  await json(cli, 'pair', '--port', String(port));
  const { secret, token, deviceId } = (await config()).connectors.default;
  const check = async () => {
    const result = await json(cli, 'check', '--name', 'default');
    const text = JSON.stringify(result);
    for (const value of [secret, token, '/mcp/', 'http://', 'https://']) assert.ok(!text.includes(value), value);
    assert.deepEqual(result.accounts.map((account) => account.label), ['default']);
    return result.accounts[0];
  };
  const step = (account, name) => account.steps.find((item) => item.step === name);

  assert.deepEqual(await check(), { label: 'default', ok: false, steps: [
    { step: 'local', ok: true, detail: `The connector answers on 127.0.0.1:${port} with 6 tools.` },
    { step: 'public', ok: false, detail: 'No public address is set or detected.' },
    { step: 'device', ok: true, detail: `Paired device ${deviceId}. Last request: never.` },
    { step: 'messages', ok: true, detail: 'Messages to sessions are on.' }] });
  // The text form has one line for each step.
  const text = await cli('check');
  assert.equal(text.code, 0, text.err);
  assert.deepEqual(text.out.split('\n').map((line) => line.split('  ').slice(0, 3).join(' ')),
    ['default local ok', 'default public failed', 'default device ok', 'default messages ok']);
  assert.match(text.out, /^default {2}local {2}ok {2}The connector answers on 127\.0\.0\.1:\d+ with 6 tools\.$/m);

  // A public address with a certificate that nobody trusts, and then with the replies that it can give.
  const [key, cert] = await Promise.all(['key', 'cert'].map((name) => readFile(path.join(phoneTlsDir(env), `${name}.pem`))));
  let reply = { status: 500, body: '' };
  const seen = [];
  const remote = https.createServer({ key, cert }, (request, response) => {
    seen.push([request.method, request.url, request.headers['x-asb-connector-check']]);
    response.writeHead(reply.status, { 'content-type': 'application/json' });
    response.end(reply.body);
  });
  const origin = `https://127.0.0.1:${await listen(remote)}`;
  t.after(() => close(remote));
  await json(cli, 'public-url', origin);
  assert.deepEqual(step(await check(), 'public'), { step: 'public', ok: false, detail: 'TLS failed: self-signed certificate.' });
  assert.deepEqual(seen, []);
  // The tests trust that certificate from here on, as a real check trusts a certificate that the system trusts.
  const request = https.request;
  t.mock.method(https, 'request', (...args) => typeof args[0] === 'string' ? request(args[0], { ...args[1], rejectUnauthorized: false }, args[2]) : request(...args));
  assert.deepEqual(step(await check(), 'public'), { step: 'public', ok: false, detail: 'The public address answered HTTP 500.' });
  reply = { status: 200, body: '{"jsonrpc":"2.0","id":1,"result":{}}' };
  assert.deepEqual(step(await check(), 'public'), { step: 'public', ok: false, detail: 'The public address sent a reply that is not a tool list.' });
  reply = { status: 200, body: JSON.stringify({ jsonrpc: '2.0', id: 1, result: { tools: [{}, {}] } }) };
  const good = await check();
  assert.deepEqual(step(good, 'public'), { step: 'public', ok: true, detail: 'The public address answers with 2 tools.' });
  assert.equal(good.ok, true);
  assert.deepEqual(seen.at(-1), ['POST', `/mcp/${secret}`, '1']);
  // A port that nothing listens on, and a server that does not speak TLS.
  const closed = await freePort();
  await json(cli, 'public-url', `https://127.0.0.1:${closed}`);
  assert.deepEqual(step(await check(), 'public'), { step: 'public', ok: false, detail: 'The public address did not answer (ECONNREFUSED).' });
  const plain = http.createServer((incoming, response) => response.end());
  t.after(() => close(plain));
  await json(cli, 'public-url', `https://127.0.0.1:${await listen(plain)}`);
  assert.equal(step(await check(), 'public').detail, 'TLS failed: wrong version number.');

  // The device step shows the last request of the usage file, a saved message: false does not turn messages off, and a removed device fails.
  const when = 1_700_000_000_000;
  await mkdir(path.dirname(usagePath(env, 'linux')), { recursive: true });
  await writeFile(usagePath(env, 'linux'), JSON.stringify({ schema: 1, labels: { default: { lastRequestAtMs: when, requestCount: 3, lastClient: null } } }));
  await gateway.updateDevicePermissions(deviceId, { answer: false, approve: false, message: false });
  let account = await check();
  assert.equal(step(account, 'device').detail, `Paired device ${deviceId}. Last request: 2023-11-14T22:13:20.000Z.`);
  assert.deepEqual(step(account, 'messages'), { step: 'messages', ok: true, detail: 'Messages to sessions are on.' });
  await gateway.revokeDevice(deviceId);
  account = await check();
  assert.deepEqual(step(account, 'device'), { step: 'device', ok: false,
    detail: `Device ${deviceId} is not in ASB. Run: asb connector unpair --name default, then pair it again. Last request: 2023-11-14T22:13:20.000Z.` });
  assert.equal(account.ok, false);
  // The engine is not running: the device and the switch fail with their reason. A switch that is off is not a failure.
  await rm(path.join(env.XDG_RUNTIME_DIR, 'asb/service.json'));
  account = await check();
  assert.deepEqual(step(account, 'device'), { step: 'device', ok: false, detail: 'ASB is not running. Last request: 2023-11-14T22:13:20.000Z.' });
  assert.deepEqual(step(account, 'messages'), { step: 'messages', ok: false, detail: 'ASB is not running.' });

  // The service answers with another status, then does not answer at all.
  const file = await config();
  const empty = createConnector({ schema: 2, port: 4631, connectors: {} });
  file.port = await listen(empty);
  t.after(() => close(empty));
  await writeFile(connectorPath(env, 'linux'), JSON.stringify(file));
  assert.deepEqual(step(await check(), 'local'), { step: 'local', ok: false, detail: 'The connector answered HTTP 404.' });
  await close(empty);
  await close(server);
  assert.deepEqual(step(await check(), 'local'), { step: 'local', ok: false, detail: `Nothing answers on 127.0.0.1:${file.port}. Start it: asb connector run` });
});

tlsTest('unpair --json prints nothing when a device cannot be removed, and the label stays', async (t) => {
  const { cli, config, gateway } = await fixture(t);
  await json(cli, 'pair', '--name', 'kept');
  await json(cli, 'pair', '--name', 'gone');
  const { connectors } = await config();
  const revoke = gateway.revokeDevice;
  t.mock.method(gateway, 'revokeDevice', async (id) => {
    if (id === connectors.kept.deviceId) throw new Error('ASB cannot save phone settings.');
    return revoke.call(gateway, id);
  });
  assert.equal(await jsonFails(cli, 1, 'unpair', '--all'), 'asb connector: ASB cannot save phone settings.');
  assert.deepEqual(Object.keys((await config()).connectors), ['kept']);
  // The text form lists what it removed before it fails.
  await json(cli, 'pair', '--name', 'second');
  const text = await cli('unpair', '--all');
  assert.deepEqual([text.code, text.out, text.err], [1, 'Removed the connector "second". Its URL no longer works.', 'asb connector: ASB cannot save phone settings.']);
});

tlsTest('check says that a service that does not answer by the deadline did not answer in time', async (t) => {
  assert.equal(LOCAL_CHECK_MS, 3000);
  const localCheckMs = process.platform === 'linux' ? 100 : 250;
  const { env, cli, config } = await fixture(t, localCheckMs);
  await json(cli, 'pair');
  const sockets = new Set();
  const silent = net.createServer((socket) => sockets.add(socket));
  const port = await listen(silent);
  t.after(() => {
    for (const socket of sockets) socket.destroy();
    return close(silent);
  });
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ ...await config(), port }));
  const started = Date.now();
  const [local] = (await json(cli, 'check')).accounts[0].steps;
  assert.deepEqual(local, { step: 'local', ok: false, detail: 'The connector did not answer in time.' });
  assert.ok(Date.now() - started >= localCheckMs * 0.95 && Date.now() - started < localCheckMs + 2000);
});

test('asb connector run saves the usage file in its state folder, and saves what is left when it stops', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-connector-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { PATH: home, HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'), XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  const port = await freePort();
  const secret = 'S'.repeat(43);
  const entry = { deviceId: 'a'.repeat(12), secret, message: false, addresses: ['127.0.0.1'], gatewayPort: 1048, fingerprint: 'a'.repeat(64), token: 'T'.repeat(43) };
  await mkdir(path.dirname(connectorPath(env, 'linux')), { recursive: true });
  await writeFile(connectorPath(env, 'linux'), JSON.stringify({ schema: 2, port, connectors: { default: entry } }));
  const child = spawn(process.execPath, [path.join(import.meta.dirname, '../scripts/asb-connector.mjs'), 'run'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => child.kill());
  let output = '';
  child.stdout.on('data', (chunk) => { output += chunk; });
  child.stderr.on('data', (chunk) => { output += chunk; });
  await until(() => output.includes('listening on'));
  const post = (body) => fetch(`http://127.0.0.1:${port}/mcp/${secret}`, { method: 'POST', body: JSON.stringify(body) });
  const file = usagePath(env, 'linux');
  const read = () => readFile(file, 'utf8').then(JSON.parse, () => null);
  await post({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { clientInfo: { name: 'claude-ai' } } });
  const first = await read();
  assert.deepEqual([first.schema, first.labels.default.requestCount, first.labels.default.lastClient], [1, 1, 'claude-ai']);
  assert.equal(first.labels.default.lastRequestAtMs > 0, true);
  assert.ok(!(await readFile(file, 'utf8')).includes(secret));
  // These two requests wait for the 5 s timer. A stop saves them at once.
  await post({ jsonrpc: '2.0', id: 2, method: 'tools/list' });
  await (await fetch(`http://127.0.0.1:${port}/mcp/${secret}`)).arrayBuffer();
  assert.equal((await read()).labels.default.requestCount, 1);
  const exited = new Promise((resolve) => child.once('exit', (code, signal) => resolve([code, signal])));
  child.kill('SIGTERM');
  assert.deepEqual(await exited, [0, null]);
  assert.equal((await until(async () => { const saved = await read(); return saved.labels.default.requestCount === 3 && saved; })).labels.default.lastClient, 'claude-ai');
  assert.equal(output.includes(secret), false);
});
