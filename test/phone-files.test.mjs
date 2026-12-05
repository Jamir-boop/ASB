import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { EventEmitter } from 'node:events';
import { lstat, mkdir, mkdtemp, readdir, readFile, rm, stat, symlink, writeFile } from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import tls from 'node:tls';
import v8 from 'node:v8';
import vm from 'node:vm';
import { AppSourceRegistry } from '../src/app-sources.mjs';
import { createAsbServer } from '../src/asb-server.mjs';
import { parseClaudeChat, readClaudeChat, validChatReply } from '../src/claude-chat.mjs';
import { createPhoneFiles, decodeFileName, FILE_IN_FLIGHT, FILE_MISSING, FILE_TOO_LARGE, FILES_PROXY_TIMEOUT_MS,
  FOLDER_CAP_BYTES, FOLDER_CAP_COUNT, FOLDER_FULL, formatAttachmentSize, INVALID_FILE, MAX_FILE_BYTES, readFileBody, safeFileName,
  SENT_TTL_MS, TOO_MANY_FILES, UNSENT_TTL_MS, UPLOAD_SLOW, UPLOAD_TIMEOUT_MS } from '../src/phone-files.mjs';
import { createPhoneGateway, phoneSettingsPath } from '../src/phone-gateway.mjs';
import { createClaudeQuestions } from '../src/claude-questions.mjs';
import { CLAUDE_QUESTION, NEXT_STEP, createSwitchboardServer } from '../src/switchboard.mjs';
import { fileTls, gatewayEnv } from './phone-tls.mjs';

let hasOpenSsl = true;
try { execFileSync('openssl', ['version'], { stdio: 'ignore' }); } catch { hasOpenSsl = false; }
const gatewayTest = (name, run) => test(name, { skip: hasOpenSsl ? false : 'openssl is not on PATH.' }, run);
const loopback = () => [{ address: '127.0.0.1', interface: 'lo', kind: 'lan' }];
const posix = process.platform !== 'win32';
// Minimal valid 1x1 PNG header + bytes (made-up test fixture, never real user data).
const TINY_PNG = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
]);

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

const certificate = fileTls('asb-files-tls-');

async function storage(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-files-test-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = {
    HOME: home,
    XDG_CONFIG_HOME: path.join(home, 'config'),
    XDG_STATE_HOME: path.join(home, 'state'),
    XDG_RUNTIME_DIR: path.join(home, 'runtime'),
  };
  const settingsPath = phoneSettingsPath(env);
  return {
    home,
    env: gatewayEnv(env),
    settingsPath,
    messagePath: path.join(path.dirname(settingsPath), 'phone-message.json'),
    filesDir: path.join(env.XDG_STATE_HOME, 'asb', 'phone-files'),
    tlsDir: certificate.dir,
  };
}

async function fixture(t, {
  enable = true,
  uploadMs,
  folderCapBytes,
  writeFileBytes = null,
  threads = null,
  claudeQuestions = null,
  deliver = null,
  relayRunning = true,
  bindOk = true,
} = {}) {
  const store = await storage(t);
  const port = await freePort();
  let clock = 1_000_000_000;
  const now = () => clock;
  const files = createPhoneFiles({
    dir: store.filesDir,
    now,
    ...(uploadMs ? { uploadMs } : {}),
    ...(folderCapBytes ? { folderCapBytes } : {}),
    ...(writeFileBytes ? { writeFileBytes } : {}),
    sweepIntervalMs: 0,
  });
  const gateway = createPhoneGateway({
    localPort: port,
    asbVersion: '1.19.0',
    ...store,
    hostName: 'files PC',
    now,
    listAddresses: loopback,
    files,
  });
  const delivered = [];
  const defaultThreads = threads ?? [{
    id: 'claude-desktop-code:local-1',
    provider: 'claude-desktop-code',
    surface: 'app',
    remote: false,
    reference: 'asb:1/m/s/t/claude:local-1',
    canMessage: true,
    canAttach: true,
  }, {
    id: 'm:bbbbbbbbbbbbbbbb:claude-desktop-code:remote-1',
    provider: 'claude-desktop-code',
    surface: 'app',
    remote: true,
    machineId: 'b'.repeat(16),
    canMessage: true,
  }];
  const machineRelay = {
    running: () => relayRunning,
    deliverBoundPhone: async (binding, sender, message) => {
      delivered.push({ binding, sender, message });
      return deliver ? deliver(binding, sender, message) : { outcome: 'submitted' };
    },
  };
  const server = createAsbServer({
    sourceToken: 'files-token',
    phoneGateway: gateway,
    claudeQuestions,
    answerEnabled: gateway.answerReady,
    approveEnabled: gateway.approveReady,
    messageReady: () => gateway.messageReady() === true,
    sendTextReady: () => gateway.sendTextReady() === true,
    machineRelay,
    relayRunning: () => relayRunning,
    bindMemberTarget: async () => (bindOk ? { ok: true, binding: { target: 'local-1' } } : { ok: false }),
    scannedMachineId: () => 'a'.repeat(16),
    now,
    loadDashboard: async () => ({ providers: [], threads: defaultThreads }),
  });
  await new Promise((resolve) => server.listen(port, '127.0.0.1', resolve));
  await gateway.start();
  const base = { enabled: true, bindAddresses: ['127.0.0.1'], port: await freePort() };
  if (enable) await gateway.updateSettings({ ...base, sendText: true, message: true });
  const request = (route, { method = 'GET', token, body, headers = {}, host = '127.0.0.1' } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const client = https.request({
      host, port: base.port, path: route, method, rejectUnauthorized: false, agent: false,
      headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers },
    }, (response) => {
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
  const loopbackRequest = (route, { method = 'GET', body, headers = {} } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
    const client = http.request({
      host: '127.0.0.1', port, path: route, method, agent: false,
      headers: { host: `127.0.0.1:${port}`, ...(method === 'POST' ? { origin: `http://127.0.0.1:${port}` } : {}), ...headers },
    }, (response) => {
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
  const upload = (token, { name = 'photo.png', data = TINY_PNG, headers = {} } = {}) => request('/phone/v1/files', {
    method: 'POST',
    token,
    body: data,
    headers: { 'content-type': 'application/octet-stream', 'x-asb-file-name': encodeURIComponent(name), ...headers },
  });
  t.after(async () => {
    try { await gateway.stop(); } finally {
      try { await close(server); } finally { await rm(store.home, { recursive: true, force: true }); }
    }
  });
  return {
    ...store, gateway, files, server, port, base, delivered, request, loopbackRequest, pair, upload,
    setNow: (value) => { clock = value; },
    advance: (amount) => { clock += amount; },
  };
}

function rawTls(port, { head, parts = [], abortAfterParts = false }) {
  return new Promise((resolve) => {
    const result = { status: null, text: '', error: '' };
    const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false }, async () => {
      socket.write(head);
      for (const part of parts) {
        if (socket.destroyed) break;
        if (!socket.write(part)) await new Promise((r) => socket.once('drain', r));
      }
      if (abortAfterParts) {
        await delay(20);
        socket.destroy();
      }
    });
    socket.on('data', (chunk) => {
      result.text += chunk.toString('utf8');
      const m = /^HTTP\/1\.\d (\d{3})/.exec(result.text);
      if (m) result.status = Number(m[1]);
    });
    socket.on('error', (error) => { result.error = error.code || error.message; });
    socket.on('close', () => resolve(result));
  });
}

test('safeFileName and decodeFileName handle ../, absolute path, NUL, trailing dot, CON.txt, and 300 characters', () => {
  assert.equal(safeFileName('../secret.png'), 'secret.png');
  assert.equal(safeFileName('../../dir/sub/pic.JPG'), 'pic.jpg');
  assert.equal(safeFileName('../'), 'file.bin');
  assert.equal(safeFileName('..'), 'file.bin');
  assert.equal(safeFileName('/etc/passwd'), 'file.bin');
  assert.equal(safeFileName('/abs/path/notes.txt'), 'notes.txt');
  assert.equal(safeFileName('C:\\Users\\demo\\doc.pdf'), 'doc.pdf');
  assert.equal(safeFileName('bad\x00name.png'), 'badname.png');
  assert.equal(safeFileName('\x00.png'), 'file.bin');
  assert.equal(safeFileName('NUL.txt'), 'file.txt');
  assert.equal(safeFileName('note.txt.'), 'note.txt');
  assert.equal(safeFileName('note..txt'), 'note.txt');
  assert.equal(safeFileName('note.txt   '), 'note.txt');
  assert.equal(safeFileName('note.'), 'file.bin');
  assert.equal(safeFileName('CON.txt'), 'file.txt');
  assert.equal(safeFileName('prn.md'), 'file.md');
  assert.equal(safeFileName('aux.json'), 'file.json');
  assert.equal(safeFileName('COM1.log'), 'file.log');
  assert.equal(safeFileName('lpt9.zip'), 'file.zip');
  assert.equal(safeFileName('con.extra.png'), 'file.png');
  assert.equal(safeFileName(`${'a'.repeat(300)}.txt`), `${'a'.repeat(100)}.txt`);
  assert.equal(safeFileName(`${'😀'.repeat(120)}.png`), `${'😀'.repeat(100)}.png`);
  assert.equal(safeFileName('.hidden.png'), 'hidden.png');
  assert.equal(safeFileName('a:*?"<>|b.csv'), 'ab.csv');
  assert.equal(safeFileName('script.sh'), 'file.bin');
  assert.equal(safeFileName('archive.exe'), 'file.bin');
  // Unicode bidi controls U+202A-U+202E and U+2066-U+2069 are stripped.
  assert.equal(safeFileName('photo\u202egnp.exe'), 'file.bin');
  assert.equal(safeFileName('photo\u202egnp.png'), 'photognp.png');
  assert.equal(safeFileName('report\u2066draft\u2069.pdf'), 'reportdraft.pdf');
  assert.equal(safeFileName('\u2067rtl\u2068fsi\u2069.txt'), 'rtlfsi.txt');
  assert.equal(safeFileName('a\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069b.md'), 'ab.md');
  for (const ext of ['png', 'jpg', 'jpeg', 'webp', 'gif', 'heic', 'pdf', 'txt', 'md', 'json', 'csv', 'log', 'zip']) {
    assert.equal(safeFileName(`sample.${ext.toUpperCase()}`), `sample.${ext}`);
  }
  assert.equal(decodeFileName(encodeURIComponent('photo.png')), 'photo.png');
  assert.equal(decodeFileName(''), null);
  assert.equal(decodeFileName('%FF'), null);
  assert.equal(decodeFileName('%C0%AF'), null);
  assert.equal(decodeFileName('%2'), null);
  assert.equal(decodeFileName('a'.repeat(256)), null);
  assert.equal(decodeFileName(encodeURIComponent('a'.repeat(300))), null);
  assert.equal(decodeFileName('%61'.repeat(350)), null); // > 1024 raw bytes
  assert.equal(formatAttachmentSize(100), '1 KB');
  assert.equal(formatAttachmentSize(2048), '2 KB');
  assert.equal(formatAttachmentSize(1.5 * 1024 * 1024), '1.5 MB');
});

test('readFileBody rejects false Content-Length (too short and too long), >10 MiB, empty, and invalid header', async () => {
  const fakeReq = (headers) => Object.assign(new EventEmitter(), { headers, complete: true });
  // False Content-Length: too short (declares 5, emits 20 bytes).
  const tooShort = fakeReq({ 'x-asb-file-name': 'a.txt', 'content-length': '5' });
  const shortPromise = readFileBody(tooShort);
  tooShort.emit('data', Buffer.from('01234567890123456789'));
  await assert.rejects(shortPromise, { statusCode: 400, message: INVALID_FILE });

  // False Content-Length: too long (declares 50, ends at 5 bytes).
  const tooLong = fakeReq({ 'x-asb-file-name': 'a.txt', 'content-length': '50' });
  const longPromise = readFileBody(tooLong);
  tooLong.emit('data', Buffer.from('12345'));
  tooLong.emit('end');
  await assert.rejects(longPromise, { statusCode: 400, message: INVALID_FILE });

  // Declared 10 MiB + 1 byte refused immediately.
  const over = fakeReq({ 'x-asb-file-name': 'a.txt', 'content-length': String(MAX_FILE_BYTES + 1) });
  await assert.rejects(readFileBody(over), { statusCode: 413, message: FILE_TOO_LARGE });

  // Declared 0 refused immediately.
  const zero = fakeReq({ 'x-asb-file-name': 'a.txt', 'content-length': '0' });
  await assert.rejects(readFileBody(zero), { statusCode: 400, message: INVALID_FILE });

  // Streamed > 10 MiB without Content-Length refused during read.
  const streamedOver = fakeReq({ 'x-asb-file-name': 'a.txt' });
  const streamedPromise = readFileBody(streamedOver, { maxBytes: 16 });
  streamedOver.emit('data', Buffer.alloc(10, 1));
  streamedOver.emit('data', Buffer.alloc(7, 1));
  await assert.rejects(streamedPromise, { statusCode: 413, message: FILE_TOO_LARGE });

  // Slow upload timeout -> 408. The upload timer is unref'd and this fake request has no socket, so a ref'd timer stands in
  // for the request socket; without it the loop empties and the Node 20/22 test runner cancels the rest of the file.
  const slow = fakeReq({ 'x-asb-file-name': 'a.txt' });
  const socketStandIn = setTimeout(() => {}, 1000);
  await assert.rejects(readFileBody(slow, { uploadMs: 30 }), { statusCode: 408, message: UPLOAD_SLOW });
  clearTimeout(socketStandIn);
});

test('symlink planted as an ID folder or as phone-files itself is never followed by sweep or deleteAll', {
  skip: !posix ? 'POSIX symlinks only.' : false,
}, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-sym-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const outsideDir = path.join(root, 'outside');
  await mkdir(outsideDir, { mode: 0o700 });
  const canary = path.join(outsideDir, 'canary.txt');
  await writeFile(canary, 'do-not-delete');

  // Case 1: symlink planted as a 32-hex ID folder inside phone-files.
  const dir1 = path.join(root, 'phone-files-1');
  let clock = 10_000_000;
  const store1 = createPhoneFiles({ dir: dir1, now: () => clock, sweepIntervalMs: 0 });
  const up = await store1.receive({ deviceId: 'dev1', rawName: 'ok.txt', data: Buffer.from('hello') });
  assert.equal(up.status, 200);
  const symId = 'a'.repeat(32);
  await symlink(outsideDir, path.join(dir1, symId));
  await writeFile(path.join(dir1, 'unrelated.txt'), 'keep');
  clock += UNSENT_TTL_MS + 1000;
  await store1.sweep();
  assert.equal(await readFile(canary, 'utf8'), 'do-not-delete');
  assert.equal((await lstat(path.join(dir1, symId))).isSymbolicLink(), true);
  assert.equal(await readFile(path.join(dir1, 'unrelated.txt'), 'utf8'), 'keep');
  await store1.deleteAll();
  assert.equal(await readFile(canary, 'utf8'), 'do-not-delete');
  assert.equal((await lstat(path.join(dir1, symId))).isSymbolicLink(), true);
  assert.equal(await readFile(path.join(dir1, 'unrelated.txt'), 'utf8'), 'keep');

  // Case 2: symlink planted as phone-files itself.
  const dir2 = path.join(root, 'phone-files-sym');
  await symlink(outsideDir, dir2);
  const store2 = createPhoneFiles({ dir: dir2, now: () => clock, sweepIntervalMs: 0 });
  await store2.sweep();
  assert.equal(await readFile(canary, 'utf8'), 'do-not-delete');
  assert.deepEqual(await store2.status(), { count: 0, bytes: 0 });
  assert.deepEqual(await store2.deleteAll(), { count: 0, bytes: 0 });
  assert.equal(await readFile(canary, 'utf8'), 'do-not-delete');
  const refused = await store2.receive({ deviceId: 'dev1', rawName: 'x.txt', data: Buffer.from('hi') });
  assert.equal(refused.status, 507);
  assert.equal(await readFile(canary, 'utf8'), 'do-not-delete');
});

test('sweep with fake time deletes unsent files at 10 minutes, sent files at 7 days, and touches nothing else', async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-sweep-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const dir = path.join(root, 'phone-files');
  let clock = 1_700_000_000_000;
  const store = createPhoneFiles({ dir, now: () => clock, sweepIntervalMs: 0 });
  const unsent = await store.receive({ deviceId: 'd1', rawName: 'unsent.txt', data: Buffer.from('unsent') });
  const sent = await store.receive({ deviceId: 'd1', rawName: 'sent.png', data: TINY_PNG });
  assert.equal(unsent.status, 200);
  assert.equal(sent.status, 200);
  // Plant an unrelated entry that is not a 32-hex folder.
  await writeFile(path.join(dir, 'other-file.txt'), 'stay');
  const claim = await store.claimForSend('d1', [sent.body.fileId]);
  assert.equal(claim.ok, true);
  await claim.markUsed();

  // At 9m 59s: both files stay.
  clock += UNSENT_TTL_MS - 1_000;
  await store.sweep();
  assert.deepEqual(await store.status(), { count: 2, bytes: 6 + TINY_PNG.length });

  // At 10m: unsent is deleted, sent stays.
  clock += 1_000;
  await store.sweep();
  assert.deepEqual(await store.status(), { count: 1, bytes: TINY_PNG.length });
  assert.equal(await stat(path.join(dir, unsent.body.fileId)).catch(() => null), null);

  // At 6d 23h 59m: sent stays (even across a fresh restarted store instance!).
  clock += SENT_TTL_MS - UNSENT_TTL_MS - 60_000;
  const restarted = createPhoneFiles({ dir, now: () => clock, sweepIntervalMs: 0 });
  await restarted.sweep();
  assert.deepEqual(await restarted.status(), { count: 1, bytes: TINY_PNG.length });

  // At 7d after send: sent is deleted; unrelated file untouched.
  clock += 60_000;
  await restarted.sweep();
  assert.deepEqual(await restarted.status(), { count: 0, bytes: 0 });
  assert.equal(await readFile(path.join(dir, 'other-file.txt'), 'utf8'), 'stay');
});

test('folder cap evicts oldest sent files, spares fresh unsent files, and returns 507 when full or ENOSPC', async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-cap-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  let clock = 1_700_000_000_000;
  const dir = path.join(root, 'phone-files');
  const store = createPhoneFiles({ dir, now: () => clock, folderCapBytes: 100, sweepIntervalMs: 0 });
  assert.equal(FOLDER_CAP_BYTES, 200 * 1024 * 1024);

  // Upload 60 B and mark sent; upload 40 B unsent.
  const first = await store.receive({ deviceId: 'd1', rawName: 'old.txt', data: Buffer.alloc(60, 0x41) });
  assert.equal(first.status, 200);
  const c1 = await store.claimForSend('d1', [first.body.fileId]);
  await c1.markUsed();
  clock += 1_000;
  const freshUnsent = await store.receive({ deviceId: 'd1', rawName: 'fresh.txt', data: Buffer.alloc(40, 0x42) });
  assert.equal(freshUnsent.status, 200);

  // Uploading 50 B evicts the oldest sent file (60 B) and keeps the fresh unsent file (40 B).
  clock += 1_000;
  const third = await store.receive({ deviceId: 'd1', rawName: 'third.txt', data: Buffer.alloc(50, 0x43) });
  assert.equal(third.status, 200);
  assert.equal(await stat(path.join(dir, first.body.fileId)).catch(() => null), null);
  assert.ok(await stat(path.join(dir, freshUnsent.body.fileId)));

  // Now folder has 40 B + 50 B = 90 B, BOTH fresh unsent (<10 min): uploading 20 B must NOT evict them -> 507.
  const full = await store.receive({ deviceId: 'd1', rawName: 'overflow.txt', data: Buffer.alloc(20, 0x44) });
  assert.deepEqual(full, { status: 507, body: { error: FOLDER_FULL } });

  // Simulated ENOSPC removes partial file/dir and returns 507.
  const enospcDir = path.join(root, 'enospc');
  const fullStore = createPhoneFiles({
    dir: enospcDir,
    now: () => clock,
    sweepIntervalMs: 0,
    writeFileBytes: async ({ tmpPath }) => {
      await writeFile(tmpPath, 'partial');
      throw Object.assign(new Error('No space left on device'), { code: 'ENOSPC' });
    },
  });
  const diskFull = await fullStore.receive({ deviceId: 'd1', rawName: 'a.txt', data: Buffer.from('abc') });
  assert.deepEqual(diskFull, { status: 507, body: { error: FOLDER_FULL } });
  assert.deepEqual(await readdir(enospcDir), []);
});

test('folder count cap evicts oldest sent folders first, spares fresh unsent uploads, and returns 507 when full', async (t) => {
  assert.equal(FOLDER_CAP_COUNT, 2000);
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-count-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  let clock = 1_700_000_000_000;
  const dir = path.join(root, 'phone-files');
  const store = createPhoneFiles({ dir, now: () => clock, folderCapCount: 3, sweepIntervalMs: 0 });

  const u1 = await store.receive({ deviceId: 'd1', rawName: '1.txt', data: Buffer.from('1') });
  clock += 1_000;
  const u2 = await store.receive({ deviceId: 'd1', rawName: '2.txt', data: Buffer.from('2') });
  clock += 1_000;
  const u3 = await store.receive({ deviceId: 'd1', rawName: '3.txt', data: Buffer.from('3') });
  assert.deepEqual([u1.status, u2.status, u3.status], [200, 200, 200]);

  // All 3 are fresh unsent (<10 min): 4th upload returns 507 and deletes nothing.
  const full1 = await store.receive({ deviceId: 'd1', rawName: '4.txt', data: Buffer.from('4') });
  assert.deepEqual(full1, { status: 507, body: { error: FOLDER_FULL } });
  assert.equal((await store.status()).count, 3);

  // Mark u2 sent earlier than u1 so u2 is the oldest SENT folder even though u1 was uploaded first.
  const c2 = await store.claimForSend('d1', [u2.body.fileId]);
  assert.equal(c2.ok, true);
  await c2.markUsed();
  clock += 1_000;
  const c1 = await store.claimForSend('d1', [u1.body.fileId]);
  assert.equal(c1.ok, true);
  await c1.markUsed();

  // 4th upload evicts u2 (oldest sent), sparing u1 (newer sent) and u3 (fresh unsent).
  clock += 1_000;
  const u4 = await store.receive({ deviceId: 'd1', rawName: '4.txt', data: Buffer.from('4') });
  assert.equal(u4.status, 200);
  assert.equal(await stat(path.join(dir, u2.body.fileId)).catch(() => null), null);
  assert.ok(await stat(path.join(dir, u1.body.fileId)));
  assert.ok(await stat(path.join(dir, u3.body.fileId)));

  // 5th upload evicts u1 (remaining sent), sparing fresh unsent u3 and u4.
  clock += 1_000;
  const u5 = await store.receive({ deviceId: 'd1', rawName: '5.txt', data: Buffer.from('5') });
  assert.equal(u5.status, 200);
  assert.equal(await stat(path.join(dir, u1.body.fileId)).catch(() => null), null);
  assert.ok(await stat(path.join(dir, u3.body.fileId)));
  assert.ok(await stat(path.join(dir, u4.body.fileId)));

  // 6th upload sees 3 fresh unsent folders (u3, u4, u5) -> 507.
  const full2 = await store.receive({ deviceId: 'd1', rawName: '6.txt', data: Buffer.from('6') });
  assert.deepEqual(full2, { status: 507, body: { error: FOLDER_FULL } });
  assert.equal((await store.status()).count, 3);
});

test('claimForSend refuses duplicate IDs in one call and claims nothing', async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-dup-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const store = createPhoneFiles({ dir: path.join(root, 'phone-files'), sweepIntervalMs: 0 });
  const a = await store.receive({ deviceId: 'd1', rawName: 'a.txt', data: Buffer.from('a') });
  const b = await store.receive({ deviceId: 'd1', rawName: 'b.txt', data: Buffer.from('b') });
  assert.deepEqual([a.status, b.status], [200, 200]);

  assert.deepEqual(await store.claimForSend('d1', [a.body.fileId, a.body.fileId]), { ok: false });
  assert.deepEqual(await store.claimForSend('d1', [a.body.fileId, b.body.fileId, a.body.fileId]), { ok: false });

  // Nothing was claimed by the refused duplicate calls, so a valid claim succeeds right away.
  const ok = await store.claimForSend('d1', [a.body.fileId, b.body.fileId]);
  assert.equal(ok.ok, true);
  assert.equal(ok.files.length, 2);
  ok.release();
});

gatewayTest('gateway rejects a second large body from the same device with 409 before reading it, allows another device, and clears the mark', async (t) => {
  const store = await storage(t);
  let fileReadCalls = 0;
  let firstFileEntered;
  const firstFileReady = new Promise((resolve) => { firstFileEntered = resolve; });

  const realFiles = createPhoneFiles({ dir: store.filesDir, sweepIntervalMs: 0 });
  const files = {
    ...realFiles,
    readBody: (req) => {
      if (req.socket?.encrypted) {
        fileReadCalls += 1;
        if (fileReadCalls === 1) firstFileEntered();
      }
      return realFiles.readBody(req);
    },
  };
  const localPort = await freePort();
  const gateway = createPhoneGateway({
    localPort,
    asbVersion: '1.19.0',
    ...store,
    hostName: 'flight PC',
    listAddresses: loopback,
    files,
  });
  const server = createAsbServer({
    sourceToken: 'flight-token',
    phoneGateway: gateway,
    messageReady: () => gateway.messageReady() === true,
    sendTextReady: () => gateway.sendTextReady() === true,
    loadDashboard: async () => ({ providers: [], threads: [] }),
  });
  await new Promise((resolve) => server.listen(localPort, '127.0.0.1', resolve));
  await gateway.start();
  const gwPort = await freePort();
  await gateway.updateSettings({ enabled: true, bindAddresses: ['127.0.0.1'], port: gwPort, sendText: true, message: true });
  t.after(async () => {
    try { await gateway.stop(); } finally { await close(server); }
  });

  const gwReq = (route, { method = 'GET', token, body, headers = {} } = {}) => new Promise((resolve, reject) => {
    const raw = body === undefined ? undefined : Buffer.isBuffer(body) || typeof body === 'string' ? body : JSON.stringify(body);
    const client = https.request({
      host: '127.0.0.1', port: gwPort, path: route, method, rejectUnauthorized: false, agent: false,
      headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers },
    }, (response) => {
      const chunks = [];
      response.on('data', (chunk) => chunks.push(chunk));
      response.on('end', () => {
        const text = Buffer.concat(chunks).toString();
        resolve({ status: response.statusCode, text, json: text.startsWith('{') ? JSON.parse(text) : null });
      });
    });
    client.on('error', reject);
    client.end(raw);
  });
  const pairDevice = async (name) => {
    const info = await gateway.createPairing();
    const code = new URL(info.uri).searchParams.get('c');
    return (await gwReq('/phone/v1/pair', { method: 'POST', body: { code, deviceName: name } })).json.token;
  };
  const openRaw = (head) => new Promise((resolve) => {
    let text = '';
    const socket = tls.connect({ host: '127.0.0.1', port: gwPort, rejectUnauthorized: false }, () => {
      socket.write(head);
      resolve({ socket, done });
    });
    const done = new Promise((finish) => {
      socket.on('data', (chunk) => { text += chunk.toString('utf8'); });
      socket.on('error', () => {});
      socket.on('close', () => {
        const m = /^HTTP\/1\.\d (\d{3})/.exec(text);
        finish({ status: m ? Number(m[1]) : null, text });
      });
    });
  });

  const tokenA = await pairDevice('Phone A');
  const tokenB = await pairDevice('Phone B');

  // 1) /phone/v1/files: open first body from Phone A (declared 2000 bytes, only 4 sent so body stays open).
  const fileOpen = await openRaw(
    `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${gwPort}\r\nAuthorization: Bearer ${tokenA}\r\n`
    + `X-ASB-File-Name: first.png\r\nContent-Length: 2000\r\nConnection: close\r\n\r\n1234`,
  );
  await firstFileReady;
  assert.equal(fileReadCalls, 1);

  // Second /phone/v1/files from Phone A sends ONLY headers (5 MiB declared, 0 body bytes) -> gets 409 immediately, readBody never called.
  const fileSecond = await openRaw(
    `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${gwPort}\r\nAuthorization: Bearer ${tokenA}\r\n`
    + `X-ASB-File-Name: second.png\r\nContent-Length: 5000000\r\nConnection: close\r\n\r\n`,
  );
  const fileSecondRes = await fileSecond.done;
  assert.equal(fileSecondRes.status, 409);
  assert.ok(fileSecondRes.text.includes(FILE_IN_FLIGHT));
  assert.equal(fileReadCalls, 1);

  // Phone B is NOT blocked while Phone A's file body is still open.
  const phoneBFile = await gwReq('/phone/v1/files', {
    method: 'POST', token: tokenB, body: TINY_PNG, headers: { 'x-asb-file-name': 'other.png' },
  });
  assert.equal(phoneBFile.status, 200);
  assert.equal(fileReadCalls, 2);

  // Close Phone A's first request -> mark clears -> Phone A can upload again.
  fileOpen.socket.destroy();
  await fileOpen.done;
  await delay(30);
  const phoneAAfterFile = await gwReq('/phone/v1/files', {
    method: 'POST', token: tokenA, body: TINY_PNG, headers: { 'x-asb-file-name': 'after.png' },
  });
  assert.equal(phoneAAfterFile.status, 200);
});

gatewayTest('upload cut at 9 MiB leaves no file, 10 MiB + 1 byte gives 413, false Content-Length fails cleanly', async (t) => {
  const { pair, base, files, filesDir, request } = await fixture(t);
  const token = (await pair()).json.token;

  // Upload cut at 9 MiB over raw TLS socket -> no file kept on disk.
  const nineMib = Buffer.alloc(9 * 1024 * 1024, 0x58);
  const headCut = `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${base.port}\r\nAuthorization: Bearer ${token}\r\n`
    + `X-ASB-File-Name: big.png\r\nContent-Length: ${9 * 1024 * 1024 + 4096}\r\nConnection: close\r\n\r\n`;
  await rawTls(base.port, { head: headCut, parts: [nineMib], abortAfterParts: true });
  await delay(50);
  assert.deepEqual(await files.status(), { count: 0, bytes: 0 });
  assert.equal(await stat(filesDir).catch(() => null), null);

  // 10 MiB + 1 byte with Content-Length -> 413 immediately, no file kept.
  const headOver = `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${base.port}\r\nAuthorization: Bearer ${token}\r\n`
    + `X-ASB-File-Name: over.png\r\nContent-Length: ${MAX_FILE_BYTES + 1}\r\nConnection: close\r\n\r\n`;
  const overRes = await rawTls(base.port, { head: headOver });
  assert.equal(overRes.status, 413);
  assert.ok(overRes.text.includes(FILE_TOO_LARGE));
  assert.deepEqual(await files.status(), { count: 0, bytes: 0 });

  // 10 MiB + 1 byte chunked (no Content-Length) -> 413, no file kept.
  const chunk = Buffer.alloc(1024 * 1024, 0x61);
  const chunkHeader = `${chunk.length.toString(16)}\r\n`;
  const parts = [];
  for (let i = 0; i < 10; i += 1) parts.push(Buffer.from(chunkHeader), chunk, Buffer.from('\r\n'));
  parts.push(Buffer.from('1\r\nZ\r\n0\r\n\r\n'));
  const headChunked = `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${base.port}\r\nAuthorization: Bearer ${token}\r\n`
    + `X-ASB-File-Name: chunked.png\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n`;
  const chunkedRes = await rawTls(base.port, { head: headChunked, parts });
  assert.equal(chunkedRes.status, 413);
  assert.ok(chunkedRes.text.includes(FILE_TOO_LARGE));
  assert.deepEqual(await files.status(), { count: 0, bytes: 0 });

  // False Content-Length (too long: declares 10000, sends 100, closes) -> no file kept.
  const headLong = `POST /phone/v1/files HTTP/1.1\r\nHost: 127.0.0.1:${base.port}\r\nAuthorization: Bearer ${token}\r\n`
    + `X-ASB-File-Name: short.txt\r\nContent-Length: 10000\r\nConnection: close\r\n\r\n`;
  await rawTls(base.port, { head: headLong, parts: [Buffer.alloc(100, 0x41)], abortAfterParts: true });
  await delay(50);
  assert.deepEqual(await files.status(), { count: 0, bytes: 0 });

  // Header > 1024 bytes refused by gateway before proxy (400).
  const longHeader = await request('/phone/v1/files', {
    method: 'POST', token, body: Buffer.from('ok'),
    headers: { 'x-asb-file-name': '%61'.repeat(350) },
  });
  assert.deepEqual([longHeader.status, longHeader.json], [400, { error: INVALID_FILE }]);
  assert.equal(FILES_PROXY_TIMEOUT_MS, 90_000);
  assert.equal(UPLOAD_TIMEOUT_MS, 60_000);
});

gatewayTest('voice input is gone: the transcribe and voice routes are 404, and no reply has a voice flag', async (t) => {
  const { pair, request, loopbackRequest } = await fixture(t);
  const token = (await pair()).json.token;
  const source = { 'x-asb-source-token': 'files-token' };
  const audio = { 'content-type': 'audio/mp4' };
  for (const [route, body, headers] of [['/api/transcribe', Buffer.from('fake-audio'), audio],
    ['/api/phone/voice', JSON.stringify({ url: 'http://127.0.0.1:8080/stt' }), { 'content-type': 'application/json' }]]) {
    const reply = await loopbackRequest(route, { method: 'POST', body, headers: { ...source, ...headers } });
    assert.deepEqual([reply.status, reply.json], [404, { error: 'Route is not available in ASB.' }], route);
  }
  const phone = await request('/phone/v1/transcribe', { method: 'POST', token, body: Buffer.from('fake-audio'), headers: audio });
  assert.deepEqual([phone.status, phone.json], [404, { error: 'Route is not available.' }]);
  // A 1.20.0 phone app shows its mic only when hello has `transcribe: true`; the new PC never sends the key.
  const hello = await request('/phone/v1/hello', { token });
  assert.equal(hello.status, 200);
  assert.equal(Object.hasOwn(hello.json, 'transcribe'), false);
  const status = await loopbackRequest('/api/phone', { headers: source });
  assert.equal(status.status, 200);
  assert.equal(Object.hasOwn(status.json, 'voice'), false);
});

gatewayTest('device rights govern phone and loopback actions and what the phone UI receives', async (t) => {
  const claudeQuestions = createClaudeQuestions();
  const questions = [{ header: 'Choice', question: 'Choose one?', options: ['A', 'B'].map((label) => ({ label, description: '' })), multiSelect: false }];
  const slot = { provider: 'claude', sessionKey: 'synthetic' };
  const question = claudeQuestions.open({ ...slot, questions });
  const approval = claudeQuestions.open({ ...slot, approval: { kind: 'tool', title: 'Allow?', display: [], note: false } });
  const row = { id: 'question', provider: 'claude-desktop-code', surface: 'app', canMessage: true,
    reference: 'asb:1/m/s/t/claude:local-1', [CLAUDE_QUESTION]: claudeQuestions.openRecords() };
  const next = { id: 'next', provider: row.provider, surface: row.surface, reference: row.reference,
    [NEXT_STEP]: { kind: 'next-step', requestId: 'f'.repeat(32), questions, ask: 'Choose one?', live: true, appActions: [] } };
  const { pair, upload, request, loopbackRequest, gateway, base, delivered } = await fixture(t, { claudeQuestions, threads: [row, next] });
  const global = { ...base, sendText: true, answer: true, approve: true, message: true };
  await gateway.updateSettings(global);
  const { token, deviceId } = (await pair('Restricted')).json;
  const other = (await pair('Unrestricted')).json;
  const source = { 'x-asb-source-token': 'files-token' };
  const device = { 'x-asb-phone-device-id': deviceId };
  const permissions = `/api/phone/devices/${deviceId}/permissions`;
  const all = { answer: true, approve: true, message: true };
  const set = (flags, headers = source) => loopbackRequest(permissions, { method: 'POST', body: { ...all, ...flags }, headers });
  const status = (await loopbackRequest('/api/phone', { headers: source })).json;
  const flags = ({ answer, approve, message }) => ({ answer, approve, message });
  assert.deepEqual(status.devices.map(flags), [all, all]);
  assert.equal((await set({ answer: false }, {})).status, 403);
  for (const body of [{ answer: true }, { ...all, approve: 1 }, { ...all, extra: true }]) {
    assert.equal((await loopbackRequest(permissions, { method: 'POST', body, headers: source })).status, 400);
  }
  assert.equal((await request(permissions, { method: 'POST', token, body: all })).status, 404);
  const put = (route, body, headers = {}) => request(`/phone/v1${route}`, { method: 'POST', token, body, headers });
  const deny = async (route, body, error, headers = {}) => {
    const phone = await put(route, body, { ...headers, 'x-asb-phone-device-id': other.deviceId });
    const local = await loopbackRequest(`/api${route}`, { method: 'POST', body, headers: { ...headers, ...device } });
    assert.deepEqual([phone.status, phone.json], [403, { error }]);
    assert.deepEqual([local.status, local.json], [403, { error }]);
  };
  const hello = async (bearer) => {
    const { answer, approve, message, files } = (await request('/phone/v1/hello', { token: bearer })).json;
    return { answer, approve, message, files };
  };
  const opt = { selected: ['A'] };
  const answer = (requestId) => ({ requestId, answers: [opt] });
  const decision = { requestId: approval.requestId, decision: 'allow' };
  const message = { messageId: 'a'.repeat(32), text: 'Synthetic message' };
  const dash = (bearer, headers) => request('/phone/v1/dashboard', { token: bearer, headers });
  const unrestricted = await dash(other.token);
  assert.equal(unrestricted.json.threads[0].question.requestId, question.requestId);
  assert.equal(unrestricted.json.threads[0].approval.requestId, approval.requestId);
  await t.test('question answer needs answer', async () => {
    assert.equal((await set({ answer: false })).status, 200);
    await deny('/threads/question/answer', answer(question.requestId), 'This phone may not answer questions.');
  });
  await t.test('approval needs both approve and answer', async () => {
    await deny('/threads/question/answer', decision, 'This phone may not approve requests.');
    assert.deepEqual(await hello(token), { ...all, answer: false, approve: false, files: true });
    assert.equal((await set({ approve: false })).status, 200);
    await deny('/threads/question/answer', decision, 'This phone may not approve requests.');
    assert.deepEqual(await hello(token), { ...all, approve: false, files: true });
  });
  await t.test('free message needs message', async () => {
    const changed = await set({ answer: false, message: false });
    assert.deepEqual(flags(changed.json.devices[0]), { ...all, answer: false, message: false });
    await deny('/threads/question/message', message, 'This phone may not send messages.');
  });
  await t.test('file upload needs message', async () => {
    await deny('/files', TINY_PNG, 'This phone may not send messages.', { 'x-asb-file-name': 'a.png' });
    assert.equal((await upload(other.token)).status, 200);
  });
  assert.deepEqual(await hello(token), { answer: false, approve: false, message: false, files: false });
  assert.deepEqual(await hello(other.token), { ...all, files: true });
  const restricted = await dash(token, { 'if-none-match': unrestricted.headers.etag });
  assert.equal(restricted.status, 200);
  assert.notEqual(restricted.headers.etag, unrestricted.headers.etag);
  assert.equal(restricted.json.threads[0].question, undefined);
  assert.equal(restricted.json.threads[0].approval, undefined);
  assert.equal(restricted.json.threads[0].canMessage, false);
  assert.equal(restricted.json.threads[1].question, undefined);
  assert.equal((await dash(token, { 'if-none-match': restricted.headers.etag })).status, 304);
  assert.equal((await dash(other.token, { 'if-none-match': unrestricted.headers.etag })).status, 304);
  await t.test('next-step answer needs answer but not message', async () => {
    await deny('/threads/next/answer', answer(next[NEXT_STEP].requestId), 'This phone may not answer questions.');
    assert.equal((await set({ message: false })).status, 200);
    assert.equal((await put('/threads/next/answer', answer(next[NEXT_STEP].requestId))).status, 200);
    assert.equal(delivered.length, 1);
  });
  assert.equal((await put('/threads/question/answer', answer(question.requestId))).status, 200);
  assert.equal((await put('/threads/question/answer', decision)).status, 200);
  assert.equal((await request('/phone/v1/threads/question/message', { method: 'POST', token: other.token, body: message })).status, 200);
  await gateway.updateSettings({ ...global, answer: false, approve: false, message: false });
  assert.deepEqual(await hello(other.token), { answer: false, approve: false, message: false, files: false });
});

gatewayTest('a 10 MiB upload goes through the gateway to /api/files and is kept whole', async (t) => {
  const { pair, upload, files } = await fixture(t);
  const token = (await pair()).json.token;
  const data = Buffer.alloc(MAX_FILE_BYTES, 0x5a);
  const reply = await upload(token, { name: 'full.bin', data });
  assert.equal(reply.status, 200, reply.text);
  assert.equal(reply.json.size, MAX_FILE_BYTES);
  assert.deepEqual(await files.status(), { count: 1, bytes: MAX_FILE_BYTES });
});

gatewayTest('upload gates, hello files flag, per-device rate/in-flight limits, and Preferences routes', async (t) => {
  const { pair, upload, request, loopbackRequest, gateway, filesDir, base, advance } = await fixture(t, { enable: false });
  await gateway.updateSettings({ ...base, sendText: true, message: false });
  const token = (await pair('Pixel')).json.token;

  // With message switch off: hello files is false, upload route is 404.
  assert.equal((await request('/phone/v1/hello', { token })).json.files, false);
  assert.equal((await upload(token)).status, 404);
  assert.equal((await loopbackRequest('/api/files', { method: 'POST', body: TINY_PNG, headers: { 'x-asb-file-name': 'a.png' } })).status, 404);
  assert.equal((await request('/peer/v1/files', { method: 'POST', token })).status, 404);

  // Turn message switch on: hello files is true.
  await gateway.updateSettings({ ...base, sendText: true, message: true });
  assert.equal((await request('/phone/v1/hello', { token })).json.files, true);
  assert.equal((await request('/phone/v1/files', { method: 'GET', token })).status, 405);
  assert.equal((await request('/phone/v1/files', { method: 'POST', body: TINY_PNG, headers: { 'x-asb-file-name': 'a.png' } })).status, 401);

  // Upload 12 files -> OK; 13th within 60 s -> 429; after 60 s -> OK.
  let firstUpload;
  for (let i = 0; i < 12; i += 1) {
    const res = await upload(token, { name: `img-${i}.png`, data: TINY_PNG, headers: { 'content-type': 'x-custom/ignored' } });
    assert.equal(res.status, 200);
    if (i === 0) firstUpload = res.json;
  }
  const thirteenth = await upload(token, { name: 'img-12.png' });
  assert.deepEqual([thirteenth.status, thirteenth.json], [429, { error: TOO_MANY_FILES }]);

  // Check POSIX modes on root, ID dir, and file.
  if (posix) {
    assert.equal((await lstat(filesDir)).mode & 0o777, 0o700);
    assert.equal((await lstat(path.join(filesDir, firstUpload.fileId))).mode & 0o777, 0o700);
    assert.equal((await lstat(path.join(filesDir, firstUpload.fileId, firstUpload.name))).mode & 0o777, 0o600);
  }

  // Preferences routes: require source token on loopback, never exposed on gateway.
  assert.equal((await request('/phone/v1/files/delete', { method: 'POST', token })).status, 404);
  assert.equal((await loopbackRequest('/api/phone/files')).status, 403);
  const statRes = await loopbackRequest('/api/phone/files', { headers: { 'x-asb-source-token': 'files-token' } });
  assert.deepEqual([statRes.status, statRes.json], [200, { count: 12, bytes: 12 * TINY_PNG.length }]);
  assert.equal((await loopbackRequest('/api/phone/files/delete', { method: 'POST', body: '{}' })).status, 403);
  const delRes = await loopbackRequest('/api/phone/files/delete', {
    method: 'POST', body: '{}', headers: { 'x-asb-source-token': 'files-token' },
  });
  assert.deepEqual([delRes.status, delRes.json], [200, { count: 0, bytes: 0 }]);

  // After 60 s sliding window passes, uploads work again.
  advance(60_001);
  assert.equal((await upload(token, { name: 'after.png' })).status, 200);

  // In-flight limit (409 A file is being sent.) via concurrent store calls.
  const hold = Promise.withResolvers();
  const root = await mkdtemp(path.join(os.tmpdir(), 'asb-files-flight-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const slowStore = createPhoneFiles({
    dir: path.join(root, 'phone-files'),
    sweepIntervalMs: 0,
    writeFileBytes: async ({ finalPath, data }) => { await hold.promise; await writeFile(finalPath, data); },
  });
  const p1 = slowStore.receive({ deviceId: 'devA', rawName: 'a.png', data: TINY_PNG });
  await delay(20);
  const p2 = await slowStore.receive({ deviceId: 'devA', rawName: 'b.png', data: TINY_PNG });
  assert.deepEqual(p2, { status: 409, body: { error: FILE_IN_FLIGHT } });
  hold.resolve();
  assert.equal((await p1).status, 200);
});

gatewayTest('send with files: device check, single-use, retry on not-sent, once list, empty text, and member refusal', async (t) => {
  let deliverOutcome = { outcome: 'not-sent', reason: 'busy' };
  const { pair, upload, request, delivered, filesDir, advance } = await fixture(t, {
    deliver: () => deliverOutcome,
  });
  const phoneA = (await pair('Pixel A')).json;
  const phoneB = (await pair('Pixel B')).json;

  const up1 = (await upload(phoneA.token, { name: 'shot.png', data: TINY_PNG })).json;
  const up2 = (await upload(phoneA.token, { name: 'notes.md', data: Buffer.from('# Hello\n') })).json;
  const upB = (await upload(phoneB.token, { name: 'other.txt', data: Buffer.from('from B') })).json;

  const sendMsg = (token, threadId, body) => request(`/phone/v1/threads/${encodeURIComponent(threadId)}/message`, {
    method: 'POST', token, body,
  });

  // Invalid files shapes -> 400 Invalid message.
  for (const bad of [
    { messageId: '1'.repeat(32), text: '', files: [] },
    { messageId: '1'.repeat(32), text: 'hi', files: [up1.fileId, up1.fileId] },
    { messageId: '1'.repeat(32), text: 'hi', files: ['not-hex'] },
    { messageId: '1'.repeat(32), text: 'hi', files: ['a'.repeat(32), 'b'.repeat(32), 'c'.repeat(32), 'd'.repeat(32), 'e'.repeat(32)] },
  ]) {
    assert.deepEqual((await sendMsg(phoneA.token, 'claude-desktop-code:local-1', bad)).status, 400);
  }

  // File ID from another device -> 400 A file is missing. Attach it again.
  const foreign = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: '2'.repeat(32), text: 'check', files: [upB.fileId],
  });
  assert.deepEqual([foreign.status, foreign.json], [400, { error: FILE_MISSING }]);

  // Member row refuses files (409).
  const member = await sendMsg(phoneA.token, 'm:bbbbbbbbbbbbbbbb:claude-desktop-code:remote-1', {
    messageId: '3'.repeat(32), text: 'check', files: [up1.fileId],
  });
  assert.equal(member.status, 409);

  // Delivery returns not-sent -> file stays UNUSED, so retry with same messageId and files succeeds!
  const msgId = '4'.repeat(32);
  const firstTry = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: msgId, text: '', files: [up1.fileId, up2.fileId],
  });
  assert.equal(firstTry.status, 409);

  deliverOutcome = { outcome: 'submitted' };
  const retry = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: msgId, text: '', files: [up1.fileId, up2.fileId],
  });
  assert.deepEqual([retry.status, retry.json], [200, { sent: true }]);
  const expectedPath1 = path.join(filesDir, up1.fileId, up1.name);
  const expectedPath2 = path.join(filesDir, up2.fileId, up2.name);
  assert.equal(delivered.at(-1).message.text, [
    "[Sent from the owner's phone (Pixel A) through ASB.]",
    `Attached file: ${expectedPath1} (shot.png, 1 KB)`,
    `Attached file: ${expectedPath2} (notes.md, 1 KB)`,
  ].join('\n'));
  // The session can read the exact file on disk.
  assert.deepEqual(await readFile(expectedPath1), TINY_PNG);

  // Once list: repeating the same (threadId, messageId) returns 200 without sending a second message.
  const countBefore = delivered.length;
  const repeat = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: msgId, text: '', files: [up1.fileId, up2.fileId],
  });
  assert.deepEqual([repeat.status, repeat.json], [200, { sent: true }]);
  assert.equal(delivered.length, countBefore);

  // Same file ID used twice with a NEW messageId -> refused with 400 A file is missing. Attach it again.
  const reuse = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: '5'.repeat(32), text: 'again', files: [up1.fileId],
  });
  assert.deepEqual([reuse.status, reuse.json], [400, { error: FILE_MISSING }]);

  // Unknown deliver outcome ALSO marks file used.
  const up3 = (await upload(phoneA.token, { name: 'u.txt', data: Buffer.from('unknown') })).json;
  deliverOutcome = { outcome: 'unknown' };
  assert.equal((await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: '6'.repeat(32), text: 'with text', files: [up3.fileId],
  })).status, 200);
  assert.ok(delivered.at(-1).message.text.endsWith('\nwith text'));
  assert.deepEqual((await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: '7'.repeat(32), text: 'again', files: [up3.fileId],
  })).status, 400);

  // Expired unsent file (> 10 minutes) cannot be sent.
  const up4 = (await upload(phoneA.token, { name: 'late.txt', data: Buffer.from('late') })).json;
  advance(UNSENT_TTL_MS);
  const expired = await sendMsg(phoneA.token, 'claude-desktop-code:local-1', {
    messageId: '8'.repeat(32), text: 'too late', files: [up4.fileId],
  });
  assert.deepEqual([expired.status, expired.json], [400, { error: FILE_MISSING }]);
});

test('chat view strips PC path on fromPhone turns, emits attachments only with tools=1, and satisfies validChatReply', async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-files-chat-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const transcript = path.join(dir, 'chat.jsonl');
  const pcPath1 = '/home/owner/.local/state/asb/phone-files/0123456789abcdef0123456789abcdef/photo (1), final.png';
  const pcPath2 = 'C:\\Users\\owner\\AppData\\Local\\asb\\state\\phone-files\\fedcba9876543210fedcba9876543210\\report.pdf';
  const body = [
    "[Sent from the owner's phone (Pixel) through ASB.]",
    `Attached file: ${pcPath1} (photo (1), final.png, 42 KB)`,
    `Attached file: ${pcPath2} (report.pdf, 1.2 MB)`,
    'Check both files.',
  ].join('\n');
  const peerBody = `Attached file: /secret/other/path/x.txt (x.txt, 2 KB)\nFrom another agent.`;
  await writeFile(transcript, [
    JSON.stringify({ type: 'user', timestamp: '2026-12-01T10:00:00Z', origin: { kind: 'peer', name: 'Phone', body }, message: { content: 'x' } }),
    JSON.stringify({ type: 'user', timestamp: '2026-12-01T10:00:05Z', origin: { kind: 'peer', name: 'Desk', body: peerBody }, message: { content: 'x' } }),
  ].join('\n') + '\n');

  // With tools=1: attachments moved out of text, size in bytes, no PC path anywhere.
  const withTools = await readClaudeChat(transcript, { tools: true });
  assert.ok(validChatReply({ api: 1, threadId: 't1', ...withTools }));
  assert.deepEqual(withTools.turns[0].attachments, [
    { name: 'photo (1), final.png', size: 42 * 1024 },
    { name: 'report.pdf', size: Math.round(1.2 * 1024 * 1024) },
  ]);
  assert.equal(withTools.turns[0].text, "[Sent from the owner's phone (Pixel) through ASB.]\nCheck both files.");
  assert.equal(JSON.stringify(withTools).includes('/home/owner'), false);
  assert.equal(JSON.stringify(withTools).includes('C:\\\\Users\\\\owner'), false);
  // Non-fromPhone peer turn is unchanged and gets no attachments field.
  assert.equal('attachments' in withTools.turns[1], false);
  assert.equal(withTools.turns[1].text, peerBody);

  // Without tools=1: no attachments field, text keeps `Attached file: <name> (<size>)` with path removed.
  const plain = await readClaudeChat(transcript, { tools: false });
  assert.ok(validChatReply({ api: 1, threadId: 't1', ...plain }));
  assert.equal('attachments' in plain.turns[0], false);
  assert.equal(plain.turns[0].text, [
    "[Sent from the owner's phone (Pixel) through ASB.]",
    'Attached file: photo (1), final.png (42 KB)',
    'Attached file: report.pdf (1.2 MB)',
    'Check both files.',
  ].join('\n'));
  assert.equal(JSON.stringify(plain).includes('/home/owner'), false);
  assert.equal(JSON.stringify(plain).includes('AppData'), false);

  // Pure parseClaudeChat check + validChatReply rejections.
  assert.equal(parseClaudeChat('', { tools: true }).length, 0);
  assert.equal(validChatReply({
    api: 1, threadId: 't1', more: false,
    turns: [{ role: 'peer', name: 'Desk', text: 'hi', atMs: 1, cut: false, attachments: [{ name: 'a.png', size: 10 }] }],
  }), null);
  assert.equal(validChatReply({
    api: 1, threadId: 't1', more: false,
    turns: [{ role: 'peer', name: 'Phone', text: 'hi', atMs: 1, cut: false, fromPhone: true, attachments: [{ name: '../a.png', size: 10 }] }],
  }), null);
});

test('canAttach is true only on local rows with canMessage true and never on member rows', async (t) => {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-files-rows-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const localLive = {
    id: 'claude-desktop-code:live-1', externalId: 'live-1', provider: 'claude-desktop-code', surface: 'app',
    remote: false, title: 'Live', cwd: '/tmp/a', projectName: 'a', state: 'idle', updatedAtMs: 1_000, archived: false,
  };
  const localDead = {
    id: 'claude-desktop-code:dead-1', externalId: 'dead-1', provider: 'claude-desktop-code', surface: 'app',
    remote: false, title: 'Dead', cwd: '/tmp/a', projectName: 'a', state: 'idle', updatedAtMs: 1_000, archived: false,
  };
  const memberRow = {
    id: 'm:bbbbbbbbbbbbbbbb:claude-desktop-code:rem-1', externalId: 'rem-1', provider: 'claude-desktop-code', surface: 'app',
    remote: true, machineId: 'b'.repeat(16), canMessage: true, canAttach: true, title: 'Rem', cwd: '/tmp/b', projectName: 'b',
    state: 'idle', updatedAtMs: 1_000, archived: false,
  };
  await mkdir(path.join(dir, '.claude', 'sessions'), { recursive: true, mode: 0o700 });
  const registry = new AppSourceRegistry({ homeDir: dir, env: {}, platform: 'linux', discoverPersonal: false });
  const server = createSwitchboardServer({
    pendingStatePath: false,
    palettePath: '',
    dashboardWatchPaths: [],
    sourceRegistry: registry,
    readClaudeRegistryFolder: async () => [{ entrypoint: 'claude-desktop', hostSessionId: 'live-1', messagingSocketPath: path.join(dir, 'fake.sock') }],
    machineIdentity: () => ({ machineId: 'a'.repeat(16), machineName: 'localPC' }),
    messageReady: () => true,
    machineRelay: { running: () => true },
    machineGroup: { merge: (loaded) => { loaded.threads.push(structuredClone(memberRow)); }, memberIds: () => ['b'.repeat(16)] },
    loadDashboard: async () => ({ providers: [], threads: [structuredClone(localLive), structuredClone(localDead)] }),
  });
  const port = await listen(server);
  t.after(() => close(server));
  const res = await fetch(`http://127.0.0.1:${port}/api/dashboard`);
  assert.equal(res.status, 200);
  const data = await res.json();
  const byId = new Map(data.threads.map((row) => [row.id, row]));
  assert.equal(byId.get(localLive.id).canMessage, true);
  assert.equal(byId.get(localLive.id).canAttach, true);
  assert.equal(byId.get(localDead.id).canMessage, false);
  assert.equal('canAttach' in byId.get(localDead.id), false);
  assert.equal(byId.get(memberRow.id).canMessage, true);
  assert.equal('canAttach' in byId.get(memberRow.id), false);
});

gatewayTest('no uploaded file marker bytes stay in the V8 heap after the upload completes', async (t) => {
  const marker = `FILEMARK${randomBytes(12).toString('hex')}`;
  const { pair, upload } = await fixture(t);
  const token = (await pair()).json.token;
  const runUpload = async () => {
    const payload = Buffer.concat([TINY_PNG, Buffer.from(`${marker}-`.repeat(1200))]);
    const reply = await upload(token, { name: 'marker.png', data: payload });
    return [reply.status, reply.json?.name, reply.json?.size === payload.length];
  };
  assert.deepEqual(await runUpload(), [200, 'marker.png', true]);
  const collect = () => {
    v8.setFlagsFromString('--expose-gc');
    const gc = vm.runInNewContext('gc');
    v8.setFlagsFromString('--no-expose-gc');
    gc({ type: 'major', execution: 'sync' });
    gc({ type: 'major', execution: 'sync' });
  };
  await delay(100);
  collect();
  const snapshot = path.join(os.tmpdir(), `asb-files-heap-${process.pid}.heapsnapshot`);
  t.after(() => rm(snapshot, { force: true }));
  v8.writeHeapSnapshot(snapshot);
  const { strings } = JSON.parse(await readFile(snapshot, 'utf8'));
  assert.deepEqual(strings.filter((value) => value.includes(marker)), [], 'file bytes stay in the heap');
  collect();
});
