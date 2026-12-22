import { execFile } from 'node:child_process';
import { createHash, createHmac, hkdfSync, randomBytes, timingSafeEqual, X509Certificate } from 'node:crypto';
import { promises as fs } from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import { isIPv4 } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { createGzip } from 'node:zlib';
import { acceptsGzip, sendJson } from './local-http.mjs';
import { configDir, stateDir } from './platform-paths.mjs';
import { createPhoneFiles, FILE_IN_FLIGHT, FILES_PROXY_TIMEOUT_MS, INVALID_FILE } from './phone-files.mjs';
import { scopeInput } from './session-references.mjs';
import { DRAWER_DURATIONS_MS, MUTE_DURATIONS_MS } from './switchboard.mjs';
import { BOARD_SYNC_MAX_BYTES } from './board-sync.mjs';
import { validChatCursor } from './claude-chat.mjs';
import { USAGE_PERIODS } from './usage-aggregation.mjs';

export const PHONE_API_VERSION = 1;
export const DEFAULT_PHONE_PORT = 4630;
// The JSON body of the phone and member routes must be complete within this time. The listener's own request timeout is longer,
// because a file upload gets 60 s (phone-files.mjs UPLOAD_TIMEOUT_MS).
const JSON_BODY_TIMEOUT_MS = 15_000;
const REQUEST_TIMEOUT_MS = 75_000;
const TIMED_OUT = 'Request timed out.';
const execFileAsync = promisify(execFile);
const invalid = (message) => Object.assign(new Error(message), { statusCode: 400 });
const controls = /[\x00-\x1f\x7f-\x9f]/;
const fields = (value, names) => value !== null && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).sort().join(',') === [...names].sort().join(',');
// New installs allow answers and approvals after message text is enabled. Existing files with these fields absent keep them off.
const defaults = () => ({ schema: 2, enabled: false, bindAddresses: [], port: DEFAULT_PHONE_PORT, answer: true, approve: true, devices: [] });
const KINDS = ['lan', 'zerotier', 'tailscale'];
// The periods of the activity routes; the message routes take the first three.
const ACTIVITY_PERIODS = Object.keys(USAGE_PERIODS).filter((period) => period !== '91d');
export const validPort = (port) => Number.isInteger(port) && port >= 1024 && port <= 65535;
const hash = (value) => createHash('sha256').update(value).digest('hex');
const equal = (left, right) => left.length === right.length && timingSafeEqual(left, right);

export function phoneSettingsPath(env = process.env, platform = process.platform) {
  return path.join(configDir(env, platform, env.HOME || os.homedir()), 'phone.json');
}

export function phoneTlsDir(env = process.env, platform = process.platform) {
  return path.join(path.dirname(phoneSettingsPath(env, platform)), 'phone-tls');
}

// The source scope tag of session references: a keyed digest of the configured source folders.
// The key comes with HKDF from the identity secret (the private key PEM on Linux, the PFX passphrase on Windows) and stays in memory.
export function referenceScopeTagger(secret) {
  if (!secret?.length) throw new Error('No machine identity secret.');
  const key = Buffer.from(hkdfSync('sha256', secret, Buffer.alloc(0), 'asb session reference scope v1', 32));
  return (source) => createHmac('sha256', key).update(scopeInput(source)).digest().subarray(0, 16).toString('hex');
}

// The key of the engine reader positions file: HKDF from the same identity secret, with its own label. It stays in memory.
export function readerPositionsKeyFrom(secret) {
  if (!secret?.length) throw new Error('No machine identity secret.');
  return Buffer.from(hkdfSync('sha256', secret, Buffer.alloc(0), 'asb reader positions v1', 32));
}

// The files of the machine certificate: openssl PEM files on Linux, PowerShell exports on Windows (plan 14.4).
export const tlsFiles = (platform = process.platform) => platform === 'win32' ? ['cert.pfx', 'pfx-pass', 'cert.cer'] : ['key.pem', 'cert.pem'];

// Appendix B part 1. The folder and the passphrase come only from the environment, never from the script text.
export const WINDOWS_CERTIFICATE_SCRIPT = `$ErrorActionPreference = 'Stop'
$c = New-SelfSignedCertificate -Subject 'CN=ASB' -KeyAlgorithm ECDSA_nistP256 -KeyExportPolicy Exportable \`
  -CertStoreLocation Cert:\\CurrentUser\\My -NotAfter (Get-Date).AddYears(10)
try {
  $p = ConvertTo-SecureString -String $env:ASB_PFX_PASS -AsPlainText -Force
  Export-PfxCertificate -Cert $c -FilePath (Join-Path $env:ASB_TLS_DIR 'cert.pfx') -Password $p | Out-Null
  Export-Certificate -Cert $c -FilePath (Join-Path $env:ASB_TLS_DIR 'cert.cer') -Type CERT | Out-Null
} finally { Remove-Item -LiteralPath $c.PSPath }`;

export function privateIPv4(address) {
  if (typeof address !== 'string' || !isIPv4(address)) return false;
  const [first, second] = address.split('.').map(Number);
  return first === 10 || (first === 172 && second >= 16 && second <= 31) || (first === 192 && second === 168);
}

// 100.64.0.0/10 is also carrier NAT and hotspot space, so it counts only on a Tailscale interface.
export function tailscaleIPv4(address) {
  if (typeof address !== 'string' || !isIPv4(address)) return false;
  const [first, second] = address.split('.').map(Number);
  return first === 100 && second >= 64 && second <= 127;
}

// Linux names (tailscale0, zt...) and Windows adapter names (Tailscale, ZeroTier One [...]).
export function addressKind(name, address) {
  if (/^tailscale/i.test(name) && tailscaleIPv4(address)) return 'tailscale';
  if (!privateIPv4(address)) return '';
  return /^(zt|zerotier)/i.test(name) ? 'zerotier' : 'lan';
}

export function listPhoneAddresses(interfaces = os.networkInterfaces()) {
  return Object.keys(interfaces).sort().flatMap((name) => (interfaces[name] || [])
    .filter((entry) => ['IPv4', 4].includes(entry.family))
    .map((entry) => ({ address: entry.address, interface: name, kind: addressKind(name, entry.address) }))
    .filter((entry) => entry.kind))
    .sort((left, right) => KINDS.indexOf(left.kind) - KINDS.indexOf(right.kind));
}

export function isAllowedRemote(address, kind = 'lan') {
  if (typeof address !== 'string') return false;
  const ipv4 = address.replace(/^::ffff:/i, '');
  if (kind === 'tailscale') return tailscaleIPv4(ipv4) || privateIPv4(ipv4);
  return address === '::1' || ipv4 === '127.0.0.1' || privateIPv4(ipv4);
}

// The query of the PC thread route, rebuilt from checked values only; null for any other query.
const THREAD_SEAT = /^[^\x00-\x1f\x7f]{1,512}$/;
function threadQuery(params) {
  const names = [...params.keys()];
  if (new Set(names).size !== names.length) return null;
  const optional = ['period', 'from', 'to', 'limit'];
  const selector = names.filter((name) => !optional.includes(name)).sort().join(',');
  if (!['a,b', 'seat', 'status', 'all'].includes(selector)) return null;
  const seat = (value) => THREAD_SEAT.test(value);
  const valid = { period: (value) => ACTIVITY_PERIODS.slice(0, 3).includes(value), a: seat, b: seat, seat,
    status: (value) => ['written', 'held', 'not-sent', 'unknown'].includes(value), all: (value) => value === '1',
    from: (value) => /^(0|[1-9][0-9]{0,15})$/.test(value), to: (value) => /^(0|[1-9][0-9]{0,15})$/.test(value),
    limit: (value) => /^[1-9][0-9]{0,2}$/.test(value) && Number(value) <= 200 };
  if (!names.every((name) => valid[name](params.get(name)))) return null;
  return new URLSearchParams([...params]).toString();
}

// Rebuild the chat query from its checked keys only.
function chatQuery(params) {
  const names = [...params.keys()];
  if (new Set(names).size !== names.length || names.some((name) => !['limit', 'tools', 'before'].includes(name))) return null;
  const parts = [];
  if (params.has('limit')) {
    const value = params.get('limit');
    if (!/^[1-9][0-9]?$/.test(value) || Number(value) > 30) return null;
    parts.push(`limit=${value}`);
  }
  // `tools` is only the exact value 1.
  if (params.has('tools')) {
    if (params.get('tools') !== '1') return null;
    parts.push('tools=1');
  }
  if (params.has('before')) {
    const before = params.get('before');
    if (!validChatCursor(before)) return null;
    parts.push(`before=${encodeURIComponent(before)}`);
  }
  return parts.length ? `?${parts.join('&')}` : '';
}

const validAddresses = (value) => Array.isArray(value) && value.length <= 8
  && value.every((address) => typeof address === 'string') && new Set(value).size === value.length;

// The device names that `asb connector pair` gives (scripts/asb-connector.mjs `deviceName`).
export const CONNECTOR_DEVICE = /^Claude connector( \([a-z0-9-]{1,32}\))?$/;
const SWITCHES = ['sendText', 'answer', 'approve'];
const DEVICE_DEFAULTS = { answer: true, approve: true, message: true };
const DEVICE_ERRORS = {
  answer: 'This phone may not answer questions.',
  approve: 'This phone may not approve requests.',
  message: 'This phone may not send messages.',
};
const validDeviceId = (id) => typeof id === 'string' && /^[a-f0-9]{12}$/.test(id);
const validPermissions = (value) => fields(value, Object.keys(DEVICE_DEFAULTS))
  && ['answer', 'approve', 'message'].every((name) => typeof value[name] === 'boolean');

function validSettings(value) {
  return (value?.schema === 1 ? fields(value, ['schema', 'enabled', 'bindAddress', 'port', 'devices']) && typeof value.bindAddress === 'string'
    // sendText, answer, and approve are saved only when they are true, so an older ASB keeps reading a file saved with the switches off.
    : fields(value, ['schema', 'enabled', 'bindAddresses', 'port', 'devices', ...SWITCHES.filter((name) => Object.hasOwn(Object(value), name))])
      && SWITCHES.every((name) => value[name] === undefined || typeof value[name] === 'boolean')
      && value.schema === 2 && validAddresses(value.bindAddresses))
    && typeof value.enabled === 'boolean' && validPort(value.port)
    && Array.isArray(value.devices) && value.devices.length <= 8 && value.devices.every((device) =>
      fields(device, ['id', 'name', 'tokenSha256', 'createdAtMs', 'lastSeenAtMs'])
      && typeof device.id === 'string' && /^[a-f0-9]{12}$/.test(device.id)
      && typeof device.name === 'string' && Array.from(device.name).length >= 1 && Array.from(device.name).length <= 64 && !controls.test(device.name)
      && typeof device.tokenSha256 === 'string' && /^[a-f0-9]{64}$/.test(device.tokenSha256)
      && Number.isSafeInteger(device.createdAtMs) && device.createdAtMs >= 0
      && Number.isSafeInteger(device.lastSeenAtMs) && device.lastSeenAtMs >= 0)
    && new Set(value.devices.map((device) => device.id)).size === value.devices.length
    && new Set(value.devices.map((device) => device.tokenSha256)).size === value.devices.length;
}

export { acceptsGzip };

// The shape of an answer body (a question's answers, or an approval's decision with an optional deny note); the engine checks it
// against the open record.
const validAnswer = (value) => typeof value?.requestId === 'string' && /^[0-9a-f]{32}$/.test(value.requestId) && (fields(value, ['requestId', 'answers'])
  && Array.isArray(value.answers) && value.answers.length >= 1 && value.answers.length <= 4
  && value.answers.every((item) => (fields(item, ['selected']) || fields(item, ['selected', 'other']) && typeof item.other === 'string')
    && Array.isArray(item.selected) && item.selected.length <= 8
    && item.selected.every((label) => typeof label === 'string' && label.length >= 1 && label.length <= 200))
  || fields(value, ['requestId', 'decision']) && ['allow', 'allow_always', 'deny'].includes(value.decision)
  || fields(value, ['requestId', 'decision', 'note']) && value.decision === 'deny' && typeof value.note === 'string'
    && value.note.length >= 1 && value.note.length <= 500 && !/[\x00-\x08\x0b-\x1f\x7f]/.test(value.note));

// The JSON body of one route. The listener's request timeout is 75 s for the file upload, so this reader keeps the old 15 s
// limit for every other route: a body that is not complete in time is a 408.
function readBody(request, limit = 64 * 1024, timeoutMs = JSON_BODY_TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    let done = false;
    const stop = (error) => { if (done) return; done = true; clearTimeout(timer); reject(error); };
    const timer = setTimeout(() => stop(Object.assign(new Error(TIMED_OUT), { statusCode: 408 })), timeoutMs);
    timer.unref?.();
    request.on('data', (chunk) => {
      if (done) return;
      size += chunk.length;
      if (size > limit) {
        chunks.length = 0;
        stop(Object.assign(new Error('Request body too large.'), { statusCode: 413 }));
      } else chunks.push(chunk);
    });
    request.on('end', () => { if (done) return; done = true; clearTimeout(timer); resolve(Buffer.concat(chunks)); });
    request.on('error', (cause) => stop(cause));
    request.on('aborted', () => stop(new Error('Request aborted.')));
  });
}

export function createPhoneGateway({ localPort, asbVersion, settingsPath = phoneSettingsPath(), messagePath = settingsPath && path.join(path.dirname(settingsPath), 'phone-message.json'), tlsDir = phoneTlsDir(),
  filesDir = null, files = null,
  now = Date.now, openssl = 'openssl', hostName = os.hostname(), listAddresses = listPhoneAddresses,
  peer = null, onPhonePaired = () => {}, onPhoneRevoked = () => {}, onSendText = () => {}, onAnswer = () => {}, onApprove = () => {}, onMessage = () => {},
  jsonBodyMs = JSON_BODY_TIMEOUT_MS, requestTimeoutMs = REQUEST_TIMEOUT_MS,
  platform = process.platform, env = process.env, execFile: run = execFileAsync }) {
  if (!Number.isInteger(localPort) || localPort < 1 || localPort > 65535) throw invalid('Invalid ASB port.');
  let settings = defaults();
  let loaded = false;
  let listeners = [];
  let fingerprint = '';
  let error = '';
  let warning = '';
  let pairing = null;
  let dirty = false;
  let bound = '';
  let timer = null;
  let work = Promise.resolve();
  const seenSavedAt = new Map();
  const olderChatReads = new Map();
  const failures = new Map();
  const sockets = new Set();
  const upstreams = new Set();
  // Per-device mark for a large upload body in flight so a second request gets 409 before reading.
  const largeBodies = new Set();
  // The saved answer and approve switches as `onAnswer` and `onApprove` last got them.
  let answerSaved = false;
  let approveSaved = false;
  // The message switch of P2 in its own file: true only from `{ schema: 1, message: true }`. A missing, unreadable, or invalid file is
  // off, and it is moved nowhere (there is no .bad rule).
  let messageOn = false;
  const devicesPath = settingsPath && path.join(path.dirname(settingsPath), 'phone-devices.json');
  let permissions = new Map();
  // A connector device (an AI account) always may send messages; "Send messages from phones" still gates them all.
  const devicePermissions = (id) => {
    const flags = permissions.get(id) ?? DEVICE_DEFAULTS;
    const connector = settings.devices.some((device) => device.id === id && CONNECTOR_DEVICE.test(String(device.name)));
    return connector ? { ...flags, message: true } : flags;
  };
  const deviceDenial = (id, right) => {
    const flags = devicePermissions(id);
    return !flags[right] || (right === 'approve' && !flags.answer) ? DEVICE_ERRORS[right] : null;
  };
  // Phone attachments (contract F): one store per engine under `<state dir>/phone-files`; when a test injects only `settingsPath`,
  // keep the folder next to it so tests never touch the user's real state folder.
  const resolvedFilesDir = filesDir || (settingsPath && settingsPath !== phoneSettingsPath(env, platform)
    ? path.join(path.dirname(settingsPath), 'phone-files') : path.join(stateDir(env, platform, env.HOME || os.homedir()), 'phone-files'));
  const filesModule = files ?? createPhoneFiles({ dir: resolvedFilesDir, now, platform, env, execFile: run });
  const filesReady = () => Boolean(filesModule) && messageReady();
  const answerChanged = () => {
    const on = settings.enabled && settings.sendText === true && settings.answer === true;
    if (on !== answerSaved) { answerSaved = on; onAnswer(on); }
    const approve = on && settings.approve === true;
    if (approve !== approveSaved) { approveSaved = approve; onApprove(approve); }
  };

  async function loadMessage() {
    let value;
    try { value = JSON.parse(await fs.readFile(messagePath, 'utf8')); } catch { messageOn = false; return; }
    messageOn = fields(value, ['schema', 'message']) && value.schema === 1 && value.message === true;
  }

  async function writePrivateJson(file, value) {
    const temporary = `${file}.tmp`;
    await fs.mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
    await fs.rm(temporary, { force: true });
    try {
      await fs.writeFile(temporary, JSON.stringify(value, null, 2) + '\n', { flag: 'wx', mode: 0o600 });
      await fs.rename(temporary, file);
    } finally { await fs.rm(temporary, { force: true }); }
  }

  async function saveMessage(on) {
    if (on) await writePrivateJson(messagePath, { schema: 1, message: true });
    else await fs.rm(messagePath, { force: true });
  }

  async function loadPermissions() {
    let value;
    try { value = JSON.parse(await fs.readFile(devicesPath, 'utf8')); } catch { return; }
    if (!fields(value, ['schema', 'devices']) || value.schema !== 1 || !value.devices
      || typeof value.devices !== 'object' || Array.isArray(value.devices)) return;
    const entries = Object.entries(value.devices);
    if (!entries.every(([id, flags]) => validDeviceId(id) && validPermissions(flags))) return;
    permissions = new Map(entries.filter(([id]) => settings.devices.some((device) => device.id === id)));
  }

  async function savePermissions(next) {
    await writePrivateJson(devicesPath, { schema: 1, devices: Object.fromEntries(next) });
    permissions = next;
  }
  const serialize = (action) => {
    const result = work.catch(() => {}).then(action);
    work = result;
    return result;
  };

  async function load() {
    if (loaded) return;
    let raw;
    try { raw = await fs.readFile(settingsPath, 'utf8'); }
    catch (cause) { if (cause.code !== 'ENOENT') throw cause; loaded = true; await loadMessage(); return; }
    let value;
    try { value = JSON.parse(raw); } catch {}
    if (!validSettings(value)) {
      await fs.rename(settingsPath, `${settingsPath}.bad`);
      warning = 'ASB moved an invalid phone.json to phone.json.bad.';
    } else {
      await fs.chmod(settingsPath, 0o600);
      // Schema 1 had one address; the next save writes schema 2.
      const { bindAddress, ...rest } = value;
      settings = value.schema === 1 ? { ...rest, schema: 2, bindAddresses: bindAddress ? [bindAddress] : [] } : value;
      for (const device of settings.devices) seenSavedAt.set(device.id, device.lastSeenAtMs);
    }
    loaded = true;
    await loadMessage();
    await loadPermissions();
    onSendText(settings.sendText === true);
    answerChanged();
  }

  async function save(next = settings) {
    const { sendText, answer, approve, ...rest } = next;
    await writePrivateJson(settingsPath, { ...rest, ...(sendText === true ? { sendText } : {}), ...(answer === true ? { answer } : {}),
      ...(approve === true ? { approve } : {}) });
    settings = next;
    dirty = false;
    onSendText(settings.sendText === true);
    answerChanged();
  }

  function activePairing() {
    if (pairing && now() >= pairing.expiresAtMs) pairing = null;
    return pairing;
  }

  // The selected addresses that are on this PC now, in the saved order.
  const available = (listed = listAddresses()) => settings.bindAddresses
    .filter((address) => listed.some((item) => item.address === address)).join(',');

  const listening = () => listeners.filter((item) => item.server.listening).map(({ kind, address }) => ({ kind, address }));
  // A phone can answer now: the switches are on and a listener runs.
  const answerReady = () => settings.enabled && settings.sendText === true && settings.answer === true && listening().length > 0;
  // A phone can approve now: it can answer, and the approve switch is on.
  const approveReady = () => answerReady() && settings.approve === true;
  // Sending does not need the switches for reading text, answering, or approving.
  const messageReady = () => settings.enabled && messageOn && listening().length > 0;
  // Contract P2b §0: the member chat flag and the home's member-chat gate are the gateway's own `enabled && sendText`.
  const sendTextReady = () => settings.enabled && settings.sendText === true;

  function status() {
    return { enabled: settings.enabled, bindAddresses: [...settings.bindAddresses], port: settings.port, sendText: settings.sendText === true,
      answer: settings.answer === true, approve: settings.approve === true, message: messageOn,
      addresses: listAddresses().map(({ address, interface: name, kind }) => ({ address, interface: name, kind })),
      listening: listening(), running: settings.enabled && listening().length > 0, error, warning, fingerprint,
      devices: settings.devices.map(({ id, name, createdAtMs, lastSeenAtMs }) => ({ id, name, createdAtMs, lastSeenAtMs, ...devicePermissions(id) })),
      pairing: { expiresAtMs: activePairing()?.expiresAtMs || 0 } };
  }

  async function closeListener() {
    pairing = null;
    const previous = listeners;
    listeners = [];
    if (!previous.length) return;
    const closed = Promise.all(previous.map(({ server }) => new Promise((resolve) => {
      if (server.listening) server.close(resolve); else resolve();
    })));
    for (const upstream of upstreams) upstream.destroy();
    for (const socket of sockets) socket.destroy();
    await closed;
  }

  const exists = (file) => fs.access(file).then(() => true, (cause) => {
    if (cause.code !== 'ENOENT') throw cause;
    return false;
  });

  async function windowsCertificate() {
    const [pfxPath, passPath, cerPath] = tlsFiles('win32').map((name) => path.join(tlsDir, name));
    const files = [pfxPath, passPath, cerPath];
    if (!(await Promise.all(files.map(exists))).every(Boolean)) {
      try {
        await Promise.all(files.map((file) => fs.rm(file, { force: true })));
        const passphrase = randomBytes(32).toString('hex');
        await fs.writeFile(passPath, passphrase, { flag: 'wx', mode: 0o600 });
        await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', WINDOWS_CERTIFICATE_SCRIPT],
          { env: { ...env, ASB_TLS_DIR: tlsDir, ASB_PFX_PASS: passphrase }, windowsHide: true, timeout: 30_000 });
      } catch (cause) {
        await Promise.all(files.map((file) => fs.rm(file, { force: true })));
        throw cause;
      }
    }
    const [pfx, passphrase, cer] = await Promise.all(files.map((file) => fs.readFile(file)));
    fingerprint = new X509Certificate(cer).fingerprint256.replaceAll(':', '').toLowerCase();
    return { pfx, passphrase: passphrase.toString('utf8').trim() };
  }

  async function certificate() {
    await fs.mkdir(tlsDir, { recursive: true, mode: 0o700 });
    if (platform === 'win32') return windowsCertificate();
    await fs.chmod(tlsDir, 0o700);
    const keyPath = path.join(tlsDir, 'key.pem');
    const certPath = path.join(tlsDir, 'cert.pem');
    const present = await Promise.all([keyPath, certPath].map((file) => fs.access(file).then(() => true, (cause) => {
      if (cause.code !== 'ENOENT') throw cause;
      return false;
    })));
    if (!present.every(Boolean)) {
      try {
        await execFileAsync(openssl, ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes',
          '-keyout', keyPath, '-out', certPath, '-days', '3650', '-subj', '/CN=ASB phone gateway'], { timeout: 20_000 });
      } catch (cause) {
        await Promise.all([keyPath, certPath].map((file) => fs.rm(file, { force: true })));
        throw cause;
      }
    }
    await Promise.all([keyPath, certPath].map((file) => fs.chmod(file, 0o600)));
    const [key, cert] = await Promise.all([fs.readFile(keyPath), fs.readFile(certPath)]);
    fingerprint = new X509Certificate(cert).fingerprint256.replaceAll(':', '').toLowerCase();
    return { key, cert };
  }

  const needsListener = () => settings.enabled || peer?.engines?.().length > 0;

  async function restart() {
    await closeListener();
    error = '';
    bound = '';
    if (!needsListener()) return;
    const listed = listAddresses();
    // A failed bind keeps this value, so the address check does not retry a busy port or a missing openssl.
    bound = available(listed);
    const missing = settings.bindAddresses.filter((address) => !listed.some((item) => item.address === address));
    if (missing.length) {
      error = missing.length === 1 ? `The phone address ${missing[0]} is not on this PC now. ASB listens on it when it appears.`
        : `The phone addresses ${missing.join(', ')} are not on this PC now. ASB listens on them when they appear.`;
    }
    const selected = listed.filter(({ address }) => settings.bindAddresses.includes(address));
    if (!selected.length) return;
    // https.Server ignores a `secureContext` option, so every listener gets the same key and certificate.
    let options;
    // Phones send no client certificate; group members send theirs, and the peer routes check it (plan 9.4).
    try { options = { ...(await certificate()), minVersion: 'TLSv1.3', requestCert: true, rejectUnauthorized: false }; }
    catch {
      fingerprint = '';
      error = platform === 'win32' ? 'ASB cannot create the phone certificate. Windows PowerShell failed.'
        : 'ASB cannot create the phone certificate. Install openssl.';
      return;
    }
    const group = selected.map(({ address, kind }) => {
      const server = https.createServer(options, (request, response) => { handle(request, response, group, kind); });
      server.requestTimeout = requestTimeoutMs;
      server.headersTimeout = 10_000;
      // The app retries only a GET that fails on a pooled socket, so it drops idle connections first (it keeps them 30 s).
      server.keepAliveTimeout = 65_000;
      server.on('connection', (socket) => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
      server.on('error', (cause) => {
        const text = cause.code === 'EADDRINUSE' ? `Port ${settings.port} is in use.` : 'ASB cannot start phone access.';
        if (!error.includes(text)) error = [error, text].filter(Boolean).join(' ');
      });
      return { server, address, kind };
    });
    listeners = group;
    await Promise.all(group.map(({ server, address }) => new Promise((resolve) => {
      server.once('error', resolve);
      server.listen(settings.port, address, resolve);
    })));
    if (!listening().length) await closeListener();
  }

  function throttled(address) {
    const record = failures.get(address);
    return record && record.blockedUntil > now();
  }

  function failed(address) {
    const time = now();
    let record = failures.get(address);
    if (!record) {
      if (failures.size >= 256) failures.delete(failures.keys().next().value);
      record = { times: [], blockedUntil: 0 };
      failures.set(address, record);
    }
    record.times = record.times.filter((at) => at > time - 60_000);
    record.times.push(time);
    if (record.times.length >= 20) record.blockedUntil = time + 60_000;
  }

  // maxBytes: the reply is read whole, and a longer reply is refused with 502. `extra` overrides the default headers of a POST.
  function proxy(request, response, device, target, body, dashboard, maxBytes = 0, extra = null, timeoutMs = 30_000) {
    const headers = { host: `127.0.0.1:${localPort}`,
      ...(request.method === 'POST' ? { origin: `http://127.0.0.1:${localPort}`, 'content-type': 'application/json' } : {}), ...extra,
      'x-asb-phone-device-id': device.id, 'x-asb-phone-device-name': encodeURIComponent(device.name) };
    const gzipAccepted = dashboard && acceptsGzip(request.headers['accept-encoding']);
    if (gzipAccepted) headers['accept-encoding'] = 'gzip';
    if (request.headers['if-none-match']) headers['if-none-match'] = request.headers['if-none-match'];
    const unavailable = () => {
      // A refused long reply has ended already; the stopped upstream must not cut it.
      if (response.destroyed || response.writableEnded) return;
      // A started gzip stream can still flush into the reply, so a gzip reply always ends this way.
      if (response.headersSent || response.hasHeader('content-encoding')) response.destroy();
      else sendJson(response, 502, { error: 'ASB is not answering.' });
    };
    const upstream = http.request({ host: '127.0.0.1', port: localPort, method: request.method, path: target, headers }, (reply) => {
      for (const name of ['content-type', 'etag']) if (reply.headers[name] !== undefined) response.setHeader(name, reply.headers[name]);
      response.statusCode = reply.statusCode;
      reply.on('error', unavailable);
      if (dashboard) response.setHeader('vary', 'Accept-Encoding');
      if (maxBytes) {
        const chunks = [];
        let size = 0;
        reply.on('data', (chunk) => {
          size += chunk.length;
          if (size <= maxBytes) { chunks.push(chunk); return; }
          chunks.length = 0;
          upstream.destroy();
          if (response.destroyed) return;
          response.removeHeader('etag');
          sendJson(response, 502, { error: 'The ASB reply is too large.' });
        });
        reply.on('end', () => { if (size <= maxBytes && !response.destroyed) response.end(Buffer.concat(chunks)); });
        return;
      }
      if (gzipAccepted && reply.statusCode === 200) {
        response.setHeader('content-encoding', 'gzip');
        if (reply.headers['content-encoding'] === 'gzip') { reply.pipe(response); return; }
        const gzip = createGzip();
        gzip.on('error', unavailable);
        response.on('close', () => gzip.destroy());
        reply.pipe(gzip).pipe(response);
      } else reply.pipe(response);
    });
    upstreams.add(upstream);
    upstream.on('close', () => upstreams.delete(upstream));
    upstream.on('error', unavailable);
    upstream.setTimeout(timeoutMs, () => upstream.destroy());
    response.on('close', () => upstream.destroy());
    upstream.end(body);
  }

  const responseDone = (response) => (response.writableEnded || response.destroyed ? Promise.resolve()
    : new Promise((resolve) => {
      let settled = false;
      const done = () => { if (!settled) { settled = true; resolve(); } };
      response.once('finish', done);
      response.once('close', done);
    }));

  // The member routes of the machine group; only `join` takes a certificate that is not a member's.
  async function handlePeer(request, response, group, route, reject) {
    // The board route takes a pull (GET) and a push (POST).
    const method = route === 'v2/board' && request.method === 'GET' ? 'GET'
      : ['join', 'leave', 'deliver', 'answer', 'message', 'files', 'update', 'v2/resolve-session', 'v2/deliver', 'v2/board'].includes(route) ? 'POST' : 'GET';
    if (request.method !== method) { response.setHeader('allow', route === 'v2/board' ? 'GET, POST' : method); reject(405, 'Method not allowed.'); return; }
    const raw = request.socket.getPeerCertificate(true)?.raw;
    const caller = raw ? hash(raw) : '';
    // A removed machine learns it from a member; this reply does not count toward the throttle.
    if (caller && route !== 'join' && peer.removedFingerprint(caller)) { request.resume(); sendJson(response, 410, { error: 'This machine was removed from the group.' }); return; }
    if (!caller || (route !== 'join' && !peer.memberFingerprint(caller))) { reject(401, 'This machine is not in the group.'); return; }
    if (route === 'files') {
      if (!filesReady()) { reject(404, 'Route is not available.'); return; }
      const id = request.headers['x-asb-phone-device-id'];
      if (typeof id !== 'string' || !/^[A-Za-z0-9-]{1,64}$/.test(id)) { reject(400, INVALID_FILE); return; }
      const deviceId = `${caller}:${id}`;
      if (largeBodies.has(deviceId)) { reject(409, FILE_IN_FLIGHT); return; }
      largeBodies.add(deviceId);
      try {
        const { name, data } = await filesModule.readBody(request);
        if (response.destroyed || group !== listeners) return;
        if (!peer.memberFingerprint(caller)) { reject(401, 'This machine is not in the group.'); return; }
        if (!filesReady()) { reject(404, 'Route is not available.'); return; }
        const result = await filesModule.receive({ deviceId, rawName: name, data });
        if (!response.destroyed) sendJson(response, result.status, result.body);
      } catch (error) {
        if (!response.destroyed) reject(error.statusCode || 500, error.statusCode ? error.message : INVALID_FILE);
      } finally { largeBodies.delete(deviceId); }
      return;
    }
    try {
      // A relayed message can be 1 MiB of text (plan 9.7).
      const body = method === 'POST' ? await readBody(request, ['deliver', 'v2/deliver'].includes(route) ? 2 * 1024 * 1024
        : route === 'v2/board' ? BOARD_SYNC_MAX_BYTES : 64 * 1024, jsonBodyMs) : null;
      if (response.destroyed || group !== listeners) return;
      let value;
      try { value = body && JSON.parse(body.toString('utf8')); } catch {}
      let result;
      if (route === 'join') {
        if (!fields(value, ['code', 'name', 'addresses', 'port']) || typeof value.code !== 'string' || typeof value.name !== 'string') {
          reject(400, 'Invalid join request.'); return;
        }
        result = await peer.join(value, caller);
      } else if (route === 'leave') {
        if (!fields(value, [])) { reject(400, 'Invalid leave request.'); return; }
        result = await peer.leave(caller);
      } else if (route === 'update') {
        if (!fields(value, [])) { reject(400, 'Invalid update request.'); return; }
        result = await peer.update(caller);
      } else if (route === 'peers') result = await peer.peers();
      else if (route === 'bridge') result = await peer.bridge();
      else if (route === 'deliver') result = await peer.deliver(value, caller);
      else if (route === 'answer') {
        if (!validAnswer(value?.answer)) { reject(400, 'Invalid answer.'); return; }
        result = await peer.answer(value);
      } else if (route === 'chat') {
        // The member checks its own switch and row. The chat query has the same limits as the phone route.
        const params = new URL(request.url, 'https://asb').searchParams;
        const ids = params.getAll('threadId');
        params.delete('threadId');
        const board = params.getAll('board').length === 1 && params.get('board') === '1';
        if (board) params.delete('board');
        if (ids.length !== 1 || chatQuery(params) === null) { reject(400, 'Invalid query.'); return; }
        result = await peer.chat(ids[0], params.get('tools') === '1', params.get('before') ?? undefined,
          params.has('limit') ? Number(params.get('limit')) : undefined, board);
      } else if (route === 'message') {
        // Contract P2b §3: the exact body is the server's check (a body that is not JSON is a non-object value).
        result = await peer.message(value, caller);
      } else if (route === 'v2/resolve-session') result = await peer.resolveExact(value, caller);
      else if (route === 'v2/deliver') result = await peer.deliverExact(value, caller);
      else if (route === 'v2/board' && method === 'POST') result = await peer.board(value, caller);
      else if (route === 'v2/board') {
        const params = new URL(request.url, 'https://asb').searchParams;
        const since = params.get('since');
        if ([...params.keys()].join() !== 'since' || !/^(0|[1-9][0-9]{0,15})$/.test(since) || !Number.isSafeInteger(Number(since))) {
          reject(400, 'Invalid query.'); return;
        }
        result = await peer.boardPull(Number(since), caller);
      }
      else if (route === 'sessions' || route === 'activity' || route === 'package') {
        let answer;
        if (route === 'activity') {
          const period = new URL(request.url, 'https://asb').searchParams.get('period') ?? '7d';
          if (!ACTIVITY_PERIODS.includes(period)) { reject(400, 'Invalid period.'); return; }
          const { status, body } = await peer.activity(period);
          answer = { status, etag: '', body: JSON.stringify(body) };
        } else if (route === 'package') {
          const { status, body } = await peer.package();
          answer = { status, etag: '', body: JSON.stringify(body) };
        } else answer = await peer.sessions(request.headers['if-none-match']);
        if (response.destroyed) return;
        response.setHeader('vary', 'Accept-Encoding');
        if (answer.etag) response.setHeader('etag', answer.etag);
        if (answer.status === 304) { response.writeHead(304); response.end(); return; }
        const gzip = answer.status === 200 && acceptsGzip(request.headers['accept-encoding']);
        response.writeHead(answer.status, { 'content-type': 'application/json; charset=utf-8', ...(gzip ? { 'content-encoding': 'gzip' } : {}) });
        if (!gzip) { response.end(answer.body); return; }
        const stream = createGzip();
        stream.on('error', () => response.destroy());
        stream.pipe(response);
        stream.end(answer.body);
        return;
      } else {
        // The hello query carries the caller's current network; an old engine sends none, and a bad one changes nothing.
        if (route === 'hello') try { await peer.seen?.(caller, new URL(request.url, 'https://asb').searchParams); } catch {}
        result = { status: 200, body: route === 'hello' ? await peer.hello() : await peer.group() };
      }
      if (response.destroyed) return;
      if (result.status === 401) reject(401, result.body.error); else sendJson(response, result.status, result.body);
    } catch (cause) {
      const code = cause.statusCode === 408 || cause.statusCode === 413 ? cause.statusCode : 500;
      if (!response.destroyed) reject(code, code === 413 ? 'Request body too large.' : code === 408 ? cause.message : 'ASB cannot answer.');
    }
  }

  async function handle(request, response, group, kind) {
    const address = request.socket.remoteAddress;
    if (!isAllowedRemote(address, kind)) { request.socket.destroy(); return; }
    response.setHeader('cache-control', 'no-store');
    response.setHeader('x-content-type-options', 'nosniff');
    let pairRoute = false;
    const reject = (code, message) => {
      if (code === 401 || pairRoute) failed(address);
      // A stopped body (too large, or too slow) must also end the connection: the client cannot keep sending on it. The reply goes
      // first, and the socket ends after it is written.
      if (code === 408 || code === 413) {
        response.setHeader('connection', 'close');
        response.once('finish', () => request.socket.destroySoon());
      }
      request.resume();
      sendJson(response, code, { error: message });
    };
    if (throttled(address)) { reject(429, 'Too many failed attempts. Wait one minute.'); return; }
    let url;
    try { url = new URL(request.url, 'https://asb'); }
    catch { reject(400, 'Invalid request URL.'); return; }
    pairRoute = url.pathname === '/phone/v1/pair';
    // The bridge route exists only when the engine gives its function.
    const peerRoute = peer && url.pathname.match(typeof peer.bridge === 'function' ? /^\/peer\/v1\/(join|hello|group|sessions|leave|peers|deliver|bridge|activity|chat|message)$/
      : /^\/peer\/v1\/(join|hello|group|sessions|leave|peers|deliver|activity|chat|message)$/);
    // The activity, chat, and message routes exist only when the engine gives their function.
    if (peerRoute && (peerRoute[1] !== 'activity' || typeof peer.activity === 'function')
      && (peerRoute[1] !== 'chat' || typeof peer.chat === 'function') && (peerRoute[1] !== 'message' || typeof peer.message === 'function')) {
      await handlePeer(request, response, group, peerRoute[1], reject);
      return;
    }
    if (url.pathname === '/peer/v1/files' && typeof peer?.message === 'function') {
      await handlePeer(request, response, group, 'files', reject);
      return;
    }
    if (url.pathname === '/peer/v1/answer' && typeof peer?.answer === 'function') {
      await handlePeer(request, response, group, 'answer', reject);
      return;
    }
    // The machine update (src/machine-update.mjs).
    const updateRoute = peer && url.pathname.match(/^\/peer\/v1\/(package|update)$/)?.[1];
    if (updateRoute && typeof peer[updateRoute] === 'function') {
      await handlePeer(request, response, group, updateRoute, reject);
      return;
    }
    // The exact member routes (v2) and the board route exist only when the engine gives their function; every other /peer/v2 path is 404.
    const exactRoute = peer && url.pathname.match(/^\/peer\/v2\/(resolve-session|deliver|board)$/)?.[1];
    if (exactRoute && typeof peer[{ deliver: 'deliverExact', 'resolve-session': 'resolveExact', board: 'board' }[exactRoute]] === 'function') {
      await handlePeer(request, response, group, `v2/${exactRoute}`, reject);
      return;
    }
    if (!settings.enabled) { reject(404, 'Route is not available.'); return; }
    const match = url.pathname.match(/^\/phone\/v1\/threads\/([^/]{1,512})\/(open|mark-read|mark-unread|pin|unpin|move-pin|discard-result|keep-result|drawer-in|drawer-out|mute|unmute|answer|message)$/);
    const hello = url.pathname === '/phone/v1/hello';
    const inbox = url.pathname === '/phone/v1/connector/inbox';
    const dashboard = url.pathname === '/phone/v1/dashboard';
    const unread = url.pathname === '/phone/v1/settings/unread';
    // Contract 3: the two activity reads always, and the thread only when the PC owner turns on message text.
    const activity = url.pathname.match(settings.sendText === true ? /^\/phone\/v1\/activity\/(messages|usage|thread)$/
      : /^\/phone\/v1\/activity\/(messages|usage)$/)?.[1];
    // The chat of one session reads message text, so it has the same switch as the thread, at the match and after the token check.
    const chat = url.pathname.match(settings.sendText === true ? /^\/phone\/v1\/threads\/([^/]{1,512})\/chat$/ : /$^/)?.[1];
    // Contract F: phone file uploads exist only while `messageReady()`, at the match and again after the token check.
    const filesRoute = url.pathname === '/phone/v1/files';
    // PC device settings, including /api/phone/devices/<id>/permissions, are not on this allowlist.
    if (!pairRoute && !hello && !inbox && !dashboard && !unread && !chat && !(filesRoute && filesReady())
      && !(match && (match[2] === 'answer' ? answerReady() : match[2] === 'message' ? messageReady() : true)) && !activity) {
      reject(404, 'Route is not available.'); return;
    }
    const method = hello || inbox || dashboard || activity || chat ? 'GET' : 'POST';
    if (request.method !== method) { response.setHeader('allow', method); reject(405, 'Method not allowed.'); return; }
    try {
      let device;
      if (!pairRoute) {
        device = await serialize(async () => {
          const token = request.headers.authorization?.match(/^Bearer ([A-Za-z0-9_-]{43})$/)?.[1];
          if (!token) return null;
          const digest = Buffer.from(hash(token), 'hex');
          const found = settings.devices.find((item) => equal(digest, Buffer.from(item.tokenSha256, 'hex')));
          if (!found) {
            // A phone paired on another group member; its last-seen time is not saved here.
            const shared = peer?.phones().find((item) => equal(digest, Buffer.from(item.tokenHash, 'hex')));
            return shared ? { id: shared.deviceId, name: shared.name } : null;
          }
          found.lastSeenAtMs = now();
          dirty = true;
          if (now() - (seenSavedAt.get(found.id) || 0) >= 600_000) {
            seenSavedAt.set(found.id, now());
            try { await save(); } catch { error = 'ASB cannot save phone settings.'; }
          }
          return found;
        });
        if (!device) { reject(401, 'This phone is not paired with ASB.'); return; }
        if (inbox && CONNECTOR_DEVICE.test(device.name)) { reject(403, 'This device cannot read AI account inbox counts.'); return; }
      }
      if (response.destroyed || group !== listeners) return;
      // A revoke removes the saved permissions. A request that already authenticated must not fall back to the default flags.
      const pairingRemoved = () => device?.tokenSha256 && !settings.devices.includes(device);
      if (pairingRemoved()) { reject(401, 'This phone is not paired with ASB.'); return; }
      if (filesRoute) {
        if (!filesReady()) { reject(404, 'Route is not available.'); return; }
        const denied = deviceDenial(device.id, 'message');
        if (denied) { reject(403, denied); return; }
        if (largeBodies.has(device.id)) {
          response.setHeader('connection', 'close');
          response.once('finish', () => request.socket.destroySoon());
          sendJson(response, 409, { error: FILE_IN_FLIGHT });
          return;
        }
        largeBodies.add(device.id);
        try {
          let body;
          try { body = await filesModule.readBody(request); }
          catch (error) { reject(error.statusCode || 400, error.message); return; }
          if (pairingRemoved()) { reject(401, 'This phone is not paired with ASB.'); return; }
          // Forward only X-ASB-File-Name (plus internal device headers); Content-Type from the phone is never trusted.
          const done = responseDone(response);
          proxy(request, response, device, '/api/files', body.data, false, 0, {
            'content-type': 'application/octet-stream', 'content-length': String(body.data.length),
            'x-asb-file-name': body.rawHeader,
          }, FILES_PROXY_TIMEOUT_MS);
          await done;
          return;
        } finally {
          largeBodies.delete(device.id);
        }
      }
      const body = request.method === 'POST' ? await readBody(request, 64 * 1024, jsonBodyMs) : null;
      if (pairingRemoved()) { reject(401, 'This phone is not paired with ASB.'); return; }
      if (pairRoute) {
        let value;
        try { value = JSON.parse(body.toString('utf8')); } catch {}
        if (!fields(value, ['code', 'deviceName']) || typeof value.code !== 'string' || typeof value.deviceName !== 'string') {
          reject(400, 'Invalid pairing request.'); return;
        }
        let paired = null;
        await serialize(async () => {
          if (response.destroyed || group !== listeners) return;
          const current = activePairing();
          if (!current || !equal(Buffer.from(value.code), Buffer.from(current.code))) {
            if (current && ++current.failures >= 8) pairing = null;
            reject(403, 'This pairing code is not valid. Make a new one in ASB.'); return;
          }
          if (settings.devices.length >= 8) { reject(409, 'Remove a paired phone in ASB first.'); return; }
          const token = randomBytes(32).toString('base64url');
          let id;
          do { id = randomBytes(6).toString('hex'); } while (settings.devices.some((item) => item.id === id));
          const name = Array.from(value.deviceName.trim().replace(/[\x00-\x1f\x7f-\x9f]/g, '')).slice(0, 64).join('') || 'Phone';
          paired = { id, name, tokenSha256: hash(token), createdAtMs: now() };
          await save({ ...settings, devices: [...settings.devices, { ...paired, lastSeenAtMs: 0 }] });
          pairing = null;
          sendJson(response, 200, { deviceId: id, token, serverName: hostName, asbVersion, api: PHONE_API_VERSION });
        });
        // After the queue: the hook can call `devices()`.
        if (paired) await onPhonePaired(paired);
      } else if (hello) {
        const machineId = fingerprint.slice(0, 16);
        sendJson(response, 200, { api: PHONE_API_VERSION, asbVersion, deviceId: device.id, serverName: hostName,
          addresses: listening(), port: settings.port, machineId,
          engines: (peer?.engines() || []).map((engine) => engine.machineId === machineId
            ? { ...engine, addresses: listening(), port: settings.port } : engine), sendText: settings.sendText === true,
          answer: answerReady() && !deviceDenial(device.id, 'answer'), approve: approveReady() && !deviceDenial(device.id, 'approve'),
          message: messageReady() && !deviceDenial(device.id, 'message'), chatTools: true,
          files: filesReady() && !deviceDenial(device.id, 'message') });
      } else if (chat) {
        // The switch can go off while the phone waits for its token check.
        if (settings.sendText !== true) { reject(404, 'Route is not available.'); return; }
        // Contract P2b §2: a member row needs this home's sendText too, and its 404 text is the P2 one.
        if (chat.startsWith('m:') && !sendTextReady()) { reject(404, 'Route is not available.'); return; }
        const query = chatQuery(url.searchParams);
        if (query === null) { reject(400, 'Invalid query.'); return; }
        if (url.searchParams.has('before')) {
          const time = now();
          for (const [id, reads] of olderChatReads) { if (reads.at(-1) <= time - 60_000) olderChatReads.delete(id); }
          const recent = (olderChatReads.get(device.id) ?? []).filter((at) => at > time - 60_000);
          if (recent.length >= 20) { reject(429, 'Too many chat requests. Try again in a minute.'); return; }
          olderChatReads.set(device.id, [...recent, time]);
        }
        proxy(request, response, device, `/api/threads/${chat}/chat${query}`, body, false, 2 * 1024 * 1024);
      } else if (activity === 'thread') {
        // The switch can go off while the phone waits for its token check.
        if (settings.sendText !== true) { reject(404, 'Route is not available.'); return; }
        const query = threadQuery(url.searchParams);
        if (!query) { reject(400, 'Invalid query.'); return; }
        proxy(request, response, device, `/api/activity/thread?${query}`, body, false, 2 * 1024 * 1024);
      } else if (activity) {
        // Only a valid period goes on; every other query value stays here.
        const period = url.searchParams.get('period') ?? (activity === 'usage' ? '30d' : '7d');
        if (!(activity === 'usage' ? ACTIVITY_PERIODS : ACTIVITY_PERIODS.slice(0, 3)).includes(period)) { reject(400, 'Invalid period.'); return; }
        proxy(request, response, device, `/api/activity/${activity}?period=${period}${activity === 'messages' ? '&text=0' : ''}`, body, true);
      } else {
        if (match?.[2] === 'mute' || match?.[2] === 'unmute' || match?.[2] === 'drawer-in') {
          let value;
          try { value = JSON.parse(body.toString('utf8')); } catch {}
          const durations = match[2] === 'drawer-in' ? DRAWER_DURATIONS_MS : match[2] === 'mute' ? MUTE_DURATIONS_MS : [];
          if (!fields(value, []) && !(fields(value, ['durationMs']) && durations.includes(value.durationMs))) {
            reject(400, 'Invalid ASB session action.'); return;
          }
        }
        if (match?.[2] === 'answer') {
          let value;
          try { value = JSON.parse(body.toString('utf8')); } catch {}
          // A decision needs the approve switch, an answer the answer switch; a switch can go off while the phone waits for its token check.
          const approval = Object.hasOwn(Object(value), 'decision');
          if (!(approval ? approveReady() : answerReady())) { reject(404, 'Route is not available.'); return; }
          if (!validAnswer(value)) { reject(400, 'Invalid answer.'); return; }
          const denied = deviceDenial(device.id, approval ? 'approve' : 'answer');
          if (denied) { reject(403, denied); return; }
        }
        // A message needs the message switch; it can go off while the phone waits for its token check. The engine checks the body.
        if (match?.[2] === 'message') {
          if (!messageReady()) { reject(404, 'Route is not available.'); return; }
          const denied = deviceDenial(device.id, 'message');
          if (denied) { reject(403, denied); return; }
        }
        // Only with the text switch on does the dashboard carry the question text of a waiting Claude session.
        const query = [url.searchParams.get('force') === '1' ? 'force=1' : '',
          settings.sendText === true ? 'text=1' : '', url.searchParams.get('archived') === '1' ? 'archived=1' : ''].filter(Boolean).join('&');
        const target = inbox ? '/api/connector/inbox' : dashboard ? `/api/dashboard${query ? `?${query}` : ''}`
          : unread ? '/api/settings/unread' : `/api/threads/${match[1]}/${match[2]}`;
        // An open from the phone sends no activation token (brief WA item 5): the engine's spawn must not raise a window for a
        // phone request. A phone token is dropped here, not an error. Only the exact body {"via":"resume"} goes on: it starts a closed
        // CLI session in a new terminal window, and the engine checks that the row can resume.
        let resume = false;
        if (match?.[2] === 'open') {
          try {
            const value = JSON.parse(body.toString('utf8'));
            resume = fields(value, ['via']) && value.via === 'resume';
          } catch {}
        }
        const forwardBody = match?.[2] === 'open' ? (resume ? Buffer.from('{"via":"resume"}') : null) : body;
        proxy(request, response, device, target, forwardBody, dashboard);
      }
    } catch (cause) {
      const code = cause.statusCode === 408 || cause.statusCode === 413 ? cause.statusCode : 500;
      if (!response.destroyed) reject(code, code === 413 ? 'Request body too large.' : code === 408 ? cause.message : 'ASB cannot save phone settings.');
    }
  }

  // An address can come or go after the start (ZeroTier often starts after ASB), so the listeners follow it.
  const checkAddresses = () => serialize(async () => {
    if (timer && needsListener() && available() !== bound) await restart();
  }).catch(() => {});

  return {
    start: () => serialize(async () => {
      await load();
      filesModule?.start();
      await restart();
      timer ??= setInterval(checkAddresses, 30_000);
      timer.unref();
      return status();
    }),
    // The group loads after gateway.start(). Keep only peer routes when phone access is off.
    refreshPeerListener: () => serialize(async () => {
      if (timer && !settings.enabled) await restart();
    }),
    stop: () => serialize(async () => {
      clearInterval(timer);
      timer = null;
      filesModule?.stop();
      await closeListener();
      if (dirty) await save();
    }),
    status: () => serialize(async () => { await load(); return status(); }),
    // Sync: the engine asks it for each new question and each answer.
    answerReady,
    approveReady,
    messageReady,
    sendTextReady,
    files: filesModule,
    filesReady,
    deviceDenial,
    // The certificate is the machine identity, also while phone access is off: the ID is its first 16 fingerprint characters.
    identity: () => serialize(async () => {
      try { await certificate(); } catch { return ''; }
      return fingerprint.slice(0, 16);
    }),
    // The scope-tag function of the same identity, or null with no identity.
    referenceScopes: () => serialize(async () => {
      try {
        const material = await certificate();
        return referenceScopeTagger(platform === 'win32' ? material.passphrase : material.key);
      } catch { return null; }
    }),
    // The key of the reader positions file, or null with no identity.
    readerPositionsKey: () => serialize(async () => {
      try {
        const material = await certificate();
        return readerPositionsKeyFrom(platform === 'win32' ? material.passphrase : material.key);
      } catch { return null; }
    }),
    updateSettings: (value) => serialize(async () => {
      await load();
      // sendText, answer, approve, and message are optional; without them the saved values stay.
      const optional = [...SWITCHES, 'message'].filter((name) => Object.hasOwn(Object(value), name));
      if (!fields(value, ['enabled', 'bindAddresses', 'port', ...optional]) || optional.some((name) => typeof value[name] !== 'boolean')
        || typeof value.enabled !== 'boolean' || !validAddresses(value.bindAddresses)) {
        throw invalid('Invalid phone settings.');
      }
      const sendText = value.sendText ?? settings.sendText === true;
      if (value.answer === true && !sendText) throw invalid('Turn on message text first.');
      const answer = sendText && (value.answer ?? settings.answer === true);
      // Message text was off and stays off: the two switches keep their saved values, so the defaults of a new install last until it is on.
      const switches = sendText ? { answer, approve: answer && (value.approve ?? settings.approve === true) }
        : settings.sendText === true ? { answer: false, approve: false } : { answer: settings.answer, approve: settings.approve };
      if (value.approve === true && !answer) throw invalid('Turn on question answers first.');
      // The message switch lives in its own file, never in phone.json.
      const message = value.message ?? messageOn;
      if (!validPort(value.port) || value.port === localPort) throw invalid('The phone port must be from 1024 to 65535 and different from the ASB port.');
      const listed = listAddresses();
      if ((value.enabled && !value.bindAddresses.length)
        // A saved address that is absent now can stay selected; it is bound only when it is on this PC again.
        || !value.bindAddresses.every((address) => listed.some((item) => item.address === address) || settings.bindAddresses.includes(address))) {
        throw invalid('Choose a phone address on this PC.');
      }
      const before = settings;
      const messageBefore = messageOn;
      const { message: _message, ...valueRest } = value;
      await save({ ...settings, ...valueRest, bindAddresses: [...value.bindAddresses], ...switches });
      if (message !== messageOn) {
        await saveMessage(message);
        messageOn = message;
        onMessage(message);
      }
      // Only a switch changed: the routes read them per request, so the listeners and their sockets stay.
      const textOnly = (SWITCHES.some((name) => (settings[name] === true) !== (before[name] === true)) || message !== messageBefore)
        && settings.enabled === before.enabled && settings.port === before.port && settings.bindAddresses.join() === before.bindAddresses.join();
      if (!textOnly) await restart();
      return status();
    }),
    createPairing: () => serialize(async () => {
      const addresses = listening();
      if (!settings.enabled || !addresses.length) throw invalid('Turn on phone access first.');
      pairing = { code: randomBytes(20).toString('base64url'), expiresAtMs: now() + 600_000, failures: 0 };
      const values = { v: 2, a: addresses.map(({ kind, address }) => `${kind}:${address}`).join(','), p: settings.port,
        f: fingerprint, c: pairing.code, n: hostName };
      return { uri: `asb://pair?${Object.entries(values).map(([key, value]) => `${key}=${encodeURIComponent(value)}`).join('&')}`,
        expiresAtMs: pairing.expiresAtMs };
    }),
    updateDevicePermissions: (id, flags) => serialize(async () => {
      await load();
      if (!settings.devices.some((device) => device.id === id)) throw invalid('This phone is not paired with ASB.');
      if (!validPermissions(flags)) throw invalid('Invalid phone permissions.');
      await savePermissions(new Map(permissions).set(id, { ...flags }));
      return status();
    }),
    revokeDevice: async (id) => {
      const result = await serialize(async () => {
        await load();
        if (!validDeviceId(id)) throw invalid('Invalid phone ID.');
        await save({ ...settings, devices: settings.devices.filter((device) => device.id !== id) });
        seenSavedAt.delete(id);
        if (permissions.has(id)) {
          const next = new Map(permissions);
          next.delete(id);
          try { await savePermissions(next); }
          catch { permissions = next; warning = 'ASB cannot remove saved phone permissions.'; }
        }
        olderChatReads.delete(id);
        return status();
      });
      await onPhoneRevoked(id);
      return result;
    },
    devices: () => serialize(async () => {
      await load();
      return settings.devices.map(({ id, name, tokenSha256, createdAtMs, lastSeenAtMs }) => ({ id, name, tokenSha256, createdAtMs, lastSeenAtMs }));
    }),
    credentials: () => serialize(async () => ({ ...(await certificate()), fingerprint })),
  };
}
