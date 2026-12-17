// The OpenCode desktop app (scheme `opencode`) and OpenCode Rune (discontinued) open one session from a link:
// <scheme>://session?id=<id>, with no confirm dialog. ASB finds the scheme in a desktop file of the user and never starts the app to detect it.
// The sessions that a running app shows come from its UI store `$XDG_DATA_HOME/<data folder>/opencode.sqlite`: `rune-opencode.stable`
// (slug `opencode`), `rune-opencode.beta` (`opencode-rune`), `rune-opencode` (`opencode-dev`, `opencode-dev-local`, and the old Rune).
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { withSqliteDatabase } from './codex-data.mjs';

// The scheme of each app in the preference order: the official OpenCode app, then the Rune channels stable, beta, dev, local.
// It is also the only allowlist of the link.
export const RUNE_SCHEMES = ['opencode', 'opencode-rune-stable', 'opencode-rune-beta', 'opencode-rune', 'opencode-rune-dev'];
// The MimeType values of the schemes, made from the one list above.
const HANDLER_MIMES = new Set(RUNE_SCHEMES.map((scheme) => `x-scheme-handler/${scheme}`));
// The window class of the official app (`ai.opencode.desktop`, and `ai.opencode.desktop.dev` for its dev channel).
const OFFICIAL_WM_CLASS = /^StartupWMClass=ai\.opencode\.desktop(\.[a-z0-9-]+)?$/m;
const MIME_LINE = /^MimeType=(.+)$/gm;
const MAX_ID_BYTES = 256;

const linkScheme = (link) => /^([a-z0-9-]+):\/\//.exec(String(link || ''))?.[1] || '';

// The link of one session, or '' when the scheme is not an OpenCode app scheme or the ID cannot make one:
// 1 to 256 UTF-8 bytes, well formed, and no control character. The ID is percent-encoded.
export function openCodeRuneLink(scheme, id) {
  if (!RUNE_SCHEMES.includes(scheme) || typeof id !== 'string' || !id || !id.isWellFormed()) return '';
  if (Buffer.byteLength(id, 'utf8') > MAX_ID_BYTES || /\p{Cc}/u.test(id)) return '';
  return `${scheme}://session?id=${encodeURIComponent(id)}`;
}

// True only for the canonical link of this ID on an OpenCode app scheme, so a changed link cannot pass.
export function isOpenCodeRuneLink(link, id) {
  return typeof link === 'string' && openCodeRuneLink(linkScheme(link), id) === link && link !== '';
}

// $XDG_DATA_HOME/applications, then each folder of $XDG_DATA_DIRS + /applications. Relative values are ignored, as the spec says.
export const applicationFolders = (env, homeDir) => [env.XDG_DATA_HOME || path.join(homeDir, '.local', 'share'),
  ...String(env.XDG_DATA_DIRS || '/usr/local/share:/usr/share').split(':')]
  .filter((dir) => path.isAbsolute(dir)).map((dir) => path.join(dir, 'applications'));

// The scheme of the installed OpenCode app or Rune, or '' when no desktop file registers one. Reads desktop files only, and no process starts.
export async function findOpenCodeRuneHandler({ env = process.env, homeDir = os.homedir(), platform = process.platform,
  readDir = fs.readdir, readFile = fs.readFile } = {}) {
  if (platform !== 'linux') return '';
  const found = new Set();
  for (const folder of applicationFolders(env, homeDir)) {
    for (const name of await readDir(folder).catch(() => [])) {
      if (!name.endsWith('.desktop')) continue;
      const text = await readFile(path.join(folder, name), 'utf8').catch(() => '');
      if (/^Hidden=true$/m.test(text)) continue;
      for (const [, value] of text.matchAll(MIME_LINE)) {
        for (const type of value.toLowerCase().split(';')) {
          const mime = type.trim();
          if (!HANDLER_MIMES.has(mime)) continue;
          const scheme = mime.slice('x-scheme-handler/'.length);
          // `opencode://` is a generic name that another app can claim, so it also needs the window class of the official app.
          if (scheme === 'opencode' && !OFFICIAL_WM_CLASS.test(text)) continue;
          found.add(scheme);
        }
      }
    }
  }
  return RUNE_SCHEMES.find((scheme) => found.has(scheme)) || '';
}

// One lookup per engine for 60 s, also cleared with the other source checks (a profile save or a removed profile): an app install
// after the engine start shows within a minute, not on every scan.
const handlers = new Map();
const HANDLER_TTL_MS = 60_000;
export function cachedOpenCodeRuneHandler({ platform = process.platform, nowMs = Date.now(), ...options } = {}) {
  const kept = handlers.get(platform);
  if (kept && nowMs >= kept.atMs && nowMs - kept.atMs < HANDLER_TTL_MS) return kept.result;
  const entry = { atMs: nowMs, result: findOpenCodeRuneHandler({ platform, ...options }) };
  handlers.set(platform, entry);
  return entry.result;
}

export function invalidateOpenCodeRune() {
  handlers.clear();
}

// The data folder (under $XDG_DATA_HOME) of each package slug of the official app: deb/rpm `<root>/bin/<slug>` and AppImage mounts
// alike have the bundled CLI at `<root>/share/<slug>/opencode-cli`. The standalone CLI and the background server have none.
const APP_FOLDERS = { opencode: 'rune-opencode.stable', 'opencode-dev': 'rune-opencode', 'opencode-rune': 'rune-opencode.beta',
  'opencode-dev-local': 'rune-opencode' };
const APP_EXE = /^(.+)\/bin\/(opencode|opencode-dev|opencode-rune|opencode-dev-local)$/;

// The data folder names of the running official apps of this user, and `rune-opencode` for a live old Rune (comm `opencode-rune`).
async function runningAppFolders(procDir) {
  const folders = new Set();
  for (const pid of await fs.readdir(procDir)) {
    if (!/^[0-9]+$/.test(pid)) continue;
    const dir = path.join(procDir, pid);
    try {
      if ((await fs.stat(dir)).uid !== process.getuid()) continue;
      const exe = APP_EXE.exec((await fs.readlink(path.join(dir, 'exe')).catch(() => '')).replace(/ \(deleted\)$/, ''));
      if (exe && (await fs.stat(path.join(exe[1], 'share', exe[2], 'opencode-cli')).catch(() => null))?.isFile()) folders.add(APP_FOLDERS[exe[2]]);
      else if (/^opencode-rune\n?$/.test(await fs.readFile(path.join(dir, 'comm'), 'utf8'))) folders.add('rune-opencode');
    } catch { /* The process can exit during the scan. */ }
  }
  return folders;
}

function readStoreSessions(database) {
  return withSqliteDatabase(database, async (query) => {
    const settings = await query("SELECT value FROM state WHERE name='opencode.settings' AND key='windowIds' LIMIT 2");
    if (settings.length !== 1 || typeof settings[0].value !== 'string') return new Set();
    const windows = JSON.parse(settings[0].value);
    if (!Array.isArray(windows) || !windows.length || windows.length > 16
      || windows.some((id) => typeof id !== 'string' || !/^[A-Za-z0-9]{1,64}$/.test(id))) return new Set();
    const names = windows.map((id) => `'opencode.window.${id}.dat'`).join(',');
    const rows = await query(`SELECT value FROM state WHERE name IN (${names}) AND key='lastActiveUrl'
      AND length(CAST(value AS BLOB)) <= 4096 LIMIT 17`);
    const sessions = new Set();
    for (const { value } of rows) {
      if (typeof value !== 'string') continue;
      let url;
      try { url = JSON.parse(value); } catch { continue; }
      const id = typeof url === 'string' && /\/session\/(ses_[A-Za-z0-9]{1,64})$/.exec(url)?.[1];
      if (id) sessions.add(id);
    }
    return sessions;
  });
}

// The union of the sessions of each running app; an error in one store gives no IDs for that store only.
async function readRuneSessions(procDir, dataHome) {
  const folders = [...await runningAppFolders(procDir)].sort().slice(0, 3);
  const stores = await Promise.all(folders.map((folder) => readStoreSessions(path.join(dataHome, folder, 'opencode.sqlite')).catch(() => new Set())));
  return new Set(stores.flatMap((ids) => [...ids]));
}

let runeScan;
export async function openCodeRuneSessions({ platform = process.platform, procDir = '/proc', env = process.env,
  homeDir = os.homedir(), nowMs = Date.now() } = {}) {
  if (platform !== 'linux') return new Set();
  const dataHome = path.isAbsolute(env.XDG_DATA_HOME || '') ? env.XDG_DATA_HOME : path.join(homeDir, '.local', 'share');
  while (runeScan?.pending && (runeScan.procDir !== procDir || runeScan.dataHome !== dataHome)) await runeScan.result;
  if (runeScan?.procDir === procDir && runeScan.dataHome === dataHome && (runeScan.pending || nowMs >= runeScan.atMs && nowMs - runeScan.atMs < 5000)) return runeScan.result;
  const entry = { procDir, dataHome, atMs: nowMs, pending: true };
  entry.result = readRuneSessions(procDir, dataHome).catch(() => new Set()).finally(() => { entry.pending = false; });
  runeScan = entry;
  return entry.result;
}
