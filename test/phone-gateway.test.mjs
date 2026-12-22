import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomBytes, X509Certificate } from 'node:crypto';
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import tls from 'node:tls';
import os from 'node:os';
import path from 'node:path';
import { gzipSync, gunzipSync } from 'node:zlib';
import { createPhoneGateway, DEFAULT_PHONE_PORT, PHONE_API_VERSION, phoneSettingsPath, phoneTlsDir,
  listPhoneAddresses, isAllowedRemote, acceptsGzip, CONNECTOR_DEVICE } from '../src/phone-gateway.mjs';
import { RUNTIME_FILES } from '../scripts/asb-package.mjs';
import { createMachineGroup } from '../src/machine-group.mjs';
import { closePeerAgents, PEER_IDLE_SOCKET_MS, peerRequest } from '../src/machine-peers.mjs';
import { BIT_INPUT, soundBaseline, soundEvents } from '../src/asb-sounds.mjs';
import { buildSwitchboardDashboard, PendingTracker } from '../src/switchboard.mjs';
import { listen, close, freePort, tlsTest as gatewayTest } from './helpers.mjs';

const sha256 = (text) => createHash('sha256').update(text).digest('hex');
const settings = (extra = {}) => ({ schema: 2, enabled: false, bindAddresses: [], port: DEFAULT_PHONE_PORT, devices: [], ...extra });
const loopback = () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }];

async function storage(t, cleanup = true) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-phone-test-'));
  if (cleanup) t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  return { home, env, settingsPath: phoneSettingsPath(env), tlsDir: phoneTlsDir(env) };
}

async function fixture(t, options = {}) {
  const store = await storage(t, false);
  const records = [];
  const local = http.createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    records.push({ method: request.method, url: request.url, headers: request.headers, body: Buffer.concat(chunks).toString() });
    if (options.reply) options.reply(request, response);
    else { response.setHeader('content-type', 'application/json'); response.end('{"ok":true}'); }
  });
  const localPort = await listen(local);
  let gateway;
  t.after(async () => {
    try { await gateway?.stop(); }
    finally {
      try { await close(local); }
      finally { await rm(store.home, { recursive: true, force: true }); }
    }
  });
  let clock = 1_000_000;
  const args = { localPort, asbVersion: '1.8.1', ...store, hostName: 'Test PC & lab', now: () => clock,
    listAddresses: loopback, ...options.gateway };
  // An install that saved its switches as off: its file has none of them.
  if (options.savedOff) {
    await mkdir(path.dirname(store.settingsPath), { recursive: true, mode: 0o700 });
    await writeFile(store.settingsPath, JSON.stringify({ schema: 2, enabled: false, bindAddresses: [], port: 4630, devices: [] }), { mode: 0o600 });
  }
  gateway = createPhoneGateway(args);
  await gateway.start();
  let port = await freePort();
  if (options.enabled !== false) {
    let status = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port });
    // Another test process can take the port between freePort() and the gateway's listen; start again on a new port.
    for (let tries = 0; !status.running && status.error === `Port ${port} is in use.` && tries < 5; tries += 1) {
      port = await freePort();
      status = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port });
    }
    assert.equal(status.running, true, status.error);
  }
  const request = (route, { method = 'GET', token, body, headers = {}, tls = {}, host = '127.0.0.1' } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const client = https.request({ host, port, path: route, method, rejectUnauthorized: false, agent: false,
      headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers }, ...tls }, (response) => {
      const fingerprint = response.socket.getPeerCertificate().fingerprint256?.replaceAll(':', '').toLowerCase();
      const protocol = response.socket.getProtocol();
      const chunks = [];
      response.on('data', (chunk) => chunks.push(chunk));
      response.on('error', reject);
      response.on('end', () => {
        const raw = Buffer.concat(chunks);
        const text = raw.toString();
        resolve({ status: response.statusCode, headers: response.headers, raw, text,
          json: text.startsWith('{') ? JSON.parse(text) : null, fingerprint, protocol });
      });
    });
    client.on('error', reject);
    client.setTimeout(5000, () => client.destroy(new Error('Test request timed out.')));
    client.end(raw);
  });
  const pair = async (deviceName = 'Test phone') => {
    const info = await gateway.createPairing();
    const code = new URL(info.uri).searchParams.get('c');
    return { ...(await request('/phone/v1/pair', { method: 'POST', body: { code, deviceName } })), code, info };
  };
  return { ...store, gateway, args, request, pair, records, local, localPort, port,
    setNow: (value) => { clock = value; }, advance: (amount) => { clock += amount; } };
}

test('a new install keeps answers and approvals on until message text is on, and turning message text off turns them off', async (t) => {
  const base = { enabled: false, bindAddresses: [], port: 4630 };
  const switches = ({ sendText, answer, approve }) => [sendText, answer, approve];
  // The setup command sends no switch; the Preferences window sends the dependent switches as off while message text is off.
  for (const first of [base, { ...base, sendText: false, answer: false, approve: false }]) {
    const store = await storage(t);
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    t.after(() => gateway.stop());
    await gateway.start();
    assert.deepEqual(switches(await gateway.updateSettings(first)), [false, true, true]);
    assert.deepEqual(switches(await gateway.updateSettings({ ...base, sendText: true })), [true, true, true]);
    assert.deepEqual(switches(await gateway.updateSettings({ ...base, sendText: false })), [false, false, false]);
    assert.deepEqual(switches(await gateway.updateSettings({ ...base, sendText: true })), [true, false, false]);
  }
});

test('phone defaults keep the listener off but allow answers and approvals, and paths use HOME when XDG_CONFIG_HOME is empty', async (t) => {
  const store = await storage(t);
  const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  t.after(() => gateway.stop());
  assert.equal(phoneSettingsPath({ HOME: store.home, XDG_CONFIG_HOME: '' }), path.join(store.home, '.config/asb/phone.json'));
  assert.equal(phoneTlsDir({ HOME: store.home }), path.join(store.home, '.config/asb/phone-tls'));
  assert.equal(PHONE_API_VERSION, 1);
  assert.deepEqual(await gateway.start(), { enabled: false, bindAddresses: [], port: 4630, sendText: false, answer: true, approve: true, message: false, addresses: [], listening: [], running: false,
    error: '', warning: '', fingerprint: '', devices: [], pairing: { expiresAtMs: 0 } });
  await assert.rejects(gateway.createPairing(), { statusCode: 400, message: 'Turn on phone access first.' });
  await assert.rejects(stat(store.settingsPath), { code: 'ENOENT' });
  assert.ok(RUNTIME_FILES.includes('src/phone-gateway.mjs'));
});

test('per-phone defaults, strict device file, private writes, restart and revoke', async (t) => {
  const store = await storage(t);
  const devicesPath = path.join(path.dirname(store.settingsPath), 'phone-devices.json');
  const id = '012345abcdef';
  const device = { id, name: 'Phone', tokenSha256: sha256('synthetic'), createdAtMs: 1, lastSeenAtMs: 0 };
  const original = settings({ devices: [device] });
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  await writeFile(store.settingsPath, JSON.stringify(original));
  const create = () => createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  const on = { answer: true, approve: true, message: true };
  const off = { answer: false, approve: false, message: false };
  const visible = { id, name: device.name, createdAtMs: 1, lastSeenAtMs: 0 };
  assert.deepEqual((await create().status()).devices, [{ ...visible, ...on }]);
  for (const bad of ['{', JSON.stringify({ schema: 2, devices: { [id]: off } }),
    JSON.stringify({ schema: 1, devices: { [id]: { ...off, answer: 1 } } }),
    JSON.stringify({ schema: 1, devices: { [id]: { 'answer,approve,message': false } } })]) {
    await writeFile(devicesPath, bad);
    assert.deepEqual((await create().status()).devices, [{ ...visible, ...on }]);
  }
  const gateway = create();
  await assert.rejects(gateway.updateDevicePermissions('000000000000', on), { statusCode: 400 });
  await assert.rejects(gateway.updateDevicePermissions(id, { ...off, extra: false }), { statusCode: 400 });
  assert.deepEqual((await gateway.updateDevicePermissions(id, off)).devices, [{ ...visible, ...off }]);
  assert.deepEqual(JSON.parse(await readFile(devicesPath, 'utf8')), { schema: 1, devices: { [id]: off } });
  if (process.platform !== 'win32') assert.equal((await stat(devicesPath)).mode & 0o777, 0o600);
  assert.deepEqual(JSON.parse(await readFile(store.settingsPath, 'utf8')), original);
  const restarted = create();
  assert.deepEqual((await restarted.status()).devices, [{ ...visible, ...off }]);
  assert.deepEqual((await restarted.revokeDevice(id)).devices, []);
  assert.deepEqual(JSON.parse(await readFile(devicesPath, 'utf8')), { schema: 1, devices: {} });
});

test('a connector device always may send messages; a phone with the message right off may not', async (t) => {
  const store = await storage(t);
  const connector = { id: 'aaaaaaaaaaaa', name: 'Claude connector (x)', tokenSha256: sha256('connector'), createdAtMs: 1, lastSeenAtMs: 0 };
  const phone = { id: 'bbbbbbbbbbbb', name: 'Phone', tokenSha256: sha256('phone'), createdAtMs: 1, lastSeenAtMs: 0 };
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  await writeFile(store.settingsPath, JSON.stringify(settings({ devices: [connector, phone] })));
  const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  const off = { answer: false, approve: false, message: false };
  await gateway.updateDevicePermissions(connector.id, off);
  const { devices } = await gateway.updateDevicePermissions(phone.id, off);
  assert.deepEqual(devices.map(({ name, answer, approve, message }) => ({ name, answer, approve, message })),
    [{ name: connector.name, answer: false, approve: false, message: true }, { name: phone.name, ...off }]);
  assert.equal(gateway.deviceDenial(connector.id, 'message'), null);
  assert.equal(gateway.deviceDenial(connector.id, 'answer'), 'This phone may not answer questions.');
  assert.equal(gateway.deviceDenial(phone.id, 'message'), 'This phone may not send messages.');
  assert.ok(CONNECTOR_DEVICE.test('Claude connector') && !CONNECTOR_DEVICE.test('Claude connector (X)'));
});

gatewayTest('revoking a phone stops an upload that already passed authorization', async (t) => {
  let endRead;
  let enteredRead;
  const reading = new Promise((resolve) => { enteredRead = resolve; });
  const files = { start() {}, stop() {}, readBody: () => new Promise((resolve) => { endRead = resolve; enteredRead(); }) };
  const { gateway, request, pair, port, records } = await fixture(t, { gateway: { files } });
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true, message: true });
  const { token, deviceId } = (await pair()).json;
  const upload = request('/phone/v1/files', { method: 'POST', token, body: Buffer.from('synthetic') });
  await Promise.race([reading, upload.then(() => assert.fail('The upload ended before it read the file.'))]);
  await gateway.revokeDevice(deviceId);
  endRead({ data: Buffer.from('synthetic'), rawHeader: 'a.txt' });
  const reply = await upload;
  assert.deepEqual([reply.status, reply.json], [401, { error: 'This phone is not paired with ASB.' }]);
  assert.deepEqual(records, []);
});

test('invalid phone settings replace phone.json.bad and set a warning', async (t) => {
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  const device = { id: 'a'.repeat(12), name: 'Phone', tokenSha256: 'b'.repeat(64), createdAtMs: 0, lastSeenAtMs: 0 };
  for (const bad of ['{', 'null', ...[
    { schema: 1 }, { schema: 3 }, { bindAddress: '' }, { enabled: 1 }, { bindAddresses: '' }, { bindAddresses: [1] },
    { bindAddresses: ['10.0.0.1', '10.0.0.1'] }, { bindAddresses: Array.from({ length: 9 }, (_, i) => `10.0.0.${i}`) },
    { port: 1023 }, { port: 65536 }, { port: 4630.5 },
    { extra: true }, { sendText: 1 }, { sendText: 'true' }, { sendText: null }, { devices: {} }, { devices: Array(9).fill(device) }, { devices: [null] },
    ...[{ id: 'ABC' }, { name: '' }, { name: 'x'.repeat(65) }, { name: 'line\nbreak' },
      { name: '\u0085' }, { tokenSha256: 'A'.repeat(64) }, { createdAtMs: -1 }, { lastSeenAtMs: 1.5 }, { token: 'secret' }]
      .map((extra) => ({ devices: [{ ...device, ...extra }] })),
    { devices: [device, device] },
  ].map((extra) => JSON.stringify(settings(extra)))]) {
    await writeFile(store.settingsPath, bad);
    await writeFile(`${store.settingsPath}.bad`, 'old');
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    const status = await gateway.start();
    assert.equal(status.warning, 'ASB moved an invalid phone.json to phone.json.bad.');
    assert.equal(status.enabled, false);
    assert.deepEqual(status.devices, []);
    assert.equal(await readFile(`${store.settingsPath}.bad`, 'utf8'), bad);
    await assert.rejects(stat(store.settingsPath), { code: 'ENOENT' });
    await gateway.stop();
  }
});

gatewayTest('phone settings, TLS files, and new folders have owner-only modes and the TLS pin matches', async (t) => {
  const { gateway, request, settingsPath, tlsDir } = await fixture(t);
  for (const file of [settingsPath, path.join(tlsDir, 'key.pem'), path.join(tlsDir, 'cert.pem')]) {
    assert.equal((await stat(file)).mode & 0o777, 0o600, file);
  }
  for (const folder of [path.dirname(settingsPath), tlsDir]) assert.equal((await stat(folder)).mode & 0o777, 0o700);
  const response = await request('/phone/v1/hello');
  assert.equal(response.fingerprint, (await gateway.status()).fingerprint);
  assert.equal(response.protocol, 'TLSv1.3');
  await assert.rejects(request('/phone/v1/hello', { tls: { maxVersion: 'TLSv1.2' } }));
  await chmod(settingsPath, 0o644);
  const restored = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', settingsPath, tlsDir, listAddresses: () => [] });
  await restored.status();
  assert.equal((await stat(settingsPath)).mode & 0o777, 0o600);
});

gatewayTest('pairing is single-use, expires, replaces old codes, and ends after eight wrong codes', async (t) => {
  const { gateway, request, pair, advance } = await fixture(t);
  const first = await pair('  Test\nphone\u0085  ');
  assert.equal(first.status, 200);
  assert.match(first.json.token, /^[A-Za-z0-9_-]{43}$/);
  assert.match(first.json.deviceId, /^[a-f0-9]{12}$/);
  assert.deepEqual(Object.keys(first.json).sort(), ['api', 'asbVersion', 'deviceId', 'serverName', 'token']);
  const link = new URL(first.info.uri);
  assert.equal(link.searchParams.get('n'), 'Test PC & lab');
  assert.equal(link.searchParams.get('v'), '2');
  assert.equal(link.searchParams.get('a'), 'lan:127.0.0.1');
  assert.equal(link.searchParams.get('h'), null);
  assert.equal((await gateway.status()).devices[0].name, 'Testphone');
  const post = (code) => request('/phone/v1/pair', { method: 'POST', body: { code, deviceName: 'Phone' } });
  assert.equal((await post(first.code)).status, 403);
  const expired = await gateway.createPairing();
  advance(600_000);
  assert.equal((await post(new URL(expired.uri).searchParams.get('c'))).status, 403);
  assert.deepEqual((await gateway.status()).pairing, { expiresAtMs: 0 });
  const replaced = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  const active = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  assert.equal((await post(replaced)).status, 403);
  for (let i = 0; i < 7; i++) assert.equal((await post('wrong')).status, 403);
  assert.equal((await post(active)).status, 403);
  assert.equal((await gateway.status()).devices.length, 1);
  assert.equal((await pair('\n\u0000')).status, 200);
  assert.equal((await gateway.status()).devices[1].name, 'Phone');
  assert.equal((await pair('x'.repeat(80))).status, 200);
  assert.equal((await gateway.status()).devices[2].name.length, 64);
});

gatewayTest('eight paired devices prevent a ninth device', async (t) => {
  const { gateway, pair } = await fixture(t);
  for (let i = 0; i < 8; i++) assert.equal((await pair(`Phone ${i}`)).status, 200);
  const ninth = await pair();
  assert.equal(ninth.status, 409);
  assert.equal(ninth.json.error, 'Remove a paired phone in ASB first.');
  assert.equal((await gateway.status()).devices.length, 8);
});

gatewayTest('bearer authentication needs the exact token and hello reports the paired device', async (t) => {
  const { request, pair, port, gateway } = await fixture(t);
  const paired = (await pair()).json;
  for (const authorization of ['', `Bearer ${randomBytes(32).toString('base64url')}`, `bearer ${paired.token}`,
    `Bearer ${paired.token}=`, `Bearer ${paired.token} extra`, 'Basic xxx']) {
    const response = await request('/phone/v1/hello', { headers: { authorization } });
    assert.equal(response.status, 401);
    assert.equal(response.json.error, 'This phone is not paired with ASB.');
    assert.equal(response.headers['cache-control'], 'no-store');
    assert.equal(response.headers['x-content-type-options'], 'nosniff');
  }
  const response = await request('/phone/v1/hello', { token: paired.token });
  assert.equal(response.status, 200);
  // No group: the machine ID is the first 16 fingerprint characters, and no other engine is listed.
  const machineId = (await gateway.status()).fingerprint.slice(0, 16);
  assert.match(machineId, /^[0-9a-f]{16}$/);
  assert.deepEqual(response.json, { api: 1, asbVersion: '1.8.1', deviceId: paired.deviceId, serverName: 'Test PC & lab',
    addresses: [{ kind: 'lan', address: '127.0.0.1' }], port, machineId, engines: [], sendText: false, answer: false, approve: false, message: false,
    chatTools: true, files: false });
  // Hook states are only in the loopback GET /api/phone, which the gateway never forwards.
  assert.equal(Object.hasOwn(response.json, 'codexHook'), false);
  assert.ok(!response.text.includes('claudeHook') && !response.text.includes(os.homedir()) && !response.text.includes(os.tmpdir()));
});

gatewayTest('hello lists the group engines with the live values of this engine, also for a phone paired on another member', async (t) => {
  const sharedToken = randomBytes(32).toString('base64url');
  const other = { machineId: 'b'.repeat(16), name: 'homeLP', port: 4630, fingerprint: 'b'.repeat(64), addresses: [{ kind: 'zerotier', address: '10.147.0.2' }] };
  let self = null;
  const peer = { engines: () => [self, other].map((item) => structuredClone(item)),
    phones: () => [{ deviceId: 'shared-phone', name: 'Pixel', tokenHash: createHash('sha256').update(sharedToken).digest('hex') }] };
  const { request, pair, port, gateway } = await fixture(t, { gateway: { peer } });
  const fingerprint = (await gateway.status()).fingerprint;
  // The saved member entry of this engine is old; hello gives the listening addresses and the port of now.
  self = { machineId: fingerprint.slice(0, 16), name: 'debian', port: 4999, fingerprint, addresses: [{ kind: 'lan', address: '192.168.1.10' }] };
  const engines = [{ ...self, addresses: [{ kind: 'lan', address: '127.0.0.1' }], port }, other];
  const paired = (await pair()).json;
  const own = await request('/phone/v1/hello', { token: paired.token });
  assert.deepEqual(Object.keys(own.json), ['api', 'asbVersion', 'deviceId', 'serverName', 'addresses', 'port', 'machineId', 'engines', 'sendText', 'answer', 'approve', 'message', 'chatTools', 'files']);
  assert.deepEqual([own.json.machineId, own.json.engines], [fingerprint.slice(0, 16), engines]);
  const shared = await request('/phone/v1/hello', { token: sharedToken });
  assert.equal(shared.status, 200);
  assert.deepEqual(shared.json, { ...own.json, deviceId: 'shared-phone' });
});

gatewayTest('twenty failures throttle the remote for one minute and use a sliding window', async (t) => {
  const { gateway, request, pair, advance } = await fixture(t);
  const paired = (await pair()).json;
  for (let i = 0; i < 10; i++) assert.equal((await request('/phone/v1/hello')).status, 401);
  advance(60_000);
  for (let i = 0; i < 19; i++) assert.equal((await request('/phone/v1/hello')).status, 401);
  assert.equal((await request('/phone/v1/pair', { method: 'POST', body: { code: 'wrong', deviceName: 'Phone' } })).status, 403);
  const blocked = await request('/phone/v1/hello', { token: paired.token });
  assert.equal(blocked.status, 429);
  assert.equal(blocked.json.error, 'Too many failed attempts. Wait one minute.');
  advance(59_999);
  assert.equal((await request('/phone/v1/hello', { token: paired.token })).status, 429);
  advance(1);
  assert.equal((await request('/phone/v1/hello', { token: paired.token })).status, 200);
  assert.equal((await gateway.status()).devices.length, 1);
});

gatewayTest('the route allowlist blocks other APIs and checks methods before bearer auth', async (t) => {
  const { request, pair, records } = await fixture(t);
  const token = (await pair()).json.token;
  for (const route of ['/phone/v1/sources', '/api/dashboard', '/api/palette', '/phone/v1/palette', '/phone/v1/threads/x/delete', '/phone/v1/threads/x/mutes', '/phone/v1/settings/phone',
    '/phone/v1/threads//open', `/phone/v1/threads/${'x'.repeat(513)}/open`, '/phone/v1/threads/x/y/open', '/phone/v1/events', '/api/events',
    '/phone/v1/settings/raise', '/phone/v1/transcribe']) {
    const response = await request(route, { method: 'POST', token, body: {} });
    assert.equal(response.status, 404, route);
    assert.equal(response.json.error, 'Route is not available.');
  }
  for (const route of ['/api/sources', '/api/phone', '/api/phone/settings', '/api/phone/devices/012345abcdef/permissions',
    '/phone/v1/devices/012345abcdef/permissions', '/api/palette', '/api/panel', '/phone/v1/panel',
    '/api/agent/status', '/api/agent/ui', '/phone/v1/agent/status', '/phone/v1/agent/ui', '/api/engine/stop', '/phone/v1/engine/stop', '/api/engine/show-window', '/phone/v1/engine/show-window',
    '/api/agent/resolve-session', '/phone/v1/agent/resolve-session', '/api/agent/resolve-bound', '/phone/v1/agent/resolve-bound',
    '/api/agent/list-references', '/phone/v1/agent/list-references',
    '/api/relay/homes', '/api/relay/remote-peers', '/api/relay/send', '/phone/v1/relay/send',
    '/api/bridge', '/api/bridge/install', '/phone/v1/bridge', '/phone/v1/bridge/install', '/api/usage/export', '/api/usage/import',
    '/api/usage/backup', '/api/usage/backup/settings', '/api/usage/backup/now', '/phone/v1/usage/backup', '/phone/v1/usage/backup/now']) {
    for (const method of ['GET', 'POST']) {
      const response = await request(route, { method, token, ...(method === 'POST' ? { body: {} } : {}) });
      assert.equal(response.status, 404, `${method} ${route}`);
      assert.equal(response.json.error, 'Route is not available.');
    }
  }
  for (const [route, method, allow] of [['/phone/v1/hello', 'POST', 'GET'], ['/phone/v1/dashboard', 'POST', 'GET'],
    ['/phone/v1/pair', 'GET', 'POST'], ['/phone/v1/settings/unread', 'GET', 'POST'], ['/phone/v1/threads/x/open', 'GET', 'POST']]) {
    const response = await request(route, { method });
    assert.equal(response.status, 405);
    assert.equal(response.headers.allow, allow);
  }
  assert.equal((await request('http://[')).status, 400);
  assert.deepEqual(records, []);
});

gatewayTest('the proxy adds local Host and Origin, strips other headers, and preserves ETag and 304', async (t) => {
  const { request, pair, records, localPort } = await fixture(t, { reply: (request, response) => {
    response.writeHead(request.headers['if-none-match'] === '"test"' ? 304 : 200,
      { etag: '"test"', 'content-type': 'application/json', 'cache-control': 'public, max-age=3600', 'set-cookie': 'private=1', 'x-private': 'hidden' });
    response.end('{"ok":true}');
  } });
  const token = (await pair()).json.token;
  for (const action of ['open', 'mark-read', 'mark-unread', 'pin', 'unpin', 'move-pin', 'discard-result', 'keep-result', 'drawer-in', 'drawer-out']) {
    const body = action === 'move-pin' ? { targetId: 'next', placement: 'after' } : {};
    const response = await request(`/phone/v1/threads/source%3Aid/${action}?ignored=1`, { method: 'POST', token, body,
      headers: { cookie: 'secret=1', origin: 'https://untrusted.invalid', 'x-asb-source-token': 'secret', 'sec-fetch-site': 'cross-site' } });
    assert.equal(response.status, 200);
    assert.equal(response.headers['cache-control'], 'no-store');
    assert.equal(response.headers['set-cookie'], undefined);
    assert.equal(response.headers['x-private'], undefined);
    const recorded = records.at(-1);
    assert.equal(recorded.url, `/api/threads/source%3Aid/${action}`);
    assert.equal(recorded.headers.host, `127.0.0.1:${localPort}`);
    assert.equal(recorded.headers.origin, `http://127.0.0.1:${localPort}`);
    assert.equal(recorded.headers['content-type'], 'application/json');
    for (const name of ['authorization', 'cookie', 'x-asb-source-token', 'sec-fetch-site']) assert.equal(recorded.headers[name], undefined);
    // An open from the phone sends no body (brief WA item 5); every other action keeps the phone's object.
    assert.deepEqual(recorded.body === '' ? {} : JSON.parse(recorded.body), action === 'open' ? {} : body);
  }
  assert.equal((await request('/phone/v1/settings/unread', { method: 'POST', token, body: { persistentUnread: true } })).status, 200);
  assert.equal(records.at(-1).url, '/api/settings/unread');
  const cached = await request('/phone/v1/dashboard?force=1&extra=secret', { token, headers: { 'if-none-match': '"test"' } });
  assert.equal(cached.status, 304);
  assert.equal(cached.text, '');
  assert.equal(cached.headers.etag, '"test"');
  assert.equal(cached.headers['cache-control'], 'no-store');
  assert.equal(cached.headers['x-content-type-options'], 'nosniff');
  assert.equal(records.at(-1).url, '/api/dashboard?force=1');
  assert.equal(records.at(-1).headers['if-none-match'], '"test"');
  assert.equal(records.at(-1).headers.origin, undefined);
  await request('/phone/v1/dashboard?force=1&archived=1&extra=secret', { token });
  assert.equal(records.at(-1).url, '/api/dashboard?force=1&archived=1');
  await request('/phone/v1/dashboard?force=true&archived=true&extra=secret', { token });
  assert.equal(records.at(-1).url, '/api/dashboard');
});

test('Accept-Encoding allows gzip only with a positive q-value for gzip, or for * when gzip is not listed', () => {
  for (const header of ['gzip', 'GZIP', 'gzip, deflate, br', 'br;q=1, gzip;q=0.5', '*', '*;q=0.1', 'gzip;q=1, *;q=0', 'deflate, gzip ; q=0.2']) {
    assert.equal(acceptsGzip(header), true, header);
  }
  for (const header of [undefined, '', 'identity', 'br, deflate', 'gzip;q=0', 'gzip;q=0.0', 'gzip; q=0', '*;q=0', 'gzip;q=0, *', 'gzip;q=abc']) {
    assert.equal(acceptsGzip(header), false, String(header));
  }
});

gatewayTest('the list and activity proxy pass engine gzip bytes unchanged and request plain for a plain phone', async (t) => {
  const body = JSON.stringify({ rows: Array.from({ length: 80 }, (_, id) => ({ id, status: 'idle' })) });
  // Level 1 makes a second compression observable even when the JSON is the same.
  const compressed = gzipSync(body, { level: 1 });
  const { request, pair, records } = await fixture(t, { reply: (request, response) => {
    const cached = request.headers['if-none-match'] === '"engine"';
    const gzip = request.headers['accept-encoding'] === 'gzip';
    response.writeHead(cached ? 304 : 200, { etag: '"engine"', 'content-type': 'application/json',
      ...(!cached && gzip ? { 'content-encoding': 'gzip' } : {}) });
    response.end(cached ? undefined : gzip ? compressed : body);
  } });
  const token = (await pair()).json.token;
  for (const route of ['/phone/v1/dashboard', '/phone/v1/activity/messages', '/phone/v1/activity/usage']) {
    const zipped = await request(route, { token, headers: { 'accept-encoding': 'gzip' } });
    assert.equal(records.at(-1).headers['accept-encoding'], 'gzip');
    assert.deepEqual([zipped.status, zipped.headers['content-encoding'], zipped.headers.vary], [200, 'gzip', 'Accept-Encoding']);
    assert.deepEqual(zipped.raw, compressed);
    assert.equal(gunzipSync(zipped.raw).toString(), body);
    for (const headers of [{}, { 'accept-encoding': 'gzip;q=0' }]) {
      const plain = await request(route, { token, headers });
      assert.equal(records.at(-1).headers['accept-encoding'], undefined);
      assert.equal(plain.headers['content-encoding'], undefined);
      assert.equal(plain.text, body);
    }
    const cached = await request(route, { token, headers: { 'accept-encoding': 'gzip', 'if-none-match': '"engine"' } });
    assert.deepEqual([cached.status, cached.headers.etag, cached.raw.length, cached.headers['content-encoding']], [304, '"engine"', 0, undefined]);
  }
});

gatewayTest('the dashboard reply is gzip only when the phone accepts it and has Vary when the loopback server answers', async (t) => {
  const dashboard = JSON.stringify({ threads: Array.from({ length: 200 }, (_, i) => ({ id: `thread-${i}`, state: 'idle' })) });
  const { request, pair, local } = await fixture(t, { reply: (request, response) => {
    if (request.url.startsWith('/api/threads/')) { response.writeHead(200, { 'content-type': 'application/json' }); response.end(dashboard); return; }
    response.writeHead(request.headers['if-none-match'] === '"v1"' ? 304 : 200, { etag: '"v1"', 'content-type': 'application/json' });
    response.end(request.headers['if-none-match'] === '"v1"' ? undefined : dashboard);
  } });
  const token = (await pair()).json.token;
  const zipped = await request('/phone/v1/dashboard', { token, headers: { 'accept-encoding': 'gzip' } });
  assert.equal(zipped.status, 200);
  assert.equal(zipped.headers['content-encoding'], 'gzip');
  assert.equal(zipped.headers.vary, 'Accept-Encoding');
  assert.equal(zipped.headers.etag, '"v1"');
  assert.equal(zipped.headers['content-type'], 'application/json');
  assert.equal(gunzipSync(zipped.raw).toString(), dashboard);
  assert.ok(zipped.raw.length < dashboard.length / 5);
  for (const headers of [{}, { 'accept-encoding': 'gzip;q=0' }]) {
    const plain = await request('/phone/v1/dashboard', { token, headers });
    assert.equal(plain.status, 200);
    assert.equal(plain.headers['content-encoding'], undefined);
    assert.equal(plain.headers.vary, 'Accept-Encoding');
    assert.equal(plain.headers.etag, '"v1"');
    assert.equal(plain.text, dashboard);
  }
  const cached = await request('/phone/v1/dashboard', { token, headers: { 'accept-encoding': 'gzip', 'if-none-match': '"v1"' } });
  assert.equal(cached.status, 304);
  assert.equal(cached.headers['content-encoding'], undefined);
  assert.equal(cached.headers.vary, 'Accept-Encoding');
  assert.equal(cached.headers.etag, '"v1"');
  assert.equal(cached.raw.length, 0);
  const action = await request('/phone/v1/threads/x/open', { method: 'POST', token, body: {}, headers: { 'accept-encoding': 'gzip' } });
  assert.equal(action.status, 200);
  assert.equal(action.headers['content-encoding'], undefined);
  assert.equal(action.headers.vary, undefined);
  assert.equal(action.text, dashboard);
  await close(local);
  const failed = await request('/phone/v1/dashboard', { token, headers: { 'accept-encoding': 'gzip' } });
  assert.equal(failed.status, 502);
  assert.equal(failed.headers['content-encoding'], undefined);
  assert.deepEqual(failed.json, { error: 'ASB is not answering.' });
});

gatewayTest('an open from the phone drops its activation token and forwards an empty body', async (t) => {
  const { request, pair, records } = await fixture(t);
  const { token } = (await pair()).json;
  // A phone body with a token is dropped, not an error; the engine gets an empty body and opens the row.
  const withToken = await request('/phone/v1/threads/x/open', { method: 'POST', token, body: { activationToken: 'phone-token' } });
  assert.equal(withToken.status, 200);
  const plain = await request('/phone/v1/threads/x/open', { method: 'POST', token, body: {} });
  assert.equal(plain.status, 200);
  assert.deepEqual(records.map((record) => record.body), ['', '']);
  // Only the exact body {"via":"resume"} goes on; every other body is dropped, as above.
  records.length = 0;
  for (const body of [{ via: 'resume' }, { via: 'cli' }, { via: 'resume', x: 1 }, { via: 'resume', activationToken: 'phone-token' }, 'not json']) {
    assert.equal((await request('/phone/v1/threads/x/open', { method: 'POST', token, body })).status, 200);
  }
  assert.deepEqual(records.map((record) => [record.url, record.body]), [['/api/threads/x/open', '{"via":"resume"}'],
    ...Array.from({ length: 4 }, () => ['/api/threads/x/open', ''])]);
});

gatewayTest('the activity routes proxy only a valid period, ask for messages with no text, gzip like the dashboard, and the thread is off by default', async (t) => {
  // The usage reply passes as it is, with its sessions.
  const body = JSON.stringify({ messages: Array.from({ length: 100 }, (_, i) => ({ id: `m-${i}`, status: 'accepted' })),
    sessions: { rows: [{ machineId: 'desk', id: 's-1', app: 'codex', title: 'release-plan', tokens: { uncached: 1, cacheRead: 2, cacheWrite: 3, output: 4 }, cost: 0.5 }],
      counts: { desk: 1 }, none: {} } });
  const { request, pair, records } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(body);
  } });
  const token = (await pair()).json.token;
  const zipped = await request('/phone/v1/activity/messages?period=24h&a=x&b=y&seat=z&force=1&text=1', { token, headers: { 'accept-encoding': 'gzip' } });
  assert.deepEqual([zipped.status, zipped.headers['content-encoding'], zipped.headers.vary, zipped.headers['cache-control']], [200, 'gzip', 'Accept-Encoding', 'no-store']);
  assert.equal(gunzipSync(zipped.raw).toString(), body);
  assert.equal((await request('/phone/v1/activity/usage?period=90d&period=7d&x=1', { token })).text, body);
  assert.equal((await request('/phone/v1/activity/usage?period=all', { token })).status, 200);
  assert.equal((await request('/phone/v1/activity/messages', { token })).status, 200);
  assert.equal((await request('/phone/v1/activity/usage', { token })).status, 200);
  assert.deepEqual(records.map((record) => [record.method, record.url]), [['GET', '/api/activity/messages?period=24h&text=0'],
    ['GET', '/api/activity/usage?period=90d'], ['GET', '/api/activity/usage?period=all'], ['GET', '/api/activity/messages?period=7d&text=0'], ['GET', '/api/activity/usage?period=30d']]);
  records.length = 0;
  for (const route of ['/phone/v1/activity/messages?period=91d', '/phone/v1/activity/usage?period=91d', '/phone/v1/activity/messages?period=90d', '/phone/v1/activity/messages?period=all', '/phone/v1/activity/messages?period=1y', '/phone/v1/activity/usage?period=']) {
    const response = await request(route, { token });
    assert.deepEqual([response.status, response.json], [400, { error: 'Invalid period.' }], route);
  }
  for (const route of ['/phone/v1/activity/messages?period=7d', '/phone/v1/activity/usage?period=7d']) {
    assert.equal((await request(route)).status, 401, route);
    assert.equal((await request(route, { method: 'POST', token, body: {} })).status, 405, route);
  }
  for (const route of ['/phone/v1/activity/thread?period=7d&seat=x', '/phone/v1/activity/thread?period=7d&seat=x&limit=120', '/phone/v1/activity/thread?period=24h&all=1&from=1&to=2', '/api/activity/thread?period=24h&all=1&from=1&to=2', '/phone/v1/activity/thread', '/phone/v1/activity', '/api/activity/thread?period=7d&seat=x',
    '/api/activity/messages?period=7d', '/phone/v1/activity/messages/x']) {
    assert.equal((await request(route, { token })).status, 404, route);
  }
  assert.deepEqual(records, []);
});

gatewayTest('drawer-in forwards only Always and the three allowed durations', async (t) => {
  const { request, pair, records } = await fixture(t);
  const token = (await pair()).json.token;
  const send = (body) => request('/phone/v1/threads/x/drawer-in', { method: 'POST', token, body });
  for (const body of [{}, { durationMs: 3_600_000 }, { durationMs: 28_800_000 }, { durationMs: 86_400_000 }]) {
    assert.equal((await send(body)).status, 200);
    const record = records.pop();
    assert.deepEqual([record.url, record.body], ['/api/threads/x/drawer-in', JSON.stringify(body)]);
  }
  for (const body of [{ durationMs: 1_800_000 }, { durationMs: '3600000' }, { durationMs: 3_600_000, extra: 1 }, [], '', '{']) {
    const response = await send(body);
    assert.deepEqual([response.status, response.json], [400, { error: 'Invalid ASB session action.' }]);
  }
  assert.deepEqual(records, []);
});

gatewayTest('mute and unmute go to the PC route only with the allowed bodies', async (t) => {
  const { request, pair, records } = await fixture(t);
  const token = (await pair()).json.token;
  for (const body of [{}, ...[1_800_000, 3_600_000, 28_800_000, 86_400_000].map((durationMs) => ({ durationMs }))]) {
    assert.equal((await request('/phone/v1/threads/x/mute', { method: 'POST', token, body })).status, 200, JSON.stringify(body));
  }
  assert.equal((await request('/phone/v1/threads/x/unmute', { method: 'POST', token, body: {} })).status, 200);
  assert.deepEqual(records.map((record) => [record.url, record.body]), [['/api/threads/x/mute', '{}'],
    ...[1_800_000, 3_600_000, 28_800_000, 86_400_000].map((durationMs) => ['/api/threads/x/mute', JSON.stringify({ durationMs })]),
    ['/api/threads/x/unmute', '{}']]);
  records.length = 0;
  for (const [action, body] of [['mute', { durationMs: 60_000 }], ['mute', { durationMs: '1800000' }], ['mute', { durationMs: 1_800_000, extra: 1 }],
    ['mute', { extra: 1 }], ['mute', []], ['mute', 'null'], ['mute', '1'], ['mute', '{'], ['mute', ''],
    ['unmute', { durationMs: 1_800_000 }], ['unmute', { extra: 1 }], ['unmute', []], ['unmute', '']]) {
    const response = await request(`/phone/v1/threads/x/${action}`, { method: 'POST', token, body });
    assert.deepEqual([response.status, response.json], [400, { error: 'Invalid ASB session action.' }], `${action} ${JSON.stringify(body)}`);
  }
  assert.equal((await request('/phone/v1/threads/x/mute', { method: 'GET', token })).status, 405);
  assert.deepEqual(records, []);
});

gatewayTest('the answer switch saves only while true, needs message text, and gates its route', async (t) => {
  const changes = [];
  const { gateway, request, pair, records, port, settingsPath } = await fixture(t, { savedOff: true, gateway: { onAnswer: (on) => changes.push(on) } });
  const token = (await pair()).json.token;
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port };
  const requestId = 'a'.repeat(32);
  const answer = { requestId, answers: [{ selected: ['A'] }] };
  const post = (body) => request('/phone/v1/threads/x/answer', { method: 'POST', token, body });
  assert.deepEqual([(await gateway.status()).answer, (await request('/phone/v1/hello', { token })).json.answer, gateway.answerReady()], [false, false, false]);
  // Off: no route, nothing proxied.
  assert.deepEqual([(await post(answer)).status, (await post(answer)).json], [404, { error: 'Route is not available.' }]);
  // On only with message text, saved or sent.
  await assert.rejects(gateway.updateSettings({ ...base, answer: true }), { statusCode: 400, message: 'Turn on message text first.' });
  await assert.rejects(gateway.updateSettings({ ...base, sendText: false, answer: true }), { statusCode: 400, message: 'Turn on message text first.' });
  await assert.rejects(gateway.updateSettings({ ...base, answer: 1 }), { statusCode: 400, message: 'Invalid phone settings.' });
  assert.equal(JSON.parse(await readFile(settingsPath, 'utf8')).answer, undefined);
  await gateway.updateSettings({ ...base, sendText: true });
  assert.equal(gateway.answerReady(), false);
  const on = await gateway.updateSettings({ ...base, answer: true });
  assert.deepEqual([on.answer, on.sendText, on.running, gateway.answerReady()], [true, true, true, true]);
  assert.deepEqual(changes, [true]);
  assert.equal(JSON.parse(await readFile(settingsPath, 'utf8')).answer, true);
  assert.equal((await request('/phone/v1/hello', { token })).json.answer, true);
  assert.equal((await post(answer)).status, 200);
  assert.deepEqual(records.map((record) => [record.url, record.body]), [['/api/threads/x/answer', JSON.stringify(answer)]]);
  records.length = 0;
  // The body shape is checked here.
  const label = (length) => 'l'.repeat(length);
  for (const body of [{}, { requestId }, { answers: answer.answers }, { ...answer, extra: 1 }, { ...answer, requestId: 'A'.repeat(32) },
    { ...answer, requestId: 'a'.repeat(31) }, { ...answer, requestId: 1 }, { requestId, answers: [] }, { requestId, answers: Array(5).fill({ selected: [] }) },
    { requestId, answers: {} }, { requestId, answers: [null] }, { requestId, answers: [{}] }, { requestId, answers: [{ selected: 'A' }] },
    { requestId, answers: [{ selected: ['A'], extra: 1 }] }, { requestId, answers: [{ selected: ['A'], other: 1 }] },
    { requestId, answers: [{ selected: Array(9).fill('A') }] }, { requestId, answers: [{ selected: [''] }] }, { requestId, answers: [{ selected: [label(201)] }] },
    { requestId, answers: [{ selected: [1] }] }, [], 'null', '{']) {
    assert.deepEqual([(await post(body)).status, (await post(body)).json], [400, { error: 'Invalid answer.' }], JSON.stringify(body));
  }
  assert.equal((await post('x'.repeat(64 * 1024 + 1))).status, 413);
  assert.equal((await request('/phone/v1/threads/x/answer', { method: 'GET', token })).status, 405);
  assert.deepEqual(records, []);
  // The upper limits pass: four answers, each with eight labels and 2,000 non-ASCII characters of typed text.
  const big = { requestId, answers: Array.from({ length: 4 }, () => ({ selected: Array.from({ length: 8 }, () => label(200)), other: 'é'.repeat(2000) })) };
  assert.equal((await post(big)).status, 200);
  assert.deepEqual(JSON.parse(records[0].body), big);
  // The wait routes are never reachable, like every /api/agent route.
  for (const route of ['/phone/v1/agent/claude-wait', '/api/agent/claude-wait', `/api/agent/claude-wait/${requestId}`, '/phone/v1/threads/x/claude-wait',
    '/api/agent/wait', `/api/agent/wait/${requestId}`, '/phone/v1/agent/wait', `/phone/v1/agent/wait/${requestId}`, '/phone/v1/threads/x/wait']) {
    assert.equal((await request(route, { method: 'POST', token, body: {} })).status, 404, route);
  }
  // An unchanged save fires nothing; sendText false clears the answer switch.
  await gateway.updateSettings({ ...base, sendText: true, answer: true });
  assert.deepEqual(changes, [true]);
  const off = await gateway.updateSettings({ ...base, sendText: false });
  assert.deepEqual([off.answer, off.sendText, gateway.answerReady()], [false, false, false]);
  assert.deepEqual(changes, [true, false]);
  assert.equal('answer' in JSON.parse(await readFile(settingsPath, 'utf8')), false);
  assert.equal((await post(answer)).status, 404);
  // Each saved condition: answer off, then phone access off.
  await gateway.updateSettings({ ...base, sendText: true, answer: true });
  await gateway.updateSettings({ ...base, answer: false });
  assert.deepEqual([gateway.answerReady(), changes], [false, [true, false, true, false]]);
  await gateway.updateSettings({ ...base, answer: true });
  await gateway.updateSettings({ ...base, enabled: false });
  assert.deepEqual([gateway.answerReady(), changes], [false, [true, false, true, false, true, false]]);
  // Saved on, but no listener (no selected address on this PC): not ready, and no saved change.
  await gateway.updateSettings({ ...base, enabled: true });
  assert.equal(gateway.answerReady(), true);
  await gateway.stop();
  assert.equal(gateway.answerReady(), false);
  assert.deepEqual(changes, [true, false, true, false, true, false, true]);
});

gatewayTest('the approve switch needs the answer switch, saves only while true, and gates the decision body', async (t) => {
  const answers = [], approves = [];
  const { gateway, request, pair, records, port, settingsPath } = await fixture(t, { savedOff: true, gateway: { onAnswer: (on) => answers.push(on), onApprove: (on) => approves.push(on) } });
  const token = (await pair()).json.token;
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port };
  const requestId = 'a'.repeat(32);
  const decision = { requestId, decision: 'allow' };
  const answer = { requestId, answers: [{ selected: ['A'] }] };
  const post = (body) => request('/phone/v1/threads/x/answer', { method: 'POST', token, body });
  const ready = () => [gateway.answerReady(), gateway.approveReady()];
  assert.deepEqual([(await gateway.status()).approve, (await request('/phone/v1/hello', { token })).json.approve, ...ready()], [false, false, false, false]);
  await assert.rejects(gateway.updateSettings({ ...base, approve: true }), { statusCode: 400, message: 'Turn on question answers first.' });
  await assert.rejects(gateway.updateSettings({ ...base, sendText: true, approve: true }), { statusCode: 400, message: 'Turn on question answers first.' });
  await assert.rejects(gateway.updateSettings({ ...base, sendText: true, answer: false, approve: true }), { statusCode: 400, message: 'Turn on question answers first.' });
  await assert.rejects(gateway.updateSettings({ ...base, approve: 1 }), { statusCode: 400, message: 'Invalid phone settings.' });
  // Each switch combination for both bodies: off, text only, text and answers, all three.
  for (const [change, expected] of [[{}, [false, false]], [{ sendText: true }, [false, false]], [{ answer: true }, [true, false]], [{ approve: true }, [true, true]]]) {
    await gateway.updateSettings({ ...base, ...change });
    assert.deepEqual(ready(), expected, JSON.stringify(change));
    records.length = 0;
    const replies = [(await post(answer)).status, (await post(decision)).status, (await post({ ...decision, decision: 'deny', note: 'Synthetic note' })).status];
    assert.deepEqual(replies, [expected[0] ? 200 : 404, ...Array(2).fill(expected[1] ? 200 : 404)], JSON.stringify(change));
    assert.equal(records.length, replies.filter((status) => status === 200).length);
  }
  assert.deepEqual([answers, approves], [[true], [true]]);
  assert.equal(JSON.parse(await readFile(settingsPath, 'utf8')).approve, true);
  assert.equal((await request('/phone/v1/hello', { token })).json.approve, true);
  assert.equal((await gateway.status()).approve, true);
  // The decision shape: exact keys, a note only with deny, 1 to 500 characters, the control rule.
  records.length = 0;
  for (const body of [{ requestId, decision: 'yes' }, { requestId, decision: 'allow', note: 'x' }, { requestId, decision: 'deny', note: '' },
    { requestId, decision: 'deny', note: 'n'.repeat(501) }, { requestId, decision: 'deny', note: 'a\x1b' }, { requestId, decision: 'deny', note: 1 },
    { ...decision, extra: 1 }, { ...decision, answers: answer.answers }, { decision: 'allow' }, { requestId: 'A'.repeat(32), decision: 'allow' }]) {
    assert.deepEqual([(await post(body)).status], [400], JSON.stringify(body));
  }
  assert.deepEqual(records, []);
  assert.equal((await post({ requestId, decision: 'deny', note: `Tab\tand\nline ${'é'.repeat(480)}` })).status, 200);
  // Turning off answers, or message text, turns off approve too.
  await gateway.updateSettings({ ...base, answer: false });
  assert.deepEqual([ready(), (await gateway.status()).approve, approves], [[false, false], false, [true, false]]);
  assert.equal('approve' in JSON.parse(await readFile(settingsPath, 'utf8')), false);
  assert.equal((await post(decision)).status, 404);
  await gateway.updateSettings({ ...base, answer: true, approve: true });
  await gateway.updateSettings({ ...base, sendText: false });
  assert.deepEqual([ready(), (await gateway.status()).approve, approves], [[false, false], false, [true, false, true, false]]);
  await gateway.updateSettings({ ...base, sendText: true, answer: true, approve: true });
  await gateway.updateSettings({ ...base, approve: false });
  assert.deepEqual([ready(), approves.at(-1), answers.at(-1)], [[true, false], false, true]);
  await gateway.updateSettings({ ...base, approve: true });
  await gateway.stop();
  assert.deepEqual(ready(), [false, false]);
});

gatewayTest('a phone.json with answer loads it, and onAnswer fires only for a saved on', async (t) => {
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  for (const [saved, answer, fired] of [[settings({ sendText: true, answer: true }), true, []], [settings({ enabled: true, sendText: true, answer: true }), true, [true]],
    [settings({ answer: false }), false, []]]) {
    await writeFile(store.settingsPath, JSON.stringify(saved), { mode: 0o600 });
    const changes = [];
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [], onAnswer: (on) => changes.push(on) });
    const status = await gateway.status();
    assert.deepEqual([status.warning, status.answer, changes], ['', answer, fired], JSON.stringify(saved));
    // Saved on but no listener runs.
    assert.equal(gateway.answerReady(), false);
    await gateway.stop();
  }
  for (const saved of [settings({ enabled: true, sendText: true, answer: true, approve: true }), settings({ approve: false })]) {
    await writeFile(store.settingsPath, JSON.stringify(saved), { mode: 0o600 });
    const changes = [];
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [], onApprove: (on) => changes.push(on) });
    const status = await gateway.status();
    assert.deepEqual([status.warning, status.approve, changes, gateway.approveReady()], ['', saved.approve, saved.approve ? [true] : [], false]);
    await gateway.stop();
  }
  for (const bad of [settings({ answer: 'yes' }), settings({ approve: 'yes' })]) {
    await writeFile(store.settingsPath, JSON.stringify(bad), { mode: 0o600 });
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    assert.match((await gateway.status()).warning, /phone\.json\.bad/);
    await gateway.stop();
  }
});

gatewayTest('a sendText change keeps the listener and its open connections; a port or address change restarts it', async (t) => {
  const listed = [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }, { address: '127.0.0.3', interface: 'ztabcdef12', kind: 'zerotier' }];
  const { gateway, request, pair, port } = await fixture(t, { gateway: { listAddresses: () => listed } });
  const token = (await pair()).json.token;
  // One keep-alive socket, as the phone pool keeps it, for requests before and after each change.
  const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false });
  await new Promise((resolve, reject) => { socket.once('secureConnect', resolve); socket.once('error', reject); });
  socket.on('error', () => {});
  let closed = false;
  socket.on('close', () => { closed = true; });
  let received = '';
  socket.on('data', (chunk) => { received += chunk; });
  const hello = async () => {
    received = '';
    socket.write(`GET /phone/v1/hello HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer ${token}\r\n\r\n`);
    const deadline = Date.now() + 5000;
    // The reply can be chunked: wait for its last chunk, then read the JSON between the first { and the last }.
    while (!/\}(\r\n)?(0\r\n\r\n)?$/.test(received) && !closed && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 10));
    const body = received.slice(received.indexOf('\r\n\r\n') + 4);
    return JSON.parse(body.slice(body.indexOf('{'), body.lastIndexOf('}') + 1));
  };
  assert.equal((await hello()).sendText, false);
  for (const sendText of [true, false, true]) {
    const status = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText });
    assert.deepEqual([status.running, status.sendText], [true, sendText]);
    assert.equal((await hello()).sendText, sendText);
  }
  assert.equal(closed, false);
  // A pairing code stays too, because the listener did not restart.
  const pairing = await gateway.createPairing();
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: false });
  const code = new URL(pairing.uri).searchParams.get('c');
  assert.equal((await request('/phone/v1/pair', { method: 'POST', body: { code, deviceName: 'Second phone' } })).status, 200);
  // Another address restarts the listener: the open socket drops, and a new request works.
  const dropped = new Promise((resolve) => socket.once('close', resolve));
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1', '127.0.0.3'], port, sendText: false })).running, true);
  await dropped;
  assert.deepEqual((await gateway.status()).listening.map(({ address }) => address).sort(), ['127.0.0.1', '127.0.0.3']);
  assert.equal((await request('/phone/v1/hello', { token })).status, 200);
  // Another port restarts it too: the old port does not answer, the new one does.
  const second = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false });
  await new Promise((resolve, reject) => { second.once('secureConnect', resolve); second.once('error', reject); });
  second.on('error', () => {});
  const secondDropped = new Promise((resolve) => second.once('close', resolve));
  const next = await freePort();
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: next, sendText: false })).running, true);
  await secondDropped;
  await assert.rejects(request('/phone/v1/hello', { token }));
  assert.equal((await gateway.status()).port, next);
  assert.equal((await gateway.devices()).length, 2);
});

gatewayTest('the thread route exists only while the PC switch for message text is on', async (t) => {
  let big = false;
  const { gateway, request, pair, records, port, settingsPath } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json', ...(big ? { etag: '"big"' } : {}) });
    response.end(big ? JSON.stringify({ total: 1, messages: [{ id: 'm-1', text: 'x'.repeat(2 * 1024 * 1024) }] })
      : '{"total":1,"messages":[{"id":"m-1","text":"Synthetic text."}]}');
  } });
  const token = (await pair()).json.token;
  const thread = '/phone/v1/activity/thread?period=7d&seat=x';
  // Off (the default): no thread, and the messages overview asks for no text.
  assert.equal((await gateway.status()).sendText, false);
  assert.equal((await request('/phone/v1/hello', { token })).json.sendText, false);
  assert.deepEqual([(await request(thread, { token })).status, (await request(thread, { token })).json], [404, { error: 'Route is not available.' }]);
  assert.equal(JSON.parse(await readFile(settingsPath, 'utf8')).sendText, undefined);
  await request('/phone/v1/activity/messages', { token });
  assert.deepEqual(records.map((record) => record.url), ['/api/activity/messages?period=7d&text=0']);
  records.length = 0;
  // On: the switch is saved, hello reports it, and only a checked query goes on.
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true })).sendText, true);
  assert.equal(JSON.parse(await readFile(settingsPath, 'utf8')).sendText, true);
  // Without the field the saved value stays.
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port })).sendText, true);
  assert.equal((await request('/phone/v1/hello', { token })).json.sendText, true);
  const valid = ['?period=7d&seat=x', '?a=x&b=unknown%3Aaaaa', '?period=24h&status=held&limit=200', '?period=30d&all=1&from=1&to=2&limit=1', '?all=1'];
  for (const query of valid) {
    const response = await request(`/phone/v1/activity/thread${query}`, { token });
    assert.deepEqual([response.status, response.json.messages[0].text], [200, 'Synthetic text.'], query);
  }
  await request('/phone/v1/activity/messages?period=24h', { token });
  assert.deepEqual(records.map((record) => record.url), [...valid.map((query) => `/api/activity/thread${query}`), '/api/activity/messages?period=24h&text=0']);
  records.length = 0;
  for (const query of ['', '?period=7d', '?seat=x&extra=1', '?seat=x&text=0', '?seat=x&limit=0', '?seat=x&limit=201', '?seat=x&limit=01',
    '?seat=x&period=7d&period=24h', '?seat=x&period=90d', '?seat=x&seat=y', '?seat=', '?seat=x%0Ay', `?seat=${'x'.repeat(513)}`, '?a=x',
    '?seat=x&a=y&b=z', '?all=0', '?all=1&status=held', '?status=bogus', '?all=1&from=-1&to=2', '?all=1&from=1&from=1&to=2']) {
    const response = await request(`/phone/v1/activity/thread${query}`, { token });
    assert.deepEqual([response.status, response.json], [400, { error: 'Invalid query.' }], query);
  }
  assert.equal((await request(thread)).status, 401);
  assert.equal((await request(thread, { method: 'POST', token, body: {} })).status, 405);
  assert.deepEqual(records, []);
  // A reply above 2 MiB is refused.
  big = true;
  const refused = await request(thread, { token });
  assert.deepEqual([refused.status, refused.json, refused.headers.etag], [502, { error: 'The ASB reply is too large.' }, undefined]);
  big = false;
  records.length = 0;
  // Off again: the next thread request is 404 and does not reach the PC, and the file has no key.
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: false })).sendText, false);
  assert.equal((await request(thread, { token })).status, 404);
  assert.equal((await request('/phone/v1/hello', { token })).json.sendText, false);
  assert.deepEqual(records, []);
  assert.equal('sendText' in JSON.parse(await readFile(settingsPath, 'utf8')), false);
  await assert.rejects(gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: 1 }), { statusCode: 400 });
});

gatewayTest('the dashboard asks for the question text only while the PC switch for message text is on', async (t) => {
  const switches = [];
  const { gateway, request, pair, records, port } = await fixture(t, { gateway: { onSendText: (on) => switches.push(on) } });
  const token = (await pair()).json.token;
  const dashboards = async () => {
    records.length = 0;
    await request('/phone/v1/dashboard', { token });
    await request('/phone/v1/dashboard?force=1&text=1', { token });
    await request('/phone/v1/dashboard?text=1', { token });
    return records.map((record) => record.url);
  };
  assert.deepEqual(await dashboards(), ['/api/dashboard', '/api/dashboard?force=1', '/api/dashboard']);
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true });
  assert.deepEqual(await dashboards(), ['/api/dashboard?text=1', '/api/dashboard?force=1&text=1', '/api/dashboard?text=1']);
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: false });
  assert.deepEqual(await dashboards(), ['/api/dashboard', '/api/dashboard?force=1', '/api/dashboard']);
  // The reader hears the switch at each save: off at the start, then on, then off.
  assert.deepEqual([switches.at(0), switches.includes(true), switches.at(-1)], [false, true, false]);
});

test('a phone.json with or without sendText loads, and a save with the switch off writes no key', async (t) => {
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  for (const [saved, expected] of [[settings(), false], [settings({ sendText: true }), true], [settings({ sendText: false }), false]]) {
    await writeFile(store.settingsPath, JSON.stringify(saved));
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    const status = await gateway.start();
    assert.deepEqual([status.warning, status.sendText], ['', expected], JSON.stringify(saved));
    await gateway.updateSettings({ enabled: false, bindAddresses: [], port: 4631 });
    const written = JSON.parse(await readFile(store.settingsPath, 'utf8'));
    assert.deepEqual(written, expected ? settings({ port: 4631, sendText: true }) : settings({ port: 4631 }));
    await gateway.stop();
  }
});

gatewayTest('an upstream error after the gzip headers ends the phone reply', async (t) => {
  const { request, pair } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.flushHeaders();
    setTimeout(() => response.socket.destroy(), 50);
  } });
  const token = (await pair()).json.token;
  const started = performance.now();
  // The gateway must end the reply itself; the helper's 5 s timeout must not be what rejects.
  await assert.rejects(request('/phone/v1/dashboard', { token, headers: { 'accept-encoding': 'gzip' } }),
    (error) => error.message !== 'Test request timed out.');
  assert.ok(performance.now() - started < 2000, 'the phone reply must end soon after the upstream error');
});

test('remote addresses and interface discovery allow only loopback or RFC1918 IPv4 as specified', () => {
  for (const kind of ['lan', 'zerotier', undefined]) {
    for (const address of ['127.0.0.1', '::1', '10.0.0.1', '10.255.255.255', '172.16.0.1', '172.31.255.255', '192.168.0.1',
      '::ffff:192.168.50.7', '::ffff:127.0.0.1', '::FFFF:10.1.2.3']) assert.equal(isAllowedRemote(address, kind), true, address);
    for (const address of ['8.8.8.8', '0.0.0.0', '127.0.0.2', '172.15.255.255', '172.32.0.0', '169.254.1.1', '100.101.102.103',
      '::ffff:100.64.0.1', '192.169.0.1', '192.168.1.256', '192.168.001.1', '::', 'fd00::1', '::ffff:8.8.8.8', '', null, 123]) {
      assert.equal(isAllowedRemote(address, kind), false, String(address));
    }
  }
  for (const address of ['100.64.0.0', '100.101.102.103', '100.127.255.255', '::ffff:100.101.102.103', '10.147.17.4', '192.168.50.7']) {
    assert.equal(isAllowedRemote(address, 'tailscale'), true, address);
  }
  for (const address of ['100.63.255.255', '100.128.0.0', '127.0.0.1', '::1', '::ffff:127.0.0.1', '8.8.8.8', '0.0.0.0', '', null]) {
    assert.equal(isAllowedRemote(address, 'tailscale'), false, String(address));
  }
  assert.deepEqual(listPhoneAddresses({
    tailscale0: [{ family: 'IPv4', address: '100.101.102.103' }, { family: 'IPv6', address: 'fd7a:115c:a1e0::1' }],
    ztabcdef12: [{ family: 'IPv4', address: '10.147.17.4' }, { family: 'IPv4', address: '100.80.0.1' }],
    enp0s1: [{ family: 'IPv4', address: '192.168.50.4' }, { family: 'IPv4', address: '8.8.8.8' }],
    wlan0: [{ family: 4, address: '172.16.1.2' }, { family: 'IPv4', address: '100.64.0.7' }, { family: 'IPv6', address: 'fd00::1' }],
    tailscale1: [{ family: 'IPv4', address: '8.8.4.4' }, { family: 'IPv4', address: '127.0.0.1' }],
    lo: [{ family: 'IPv4', address: '127.0.0.1' }], absent: undefined }),
  [{ address: '192.168.50.4', interface: 'enp0s1', kind: 'lan' }, { address: '172.16.1.2', interface: 'wlan0', kind: 'lan' },
    { address: '10.147.17.4', interface: 'ztabcdef12', kind: 'zerotier' },
    { address: '100.101.102.103', interface: 'tailscale0', kind: 'tailscale' }]);
});

test('a schema 1 phone.json loads as schema 2 and saves as schema 2 at the next save', async (t) => {
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  const device = { id: 'a'.repeat(12), name: 'Phone', tokenSha256: 'b'.repeat(64), createdAtMs: 1, lastSeenAtMs: 2 };
  for (const [bindAddress, bindAddresses] of [['', []], ['192.168.50.4', ['192.168.50.4']]]) {
    const old = { schema: 1, enabled: false, bindAddress, port: 4631, devices: [device] };
    await writeFile(store.settingsPath, JSON.stringify(old));
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    const status = await gateway.start();
    assert.equal(status.warning, '');
    assert.deepEqual(status.bindAddresses, bindAddresses);
    assert.equal(status.port, 4631);
    assert.equal(status.devices[0].id, device.id);
    assert.deepEqual(JSON.parse(await readFile(store.settingsPath, 'utf8')), old);
    await gateway.revokeDevice('c'.repeat(12));
    assert.deepEqual(JSON.parse(await readFile(store.settingsPath, 'utf8')),
      { schema: 2, enabled: false, bindAddresses, port: 4631, devices: [device] });
    await gateway.stop();
  }
});

gatewayTest('several listeners share one certificate, skip a missing address, and check callers per kind', async (t) => {
  const { gateway, request, settingsPath, args, port } = await fixture(t, { enabled: false });
  await assert.rejects(gateway.createPairing(), { statusCode: 400 });
  await mkdir(path.dirname(settingsPath), { recursive: true });
  // Loopback stands in for real interfaces; the kind decides the caller rule.
  const listed = [{ address: '127.0.0.1', interface: 'enp0s1', kind: 'lan' },
    { address: '127.0.0.3', interface: 'ztabcdef12', kind: 'zerotier' },
    { address: '127.0.0.2', interface: 'tailscale0', kind: 'tailscale' }];
  await writeFile(settingsPath, JSON.stringify(settings({ enabled: true, port,
    bindAddresses: ['127.0.0.2', '192.168.50.4', '127.0.0.1', '127.0.0.3'] })));
  const multi = createPhoneGateway({ ...args, listAddresses: () => listed });
  t.after(() => multi.stop());
  const status = await multi.start();
  assert.equal(status.running, true);
  assert.equal(status.error, 'The phone address 192.168.50.4 is not on this PC now. ASB listens on it when it appears.');
  assert.deepEqual(status.listening, [{ kind: 'lan', address: '127.0.0.1' }, { kind: 'zerotier', address: '127.0.0.3' },
    { kind: 'tailscale', address: '127.0.0.2' }]);
  assert.deepEqual(status.addresses, listed);
  const info = await multi.createPairing();
  const link = new URL(info.uri);
  assert.deepEqual([...link.searchParams.keys()], ['v', 'a', 'p', 'f', 'c', 'n']);
  assert.equal(link.searchParams.get('v'), '2');
  assert.equal(link.searchParams.get('a'), 'lan:127.0.0.1,zerotier:127.0.0.3,tailscale:127.0.0.2');
  assert.ok(info.uri.includes('&a=lan%3A127.0.0.1%2Czerotier%3A127.0.0.3%2Ctailscale%3A127.0.0.2&'));
  assert.equal(link.searchParams.get('p'), String(port));
  assert.equal(link.searchParams.get('f'), status.fingerprint);
  const paired = await request('/phone/v1/pair', { method: 'POST', body: { code: link.searchParams.get('c'), deviceName: 'Phone' }, host: '127.0.0.3' });
  assert.equal(paired.status, 200);
  for (const host of ['127.0.0.1', '127.0.0.3']) {
    const hello = await request('/phone/v1/hello', { token: paired.json.token, host });
    assert.equal(hello.status, 200);
    assert.equal(hello.fingerprint, status.fingerprint);
    assert.equal(hello.protocol, 'TLSv1.3');
    assert.deepEqual(hello.json.addresses, status.listening);
    assert.equal(hello.json.port, port);
  }
  // A Tailscale listener does not accept loopback callers.
  await assert.rejects(request('/phone/v1/hello', { token: paired.json.token, host: '127.0.0.2' }));
  await multi.stop();
  assert.equal((await multi.status()).running, false);
  await assert.rejects(request('/phone/v1/hello', { token: paired.json.token, host: '127.0.0.3' }));
});

gatewayTest('revoking a device rejects its old token and persists across a new gateway', async (t) => {
  const { gateway, request, pair, settingsPath, args } = await fixture(t);
  const paired = (await pair()).json;
  assert.equal((await request('/phone/v1/hello', { token: paired.token })).status, 200);
  const status = await gateway.revokeDevice(paired.deviceId);
  assert.deepEqual(status.devices, []);
  assert.equal((await request('/phone/v1/hello', { token: paired.token })).status, 401);
  assert.deepEqual(JSON.parse(await readFile(settingsPath, 'utf8')).devices, []);
  const restored = createPhoneGateway(args);
  assert.deepEqual((await restored.status()).devices, []);
  await assert.rejects(gateway.revokeDevice('../phone.json'), { statusCode: 400 });
});

gatewayTest('status omits pairing codes, tokens and hashes and returns independent data', async (t) => {
  const { gateway, pair, settingsPath } = await fixture(t);
  const paired = await pair();
  const active = await gateway.createPairing();
  const status = await gateway.status();
  const text = JSON.stringify(status);
  for (const secret of ['"token"', 'tokenSha256', paired.json.token, sha256(paired.json.token), new URL(active.uri).searchParams.get('c')]) {
    assert.equal(text.includes(secret), false, secret);
  }
  assert.equal(status.pairing.expiresAtMs, active.expiresAtMs);
  status.devices[0].name = 'changed';
  status.addresses[0].address = '8.8.8.8';
  assert.equal((await gateway.status()).devices[0].name, 'Test phone');
  const persisted = await readFile(settingsPath, 'utf8');
  assert.equal(persisted.includes(paired.json.token), false);
  assert.equal(persisted.includes(sha256(paired.json.token)), true);
});

gatewayTest('pairing validation and byte limits reject malformed requests before proxying', async (t) => {
  const { gateway, request, pair, records } = await fixture(t);
  for (const body of ['{', 'null', '[]', '{}', '{"code":"a"}', '{"code":1,"deviceName":"Phone"}',
    '{"code":"a","deviceName":null}', '{"code":"a","deviceName":"Phone","extra":true}']) {
    const response = await request('/phone/v1/pair', { method: 'POST', body });
    assert.equal(response.status, 400);
    assert.equal(response.json.error, 'Invalid pairing request.');
  }
  const { token } = (await pair()).json;
  for (const route of ['/phone/v1/pair', '/phone/v1/threads/x/open']) {
    const response = await request(route, { method: 'POST', token, body: 'é'.repeat(33_000) });
    assert.equal(response.status, 413);
    assert.equal(response.json.error, 'Request body too large.');
  }
  assert.equal((await request('/phone/v1/threads/x/open', { method: 'POST', token, body: Buffer.alloc(65_536, 32) })).status, 200);
  assert.equal(records.length, 1);
  // The phone's 65 KiB open body is read and then dropped: the engine gets an empty body.
  assert.equal(records[0].body, '');
  assert.equal((await gateway.status()).devices.length, 1);
});

gatewayTest('concurrent pairing cannot consume one code twice or exceed the device limit', async (t) => {
  const { gateway, request, pair } = await fixture(t);
  const code = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  const post = () => request('/phone/v1/pair', { method: 'POST', body: { code, deviceName: 'Phone' } });
  assert.deepEqual((await Promise.all([post(), post()])).map((reply) => reply.status).sort(), [200, 403]);
  for (let i = 0; i < 6; i++) assert.equal((await pair()).status, 200);
  const last = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  const replies = await Promise.all([1, 2, 3].map(() => request('/phone/v1/pair', { method: 'POST', body: { code: last, deviceName: 'Last' } })));
  assert.equal(replies.filter((reply) => reply.status === 200).length, 1);
  assert.equal((await gateway.status()).devices.length, 8);
});

gatewayTest('failed persistence does not pair or revoke a device and leaves pairing retryable', async (t) => {
  const { gateway, request, pair, settingsPath } = await fixture(t);
  const code = new URL((await gateway.createPairing()).uri).searchParams.get('c');
  await mkdir(`${settingsPath}.tmp`);
  const post = () => request('/phone/v1/pair', { method: 'POST', body: { code, deviceName: 'Phone' } });
  assert.equal((await post()).status, 500);
  assert.equal((await gateway.status()).devices.length, 0);
  await rm(`${settingsPath}.tmp`, { recursive: true });
  assert.equal((await post()).status, 200);
  const paired = (await pair()).json;
  await mkdir(`${settingsPath}.tmp`);
  await assert.rejects(gateway.revokeDevice(paired.deviceId));
  assert.equal((await gateway.status()).devices.length, 2);
  assert.equal((await request('/phone/v1/hello', { token: paired.token })).status, 200);
  await rm(`${settingsPath}.tmp`, { recursive: true });
});

gatewayTest('last-seen state saves at most once per ten minutes and flushes on stop', async (t) => {
  const { gateway, request, pair, settingsPath, advance } = await fixture(t);
  const paired = (await pair()).json;
  const storedSeen = async () => JSON.parse(await readFile(settingsPath, 'utf8')).devices[0].lastSeenAtMs;
  assert.equal(await storedSeen(), 0);
  await request('/phone/v1/hello', { token: paired.token });
  assert.equal(await storedSeen(), 1_000_000);
  advance(599_999);
  await request('/phone/v1/hello', { token: paired.token });
  assert.equal(await storedSeen(), 1_000_000);
  assert.equal((await gateway.status()).devices[0].lastSeenAtMs, 1_599_999);
  assert.equal((await gateway.devices())[0].lastSeenAtMs, 1_599_999);
  advance(1);
  await request('/phone/v1/hello', { token: paired.token });
  assert.equal(await storedSeen(), 1_600_000);
  advance(1);
  await request('/phone/v1/hello', { token: paired.token });
  await gateway.stop();
  assert.equal(await storedSeen(), 1_600_001);
  assert.equal((await gateway.status()).running, false);
  await assert.rejects(request('/phone/v1/hello', { token: paired.token }));
});

gatewayTest('settings reject unsupported addresses and ports, and a vanished address keeps the listener off', async (t) => {
  const { gateway, localPort, port } = await fixture(t);
  for (const extra of [{ enabled: 'true' }, { bindAddresses: ['0.0.0.0'] }, { bindAddresses: [] }, { bindAddresses: ['8.8.8.8'] },
    { bindAddresses: '127.0.0.1' }, { bindAddresses: ['127.0.0.1', '127.0.0.1'] }, { bindAddresses: ['127.0.0.1', '192.168.50.4'] },
    { bindAddress: '127.0.0.1' }, { port: 1023 }, { port: 65536 }, { port: localPort }, { port: 1234.5 }, { other: true }]) {
    await assert.rejects(gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, ...extra }), { statusCode: 400 });
  }
  await assert.rejects(gateway.updateSettings({ enabled: false, bindAddresses: ['192.168.50.4'], port }), { statusCode: 400 });
  assert.equal((await gateway.status()).running, true);
  await gateway.updateSettings({ enabled: false, bindAddresses: [], port });
  assert.equal((await gateway.status()).running, false);
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  await writeFile(store.settingsPath, JSON.stringify(settings({ enabled: true, bindAddresses: ['192.168.1.2'], port })));
  const missing = createPhoneGateway({ localPort, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  const status = await missing.start();
  assert.equal(status.running, false);
  assert.equal(status.error, 'The phone address 192.168.1.2 is not on this PC now. ASB listens on it when it appears.');
  await writeFile(store.settingsPath, JSON.stringify(settings({ enabled: true, bindAddresses: ['192.168.1.2', '10.147.17.4'], port })));
  const both = createPhoneGateway({ localPort, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  assert.equal((await both.start()).error, 'The phone addresses 192.168.1.2, 10.147.17.4 are not on this PC now. ASB listens on them when they appear.');
});

gatewayTest('a busy port and missing openssl leave the listener off with a useful error', async (t) => {
  const { gateway, localPort, args, port } = await fixture(t, { enabled: false });
  const occupied = net.createServer();
  const busyPort = await listen(occupied);
  t.after(() => close(occupied));
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: busyPort })).error, `Port ${busyPort} is in use.`);
  assert.equal((await gateway.status()).running, false);
  assert.equal((await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port })).running, true);
  await gateway.stop();
  const store = await storage(t);
  const missing = createPhoneGateway({ ...args, ...store, localPort, openssl: path.join(store.home, 'missing-openssl') });
  t.after(() => missing.stop());
  const failed = await missing.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port });
  assert.equal(failed.running, false);
  assert.equal(failed.error, 'ASB cannot create the phone certificate. Install openssl.');
  assert.equal(failed.fingerprint, '');
  const restarted = createPhoneGateway({ ...args, ...store, openssl: path.join(store.home, 'missing-openssl') });
  assert.equal((await restarted.start()).error, failed.error);
  assert.equal((await restarted.status()).running, false);
});

gatewayTest('the address check binds a selected address that appears later and restarts only when the set changes', async (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const created = t.mock.method(https, 'createServer');
  const { args, port } = await fixture(t, { enabled: false });
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  await writeFile(store.settingsPath, JSON.stringify(settings({ enabled: true, port, bindAddresses: ['127.0.0.1', '127.0.0.3'] })));
  const lan = { address: '127.0.0.1', interface: 'enp0s1', kind: 'lan' };
  const zerotier = { address: '127.0.0.3', interface: 'ztabcdef12', kind: 'zerotier' };
  let listed = [lan];
  const gateway = createPhoneGateway({ ...args, ...store, listAddresses: () => listed });
  t.after(() => gateway.stop());
  let status = await gateway.start();
  assert.deepEqual(status.listening, [{ kind: 'lan', address: '127.0.0.1' }]);
  assert.equal(status.error, 'The phone address 127.0.0.3 is not on this PC now. ASB listens on it when it appears.');
  const before = created.mock.callCount();
  t.mock.timers.tick(90_000);
  assert.deepEqual((await gateway.status()).listening, [{ kind: 'lan', address: '127.0.0.1' }]);
  assert.equal(created.mock.callCount(), before);
  // A saved address that is absent now stays selected when the user applies the settings again.
  status = await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1', '127.0.0.3'], port });
  assert.deepEqual(status.bindAddresses, ['127.0.0.1', '127.0.0.3']);
  listed = [lan, zerotier];
  t.mock.timers.tick(29_999);
  assert.equal((await gateway.status()).listening.length, 1);
  t.mock.timers.tick(1);
  status = await gateway.status();
  assert.deepEqual(status.listening, [{ kind: 'lan', address: '127.0.0.1' }, { kind: 'zerotier', address: '127.0.0.3' }]);
  assert.equal(status.error, '');
  listed = [lan];
  t.mock.timers.tick(30_000);
  status = await gateway.status();
  assert.deepEqual(status.listening, [{ kind: 'lan', address: '127.0.0.1' }]);
  assert.match(status.error, /127\.0\.0\.3 is not on this PC now/);
  await gateway.stop();
  const stopped = created.mock.callCount();
  listed = [lan, zerotier];
  t.mock.timers.tick(60_000);
  assert.equal((await gateway.status()).running, false);
  assert.equal(created.mock.callCount(), stopped);
});

gatewayTest('the address check retries a busy port or a missing openssl only when the addresses change', async (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const created = t.mock.method(https, 'createServer');
  let listed = loopback();
  const { args, localPort } = await fixture(t, { enabled: false, gateway: { listAddresses: () => listed } });
  const occupied = net.createServer();
  const busyPort = await listen(occupied);
  t.after(() => close(occupied));
  const busy = createPhoneGateway({ ...args, ...(await storage(t)) });
  t.after(() => busy.stop());
  await busy.start();
  assert.equal((await busy.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: busyPort })).error, `Port ${busyPort} is in use.`);
  const count = created.mock.callCount();
  t.mock.timers.tick(120_000);
  assert.equal((await busy.status()).error, `Port ${busyPort} is in use.`);
  assert.equal(created.mock.callCount(), count);
  listed = [];
  t.mock.timers.tick(30_000);
  await busy.status();
  assert.equal(created.mock.callCount(), count);
  listed = loopback();
  t.mock.timers.tick(30_000);
  assert.equal((await busy.status()).error, `Port ${busyPort} is in use.`);
  assert.equal(created.mock.callCount(), count + 1);
  await busy.stop();
  const store = await storage(t);
  const log = path.join(store.home, 'openssl.log');
  const openssl = path.join(store.home, 'openssl');
  await writeFile(openssl, `#!/bin/sh\necho run >> '${log}'\nexit 1\n`);
  await chmod(openssl, 0o755);
  const missing = createPhoneGateway({ ...args, ...store, localPort, openssl });
  t.after(() => missing.stop());
  await missing.start();
  assert.equal((await missing.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: await freePort() })).error,
    'ASB cannot create the phone certificate. Install openssl.');
  const runs = async () => (await readFile(log, 'utf8')).split('\n').filter(Boolean).length;
  t.mock.timers.tick(120_000);
  await missing.status();
  assert.equal(await runs(), 1);
  listed = [...loopback(), { address: '127.0.0.3', interface: 'ztabcdef12', kind: 'zerotier' }];
  await missing.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1', '127.0.0.3'], port: await freePort() });
  assert.equal(await runs(), 2);
  listed = loopback();
  t.mock.timers.tick(30_000);
  await missing.status();
  assert.equal(await runs(), 3);
});

gatewayTest('existing certificates are reused and a missing key replaces both TLS files', async (t) => {
  const { gateway, tlsDir, args } = await fixture(t);
  const old = (await gateway.status()).fingerprint;
  await gateway.stop();
  const restored = createPhoneGateway({ ...args, openssl: '/does-not-exist' });
  t.after(() => restored.stop());
  assert.equal((await restored.start()).fingerprint, old);
  assert.equal((await restored.status()).running, true);
  await restored.stop();
  await rm(path.join(tlsDir, 'key.pem'));
  assert.equal((await gateway.start()).running, true);
  assert.notEqual((await gateway.status()).fingerprint, old);
});

gatewayTest('a failed loopback request gives 502 and stopping closes TLS handshakes', async (t) => {
  const { gateway, local, request, pair, port } = await fixture(t);
  const token = (await pair()).json.token;
  await close(local);
  const response = await request('/phone/v1/dashboard', { token });
  assert.equal(response.status, 502);
  assert.equal(response.json.error, 'ASB is not answering.');
  const socket = net.connect({ host: '127.0.0.1', port });
  socket.on('error', () => {});
  await new Promise((resolve) => socket.once('connect', resolve));
  const closed = new Promise((resolve) => socket.once('close', resolve));
  await gateway.stop();
  await closed;
  assert.equal((await gateway.status()).running, false);
});

gatewayTest('stopping closes a pending proxy request and its loopback connection', async (t) => {
  const started = Promise.withResolvers();
  const disconnected = Promise.withResolvers();
  const { gateway, request, pair } = await fixture(t, { reply: (request, response) => {
    response.on('close', disconnected.resolve);
    started.resolve();
  } });
  const token = (await pair()).json.token;
  const pending = assert.rejects(request('/phone/v1/dashboard', { token }));
  await started.promise;
  await gateway.stop();
  await pending;
  await disconnected.promise;
});

gatewayTest('the machine identity is the first 16 fingerprint characters, also while phone access is off', async (t) => {
  const store = await storage(t);
  const gateway = createPhoneGateway({ localPort: 4629, asbVersion: '1.8.1', ...store, listAddresses: loopback });
  t.after(() => gateway.stop());
  await gateway.start();
  assert.equal((await gateway.status()).enabled, false);
  const id = await gateway.identity();
  assert.match(id, /^[0-9a-f]{16}$/);
  assert.equal(id, (await gateway.status()).fingerprint.slice(0, 16));
  assert.equal(await gateway.identity(), id);
  const failing = await storage(t);
  const openssl = path.join(failing.home, 'openssl');
  await writeFile(openssl, '#!/bin/sh\nexit 1\n');
  await chmod(openssl, 0o755);
  const missing = createPhoneGateway({ localPort: 4629, asbVersion: '1.8.1', ...failing, openssl, listAddresses: loopback });
  t.after(() => missing.stop());
  await missing.start();
  assert.equal(await missing.identity(), '');
});

async function clientIdentity(dir, name) {
  const key = path.join(dir, `${name}-key.pem`);
  const cert = path.join(dir, `${name}-cert.pem`);
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes', '-keyout', key,
    '-out', cert, '-days', '2', '-subj', `/CN=${name}`], { stdio: 'ignore' });
  const tls = { key: await readFile(key), cert: await readFile(cert) };
  return { tls, fingerprint: sha256(new X509Certificate(tls.cert).raw) };
}

// The gateway with the real machine group behind its peer routes, on a 127.0.0.x address.
async function peerFixture(t, options = {}) {
  let fx;
  const store = await storage(t);
  const exportBoard = { threads: [{ id: 'codex:1', externalId: '1', provider: 'codex', title: 'Shared row', state: 'idle', remote: false }], messages: [] };
  const logs = [];
  const group = createMachineGroup({ file: path.join(store.home, 'group.json'), gateway: () => fx.gateway, addressOk: () => true,
    hostName: 'debian', log: (line) => logs.push(line),
    server: () => ({ dashboardForRequest: async () => group.merge(structuredClone(exportBoard)), ...options.server }) });
  const address = options.address || '127.0.0.2';
  fx = await fixture(t, { enabled: false, gateway: { peer: { ...group.peer, ...options.relay }, onPhonePaired: group.onPhonePaired, onPhoneRevoked: group.onPhoneRevoked,
    listAddresses: () => [{ address, interface: 'lo', kind: 'lan' }] } });
  await fx.gateway.updateSettings({ enabled: true, bindAddresses: [address], port: fx.port });
  await group.start();
  t.after(() => group.stop());
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-peer-certs-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const [joiner, stranger] = await Promise.all([clientIdentity(dir, 'joiner'), clientIdentity(dir, 'stranger')]);
  const peer = (route, { as, ...rest } = {}) => fx.request(route, { host: address, ...(as ? { tls: as.tls } : {}), ...rest });
  const joinBody = (code, name = 'laptop') => ({ code, name, addresses: [{ kind: 'lan', address: '127.0.0.9' }], port: 4999 });
  const code = async () => new URL((await group.invite()).link.replace('asb://', 'https://')).searchParams.get('c');
  const pair = async (deviceName) => {
    const value = new URL((await fx.gateway.createPairing()).uri).searchParams.get('c');
    return fx.request('/phone/v1/pair', { host: address, method: 'POST', body: { code: value, deviceName } });
  };
  return { ...fx, group, logs, joiner, stranger, peer, joinBody, code, pair };
}

gatewayTest('the machine group gives hello its active members, with this engine at its live addresses', async (t) => {
  const { group, peer, joiner, joinBody, code, pair, port, request } = await peerFixture(t);
  const phone = (await pair('Pixel')).json;
  const alone = await request('/phone/v1/hello', { host: '127.0.0.2', token: phone.token });
  assert.deepEqual(alone.json.engines, []);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const status = await group.status();
  const hello = await request('/phone/v1/hello', { host: '127.0.0.2', token: phone.token });
  assert.equal(hello.json.machineId, status.self.machineId);
  assert.deepEqual(hello.json.engines, [
    { machineId: status.self.machineId, name: 'debian', port, fingerprint: hello.fingerprint, addresses: [{ kind: 'lan', address: '127.0.0.2' }] },
    { machineId: joiner.fingerprint.slice(0, 16), name: 'laptop', port: 4999, fingerprint: joiner.fingerprint, addresses: [{ kind: 'lan', address: '127.0.0.9' }] }]);
});

gatewayTest('peer routes need a member certificate; join takes any certificate with a valid code', async (t) => {
  const { group, peer, joiner, stranger, joinBody, code, gateway, logs } = await peerFixture(t);
  assert.equal((await peer('/peer/v1/hello')).status, 401);
  assert.equal((await peer('/peer/v1/hello', { as: joiner })).status, 401);
  assert.equal((await peer('/peer/v1/hello', { method: 'POST', as: joiner })).status, 405);
  const first = await code();
  const join = (body, as = joiner) => peer('/peer/v1/join', { method: 'POST', as, body });
  assert.deepEqual([(await peer('/peer/v1/join', { method: 'POST', body: joinBody(first) })).status], [401]);
  assert.equal((await join({ ...joinBody(first), extra: 1 })).status, 400);
  const wrong = await join(joinBody('x'.repeat(27)));
  assert.deepEqual([wrong.status, wrong.json.error], [401, 'This join code is not valid. Make a new invite.']);
  const taken = await join(joinBody(first, 'DEBIAN'));
  assert.deepEqual([taken.status, taken.json], [409, { error: 'Another machine in the group has this name.', suggestion: 'DEBIAN-2' }]);
  const invalid = await join(joinBody(first, 'my laptop'));
  assert.deepEqual([invalid.status, invalid.json.suggestion], [409, 'mylaptop']);
  const joined = await join(joinBody(first));
  assert.equal(joined.status, 200);
  const status = await group.status();
  assert.deepEqual(Object.keys(joined.json), ['groupId', 'group']);
  assert.equal(joined.json.groupId, status.groupId);
  assert.equal('self' in joined.json.group, false);
  assert.deepEqual(joined.json.group.members.map((item) => [item.name, item.machineId]),
    [['debian', status.self.machineId], ['laptop', joiner.fingerprint.slice(0, 16)]]);
  // One use.
  assert.equal((await join(joinBody(first, 'again'), stranger)).status, 401);
  // A member gets the member routes.
  const hello = await peer('/peer/v1/hello', { as: joiner });
  assert.deepEqual([hello.status, hello.json.machineId, hello.json.name, hello.json.groupId, hello.json.api, hello.json.asbVersion],
    [200, status.self.machineId, 'debian', status.groupId, 1, '']);
  assert.deepEqual((await peer('/peer/v1/group', { as: joiner })).json, joined.json.group);
  assert.equal((await peer('/peer/v1/group', { as: stranger })).status, 401);
  // A member that joins again (its first reply was lost) gets the group with its saved name, and the invite is used.
  const repeated = await code();
  const again = await join(joinBody(repeated, 'other'));
  assert.deepEqual([again.status, Object.keys(again.json), again.json.groupId], [200, ['groupId', 'group'], status.groupId]);
  assert.deepEqual(again.json.group.members.map((item) => item.name), ['debian', 'laptop']);
  assert.equal((await join(joinBody(repeated, 'other'))).status, 401);
  // Leave adds a tombstone; the machine cannot come back with the same certificate.
  assert.equal((await peer('/peer/v1/leave', { method: 'POST', as: joiner, body: { x: 1 } })).status, 400);
  assert.deepEqual((await peer('/peer/v1/leave', { method: 'POST', as: joiner, body: {} })).json, { left: true });
  assert.equal((await peer('/peer/v1/hello', { as: joiner })).status, 410);
  const removed = await join(joinBody(await code(), 'laptop'));
  assert.deepEqual([removed.status, removed.json.error], [409, 'This machine was removed. Reset its identity and join again.']);
  assert.deepEqual((await group.status()).members.map((item) => item.name), ['debian']);
  // Eight wrong codes void the invite.
  const last = await code();
  for (let index = 0; index < 8; index += 1) assert.equal((await join(joinBody('y'.repeat(27)), stranger)).status, 401);
  assert.equal((await join(joinBody(last, 'stranger'), stranger)).status, 401);
  assert.equal((await gateway.credentials()).fingerprint, (await gateway.status()).fingerprint);
  assert.deepEqual(logs, []);
});

gatewayTest('the hello query goes to peer.seen with the caller fingerprint, and hello answers as without it', async (t) => {
  const calls = [];
  const seen = async (fingerprint, params) => { calls.push([fingerprint, Object.fromEntries(params)]); if (params.get('p') === 'throw') throw new Error('bad'); };
  let caller = '';
  for (const relay of [{ seen }, { seen: undefined }]) {
    const { peer, joiner, joinBody, code } = await peerFixture(t, { relay });
    caller ||= joiner.fingerprint;
    assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
    const plain = await peer('/peer/v1/hello', { as: joiner });
    assert.equal(plain.status, 200);
    for (const query of ['?a=lan%3A127.0.0.9&p=4998', '?a=%E0%A4%A&p=1', '?p=throw', '?a=x&a=y']) {
      const reply = await peer(`/peer/v1/hello${query}`, { as: joiner });
      assert.deepEqual([reply.status, reply.json], [200, plain.json], query);
    }
  }
  assert.deepEqual(calls.map(([fingerprint]) => fingerprint), Array(5).fill(caller));
  assert.deepEqual(calls.map(([, params]) => params), [{}, { a: 'lan:127.0.0.9', p: '4998' }, { a: '\uFFFD%A', p: '1' }, { p: 'throw' }, { a: 'y' }]);
});

gatewayTest('the member chat route takes threadId and checked chat query keys', async (t) => {
  const calls = [];
  const relay = { chat: async (...args) => { const [threadId] = args; calls.push(args); return { status: 200, body: {
    api: 1, threadId, more: false, turns: [{ role: 'tool', name: 'Bash', label: 'Made-up', state: 'done', atMs: 1 }] } }; } };
  const { peer, joiner, joinBody, code } = await peerFixture(t, { relay });
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const ok = await peer('/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x', { as: joiner });
  assert.deepEqual([ok.status, ok.json.turns[0].name], [200, 'Bash']);
  assert.deepEqual(calls.at(-1), ['claude-desktop-code:local_x', false, undefined, undefined, false]);
  assert.equal((await peer('/peer/v1/chat?threadId=claude-desktop-code%3Alocal_x&tools=1', { as: joiner })).status, 200);
  assert.deepEqual(calls.at(-1), ['claude-desktop-code:local_x', true, undefined, undefined, false]);
  assert.equal((await peer('/peer/v1/chat?threadId=x&tools=1&limit=5&before=abc%2B', { as: joiner })).status, 200);
  assert.deepEqual(calls.at(-1), ['x', true, 'abc+', 5, false]);
  const count = calls.length;
  for (const query of ['?board=1&threadId=x&board=1', '?threadId=x&board=0', '?tools=1', '?threadId=x&tools=0', '?threadId=x&tools=', '?threadId=x&tools=1&tools=1',
    '?threadId=x&tools=true', '?threadId=x&extra=1', '?threadId=x&before=%0A', '?threadId=x&threadId=y']) {
    assert.deepEqual([(await peer(`/peer/v1/chat${query}`, { as: joiner })).status, (await peer(`/peer/v1/chat${query}`, { as: joiner })).json],
      [400, { error: 'Invalid query.' }], query);
  }
  assert.equal(calls.length, count, 'no bad query reaches peer.chat');
});

gatewayTest('a removed certificate gets 410 on the member routes, and 410 does not count toward the throttle', async (t) => {
  const { group, peer, joiner, stranger, joinBody, code } = await peerFixture(t);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  await group.remove((await group.status()).members.find((item) => item.name === 'laptop').machineId);
  for (const [route, method] of [['/peer/v1/hello', 'GET'], ['/peer/v1/group', 'GET'], ['/peer/v1/sessions', 'GET'], ['/peer/v1/leave', 'POST']]) {
    const reply = await peer(route, { method, as: joiner, ...(method === 'POST' ? { body: {} } : {}) });
    assert.deepEqual([reply.status, reply.json], [410, { error: 'This machine was removed from the group.' }], route);
  }
  for (let index = 0; index < 25; index += 1) assert.equal((await peer('/peer/v1/sessions', { as: joiner })).status, 410);
  assert.equal((await peer('/peer/v1/hello', { as: stranger })).status, 401);
  const again = await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code(), 'laptop') });
  assert.deepEqual([again.status, again.json.error], [409, 'This machine was removed. Reset its identity and join again.']);
});

gatewayTest('the relay member routes need a member certificate, check methods, and take up to 2 MiB for deliver', async (t) => {
  const calls = [];
  const relay = { peers: async () => ({ status: 200, body: { peers: [] } }),
    deliver: async (value, fingerprint) => { calls.push([value, fingerprint]); return { status: 403, body: { error: 'The sender machine does not match.' } }; } };
  const { peer, joiner, stranger, joinBody, code } = await peerFixture(t, { address: '127.0.0.4', relay });
  assert.equal((await peer('/peer/v1/peers', { as: stranger })).status, 401);
  assert.equal((await peer('/peer/v1/deliver', { method: 'POST', as: stranger, body: {} })).status, 401);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const listed = await peer('/peer/v1/peers', { as: joiner });
  assert.deepEqual([listed.status, listed.json, listed.headers['cache-control']], [200, { peers: [] }, 'no-store']);
  assert.equal((await peer('/peer/v1/peers', { method: 'POST', as: joiner, body: {} })).status, 405);
  assert.equal((await peer('/peer/v1/deliver', { as: joiner })).status, 405);
  // A body above 64 KiB passes on deliver; the relay gets the caller's certificate fingerprint.
  const large = { text: 'x'.repeat(1_500_000) };
  const reply = await peer('/peer/v1/deliver', { method: 'POST', as: joiner, body: large });
  assert.deepEqual([reply.status, reply.json], [403, { error: 'The sender machine does not match.' }]);
  assert.deepEqual(calls, [[large, joiner.fingerprint]]);
  assert.equal((await peer('/peer/v1/deliver', { method: 'POST', as: joiner, body: { text: 'x'.repeat(2 * 1024 * 1024) } })).status, 413);
  assert.equal(calls.length, 1);
});

gatewayTest('the answer member route requires a current member certificate, not a phone token', async (t) => {
  const calls = [];
  const { group, peer, joiner, stranger, joinBody, code, pair } = await peerFixture(t, { server: {
    answerLocalThread: async (threadId, answer) => { calls.push([threadId, answer]); return { status: 200, body: { answered: true } }; },
  } });
  const phone = (await pair('Phone')).json;
  const route = '/peer/v1/answer';
  const body = { threadId: 'codex:1', answer: { requestId: 'a'.repeat(32), answers: [{ selected: ['A'] }] } };
  const post = (as, value = body, requestPath = route) => peer(requestPath, { as, method: 'POST', token: phone.token, body: value });
  assert.equal((await post()).status, 401);
  assert.equal((await post(stranger)).status, 401);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  assert.equal((await peer(route, { as: joiner })).status, 405);
  assert.equal((await post(joiner, { ...body, extra: true })).status, 400);
  assert.equal((await post(joiner, { ...body, answer: { ...body.answer, requestId: 'bad' } })).status, 400);
  assert.equal((await post(joiner, body, '/api/threads/codex%3A1/answer')).status, 404);
  const result = await post(joiner);
  assert.deepEqual([result.status, result.json, result.headers['cache-control']], [200, { answered: true }, 'no-store']);
  await group.remove(joiner.fingerprint.slice(0, 16));
  assert.equal((await post(joiner)).status, 410);
  assert.deepEqual(calls, [[body.threadId, body.answer]]);
});

gatewayTest('the exact member routes exist only with their function, use the member checks, and take up to 2 MiB for deliver', async (t) => {
  const calls = [];
  const relay = { resolveExact: async (value, fingerprint) => { calls.push(['resolve', value, fingerprint]); return { status: 200, body: { api: 2, outcome: 'ready' } }; },
    deliverExact: async (value, fingerprint) => { calls.push(['deliver', value, fingerprint]); return { status: 400, body: { error: 'Invalid relay request.' } }; } };
  const { group, peer, joiner, stranger, joinBody, code } = await peerFixture(t, { address: '127.0.0.5', relay });
  for (const route of ['/peer/v2/resolve-session', '/peer/v2/deliver']) assert.equal((await peer(route, { method: 'POST', as: stranger, body: {} })).status, 401);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const resolved = await peer('/peer/v2/resolve-session', { method: 'POST', as: joiner, body: { api: 2 } });
  assert.deepEqual([resolved.status, resolved.json, resolved.headers['cache-control']], [200, { api: 2, outcome: 'ready' }, 'no-store']);
  for (const route of ['/peer/v2/resolve-session', '/peer/v2/deliver']) assert.equal((await peer(route, { as: joiner })).status, 405);
  assert.equal((await peer('/peer/v2/resolve-session', { method: 'POST', as: joiner, body: { text: 'x'.repeat(70 * 1024) } })).status, 413);
  const large = { text: 'x'.repeat(1_500_000) };
  assert.deepEqual((await peer('/peer/v2/deliver', { method: 'POST', as: joiner, body: large })).json, { error: 'Invalid relay request.' });
  assert.equal((await peer('/peer/v2/deliver', { method: 'POST', as: joiner, body: { text: 'x'.repeat(2 * 1024 * 1024) } })).status, 413);
  assert.deepEqual(calls, [['resolve', { api: 2 }, joiner.fingerprint], ['deliver', large, joiner.fingerprint]]);
  // Every other /peer/v2 path is not a route.
  for (const route of ['/peer/v2/capabilities', '/peer/v2/peers', '/peer/v2/hello', '/peer/v2/deliver/x', '/peer/v2/']) {
    assert.equal((await peer(route, { method: 'POST', as: joiner, body: {} })).status, 404, route);
  }
  await group.remove((await group.status()).members.find((item) => item.name === 'laptop').machineId);
  for (const route of ['/peer/v2/resolve-session', '/peer/v2/deliver']) {
    assert.equal((await peer(route, { method: 'POST', as: joiner, body: {} })).status, 410, route);
  }
  assert.equal(calls.length, 2);
});

gatewayTest('an engine without the exact functions has no v2 routes: 404', async (t) => {
  const { peer, joiner, joinBody, code } = await peerFixture(t, { address: '127.0.0.6', relay: { resolveExact: async () => ({ status: 200, body: {} }) } });
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  assert.equal((await peer('/peer/v2/deliver', { method: 'POST', as: joiner, body: {} })).status, 404);
  assert.equal((await peer('/peer/v2/resolve-session', { method: 'POST', as: joiner, body: {} })).status, 200);
  const old = await peerFixture(t, { address: '127.0.0.7' });
  assert.equal((await old.peer('/peer/v1/join', { method: 'POST', as: old.joiner, body: old.joinBody(await old.code()) })).status, 200);
  for (const route of ['/peer/v2/resolve-session', '/peer/v2/deliver']) assert.equal((await old.peer(route, { method: 'POST', as: old.joiner, body: {} })).status, 404);
});

gatewayTest('the activity member route needs a member certificate and a valid period, and its reply has no text', async (t) => {
  const periods = [];
  const reply = { messages: [{ id: 'm-1', from: 'a', to: 'b', atMs: 1, status: 'accepted', reason: '', direction: 'out' }], usage: [],
    scan: { complete: true, files: 0, scannedFiles: 0 } };
  const { peer, joiner, stranger, joinBody, code } = await peerFixture(t, { address: '127.0.0.8',
    server: { activityMember: async (period) => { periods.push(period); return reply; } } });
  assert.equal((await peer('/peer/v1/activity?period=7d', { as: stranger })).status, 401);
  assert.equal((await peer('/peer/v1/activity?period=7d')).status, 401);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const plain = await peer('/peer/v1/activity?period=90d', { as: joiner });
  assert.deepEqual([plain.status, plain.json, plain.headers['cache-control']], [200, reply, 'no-store']);
  assert.equal(plain.text.includes('"text"'), false);
  const zipped = await peer('/peer/v1/activity?period=24h', { as: joiner, headers: { 'accept-encoding': 'gzip' } });
  assert.deepEqual([zipped.headers['content-encoding'], JSON.parse(gunzipSync(zipped.raw))], ['gzip', reply]);
  assert.equal((await peer('/peer/v1/activity?period=all', { as: joiner })).status, 200);
  const apiOnly = await peer('/peer/v1/activity?period=91d', { as: joiner });
  assert.deepEqual([apiOnly.status, apiOnly.json], [400, { error: 'Invalid period.' }]);
  assert.deepEqual((await peer('/peer/v1/activity?period=1y', { as: joiner })).json, { error: 'Invalid period.' });
  assert.equal((await peer('/peer/v1/activity?period=7d', { method: 'POST', as: joiner, body: {} })).status, 405);
  assert.equal((await peer('/peer/v1/activity/thread?a=x&b=y', { as: joiner })).status, 404);
  assert.deepEqual(periods, ['90d', '24h', 'all']);
  // An engine without the activity service answers 404.
  const old = await peerFixture(t, { address: '127.0.0.9' });
  assert.equal((await old.peer('/peer/v1/join', { method: 'POST', as: old.joiner, body: old.joinBody(await old.code()) })).status, 200);
  assert.equal((await old.peer('/peer/v1/activity?period=7d', { as: old.joiner })).status, 404);
});

gatewayTest('a non-member certificate counts toward the throttle on peer routes', async (t) => {
  const { peer, stranger, advance } = await peerFixture(t);
  for (let index = 0; index < 20; index += 1) assert.equal((await peer('/peer/v1/sessions', { as: stranger })).status, 401);
  assert.equal((await peer('/peer/v1/sessions', { as: stranger })).status, 429);
  advance(60_000);
  assert.equal((await peer('/peer/v1/sessions', { as: stranger })).status, 401);
});

gatewayTest('the sessions route gives 304 for the same tag and gzip when the member accepts it', async (t) => {
  const { peer, joiner, joinBody, code } = await peerFixture(t, { address: '127.0.0.3' });
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const plain = await peer('/peer/v1/sessions', { as: joiner });
  assert.deepEqual([plain.status, plain.headers.vary, plain.headers['content-encoding'], plain.headers['cache-control']],
    [200, 'Accept-Encoding', undefined, 'no-store']);
  assert.deepEqual([plain.json.api, plain.json.name, plain.json.rows.map((row) => row.title)], [1, 'debian', ['Shared row']]);
  assert.match(plain.headers.etag, /^"[a-f0-9]{64}"$/);
  const zipped = await peer('/peer/v1/sessions', { as: joiner, headers: { 'accept-encoding': 'gzip' } });
  assert.equal(zipped.headers['content-encoding'], 'gzip');
  assert.deepEqual(JSON.parse(gunzipSync(zipped.raw)).rows, plain.json.rows);
  const cached = await peer('/peer/v1/sessions', { as: joiner, headers: { 'if-none-match': plain.headers.etag } });
  assert.deepEqual([cached.status, cached.text, cached.headers.etag], [304, '', plain.headers.etag]);
});

gatewayTest('the gateway keeps the connection of the peer client between GET requests and keeps idle ones longer than the client does', async (t) => {
  // Every https listener that the gateway makes while the fixture starts.
  const servers = [];
  const create = https.createServer;
  https.createServer = (...args) => { const server = create.apply(https, args); servers.push(server); return server; };
  let fx;
  try { fx = await peerFixture(t, { address: '127.0.0.5' }); } finally { https.createServer = create; }
  const { peer, joiner, joinBody, code, gateway, port } = fx;
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  let connections = 0;
  for (const server of servers) server.on('secureConnection', () => { connections += 1; });
  const { fingerprint } = await gateway.credentials();
  const member = { machineId: fingerprint.slice(0, 16), certFingerprint: fingerprint, port, addresses: [{ kind: 'lan', address: '127.0.0.5' }] };
  t.after(() => closePeerAgents(fingerprint));
  const statuses = [];
  for (const route of ['/peer/v1/hello', '/peer/v1/group', '/peer/v1/sessions', '/peer/v1/sessions', '/peer/v1/hello']) {
    statuses.push((await peerRequest({ member, path: route, tls: joiner.tls })).status);
  }
  assert.deepEqual([statuses, connections], [[200, 200, 200, 200, 200], 1]);
  assert.ok(servers.length > 0 && servers.every((server) => server.keepAliveTimeout > PEER_IDLE_SOCKET_MS), String(servers.map((server) => server.keepAliveTimeout)));
});

gatewayTest('a group phone token works on the phone routes, and pairing and revoking follow the group', async (t) => {
  const { group, request, pair, gateway, records } = await peerFixture(t);
  const peerless = await fixture(t);
  assert.equal((await peerless.request('/peer/v1/hello')).status, 404);
  const before = (await pair('Before')).json;
  await group.invite();
  assert.deepEqual((await group.status()).phones.map((item) => item.name), ['Before']);
  const token = randomBytes(32).toString('base64url');
  await group.onPhonePaired({ id: 'abcdefabcdef', name: 'Shared', tokenSha256: sha256(token), createdAtMs: 1 });
  const hello = await request('/phone/v1/hello', { host: '127.0.0.2', token });
  assert.deepEqual([hello.status, hello.json.deviceId], [200, 'abcdefabcdef']);
  assert.equal((await request('/phone/v1/dashboard', { host: '127.0.0.2', token })).status, 200);
  assert.equal(records.at(-1).url, '/api/dashboard');
  assert.deepEqual((await gateway.status()).devices.map((item) => item.name), ['Before']);
  // A phone paired while in the group joins the group list; a revoked phone gets a tombstone.
  const after = (await pair('After')).json;
  assert.equal((await request('/phone/v1/hello', { host: '127.0.0.2', token: after.token })).status, 200);
  assert.deepEqual((await group.status()).phones.map((item) => item.name), ['Before', 'Shared', 'After']);
  assert.deepEqual((await gateway.devices()).map((item) => Object.keys(item).sort()), Array(2).fill(['createdAtMs', 'id', 'lastSeenAtMs', 'name', 'tokenSha256']));
  await gateway.revokeDevice(before.deviceId);
  assert.deepEqual((await group.status()).phones.map((item) => item.name), ['Shared', 'After']);
  assert.equal((await request('/phone/v1/hello', { host: '127.0.0.2', token: before.token })).status, 401);
});

gatewayTest('the group member copy carries the phone entry and the phones switch only, never the message file', async (t) => {
  const { group, request, pair, gateway, settingsPath, port } = await peerFixture(t);
  const paired = (await pair('Pixel')).json;
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.2'], port, sendText: true, message: true });
  // The message file is on this PC next to phone.json, and the member copy has only the device entry (deviceId, name, tokenHash and times).
  assert.equal((await stat(path.join(path.dirname(settingsPath), 'phone-message.json'))).mode & 0o777, 0o600);
  await group.invite();
  const phones = (await group.status()).phones;
  assert.deepEqual(phones.map((item) => [item.deviceId, item.name]), [[paired.deviceId, 'Pixel']]);
  assert.equal(Object.keys(phones[0]).sort().join(','), 'deviceId,name');
  assert.equal(JSON.stringify(await group.peer.group()).includes('phone-message'), false);
  // The member routes carry no message file or switch: a phone token is not a member certificate (401), and neither reply names it.
  assert.equal((await request('/peer/v1/group', { host: '127.0.0.2', token: paired.token })).status, 401);
  assert.equal((await request('/peer/v1/hello', { host: '127.0.0.2', token: paired.token })).text.includes('phone-message'), false);
});

gatewayTest('the member route /peer/v1/bridge gives the reply of peer.bridge to members only, and is 404 without it', async (t) => {
  let calls = 0;
  const relay = { bridge: async () => { calls += 1; return { status: 200, body: { api: 1, apps: [] } }; } };
  const { group, peer, joiner, stranger, joinBody, code } = await peerFixture(t, { address: '127.0.0.11', relay });
  assert.equal((await peer('/peer/v1/bridge', { as: stranger })).status, 401);
  assert.equal((await peer('/peer/v1/join', { method: 'POST', as: joiner, body: joinBody(await code()) })).status, 200);
  const reply = await peer('/peer/v1/bridge', { as: joiner });
  assert.deepEqual([reply.status, reply.json, reply.headers['cache-control']], [200, { api: 1, apps: [] }, 'no-store']);
  const post = await peer('/peer/v1/bridge', { method: 'POST', as: joiner, body: {} });
  assert.deepEqual([post.status, post.headers.allow], [405, 'GET']);
  assert.equal(calls, 1);
  await group.remove((await group.status()).members.find((item) => item.name === 'laptop').machineId);
  assert.equal((await peer('/peer/v1/bridge', { as: joiner })).status, 410);
  assert.equal(calls, 1);
  const old = await peerFixture(t, { address: '127.0.0.12' });
  assert.equal((await old.peer('/peer/v1/join', { method: 'POST', as: old.joiner, body: old.joinBody(await old.code()) })).status, 200);
  const missing = await old.peer('/peer/v1/bridge', { as: old.joiner });
  assert.deepEqual([missing.status, missing.json], [404, { error: 'Route is not available.' }]);
});

gatewayTest('the session chat route is off with message text, proxies a checked limit, and is absent for members', async (t) => {
  const body = JSON.stringify({ api: 1, threadId: 'source:id', turns: [{ role: 'user', text: 'Synthetic chat.', atMs: 1, cut: false }], more: false });
  const { gateway, request, pair, records, port } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(body);
  } });
  const token = (await pair()).json.token;
  const chat = '/phone/v1/threads/source%3Aid/chat';
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port };
  // Off (the default): 404 at the match, before and after the token check, and nothing reaches the PC.
  assert.deepEqual([(await request(chat)).status, (await request(chat)).json], [404, { error: 'Route is not available.' }]);
  assert.deepEqual([(await request(chat, { token })).status, (await request(chat, { token })).json], [404, { error: 'Route is not available.' }]);
  assert.deepEqual(records, []);
  await gateway.updateSettings({ ...base, sendText: true });
  const reply = await request(`${chat}?limit=7`, { token });
  assert.deepEqual([reply.status, reply.json], [200, JSON.parse(body)]);
  assert.deepEqual(records.map((record) => [record.method, record.url]), [['GET', '/api/threads/source%3Aid/chat?limit=7']]);
  records.length = 0;
  assert.equal((await request(chat, { token })).text, body);
  assert.deepEqual(records.map((record) => record.url), ['/api/threads/source%3Aid/chat']);
  records.length = 0;
  for (const query of ['?limit=0', '?limit=31', '?limit=8&limit=9', '?limit=', '?extra=1', '?limit=7&extra=1',
    '?tools=0', '?tools=2', '?tools=', '?tools=1&tools=1', '?tools=1&extra=1', '?tools=true', '?before=', '?before=%0A', '?before=abc%0A',
    '?before=x&before=y', `?before=${'x'.repeat(129)}`]) {
    assert.deepEqual([(await request(`${chat}${query}`, { token })).status, (await request(`${chat}${query}`, { token })).json],
      [400, { error: 'Invalid query.' }], query);
  }
  // Contract T: `tools=1` once, alone or with a limit, and the rebuilt query is forwarded.
  records.length = 0;
  assert.equal((await request(`${chat}?tools=1`, { token })).status, 200);
  assert.deepEqual(records.map((record) => record.url), ['/api/threads/source%3Aid/chat?tools=1']);
  records.length = 0;
  assert.equal((await request(`${chat}?limit=5&tools=1`, { token })).status, 200);
  assert.deepEqual(records.map((record) => record.url), ['/api/threads/source%3Aid/chat?limit=5&tools=1']);
  records.length = 0;
  assert.equal((await request(chat)).status, 401);
  assert.equal((await request(chat, { method: 'POST', token, body: {} })).status, 405);
  assert.deepEqual(records, []);
  // No member route and no other chat path.
  for (const route of ['/peer/v1/threads/x/chat', '/peer/v1/chat', '/peer/v1/threads/x/chat', '/phone/v1/chat', '/phone/v1/threads/x/chat/y',
    '/phone/v1/threads//chat', `/phone/v1/threads/${'x'.repeat(513)}/chat`, '/api/threads/x/chat']) {
    assert.equal((await request(route, { token })).status, 404, route);
  }
  // The switch can go off after the token check is passed: the route answers 404 again.
  await gateway.updateSettings({ ...base, sendText: false });
  assert.deepEqual([(await request(chat, { token })).status, (await request(chat, { token })).json], [404, { error: 'Route is not available.' }]);
  assert.deepEqual(records, []);
});

gatewayTest('the session chat route refuses a reply above 2 MiB', async (t) => {
  let big = false;
  const { gateway, request, pair, records, port } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(big ? JSON.stringify({ api: 1, turns: [{ role: 'user', text: 'x'.repeat(2 * 1024 * 1024), atMs: 1, cut: false }] })
      : '{"api":1,"turns":[],"more":false}');
  } });
  const token = (await pair()).json.token;
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true });
  const chat = '/phone/v1/threads/source%3Aid/chat';
  assert.equal((await request(chat, { token })).status, 200);
  assert.deepEqual(records.map((record) => record.url), ['/api/threads/source%3Aid/chat']);
  records.length = 0;
  big = true;
  const refused = await request(chat, { token });
  assert.deepEqual([refused.status, refused.json, refused.headers.etag], [502, { error: 'The ASB reply is too large.' }, undefined]);
});

// The 1.19.0 validSettings rules, copied from `git show v1.19.0:src/phone-gateway.mjs` as the downgrade fixture: an older ASB
// accepts the phone.json that this build writes with the message switch on, so the pairing stays.
const OLD_SWITCHES = ['sendText', 'answer', 'approve'];
const oldControls = /[\x00-\x1f\x7f-\x9f]/;
const oldFields = (value, names) => value !== null && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).sort().join(',') === [...names].sort().join(',');
const oldValidAddresses = (value) => Array.isArray(value) && value.length <= 8
  && value.every((address) => typeof address === 'string') && new Set(value).size === value.length;
function validSettings119(value) {
  return (value?.schema === 1 ? oldFields(value, ['schema', 'enabled', 'bindAddress', 'port', 'devices']) && typeof value.bindAddress === 'string'
    : oldFields(value, ['schema', 'enabled', 'bindAddresses', 'port', 'devices', ...OLD_SWITCHES.filter((name) => Object.hasOwn(Object(value), name))])
      && OLD_SWITCHES.every((name) => value[name] === undefined || typeof value[name] === 'boolean')
      && value.schema === 2 && oldValidAddresses(value.bindAddresses))
    && typeof value.enabled === 'boolean' && Number.isInteger(value.port) && value.port >= 1024 && value.port <= 65535
    && Array.isArray(value.devices) && value.devices.length <= 8 && value.devices.every((device) =>
      oldFields(device, ['id', 'name', 'tokenSha256', 'createdAtMs', 'lastSeenAtMs'])
      && typeof device.id === 'string' && /^[a-f0-9]{12}$/.test(device.id)
      && typeof device.name === 'string' && Array.from(device.name).length >= 1 && Array.from(device.name).length <= 64 && !oldControls.test(device.name)
      && typeof device.tokenSha256 === 'string' && /^[a-f0-9]{64}$/.test(device.tokenSha256)
      && Number.isSafeInteger(device.createdAtMs) && device.createdAtMs >= 0
      && Number.isSafeInteger(device.lastSeenAtMs) && device.lastSeenAtMs >= 0)
    && new Set(value.devices.map((device) => device.id)).size === value.devices.length
    && new Set(value.devices.map((device) => device.tokenSha256)).size === value.devices.length;
}

const messagePath = (store) => path.join(path.dirname(store.settingsPath), 'phone-message.json');

gatewayTest('the message switch keeps phone.json byte-identical and its own file, and an older ASB still reads the pairing', async (t) => {
  const changes = [];
  const { gateway, request, pair, settingsPath, port } = await fixture(t, { savedOff: true, gateway: { onMessage: (on) => changes.push(on) } });
  const token = (await pair()).json.token;
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port };
  const file = path.join(path.dirname(settingsPath), 'phone-message.json');
  const info = await request('/phone/v1/hello', { token });
  assert.deepEqual([(await gateway.status()).message, info.json.message, gateway.messageReady()], [false, false, false]);
  await gateway.updateSettings({ ...base, sendText: true });
  const before = await readFile(settingsPath);
  assert.equal(gateway.messageReady(), false);
  // On: the own file, 0600 and schema 1; phone.json keeps its exact bytes, so the older ASB reads it as it is.
  assert.equal((await gateway.updateSettings({ ...base, message: true })).message, true);
  assert.equal(gateway.messageReady(), true);
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { schema: 1, message: true });
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  assert.deepEqual(await readFile(settingsPath), before);
  assert.equal(validSettings119(JSON.parse(before.toString('utf8'))), true, 'the 1.19.0 rules accept phone.json with message on');
  assert.deepEqual(changes, [true]);
  assert.equal((await request('/phone/v1/hello', { token })).json.message, true);
  // A save without the field keeps it.
  assert.equal((await gateway.updateSettings({ ...base })).message, true);
  // Off: the file goes.
  assert.equal((await gateway.updateSettings({ ...base, message: false })).message, false);
  await assert.rejects(stat(file), { code: 'ENOENT' });
  assert.equal(gateway.messageReady(), false);
  assert.deepEqual(changes, [true, false]);
  assert.deepEqual(await readFile(settingsPath), before);
  // The message switch does not depend on answer or approve.
  await assert.rejects(gateway.updateSettings({ ...base, message: 1 }), { statusCode: 400, message: 'Invalid phone settings.' });
  assert.equal((await gateway.updateSettings({ ...base, message: true })).message, true);
  assert.equal((await gateway.status()).answer, false);
  // Turning off sendText does not change the message switch or its file.
  const off = await gateway.updateSettings({ ...base, sendText: false });
  assert.deepEqual([off.sendText, off.message, gateway.messageReady()], [false, true, true]);
  assert.deepEqual(JSON.parse(await readFile(file, 'utf8')), { schema: 1, message: true });
  assert.deepEqual(changes, [true, false, true], 'only message changes fire onMessage');
});

gatewayTest('a missing, bad, or unreadable phone-message.json is off, moves nothing to .bad, and an old phone.json still loads', async (t) => {
  const store = await storage(t);
  await mkdir(path.dirname(store.settingsPath), { recursive: true });
  await writeFile(store.settingsPath, JSON.stringify(settings({ sendText: true })), { mode: 0o600 });
  const file = messagePath(store);
  for (const raw of ['{', 'null', '[]', '{"schema":1,"message":false}', '{"schema":2,"message":true}', '{"schema":1,"message":"yes"}',
    '{"schema":1,"message":true,"extra":1}']) {
    await writeFile(file, raw, { mode: 0o600 });
    const gateway = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
    const status = await gateway.status();
    assert.deepEqual([status.message, status.warning], [false, ''], raw);
    await assert.rejects(stat(`${file}.bad`), { code: 'ENOENT' }, raw);
    await assert.rejects(stat(`${store.settingsPath}.bad`), { code: 'ENOENT' }, raw);
    await gateway.stop();
  }
  // An unreadable file (a folder) is off too, with no .bad.
  await rm(file, { force: true });
  await mkdir(file);
  const unreadable = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  assert.equal((await unreadable.status()).message, false);
  await assert.rejects(stat(`${store.settingsPath}.bad`), { code: 'ENOENT' });
  await unreadable.stop();
  await rm(file, { recursive: true, force: true });
  // The saved valid file loads as on.
  await writeFile(file, JSON.stringify({ schema: 1, message: true }), { mode: 0o600 });
  const on = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  assert.equal((await on.status()).message, true);
  await on.stop();
  // An older-ASB phone.json (no switch keys) still loads with no .bad, and message stays off.
  const old = settings({ enabled: true, bindAddresses: ['127.0.0.1'], port: 4630 });
  await writeFile(store.settingsPath, JSON.stringify(old), { mode: 0o600 });
  await rm(file, { force: true });
  const loaded = createPhoneGateway({ localPort: 12345, asbVersion: '1.8.1', ...store, listAddresses: () => [] });
  const status = await loaded.status();
  assert.deepEqual([status.warning, status.message, status.sendText], ['', false, false]);
  await loaded.stop();
});

gatewayTest('the message switch is this PC\'s own: it is never in phone.json, the status, or the member copy', async (t) => {
  const { gateway, request, pair, settingsPath, port } = await fixture(t);
  const token = (await pair()).json.token;
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true, message: true });
  const saved = JSON.parse(await readFile(settingsPath, 'utf8'));
  assert.equal(Object.hasOwn(saved, 'message'), false, 'phone.json has no message key');
  const text = JSON.stringify(await gateway.status());
  assert.equal(text.includes('phone-message'), false);
  // The hello carries only the boolean that the route needs; the file and its path are never sent.
  const hello = await request('/phone/v1/hello', { token });
  assert.equal(hello.json.message, true);
  assert.equal(hello.text.includes('phone-message'), false);
  assert.equal(JSON.stringify(JSON.parse(await readFile(`${path.dirname(settingsPath)}/phone-message.json`, 'utf8'))).includes(token), false);
});

gatewayTest('the phone dashboard route carries the model and effort of a row', async (t) => {
  const thread = { id: 'made-up-phone', externalId: '123e4567-e89b-12d3-a456-426614174000', provider: 'claude-desktop-code',
    source: 'claude-desktop-code', title: 'Made-up phone session', cwd: '/work/made-up', updatedAtMs: 1_000_000,
    model: 'claude-fable-5-dd-rekrow', reasoningEffort: 'max' };
  const body = JSON.stringify(buildSwitchboardDashboard([thread], [], 1_000_000));
  const { request, pair } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(body);
  } });
  const token = (await pair()).json.token;
  const dashboard = (await request('/phone/v1/dashboard', { token })).json;
  assert.deepEqual([dashboard.threads[0].model, dashboard.threads[0].effort], ['claude-fable-5-dd-rekrow', 'max']);
});


gatewayTest('older chat reads have their own per-device budget and do not throttle polling', async (t) => {
  const { gateway, request, pair, records, port, advance } = await fixture(t);
  const token = (await pair()).json.token;
  const other = (await pair('Another phone')).json.token;
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true });
  const chat = '/phone/v1/threads/source%3Aid/chat';
  const older = `${chat}?limit=5&tools=1&before=abc%2B%26xyz`;
  for (let index = 0; index < 20; index++) {
    if (index < 12) assert.equal((await request(chat, { token })).status, 200);
    assert.equal((await request(older, { token })).status, 200);
    if (index < 11) advance(5_000);
  }
  assert.equal(records.at(-1).url, '/api/threads/source%3Aid/chat?limit=5&tools=1&before=abc%2B%26xyz');
  const refused = await request(older, { token });
  assert.deepEqual([refused.status, refused.json], [429, { error: 'Too many chat requests. Try again in a minute.' }]);
  assert.equal((await request(chat, { token })).status, 200);
  assert.equal(records.length, 33);
  assert.equal((await request(older, { token: other })).status, 200);
  advance(5_000);
  assert.equal((await request(older, { token })).status, 200);
});

gatewayTest('phone dashboard posts Needs input again at drawer and mute expiry', async (t) => {
  let dashboard;
  const { request, pair } = await fixture(t, { reply: (request, response) => {
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(JSON.stringify(dashboard));
  } });
  const token = (await pair()).json.token;
  const now = 1_800_000_000_000;
  for (const method of ['setDrawer', 'setMuted']) for (const flag of ['questionPending', 'actionRequired']) {
    const tracker = new PendingTracker(false);
    const read = async (generatedAtMs) => {
      dashboard = await tracker.observe({ generatedAtMs, providers: [], threads: [{ id: 'one', state: 'waiting', [flag]: true }] });
      return (await request('/phone/v1/dashboard', { token })).json.threads;
    };
    const baseline = soundBaseline(null, await read(now));
    await tracker[method](dashboard.threads[0], true, now + 3_600_000, now);
    const hidden = await read(now + 1);
    assert.equal(hidden[0].drawerUntilMs, method === 'setDrawer' ? now + 3_600_000 : 0);
    assert.deepEqual(soundEvents(baseline, hidden), []);
    const events = soundEvents(soundBaseline(baseline, hidden), await read(now + 3_600_000));
    assert.deepEqual(events.map(({ kind }) => kind), [BIT_INPUT]);
  }
});

gatewayTest('only phones can read the connector inbox summary', async (t) => {
  const { pair, request, records } = await fixture(t);
  const token = (await pair()).json.token;
  const route = '/phone/v1/connector/inbox';
  assert.equal((await request(route + '?text=1', { token })).status, 200);
  assert.equal(records.at(-1).url, '/api/connector/inbox');
  assert.equal((await request(route + '/other', { token })).status, 404);
  assert.equal((await request(route, { token, method: 'POST' })).status, 405);
  const connector = (await pair('Claude connector (work)')).json;
  assert.equal((await request(route, { token: connector.token })).status, 403);
  assert.equal(records.length, 1);
});

gatewayTest('every loopback forward carries the authenticated device, never the supplied header', async (t) => {
  const files = { start() {}, stop() {}, readBody: async () => ({ data: Buffer.from('file'), rawHeader: 'file.txt' }) };
  const { gateway, request, pair, port, records } = await fixture(t, { gateway: { files } });
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port, sendText: true, answer: true, message: true });
  const { token, deviceId } = (await pair()).json;
  const check = async (route, body) => {
    const count = records.length;
    await request(`/phone/v1/${route}`, { token, method: body ? 'POST' : 'GET', body, headers: { 'x-asb-phone-device-id': 'fake' } });
    assert.equal(records.length, count + 1, route);
    assert.equal(records.at(-1).headers['x-asb-phone-device-id'], deviceId, route);
  };
  for (const route of ['dashboard', 'connector/inbox', 'threads/x/chat', 'activity/messages', 'activity/usage', 'activity/thread?period=7d&seat=x']) await check(route);
  for (const action of ['open', 'mark-read', 'mark-unread', 'pin', 'unpin', 'move-pin', 'discard-result', 'keep-result', 'drawer-in', 'drawer-out', 'mute', 'unmute', 'message']) {
    await check(`threads/x/${action}`, {});
  }
  await check('threads/x/answer', { requestId: 'a'.repeat(32), answers: [{ selected: ['yes'] }] });
  await check('settings/unread', { persistentUnread: true });
  await check('files', 'file');
});
