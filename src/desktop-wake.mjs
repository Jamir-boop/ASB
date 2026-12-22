// Wakes a closed Claude Desktop Code session on Linux: ASB starts the app's own pinned Claude Code binary with no window
// (`claude --resume <CLI session ID> -p` with stream-json input), so a native SendMessage can start a turn. The owner turns it on with
// ASB's own `wake.json` and `wake-key` files; the key goes only into the environment of the process that ASB starts.
import { spawn as spawnChild } from 'node:child_process';
import { constants, promises as fs } from 'node:fs';
import { once } from 'node:events';
import os from 'node:os';
import path from 'node:path';
import { readLiveClaudeRegistry } from './claude-registry.mjs';
import { configDir as asbConfigDir } from './platform-paths.mjs';
import { programArgs, UUID } from './session-resume.mjs';

// The permission mode and the model of a local Desktop app row, from the app's session record. Only this engine reads it.
export const WAKE_LAUNCH = Symbol('ASB Claude Desktop wake launch');

export const WAKES_PER_HOUR = 6;
// The cap over all sessions: each wake starts a model turn outside the app.
export const WAKES_PER_HOUR_ALL = 20;
const PERMISSION_MODES = ['default', 'manual', 'acceptEdits', 'auto', 'bypassPermissions', 'dontAsk', 'plan'];
const MODEL = /^[A-Za-z0-9][A-Za-z0-9._:[\]-]{0,127}$/;
const LOOPBACK_HOSTS = ['127.0.0.1', '[::1]', 'localhost'];
const MAX_FILE_BYTES = 4096;
const refused = (message, code) => ({ result: 'refused', message, ...(code ? { code } : {}) });
const configError = (message) => Object.assign(new Error(message), { code: 'wake-config' });

// One of ASB's own wake files: a regular file of this user (no symlink); the key with mode 0600, the config with no group or other write.
// null when the file does not exist.
async function readOwnFile(file, secret, uid) {
  let handle;
  try {
    handle = await fs.open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (error) {
    if (error.code === 'ENOENT') return null;
    throw configError(`ASB cannot read ${path.basename(file)}: it must be a regular file, not a symlink.`);
  }
  try {
    const info = await handle.stat();
    if (!info.isFile() || info.uid !== uid) throw configError(`${path.basename(file)} must be a regular file of this user.`);
    if (secret ? (info.mode & 0o777) !== 0o600 : (info.mode & 0o022) !== 0) {
      throw configError(secret ? 'wake-key must have mode 0600.' : 'wake.json must not be writable by the group or others.');
    }
    if (info.size > MAX_FILE_BYTES) throw configError(`${path.basename(file)} is too large.`);
    return (await handle.readFile()).toString('utf8');
  } finally { await handle.close(); }
}

// `{ baseUrl, configDir }` of `<ASB config dir>/wake.json`, null when it does not exist. An unsafe or invalid file throws.
export async function readWakeConfig({ dir = asbConfigDir(), uid = process.getuid?.() } = {}) {
  const text = await readOwnFile(path.join(dir, 'wake.json'), false, uid);
  if (text === null) return null;
  let value;
  try { value = JSON.parse(text); } catch { throw configError('wake.json is not valid JSON.'); }
  if (!value || typeof value !== 'object' || Array.isArray(value) || Object.keys(value).some((key) => !['baseUrl', 'configDir'].includes(key))
    || typeof value.baseUrl !== 'string' || typeof value.configDir !== 'string' || !path.isAbsolute(value.configDir)) {
    throw configError('wake.json needs only "baseUrl" and an absolute "configDir".');
  }
  let url;
  try { url = new URL(value.baseUrl); } catch { throw configError('The baseUrl of wake.json is not a URL.'); }
  // A token sent over plain HTTP must stay on this PC.
  if (url.username || url.password || !(url.protocol === 'https:' || (url.protocol === 'http:' && LOOPBACK_HOSTS.includes(url.hostname)))) {
    throw configError('The baseUrl of wake.json must use https, or http only to 127.0.0.1, ::1, or localhost.');
  }
  return { baseUrl: value.baseUrl, configDir: path.resolve(value.configDir) };
}

async function readWakeKey(dir, uid) {
  const text = await readOwnFile(path.join(dir, 'wake-key'), true, uid);
  const key = text?.trim();
  // Never put the key or a part of it in a message.
  if (!key || /[\s\p{C}]/u.test(key)) throw configError('wake-key is missing or is not one line of text.');
  return key;
}

const versionParts = (name) => /^\d+(?:\.\d+)*$/.test(name) ? name.split('.').map(Number) : null;
const compareVersions = (a, b) => {
  for (let index = 0; index < Math.max(a.length, b.length); index++) {
    const difference = (b[index] ?? 0) - (a[index] ?? 0);
    if (difference) return difference;
  }
  return 0;
};

// The newest `<app dir>/claude-code/<version>/<hash>/claude` that resolves inside that folder and is an executable regular file of this
// user. No other claude binary is used.
export async function wakeBinary(appDir, uid = process.getuid?.()) {
  let root;
  try { root = await fs.realpath(path.join(appDir, 'claude-code')); } catch { return null; }
  const candidates = [];
  for (const version of await fs.readdir(root).catch(() => [])) {
    const parts = versionParts(version);
    if (!parts) continue;
    for (const hash of await fs.readdir(path.join(root, version)).catch(() => [])) {
      try {
        const real = await fs.realpath(path.join(root, version, hash, 'claude'));
        if (!real.startsWith(root + path.sep)) continue;
        const info = await fs.stat(real);
        if (!info.isFile() || info.uid !== uid || (info.mode & 0o100) === 0) continue;
        candidates.push({ real, parts, mtimeMs: info.mtimeMs });
      } catch { /* Not a binary. */ }
    }
  }
  candidates.sort((a, b) => compareVersions(a.parts, b.parts) || b.mtimeMs - a.mtimeMs);
  return candidates[0]?.real ?? null;
}

// Only what Claude Code needs to run: no CLAUDE_CODE_* or ANTHROPIC_* value of the engine goes to the child.
function childEnv(env, homeDir, configDir, baseUrl, key) {
  const kept = Object.fromEntries(Object.entries(env).filter(([name]) => /^XDG_/.test(name)
    || ['PATH', 'HOME', 'LANG', 'USER', 'LOGNAME', 'SHELL', 'TMPDIR'].includes(name)));
  // Claude reads ~/.claude.json only without CLAUDE_CONFIG_DIR (as in src/session-resume.mjs).
  return { ...kept, ...(path.resolve(configDir) === path.resolve(homeDir, '.claude') ? {} : { CLAUDE_CONFIG_DIR: configDir }),
    ANTHROPIC_BASE_URL: baseUrl, ANTHROPIC_AUTH_TOKEN: key };
}

export function createDesktopWake({ platform = process.platform, env = process.env, homeDir = os.homedir(), dir = asbConfigDir(env, platform, homeDir),
  uid = process.getuid?.(), spawn = spawnChild, procDir, now = Date.now, idleMs = 30_000, graceMs = 5_000, pollMs = 1_000,
  stallMs = 15 * 60_000, log = (line) => process.stderr.write(`ASB wake: ${line}\n`) } = {}) {
  const children = new Map();
  // The hold of each running child: a bind to it restarts its grace and counts as activity for its idle end.
  const holds = new Map();
  const pending = new Set();
  // Sessions whose hidden process has its stdin closed but still runs: a message sent to it now would be lost.
  const stopping = new Set();
  const starts = new Map();
  let allStarts = [];

  // A live process of the session in the profile registry (app or hidden), or any claude process with one of its IDs in its argv.
  const sessionRecords = async (configDir, ids, hostSessionId) => (await readLiveClaudeRegistry([path.join(configDir, 'sessions')])
    .catch(() => [])).filter((record) => ids.has(String(record.sessionId).toLowerCase()) || record.hostSessionId === hostSessionId);
  const anyProcess = async (configDir, ids, hostSessionId) => (await sessionRecords(configDir, ids, hostSessionId)).length > 0
    || (await programArgs('claude', { procDir, uid }).catch(() => [])).some((argv) => argv.some((arg) => ids.has(arg.toLowerCase())));

  // The lifetime rules: end at the first turn result when no other message comes within the grace, after idleMs with no message,
  // and as soon as its turn ends when another process of the session appears. The child ends when its stdin closes.
  const watch = (child, key, { configDir, ids, hostSessionId }) => {
    const startedAtMs = now();
    let readyAtMs = 0, lastEventAtMs = startedAtMs, lastResultAtMs = 0, inTurn = false, sawTurn = false, closeAtTurnEnd = false, ended = false;
    let heldAtMs = 0;
    let grace = null;
    const stopGrace = () => { clearTimeout(grace); grace = null; };
    const startGrace = () => { stopGrace(); grace = setTimeout(() => { grace = null; end('the turn ended'); }, graceMs); };
    const end = (reason) => {
      if (ended) return;
      ended = true;
      stopping.add(key);
      stopGrace();
      log(`session ${key.slice(0, 8)} ends: ${reason}.`);
      child.stdin.end();
      setTimeout(() => { if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM'); }, 60_000).unref();
    };
    let buffered = '';
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      buffered += chunk;
      const lines = buffered.split('\n');
      buffered = lines.pop().slice(-1024 * 1024);
      for (const line of lines) {
        let event;
        try { event = JSON.parse(line); } catch { continue; }
        lastEventAtMs = now();
        // ASB answers no host request (an auth refresh, a permission prompt): it ends the process.
        if (event?.type === 'control_request') { end('Claude asked the host for an answer'); continue; }
        if (event?.type === 'result') {
          inTurn = false;
          lastResultAtMs = now();
          if (closeAtTurnEnd) end('another process has the session');
          else startGrace();
        } else if (['assistant', 'user', 'stream_event'].includes(event?.type)) {
          inTurn = true;
          sawTurn = true;
          stopGrace();
        }
      }
    });
    const poll = setInterval(async () => {
      if (ended) return;
      const records = await sessionRecords(configDir, ids, hostSessionId);
      if (ended) return;
      const own = records.find((record) => record.pid === child.pid);
      if (!readyAtMs && typeof own?.messagingSocketPath === 'string') readyAtMs = now();
      // A message can take a while to give its first stdout event; the registry shows the turn at once.
      if (own?.status === 'busy' && own.statusUpdatedAt > lastResultAtMs) {
        if (!inTurn) lastEventAtMs = now();
        inTurn = sawTurn = true;
        stopGrace();
      }
      if (records.some((record) => record.pid !== child.pid)) {
        closeAtTurnEnd = true;
        if (!inTurn) end('another process has the session');
      } else if (!sawTurn && now() - Math.max(readyAtMs || startedAtMs, heldAtMs) >= idleMs) end(readyAtMs ? 'no message came' : 'it did not start');
      else if (inTurn && now() - lastEventAtMs >= stallMs) end('its turn showed no progress');
    }, pollMs);
    const hold = () => {
      if (ended) return;
      heldAtMs = now();
      if (grace) startGrace();
    };
    holds.set(key, hold);
    child.on('exit', () => {
      ended = true;
      clearInterval(poll);
      stopGrace();
      if (holds.get(key) === hold) holds.delete(key);
      if (children.get(key) === child) {
        children.delete(key);
        stopping.delete(key);
      }
    });
  };
  // The running child that ASB started for this CLI session ID, while it still takes messages (not stopping, not exited).
  const ownedProcess = (cliSessionId) => {
    const key = String(cliSessionId).toLowerCase();
    const child = children.get(key);
    return child && !stopping.has(key) && child.exitCode === null && child.signalCode === null && child.pid ? { pid: child.pid } : null;
  };

  return {
    config: () => platform === 'linux' ? readWakeConfig({ dir, uid }) : Promise.resolve(null),
    // `row` is a local Desktop app row; `appDir` and `configDir` are its source's app folder and Claude profile folder.
    async wake(row, { appDir, configDir, config }) {
      const ids = new Set((row.cliSessionIds || []).map((id) => String(id).toLowerCase()));
      const cliSessionId = row.cliSessionIds?.[0];
      if (platform !== 'linux' || typeof cliSessionId !== 'string' || !UUID.test(cliSessionId)) return refused('ASB cannot wake this session.');
      if (path.resolve(configDir) !== config.configDir) return refused('The wake config is for another Claude profile.');
      const key = cliSessionId.toLowerCase();
      if (stopping.has(key)) return refused('It is stopping. Try again in a moment.', 'busy');
      if (children.has(key)) {
        holds.get(key)?.();
        return { result: 'live' };
      }
      if (pending.has(key)) return refused('ASB is already starting this session.', 'busy');
      pending.add(key);
      try { return await start(row, key, ids, cliSessionId, { appDir, configDir, config }); } finally { pending.delete(key); }
    },
    ownedProcess,
    // A hidden process runs or starts now: a stop of this engine would close its pipes in the middle of a turn.
    running: () => children.size > 0 || pending.size > 0,
    // A bind to the owned child (and a live answer of an open): its grace starts again and its idle time counts from now, so it cannot
    // end between the bind and the delivery. False when ASB owns no such child.
    hold(cliSessionId) {
      if (!ownedProcess(cliSessionId)) return false;
      holds.get(String(cliSessionId).toLowerCase())?.();
      return true;
    },
    // For tests and a stopping engine: closes the stdin of every hidden process.
    close() { for (const child of children.values()) child.stdin.end(); },
  };

  async function start(row, key, ids, cliSessionId, { appDir, configDir, config }) {
    if (await anyProcess(configDir, ids, row.externalId)) return { result: 'live' };
    const recent = (starts.get(key) || []).filter((atMs) => now() - atMs < 3_600_000);
    starts.set(key, recent);
    if (recent.length >= WAKES_PER_HOUR) return refused(`ASB woke this session ${WAKES_PER_HOUR} times in the last hour.`, 'limit');
    allStarts = allStarts.filter((atMs) => now() - atMs < 3_600_000);
    if (allStarts.length >= WAKES_PER_HOUR_ALL) {
      return refused(`ASB woke ${WAKES_PER_HOUR_ALL} sessions in the last hour. Open the session in the app, or try again later.`, 'limit');
    }
    const mode = row.permissionMode || 'default';
    if (!PERMISSION_MODES.includes(mode)) return refused('ASB does not know the permission mode of this session.');
    if (typeof row.model !== 'string' || !MODEL.test(row.model)) return refused('ASB does not know the model of this session.');
    try {
      if (!path.isAbsolute(row.cwd) || !(await fs.stat(row.cwd)).isDirectory()) return refused('The session folder is gone.');
    } catch { return refused('The session folder is gone.'); }
    const binary = await wakeBinary(appDir, uid);
    if (!binary) return refused('The Claude app has no Claude Code binary to wake this session.');
    let wakeKey;
    try { wakeKey = await readWakeKey(dir, uid); } catch (error) { return refused(error.message); }
    const child = spawn(binary, ['--resume', cliSessionId, '-p', '--input-format', 'stream-json', '--output-format', 'stream-json',
      '--verbose', '--permission-prompts', 'none', '--permission-mode', mode, '--model', row.model],
    { cwd: row.cwd, env: childEnv(env, homeDir, configDir, config.baseUrl, wakeKey), stdio: ['pipe', 'pipe', 'ignore'] });
    children.set(key, child);
    try { await once(child, 'spawn'); } catch {
      children.delete(key);
      return refused('ASB could not start Claude Code.');
    }
    child.stdin.on('error', () => {});
    recent.push(now());
    allStarts.push(now());
    watch(child, key, { configDir, ids, hostSessionId: row.externalId });
    log(`session ${key.slice(0, 8)} started, PID ${child.pid}.`);
    return { result: 'opened', notes: ['ASB started it with no window. It stops after its turn, or after 30 s with no message.'] };
  }
}
