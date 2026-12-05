import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { chmod, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import tls from 'node:tls';
import v8 from 'node:v8';
import vm from 'node:vm';
import { createAsbServer } from '../src/asb-server.mjs';
import { createMachineGroup } from '../src/machine-group.mjs';
import { createPhoneGateway, phoneSettingsPath } from '../src/phone-gateway.mjs';
import { CLEANUP_MODEL_ERROR, CLEANUP_TIMEOUT_MS, CLEANUP_URL_ERROR, cleanTranscript, createPhoneVoice, MAX_AUDIO_BYTES, parseVoiceUrl, REPLY_LIMIT_BYTES, UPSTREAM_TIMEOUT_MS, UPLOAD_TIMEOUT_MS, validVoiceKey, URL_ERROR,
  VOICE_PROXY_TIMEOUT_MS } from '../src/phone-voice.mjs';
import { fileTls, gatewayEnv } from './phone-tls.mjs';

let hasOpenSsl = true;
try { execFileSync('openssl', ['version'], { stdio: 'ignore' }); } catch { hasOpenSsl = false; }
const gatewayTest = (name, run) => test(name, { skip: hasOpenSsl ? false : 'openssl is not on PATH.' }, run);
const loopback = () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }];
const audioOf = (tag) => Buffer.from(`${tag}-`.repeat(700));
const TRANSCRIPT = 'Made-up speech for the stub STT server.';
// Windows keeps no POSIX mode bits: the 0600 and unreadable checks run only on Linux and macOS.
const cleanupOff = { cleanupUrl: '', hasCleanupKey: false, cleanupModel: '' };
const posix = process.platform !== 'win32';

const certificate = fileTls('asb-voice-tls-');

async function storage(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-voice-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime') };
  const settingsPath = phoneSettingsPath(env);
  return { home, env: gatewayEnv(env), settingsPath,
    voicePath: path.join(path.dirname(settingsPath), 'phone-voice.json'), messagePath: path.join(path.dirname(settingsPath), 'phone-message.json'),
    filesDir: path.join(env.XDG_STATE_HOME, 'asb', 'phone-files'), tlsDir: certificate.dir };
}

async function listen(server) {
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  return server.address().port;
}

async function close(server) {
  const closed = new Promise((resolve) => server.close(resolve));
  server.closeAllConnections?.();
  await closed;
}

async function freePort() {
  const server = net.createServer();
  const port = await listen(server);
  await close(server);
  return port;
}

// A stub STT server on a free OS port. It does not keep the audio bytes unless `keep` is set: the heap check reads its calls.
async function sttServer(t, reply = null) {
  const calls = [];
  const server = http.createServer(async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    calls.push({ method: request.method, url: request.url, headers: { ...request.headers }, raw: Buffer.concat(chunks), size: Buffer.concat(chunks).length });
    if (reply) reply(request, response);
    else { response.setHeader('content-type', 'application/json'); response.end(JSON.stringify({ text: TRANSCRIPT })); }
  });
  const port = await listen(server);
  t.after(() => close(server));
  return { url: `http://127.0.0.1:${port}/v1/audio/transcriptions`, port, calls, server };
}

// The parts of the one multipart body: each field's name, file name, type, and bytes.
function multipart(raw, contentType) {
  const boundary = /boundary=(.+)$/.exec(contentType)[1];
  const parts = [];
  for (const piece of raw.toString('binary').split(`--${boundary}`)) {
    const match = /^(\r\n)?Content-Disposition: form-data; name="([^"]+)"(?:; filename="([^"]+)")?\r\n(?:Content-Type: ([^\r\n]+)\r\n)?\r\n/.exec(piece);
    if (match) parts.push({ name: match[2], filename: match[3], type: match[4], data: Buffer.from(piece.slice(match[0].length, -2), 'binary') });
  }
  return parts;
}

// The gateway, its loopback twin on the same ASB server, and one voice module in both, as the engine wires them. `uploadMs` and
// `upstreamMs` shorten the 60 s limits for the tests; `jsonBodyMs` and `requestTimeoutMs` shorten the listener limits.
async function fixture(t, { reply = null, uploadMs, upstreamMs, cleanupMs, enable = true, jsonBodyMs, requestTimeoutMs } = {}) {
  const store = await storage(t);
  const stt = await sttServer(t, reply);
  const port = await freePort();
  let clock = 1_000_000;
  const now = () => clock;
  const voice = createPhoneVoice({ settingsPath: store.voicePath, now, uploadMs, upstreamMs, cleanupMs });
  // The gateway comes first (it needs the loopback port), then the server that owns the twin, then the listen and the start.
  const gateway = createPhoneGateway({ localPort: port, asbVersion: '1.19.0', ...store, hostName: 'voice PC', now, listAddresses: loopback, voice,
    ...(jsonBodyMs ? { jsonBodyMs } : {}), ...(requestTimeoutMs ? { requestTimeoutMs } : {}) });
  const server = createAsbServer({ sourceToken: 'voice-token', phoneGateway: gateway, now, loadDashboard: async () => ({ providers: [], threads: [] }) });
  await new Promise((resolve) => server.listen(port, '127.0.0.1', resolve));
  await gateway.start();
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port: await freePort() };
  if (enable) await gateway.updateSettings({ ...base, sendText: true, message: true });
  const request = (route, { method = 'GET', token, body, headers = {}, host = '127.0.0.1' } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const client = https.request({ host, port: base.port, path: route, method, rejectUnauthorized: false, agent: false,
      headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers } }, (response) => {
      const chunks = [];
      response.on('data', (chunk) => chunks.push(chunk));
      response.on('end', () => {
        const text = Buffer.concat(chunks).toString();
        resolve({ status: response.statusCode, headers: response.headers, text, json: text.startsWith('{') ? JSON.parse(text) : null });
      });
    });
    client.on('error', reject);
    client.setTimeout(20_000, () => client.destroy(new Error('Test request timed out.')));
    client.end(raw);
  });
  // The loopback twin: the same server, with its own Host and Origin.
  const loopbackRequest = (route, { method = 'GET', body, headers = {} } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const client = http.request({ host: '127.0.0.1', port, path: route, method, agent: false,
      headers: { host: `127.0.0.1:${port}`, ...(method === 'POST' ? { origin: `http://127.0.0.1:${port}` } : {}), ...headers } }, (response) => {
      const chunks = [];
      response.on('data', (chunk) => chunks.push(chunk));
      response.on('end', () => {
        const text = Buffer.concat(chunks).toString();
        resolve({ status: response.statusCode, text, json: text.startsWith('{') ? JSON.parse(text) : null });
      });
    });
    client.on('error', reject);
    client.setTimeout(20_000, () => client.destroy(new Error('Test request timed out.')));
    client.end(raw);
  });
  const pair = async (deviceName = 'Test phone') => {
    const info = await gateway.createPairing();
    const code = new URL(info.uri).searchParams.get('c');
    return request('/phone/v1/pair', { method: 'POST', body: { code, deviceName } });
  };
  const transcribe = (token, { type = 'audio/mp4', audio, headers = {} } = {}) => request('/phone/v1/transcribe', { method: 'POST', token,
    body: audio ?? audioOf('AUDIO'), headers: { 'content-type': type, ...headers } });
  t.after(async () => {
    try { await gateway.stop(); } finally {
      try { await close(server); } finally { await rm(store.home, { recursive: true, force: true }); }
    }
  });
  return { ...store, gateway, voice, server, port, serverPort: port, request, loopbackRequest, pair, transcribe, stt, base,
    setNow: (value) => { clock = value; }, advance: (amount) => { clock += amount; } };
}

// A raw HTTPS request, so a body can arrive in parts and a false Content-Length is possible. `written` counts the parts the client
// sent before the server closed the socket.
function rawTls(port, { head, parts = [], gapMs = 0, endDelayMs = 0 }) {
  return new Promise((resolve) => {
    const result = { status: null, text: '', error: '', written: 0 };
    const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false }, async () => {
      socket.write(head);
      for (const part of parts) {
        await new Promise((r) => setTimeout(r, gapMs));
        if (socket.destroyed) break;
        socket.write(part);
        result.written += 1;
      }
      if (!socket.destroyed) setTimeout(() => socket.end(), endDelayMs);
    });
    socket.on('data', (chunk) => { result.text += chunk.toString('latin1'); });
    socket.on('error', (cause) => { result.error = cause.code || cause.message; });
    socket.on('close', () => {
      const match = /^HTTP\/1\.1 (\d{3})/.exec(result.text);
      result.status = match ? Number(match[1]) : null;
      resolve(result);
    });
    setTimeout(() => socket.destroy(), 15_000);
  });
}

const POST_HEAD = (port, extra) => `POST /phone/v1/transcribe HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nAuthorization: Bearer ${extra.token}\r\n`
  + `Content-Type: ${extra.type}\r\n${extra.length ? `Content-Length: ${extra.length}\r\n` : 'Transfer-Encoding: chunked\r\n'}\r\n`;

// The URL rule: each accepted form, each refused one.
test('the URL rule accepts only the two literal loopback forms with a port and a path', () => {
  for (const url of ['http://127.0.0.1:8080/v1/audio/transcriptions', 'http://[::1]:1/x', 'http://127.0.0.1:65535/a/b']) {
    assert.equal(parseVoiceUrl(url), url, url);
  }
  for (const url of ['http://localhost:8080/x', 'http://192.168.1.2:8080/x', 'https://127.0.0.1:8080/x', 'http://user:pw@127.0.0.1:8080/x',
    'http://127.0.0.1:8080/x?y=1', 'http://127.0.0.1:8080/x#f', 'http://127.0.0.1:8080', 'http://127.0.0.1:8080/', 'http://127.0.0.1:0/x',
    'http://127.0.0.1:65536/x', 'http://127.0.0.1:08080/x', 'http://[::2]:8080/x', 'http://127.0.0.2:8080/x', 'ftp://127.0.0.1:22/x',
    'http://127.0.0.1:8080/ x', 'http://127.0.0.1:8080/\\x', 'http://127.0.0.1:8080/é', '', 'localhost', 7, null, { url: 'x' }]) {
    assert.equal(parseVoiceUrl(url), '', JSON.stringify(url));
  }
});

test('the key rule and the reply shaping: control characters, trim, 4000 code points, empty text', () => {
  for (const [key, ok] of [['own key', true], ['a'.repeat(512), true], ['', false], ['a'.repeat(513), false], ['has\nnewline', false],
    ['tab\t', false], ['é', false], ['\u007f', false]]) assert.equal(validVoiceKey(key), ok, JSON.stringify(key));
  assert.equal(cleanTranscript('  a\u0000b\tc\nd\u009f  '), 'ab\tc\nd');
  assert.equal(cleanTranscript('\u0000\u0001 '), '');
  assert.equal(cleanTranscript(''), '');
  assert.equal([...cleanTranscript(`${'x'.repeat(4001)}y`)].length, 4000);
  assert.equal(cleanTranscript('\u{1F600}'.repeat(4001)), '\u{1F600}'.repeat(4000));
});

test('the settings file is 0600, written by temp file and rename, removed on clear, and bad or missing means off with no .bad', async (t) => {
  const store = await storage(t);
  const voice = createPhoneVoice({ settingsPath: store.voicePath });
  assert.deepEqual(await voice.status(), { url: '', hasKey: false, ...cleanupOff });
  assert.deepEqual(await voice.update({ url: 'http://127.0.0.1:8080/v1/audio/transcriptions' }), { url: 'http://127.0.0.1:8080/v1/audio/transcriptions', hasKey: false, ...cleanupOff });
  if (posix) assert.equal((await stat(store.voicePath)).mode & 0o777, 0o600);
  // Written by a temp file and a rename: no temp file stays next to it.
  await assert.rejects(stat(`${store.voicePath}.tmp`), { code: 'ENOENT' });
  assert.deepEqual(await voice.update({ url: 'http://127.0.0.1:8080/v1/audio/transcriptions', key: 'own-key' }), { url: 'http://127.0.0.1:8080/v1/audio/transcriptions', hasKey: true, ...cleanupOff });
  assert.deepEqual(JSON.parse(await readFile(store.voicePath, 'utf8')), { schema: 1, sttUrl: 'http://127.0.0.1:8080/v1/audio/transcriptions', sttKey: 'own-key' });
  await voice.update({ url: 'http://[::1]:9090/other' });
  assert.deepEqual(await voice.status(), { url: 'http://[::1]:9090/other', hasKey: true, ...cleanupOff });
  await voice.update({ url: 'http://[::1]:9090/other', key: '' });
  assert.deepEqual(await voice.status(), { url: 'http://[::1]:9090/other', hasKey: false, ...cleanupOff });
  await voice.update({ url: '' });
  await assert.rejects(stat(store.voicePath), { code: 'ENOENT' });
  for (const content of ['{nope', JSON.stringify({ schema: 1, sttUrl: 'http://localhost:1/x' }), JSON.stringify({ schema: 2, sttUrl: 'http://127.0.0.1:1/x' }),
    JSON.stringify({ schema: 1, sttUrl: 'http://127.0.0.1:1/x', extra: 1 }), JSON.stringify({ schema: 1, sttUrl: 'http://127.0.0.1:1/x', sttKey: 'bad\nkey' })]) {
    await writeFile(store.voicePath, content);
    const other = createPhoneVoice({ settingsPath: store.voicePath });
    assert.deepEqual(await other.status(), { url: '', hasKey: false, ...cleanupOff }, content);
    await assert.rejects(stat(`${store.voicePath}.bad`), { code: 'ENOENT' });
    assert.equal(await readFile(store.voicePath, 'utf8'), content);
  }
  await writeFile(store.voicePath, JSON.stringify({ schema: 1, sttUrl: 'http://127.0.0.1:1/x' }));
  if (posix && process.getuid?.() !== 0) {
    await chmod(store.voicePath, 0o000);
    const unreadable = createPhoneVoice({ settingsPath: store.voicePath });
    assert.deepEqual(await unreadable.status(), { url: '', hasKey: false, ...cleanupOff });
    await chmod(store.voicePath, 0o600);
  }
  const before = await readFile(store.voicePath);
  await assert.rejects(voice.update({ url: 'http://localhost:8080/x' }), { statusCode: 400, message: URL_ERROR });
  await assert.rejects(voice.update({ url: 'http://127.0.0.1:1/x', key: 'a'.repeat(600) }), { statusCode: 400 });
  await assert.rejects(voice.update(null), { statusCode: 400 });
  assert.deepEqual(await readFile(store.voicePath), before);
});

test('the voice file never touches phone.json or phone-message.json, and neither key leaves the module in status', async (t) => {
  const { request, loopbackRequest, settingsPath, messagePath, voice } = await fixture(t);
  const phoneBefore = await readFile(settingsPath);
  const messageBefore = await readFile(messagePath);
  const reply = await loopbackRequest('/api/phone', { headers: { 'x-asb-source-token': 'voice-token' } });
  assert.deepEqual(reply.json.voice, { url: '', hasKey: false, ...cleanupOff });
  assert.equal(reply.text.includes('sttKey'), false);
  const changed = await loopbackRequest('/api/phone/voice', { method: 'POST', body: { url: 'http://127.0.0.1:8080/x', key: 'own-key' },
    headers: { 'x-asb-source-token': 'voice-token' } });
  assert.deepEqual([changed.status, changed.json], [200, { url: 'http://127.0.0.1:8080/x', hasKey: true, ...cleanupOff }]);
  assert.equal(changed.text.includes('own-key'), false);
  const cleanup = await loopbackRequest('/api/phone/voice', { method: 'POST', body: { url: changed.json.url,
    cleanupUrl: 'http://127.0.0.1:8081/chat', cleanupKey: 'private-cleanup-key', cleanupModel: 'stub' },
  headers: { 'x-asb-source-token': 'voice-token' } });
  assert.deepEqual([cleanup.status, cleanup.json], [200, { url: changed.json.url, hasKey: true,
    cleanupUrl: 'http://127.0.0.1:8081/chat', hasCleanupKey: true, cleanupModel: 'stub' }]);
  assert.equal(cleanup.text.includes('private-cleanup-key'), false);
  assert.equal((await loopbackRequest('/api/phone', { headers: { 'x-asb-source-token': 'voice-token' } })).text.includes('own-key'), false);
  assert.deepEqual(await readFile(settingsPath), phoneBefore);
  assert.deepEqual(await readFile(messagePath), messageBefore);
  assert.deepEqual(await voice.status(), cleanup.json);
  assert.deepEqual((await loopbackRequest('/api/phone', { headers: { 'x-asb-source-token': 'voice-token' } })).json.voice, cleanup.json);
  for (const [body, error] of [[{ url: 'http://localhost:8080/x' }, URL_ERROR],
    [{ url: 'http://127.0.0.1:8080/x', key: 'bad\nkey' }, 'Use 1 to 512 printable ASCII characters for the key.'],
    [{ url: 'http://127.0.0.1:8080/x', other: 1 }, 'Invalid phone action.'], [{ url: 7 }, 'Invalid phone action.']]) {
    const refused = await loopbackRequest('/api/phone/voice', { method: 'POST', body, headers: { 'x-asb-source-token': 'voice-token' } });
    assert.deepEqual([refused.status, refused.json], [400, { error }], JSON.stringify(body));
  }
  assert.equal((await loopbackRequest('/api/phone/voice', { method: 'POST', body: { url: '' }, headers: { 'x-asb-source-token': 'wrong' } })).status, 403);
  assert.equal((await request('/phone/v1/voice', { method: 'POST', token: 'x', body: {} })).status, 404);
  await loopbackRequest('/api/phone/voice', { method: 'POST', body: { url: '' }, headers: { 'x-asb-source-token': 'voice-token' } });
  await assert.rejects(stat(path.join(path.dirname(settingsPath), 'phone-voice.json')), { code: 'ENOENT' });
});

test('cleanup fields validate, persist with mode 0600, and clear without exposing the key', async (t) => {
  const { voicePath } = await storage(t);
  const cleanupPath = path.join(path.dirname(voicePath), 'phone-voice-cleanup.json');
  const voice = createPhoneVoice({ settingsPath: voicePath });
  const url = 'http://127.0.0.1:1/voice';
  const inputCleanupUrl = 'http://[::1]:1/v1/chat%20completions';
  const cleanupUrl = parseVoiceUrl(inputCleanupUrl);
  assert.equal(cleanupUrl, inputCleanupUrl);
  await assert.rejects(voice.update({ url: '', cleanupKey: 'secret' }), { statusCode: 400 });
  await assert.rejects(voice.update({ url, cleanupUrl: 'http://localhost:1/x' }), { statusCode: 400, message: CLEANUP_URL_ERROR });
  for (const cleanupModel of ['', 'é', 'x\n', 'x'.repeat(201)]) {
    await assert.rejects(voice.update({ url, cleanupUrl, cleanupModel }), { statusCode: 400, message: CLEANUP_MODEL_ERROR });
  }
  await assert.rejects(voice.update({ url, cleanupKey: 'has\ttab' }), { statusCode: 400 });
  await assert.rejects(voice.update({ url, cleanupModel: 7 }), { statusCode: 400 });
  await voice.update({ url });
  if (posix) await chmod(path.dirname(cleanupPath), 0o755);
  const cleanupModel = 'a'.repeat(200);
  const configured = { url, hasKey: false, cleanupUrl, hasCleanupKey: true, cleanupModel };
  assert.deepEqual(await voice.update({ url, cleanupUrl: inputCleanupUrl, cleanupKey: 'secret', cleanupModel }), configured);
  await assert.rejects(voice.update({ url, cleanupUrl: `${inputCleanupUrl} ` }), { statusCode: 400, message: CLEANUP_URL_ERROR });
  assert.deepEqual(await voice.update({ url }), configured);
  assert.deepEqual(await createPhoneVoice({ settingsPath: voicePath }).status(), configured);
  const saved = JSON.parse(await readFile(cleanupPath, 'utf8'));
  assert.deepEqual(saved, { schema: 1, cleanupUrl, cleanupKey: 'secret', cleanupModel });
  if (posix) {
    assert.equal((await stat(cleanupPath)).mode & 0o777, 0o600);
    assert.equal((await stat(path.dirname(cleanupPath))).mode & 0o777, 0o700);
  }
  const sttBefore = await readFile(voicePath, 'utf8');
  assert.deepEqual(JSON.parse(sttBefore), { schema: 1, sttUrl: url });
  await assert.rejects(voice.update({ url, cleanupModel: '' }), { statusCode: 400, message: CLEANUP_MODEL_ERROR });
  assert.deepEqual(await voice.update({ url, cleanupKey: '' }), { ...configured, hasCleanupKey: false });
  assert.deepEqual(await voice.update({ url, cleanupUrl: '', cleanupModel: '' }), { url, hasKey: false, ...cleanupOff });
  await assert.rejects(stat(cleanupPath), { code: 'ENOENT' });
  assert.equal(await readFile(voicePath, 'utf8'), sttBefore);
  for (const invalid of [{ ...saved, cleanupModel: undefined }, { ...saved, cleanupUrl: 'https://localhost:1/chat' },
    { ...saved, sttUrl: url }, { ...saved, cleanupKey: 'bad\u0000key' }]) {
    await writeFile(cleanupPath, JSON.stringify(invalid), { mode: 0o600 });
    assert.deepEqual(await createPhoneVoice({ settingsPath: voicePath }).status(), { url, hasKey: false, ...cleanupOff });
  }
  await voice.update({ url, cleanupUrl, cleanupModel });
  assert.deepEqual(await voice.update({ url: '' }), { url: '', hasKey: false, ...cleanupOff });
  await assert.rejects(stat(voicePath), { code: 'ENOENT' });
  await assert.rejects(stat(cleanupPath), { code: 'ENOENT' });
  // V1 only removes its own file. A leftover cleanup file does not enable voice by itself.
  await writeFile(cleanupPath, JSON.stringify(saved), { mode: 0o600 });
  assert.deepEqual(await createPhoneVoice({ settingsPath: voicePath }).status(), { url: '', hasKey: false, ...cleanupOff });
});

const chatReply = (content) => JSON.stringify({ choices: [{ message: { content } }] });

gatewayTest('the phone receives cleanup from one loopback POST with the exact prompt and optional key', async (t) => {
  const { voice, pair, transcribe, stt, request } = await fixture(t);
  const token = (await pair()).json.token;
  const chat = await sttServer(t, (_req, res) => res.end(chatReply('  <transcript>\nCl\u0000eaned text.\n</transcript>  ')));
  const cleanupUrl = new URL('/v1/chat/completions', chat.url).href;
  const helloBefore = (await request('/phone/v1/hello', { token })).json;
  await voice.update({ url: stt.url });
  assert.deepEqual((await transcribe(token)).json, { text: TRANSCRIPT, cleaned: false });
  assert.equal(chat.calls.length, 0);
  await voice.update({ url: stt.url, cleanupUrl, cleanupModel: 'test-model', cleanupKey: 'test-key' });
  assert.deepEqual((await transcribe(token)).json, { text: 'Cleaned text.', cleaned: true });
  assert.equal(chat.calls.length, 1);
  const [call] = chat.calls;
  assert.deepEqual([call.method, call.url, call.headers['content-type'], call.headers.authorization, call.headers.connection],
    ['POST', '/v1/chat/completions', 'application/json', 'Bearer test-key', 'close']);
  const payload = JSON.parse(call.raw);
  const prompt = payload.messages[0].content;
  // Digest of the upstream cleanupPrompt after replacing {{agentName}} with Assistant.
  assert.equal(createHash('sha256').update(prompt).digest('hex'), '98ba6e749ec81d0ed82b9eb38f0b9cf33cd21c9867a2a7778e75dc9aacf0f105');
  assert.deepEqual(payload, { model: 'test-model', messages: [
    { role: 'system', content: prompt },
    { role: 'user', content: `<transcript>\n${TRANSCRIPT}\n</transcript>\n\nOutput only the cleaned transcript.` },
  ], temperature: 0, stream: false });
  await voice.update({ url: stt.url, cleanupKey: '' });
  assert.deepEqual((await transcribe(token)).json, { text: 'Cleaned text.', cleaned: true });
  assert.equal(chat.calls.length, 2);
  assert.equal(chat.calls[1].headers.authorization, undefined);
  assert.deepEqual((await request('/phone/v1/hello', { token })).json, { ...helloBefore, transcribe: true });
  assert.equal((await request('/api/phone/voice', { method: 'POST', token, body: {} })).status, 404);
});

test('empty STT skips cleanup and empty cleanup output preserves the raw transcript', async (t) => {
  const { voicePath } = await storage(t);
  const stt = await sttServer(t, (_req, res) => res.end(JSON.stringify({ text: stt.calls.length === 1 ? '  ' : 'um' })));
  const emptyResults = ['', '   ', '<transcript></transcript>'];
  const chat = await sttServer(t, (_req, res) => res.end(chatReply(emptyResults[chat.calls.length - 1])));
  const voice = createPhoneVoice({ settingsPath: voicePath });
  await voice.update({ url: stt.url, cleanupUrl: chat.url, cleanupModel: 'stub' });
  const receive = () => voice.receive({ deviceId: 'test', contentType: 'audio/mp4', audio: audioOf('test') });
  assert.deepEqual(await receive(), { status: 200, body: { text: '', cleaned: false } });
  assert.equal(chat.calls.length, 0);
  for (const [index, content] of emptyResults.entries()) {
    assert.deepEqual(await receive(), { status: 200, body: { text: 'um', cleaned: false } }, JSON.stringify(content));
    assert.equal(chat.calls.length, index + 1);
  }
});

gatewayTest('cleanup success and all failure replies and logs keep the cleanup key private', async (t) => {
  const key = 'test-voice-secret-71c917';
  let raw = TRANSCRIPT;
  const { stt, pair, request, loopbackRequest, transcribe, advance, gateway } = await fixture(t, { cleanupMs: 400,
    reply: (_req, res) => res.end(JSON.stringify({ text: raw })) });
  const token = (await pair()).json.token;
  const forbidden = (text) => String(text).includes(key);
  const chunks = [];
  const writes = [process.stdout, process.stderr].map((stream) => {
    const write = stream.write;
    return t.mock.method(stream, 'write', function (chunk, ...args) {
      chunks.push(String(chunk));
      return write.call(this, chunk, ...args);
    });
  });
  try {
    for (const [name, respond, input = TRANSCRIPT, expected] of [
      ['success', (_req, res) => res.end(chatReply('Cleaned.')), TRANSCRIPT, 'Cleaned.'],
      ['within code-point limit', (_req, res) => res.end(chatReply('🐱🐱🐱🐱')), 'hi', '🐱🐱🐱🐱'],
      ['non-200', (_req, res) => res.writeHead(503, { 'x-private': key }).end(chatReply(key))],
      ['redirect', (_req, res) => res.writeHead(307, { location: stt.url }).end(chatReply(key))],
      ['bad JSON', (_req, res) => res.end(key)],
      ['missing choices', (_req, res) => res.end(JSON.stringify({ error: key }))],
      ['over reply cap', (_req, res) => res.end(chatReply(key + 'x'.repeat(REPLY_LIMIT_BYTES)))],
      ['over twice the raw length', (_req, res) => res.end(chatReply('🐱🐱🐱🐱🐱')), 'hi'],
      ['over 4000 code points', (_req, res) => res.end(chatReply('🐱'.repeat(4001))), 'x'.repeat(2100)],
      ['key echoed into cleaned text', (_req, res) => res.end(chatReply(key))],
      ['timeout', () => {}],
      ['connection refused', null],
    ]) {
      await t.test(name, async (t) => {
        raw = input;
        advance(60_000);
        const chat = respond && await sttServer(t, respond);
        const cleanupUrl = chat?.url ?? `http://127.0.0.1:${await freePort()}/chat`;
        const headers = { 'x-asb-source-token': 'voice-token' };
        const updated = await loopbackRequest('/api/phone/voice', { method: 'POST', headers,
          body: { url: stt.url, cleanupUrl, cleanupKey: key, cleanupModel: 'stub' } });
        const settings = await loopbackRequest('/api/phone', { headers });
        const rejected = await loopbackRequest('/api/phone/voice', { method: 'POST', headers,
          body: { url: stt.url, cleanupKey: key, cleanupUrl: 'https://localhost:1/chat' } });
        const hello = await request('/phone/v1/hello', { token });
        const before = stt.calls.length;
        const reply = await transcribe(token);
        for (const response of [updated, settings, rejected, hello, reply]) {
          assert.ok(!forbidden(response.text), 'a reply must not contain the cleanup key');
        }
        assert.equal(updated.json.hasCleanupKey, true);
        assert.equal(settings.json.voice.hasCleanupKey, true);
        assert.deepEqual(rejected.json, { error: CLEANUP_URL_ERROR });
        assert.deepEqual([reply.status, reply.json], [200, { text: expected ?? raw, cleaned: expected !== undefined }]);
        assert.ok(!forbidden(JSON.stringify(await gateway.status())), 'gateway status must not contain the cleanup key');
        if (chat) assert.equal(chat.calls.length, 1);
        assert.equal(stt.calls.length, before + 1);
      });
    }
  } finally {
    for (const write of writes) write.mock.restore();
  }
  for (const line of chunks.join('').split('\n')) assert.ok(!forbidden(line), 'a log line must not contain the cleanup key');
});

gatewayTest('the voice settings are never exported to the group: no member payload has the URL or the key', async (t) => {
  const { gateway, voice, home } = await fixture(t);
  const group = createMachineGroup({ file: path.join(home, 'group.json'), gateway: () => gateway, addressOk: () => true, hostName: 'debian' });
  await group.start();
  t.after(() => group.stop());
  await voice.update({ url: 'http://127.0.0.1:8080/voice', key: 'own-key', cleanupUrl: 'http://127.0.0.1:8081/chat',
    cleanupKey: 'fake-cleanup-key', cleanupModel: 'fake-model' });
  const payload = JSON.stringify(await group.status());
  assert.equal(payload.includes('own-key'), false);
  assert.equal(payload.includes('fake-cleanup-key'), false);
  assert.equal(payload.includes('8081'), false);
  assert.equal(payload.includes('8080'), false);
  assert.equal(payload.includes('voice'), false);
  // The group file holds no voice entry: pairing copies the devices, and the voice file is not merged.
  const saved = JSON.parse(await readFile(path.join(home, 'group.json'), 'utf8').catch(() => '{}'));
  assert.equal(JSON.stringify(saved).includes('own-key'), false);
  assert.equal(JSON.stringify(saved).includes('fake-cleanup-key'), false);
});

gatewayTest('hello carries transcribe only while the URL is set and the message switch is ready, and no status carries the key', async (t) => {
  const { gateway, request, pair, base, voice } = await fixture(t);
  const token = (await pair()).json.token;
  const hello = async () => (await request('/phone/v1/hello', { token })).json;
  assert.equal((await hello()).transcribe, false);
  await voice.update({ url: 'http://127.0.0.1:8080/x', key: 'own-key' });
  assert.equal((await hello()).transcribe, true);
  await gateway.updateSettings({ ...base, message: false });
  assert.equal((await hello()).transcribe, false);
  await gateway.updateSettings({ ...base, message: true });
  await voice.update({ url: '' });
  assert.equal((await hello()).transcribe, false);
  // The key never goes out: hello, the gateway status, and the group export have no key field.
  await voice.update({ url: 'http://127.0.0.1:8080/x', key: 'own-key' });
  assert.equal((await request('/phone/v1/hello', { token })).text.includes('own-key'), false);
  const status = await gateway.status();
  assert.equal(Object.hasOwn(status, 'voice'), false);
  assert.equal(JSON.stringify(status).includes('own-key'), false);
});

gatewayTest('the voice route takes a 5 MiB body while every other phone route keeps the 64 KiB cap', async (t) => {
  const { voice, pair, request, stt } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  // Another POST route: one byte above 64 KiB is 413, before the engine sees it.
  const big = JSON.stringify({ text: 'x'.repeat(64 * 1024) });
  const refused = await request('/phone/v1/threads/source%3Aid/message', { method: 'POST', token, body: big });
  assert.deepEqual([refused.status, refused.json], [413, { error: 'Request body too large.' }]);
  const ok = await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('E'), headers: { 'content-type': 'audio/mp4' } });
  assert.deepEqual([ok.status, ok.json], [200, { text: TRANSCRIPT, cleaned: false }]);
});

gatewayTest('the transcribe route gates at the match and after the token check, and is never a member route', async (t) => {
  const { gateway, request, pair, base, voice, stt } = await fixture(t);
  const token = (await pair()).json.token;
  const notReady = { error: 'Route is not available.' };
  assert.deepEqual([(await request('/phone/v1/transcribe', { method: 'POST', body: audioOf('A') })).status,
    (await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('A') })).status], [404, 404]);
  assert.deepEqual((await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('A') })).json, notReady);
  await voice.update({ url: 'http://127.0.0.1:8080/x' });
  // With the URL set, a missing token is 401 now, so the gate ran before the token check and the token check ran next.
  assert.equal((await request('/phone/v1/transcribe', { method: 'POST', body: audioOf('A'), headers: { 'content-type': 'audio/mp4' } })).status, 401);
  await gateway.updateSettings({ ...base, message: false });
  assert.deepEqual([(await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('A'), headers: { 'content-type': 'audio/mp4' } })).status,
    (await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('A'), headers: { 'content-type': 'audio/mp4' } })).json], [404, notReady]);
  await gateway.updateSettings({ ...base, message: true });
  assert.equal((await request('/phone/v1/transcribe', { token })).status, 405);
  assert.deepEqual(stt.calls, []);
  for (const route of ['/peer/v1/transcribe', '/peer/v1/threads/x/transcribe', '/phone/v1/threads/x/transcribe', '/phone/v1/transcribes', '/api/transcribe']) {
    assert.equal((await request(route, { method: 'POST', token, body: '{}' })).status, 404, route);
  }
  // The URL can go while the phone waits for its token check: the route answers 404 after it.
  await voice.update({ url: '' });
  assert.deepEqual([(await request('/phone/v1/transcribe', { method: 'POST', token, body: audioOf('A'), headers: { 'content-type': 'audio/mp4' } })).status], [404]);
  assert.deepEqual(stt.calls, []);
});

gatewayTest('both transcribe routes refuse the type and the length before any read, and count while they read', async (t) => {
  const { voice, pair, transcribe, loopbackRequest, stt, base } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  for (const type of ['audio/mpeg', 'Audio/MP4', 'audio/mp4; charset=utf-8', '', undefined]) {
    const headers = type === undefined ? {} : { 'content-type': type };
    const response = await loopbackRequest('/api/transcribe', { method: 'POST', body: audioOf('B'), headers });
    assert.deepEqual([response.status, response.json], [400, { error: 'Invalid recording.' }], String(type));
  }
  // An empty body is 400; a declared length above 5 MiB is 413 at once; the read counts too when the length is absent.
  assert.deepEqual((await loopbackRequest('/api/transcribe', { method: 'POST', body: '', headers: { 'content-type': 'audio/ogg', 'content-length': '0' } })).status, 400);
  assert.deepEqual((await loopbackRequest('/api/transcribe', { method: 'POST', body: 'ab', headers: { 'content-type': 'audio/ogg', 'content-length': String(MAX_AUDIO_BYTES + 1) } })).json,
    { error: 'The recording is too long.' });
  const big = Buffer.alloc(MAX_AUDIO_BYTES + 1, 0x61);
  const streamed = await loopbackRequest('/api/transcribe', { method: 'POST', body: big, headers: { 'content-type': 'audio/ogg', 'transfer-encoding': 'chunked' } });
  assert.deepEqual([streamed.status, streamed.json], [413, { error: 'The recording is too long.' }]);
  const exact = await loopbackRequest('/api/transcribe', { method: 'POST', body: Buffer.alloc(MAX_AUDIO_BYTES, 0x61), headers: { 'content-type': 'audio/ogg' } });
  assert.equal(exact.status, 200);
  assert.deepEqual(multipart(stt.calls[0].raw, stt.calls[0].headers['content-type'])[0].data.length, MAX_AUDIO_BYTES);
  // The gateway route has the same rules before it reads.
  for (const [type, expected] of [['audio/mpeg', { error: 'Invalid recording.' }], ['', { error: 'Invalid recording.' }]]) {
    const response = await transcribe(token, { type });
    assert.deepEqual([response.status, response.json], [400, expected]);
  }
  assert.deepEqual(stt.calls.length, 1);
  // Over TLS, a declared length above 5 MiB is 413 before the body arrives.
  const early = await rawTls(base.port, { head: POST_HEAD(base.port, { token, type: 'audio/mp4', length: MAX_AUDIO_BYTES + 1 }), parts: ['x'] });
  assert.equal(early.status, 413);
  assert.match(early.text, /The recording is too long\./);
  // A chunked body above 5 MiB + 1 is 413 while it reads.
  const chunks = [];
  for (let sent = 0; sent <= MAX_AUDIO_BYTES + 1; sent += 64 * 1024) chunks.push(`${(64 * 1024).toString(16)}\r\n${'a'.repeat(64 * 1024)}\r\n`);
  const slow = await rawTls(base.port, { head: POST_HEAD(base.port, { token, type: 'audio/ogg', length: 0 }), parts: [chunks.join(''), '0\r\n\r\n'] });
  assert.equal(slow.status, 413);
  assert.equal(stt.calls.length, 1);
});

gatewayTest('a slow upload stops at the 60 s total limit with 408 on both routes', async (t) => {
  const { voice, pair, loopbackRequest, request, base, stt } = await fixture(t, { uploadMs: 300 });
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  // The twin: the body starts, then stalls past the limit.
  const stalled = await loopbackRequest('/api/transcribe', { method: 'POST', body: audioOf('C'), headers: { 'content-type': 'audio/ogg', 'content-length': '5000' } });
  assert.deepEqual([stalled.status, stalled.json], [408, { error: 'The upload took too long.' }]);
  // The gateway: same body rule, same text.
  const response = await request('/phone/v1/transcribe', { method: 'POST', token, body: Buffer.alloc(10), headers: { 'content-type': 'audio/ogg', 'content-length': '5000' } });
  assert.deepEqual([response.status, response.json], [408, { error: 'The upload took too long.' }]);
  assert.deepEqual(stt.calls, []);
});

// The real defaults: the 15 s JSON body limit, the 60 s upload limit, and the 75 s listener request timeout. The tests below use
// 300 ms for the JSON body and a few seconds for the upload, and keep the listener above both.
const SCALED = { jsonBodyMs: 300, requestTimeoutMs: 60_000 };

gatewayTest('an upload slower than the 15 s JSON body limit but faster than the 60 s upload limit passes', async (t) => {
  const { voice, pair, base, stt } = await fixture(t, { ...SCALED, uploadMs: 2500 });
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  const audio = audioOf('SLOWOK');
  // A chunked body: the first chunk, then the last one 600 ms later, then the terminating chunk. The body is complete well after
  // 300 ms (the JSON body limit) and before 2500 ms (the upload limit).
  const head = POST_HEAD(base.port, { token, type: 'audio/mp4', length: 0 });
  const half = Math.floor(audio.length / 2);
  const chunk = (bytes) => `${bytes.length.toString(16)}\r\n${bytes.toString('latin1')}\r\n`;
  const response = await rawTls(base.port, { head, parts: [chunk(audio.subarray(0, half)), chunk(audio.subarray(half)), '0\r\n\r\n'], gapMs: 600,
    endDelayMs: 500 });
  assert.equal(response.status, 200);
  assert.match(response.text, new RegExp(TRANSCRIPT));
  assert.equal(stt.calls.length, 1);
  assert.equal(stt.calls[0].size > audio.length, true);
});

gatewayTest('a JSON POST body that stalls past the JSON body limit is 408 with the timeout text and closes the connection', async (t) => {
  const { request, pair } = await fixture(t, SCALED);
  const token = (await pair()).json.token;
  const response = await request('/phone/v1/threads/source%3Aid/open', { method: 'POST', token, body: '{"x":1}', headers: { 'content-length': '5000' } });
  assert.deepEqual([response.status, response.json], [408, { error: 'Request timed out.' }]);
  assert.equal(response.headers.connection, 'close');
});

gatewayTest('a voice upload slower than the upload limit gives the 408 upload text', async (t) => {
  const { voice, pair, base, stt } = await fixture(t, { ...SCALED, uploadMs: 400 });
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  const head = POST_HEAD(base.port, { token, type: 'audio/ogg', length: 10_000 });
  // One part, then a second half a second later: the upload limit ends it first.
  const response = await rawTls(base.port, { head, parts: ['a'.repeat(10), 'b'.repeat(10)], gapMs: 600 });
  assert.equal(response.status, 408);
  assert.match(response.text, /The upload took too long\./);
  assert.deepEqual(stt.calls, []);
});

gatewayTest('after a 413 for a body over 5 MiB the socket closes while the client still writes', async (t) => {
  const { voice, pair, base } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: 'http://127.0.0.1:8080/x' });
  const head = POST_HEAD(base.port, { token, type: 'audio/ogg', length: MAX_AUDIO_BYTES + 10_000 });
  const part = 'a'.repeat(64 * 1024);
  const parts = Array.from({ length: 120 }, () => part);
  const response = await rawTls(base.port, { head, parts, gapMs: 5 });
  assert.equal(response.status, 413);
  assert.match(response.text, /The recording is too long\./);
  assert.match(response.text, /connection: close/i);
  // The client saw `close` long before it wrote all 120 parts.
  assert.ok(response.written < parts.length, `wrote ${response.written} of ${parts.length}`);
});

gatewayTest('one multipart to the STT URL: file name by type, model auto, response_format json, the optional Bearer, text only', async (t) => {
  const { voice, pair, transcribe, stt, advance } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  const first = await transcribe(token, { type: 'audio/mp4', audio: audioOf('M4A') });
  assert.deepEqual(first.json, { text: TRANSCRIPT, cleaned: false });
  assert.equal(first.status, 200);
  assert.equal(first.headers['cache-control'], 'no-store');
  const call = stt.calls[0];
  assert.deepEqual([call.method, call.url, call.headers.authorization], ['POST', '/v1/audio/transcriptions', undefined]);
  const parts = multipart(call.raw, call.headers['content-type']);
  assert.deepEqual(parts.map((part) => part.name), ['file', 'model', 'response_format']);
  assert.deepEqual([parts[0].filename, parts[0].type, parts[0].data], ['voice.m4a', 'audio/mp4', audioOf('M4A')]);
  assert.deepEqual([parts[1].data.toString(), parts[2].data.toString()], ['auto', 'json']);
  assert.equal(call.headers.host, `127.0.0.1:${stt.port}`);
  // Ogg Opus: voice.ogg, and the saved key goes only as the Bearer header.
  await voice.update({ url: stt.url, key: 'own-key' });
  const second = await transcribe(token, { type: 'audio/ogg', audio: audioOf('OGG') });
  assert.deepEqual(second.json, { text: TRANSCRIPT, cleaned: false });
  const call2 = stt.calls[1];
  assert.equal(call2.headers.authorization, 'Bearer own-key');
  assert.deepEqual(multipart(call2.raw, call2.headers['content-type'])[0].filename, 'voice.ogg');
  assert.equal(call2.raw.toString('latin1').includes('own-key'), false);
  advance(60_000);
  assert.equal((await transcribe(token)).status, 200);
});

gatewayTest('every upstream failure is the fixed text: 503 busy, 502 for the rest, 3xx not followed, 64 KiB cap, no upstream text or header', async (t) => {
  let mode = 'ok';
  const extra = { 'x-upstream-private': 'SECRETHEADER' };
  const { voice, pair, transcribe, stt, advance } = await fixture(t, { reply: (request, response) => {
    const send = (code, body) => { response.writeHead(code, { 'content-type': 'application/json', ...extra }); response.end(body); };
    if (mode === 'busy') { send(503, '{"error":"no_account","detail":"ROUTERDETAIL"}'); return; }
    if (mode === 'redirect') { response.writeHead(302, { location: 'http://127.0.0.1:1/elsewhere' }); response.end('MOVED'); return; }
    if (mode === '404') { send(404, '{"error":"NOTFOUNDDETAIL"}'); return; }
    if (mode === '500') { send(500, '{"error":"SERVERDETAIL"}'); return; }
    if (mode === 'badjson') { send(200, 'not json at all'); return; }
    if (mode === 'notext') { send(200, '{"text":7,"other":"NO TEXT DETAIL"}'); return; }
    if (mode === 'big') { send(200, JSON.stringify({ text: 'x'.repeat(65 * 1024) })); return; }
    if (mode === 'blank') { send(200, JSON.stringify({ text: ' \u0000 ' })); return; }
    send(200, JSON.stringify({ text: 'OKTEXT', extra: 'IGNORED' }));
  } });
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  const check = async (which, status, error) => {
    mode = which;
    const response = await transcribe(token);
    assert.deepEqual([response.status, response.json], [status, { error }], which);
    for (const text of ['ROUTERDETAIL', 'NOTFOUNDDETAIL', 'SERVERDETAIL', 'NO TEXT DETAIL', 'SECRETHEADER', 'MOVED', 'x-upstream-private']) {
      assert.equal(response.text.includes(text), false, `${which}: ${text}`);
    }
    advance(60_000);
  };
  await check('busy', 503, 'Voice input is busy. Try again in a minute.');
  for (const which of ['redirect', '404', '500', 'badjson', 'notext', 'big']) await check(which, 502, 'Cannot turn the recording into text.');
  mode = 'redirect';
  const before = stt.calls.length;
  await transcribe(token);
  assert.equal(stt.calls.length, before + 1);
  advance(60_000);
  // A body above 64 KiB is a failure, as a missing text is; a blank text is 200 with "".
  mode = 'blank';
  const blank = await transcribe(token);
  assert.deepEqual([blank.status, blank.json], [200, { text: '', cleaned: false }]);
  mode = 'ok';
  const ok = await transcribe(token);
  assert.deepEqual(ok.json, { text: 'OKTEXT', cleaned: false });
  advance(60_000);
  // A refused connection is a 502 too.
  stt.server.closeAllConnections?.();
  const refused = await (async () => { mode = 'ok'; await new Promise((r) => stt.server.close(r)); return transcribe(token); })();
  assert.deepEqual([refused.status, refused.json], [502, { error: 'Cannot turn the recording into text.' }]);
});

gatewayTest('the upstream call ends at its timeout as a 502, and no redirect is followed', async (t) => {
  let hang = false;
  const { voice, pair, transcribe } = await fixture(t, { upstreamMs: 200, reply: (request, response) => {
    if (hang) return; // No reply: the deadline fires.
    response.end(JSON.stringify({ text: 'x' }));
  } });
  const token = (await pair()).json.token;
  await voice.update({ url: 'http://127.0.0.1:1/x' });
  const refused = await transcribe(token);
  assert.deepEqual([refused.status, refused.json], [502, { error: 'Cannot turn the recording into text.' }]);
  const stt = await (async () => {
    const server = http.createServer((request, response) => { if (!hang) response.end('{"text":"x"}'); });
    const port = await listen(server);
    t.after(() => close(server));
    return { url: `http://127.0.0.1:${port}/x` };
  })();
  await voice.update({ url: stt.url });
  hang = true;
  const timeout = await transcribe(token);
  assert.deepEqual([timeout.status, timeout.json], [502, { error: 'Cannot turn the recording into text.' }]);
  hang = false;
  assert.deepEqual((await transcribe(token)).json, { text: 'x', cleaned: false });
});

gatewayTest('the loopback twin has the same body rules and limits, and the gateway route cannot reach past its own', async (t) => {
  const { voice, pair, loopbackRequest, transcribe, gateway, stt, advance } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  // Both routes answer the same way for one recording.
  const twin = await loopbackRequest('/api/transcribe', { method: 'POST', body: audioOf('D'), headers: { 'content-type': 'audio/ogg' } });
  assert.deepEqual([twin.status, twin.json], [200, { text: TRANSCRIPT, cleaned: false }]);
  // The per-device rate is 6 in a sliding minute, shared by both routes.
  for (let i = 0; i < 6; i++) assert.equal((await transcribe(token)).status, 200);
  const limited = await transcribe(token);
  assert.deepEqual([limited.status, limited.json], [429, { error: 'Too many recordings. Try again in a minute.' }]);
  assert.equal((await loopbackRequest('/api/transcribe', { method: 'POST', body: audioOf('D'), headers: { 'content-type': 'audio/ogg', 'x-asb-phone-device-id': 'loopback' } })).status, 200);
  advance(59_000);
  assert.equal((await transcribe(token)).status, 429);
  advance(1_001);
  assert.equal((await transcribe(token)).status, 200);
  assert.equal(gateway.voiceReady(), true);
});

gatewayTest('one recording in flight per device is 409, and a second device is not held', async (t) => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const { voice, pair, transcribe, advance, stt, request } = await fixture(t, { reply: async (request, response) => {
    await gate;
    response.end(JSON.stringify({ text: 'slow' }));
  } });
  const token = (await pair()).json.token;
  const second = (await pair('Second phone')).json.token;
  await voice.update({ url: stt.url });
  const first = transcribe(token);
  await new Promise((resolve) => setTimeout(resolve, 50));
  const busy = await transcribe(token);
  assert.deepEqual([busy.status, busy.json], [409, { error: 'A recording is being transcribed.' }]);
  // Another device is not in flight, so it tries its own call (which waits on the same stub gate).
  const other = transcribe(second);
  release();
  assert.deepEqual((await first).json, { text: 'slow', cleaned: false });
  assert.deepEqual((await other).json, { text: 'slow', cleaned: false });
  assert.equal((await transcribe(token)).status, 200);
  advance(60_000);
});

gatewayTest('the gateway proxy timeout for this route is 90 s, and the route carries the device for the twin', async (t) => {
  assert.deepEqual([VOICE_PROXY_TIMEOUT_MS, UPSTREAM_TIMEOUT_MS, UPLOAD_TIMEOUT_MS, CLEANUP_TIMEOUT_MS], [90_000, 60_000, 60_000, 20_000]);
  const { pair, transcribe, voice, stt, gateway } = await fixture(t);
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  assert.deepEqual((await transcribe(token)).json, { text: TRANSCRIPT, cleaned: false });
  assert.equal(gateway.voiceReady(), true);
});

test('no audio bytes and no transcript text stay in the heap after the call', async (t) => {
  // The markers are made at run time from random bytes, so no source literal and no variable of this test holds them at the snapshot.
  // The whole call runs in a separate function: its frames, and the reply objects, are gone before the snapshot.
  const tag = () => `VOICEMARK${randomBytes(12).toString('hex')}`;
  const audioTag = tag();
  const textTag = tag();
  const { voice, pair, transcribe, stt } = await fixture(t, { reply: (request, response) =>
    response.end(JSON.stringify({ text: `${textTag} made-up speech` })) });
  const token = (await pair()).json.token;
  await voice.update({ url: stt.url });
  const record = async () => {
    const audio = Buffer.from(`${audioTag}-`.repeat(900));
    const reply = await transcribe(token, { type: 'audio/mp4', audio });
    return [reply.status, reply.json.cleaned, reply.json.text === `${textTag} made-up speech`];
  };
  assert.deepEqual(await record(), [200, false, true]);
  // The stub keeps its echo of the body; drop it before the snapshot.
  stt.calls.length = 0;
  const collect = () => {
    v8.setFlagsFromString('--expose-gc');
    const gc = vm.runInNewContext('gc');
    v8.setFlagsFromString('--no-expose-gc');
    gc({ type: 'major', execution: 'sync' });
    gc({ type: 'major', execution: 'sync' });
  };
  await delay(100);
  collect();
  const file = path.join(os.tmpdir(), `asb-voice-heap-${process.pid}.heapsnapshot`);
  t.after(() => rm(file, { force: true }));
  v8.writeHeapSnapshot(file);
  const { strings } = JSON.parse(await readFile(file, 'utf8'));
  // A plain substring search: a regexp would keep its last match in RegExpMatchInfo.
  assert.deepEqual(strings.filter((value) => value.includes(audioTag)), [], 'audio bytes stay in the heap');
  assert.deepEqual(strings.filter((value) => value.includes(textTag)), [], 'transcript text stays in the heap');
  collect();
});
