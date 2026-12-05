// The desktop app of an open (brief OR item 1a): the GNOME Shell extension gets one `asb-raise` event per successful open, and an app
// launch names the `.desktop` file that the event raises. Reads desktop files only (the opencode-rune folders, cached for 60 s).
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { applicationFolders } from './opencode-rune.mjs';

export const APP_ID = /^[A-Za-z0-9._-]{1,128}\.desktop$/;
const MIME_LINE = /^MimeType=(.+)$/gm;
const EXEC_LINE = /^Exec=(.*)$/m;
// The link type of each builtin row (brief OR item 1a).
const LINK_MIME = { 'claude-desktop-code': 'x-scheme-handler/claude', codex: 'x-scheme-handler/codex' };

// The Exec first word per the desktop entry spec: a quoted first word gives its text, with an escaped quote or backslash as one
// character; else the text up to the first blank.
export function execProgram(exec) {
  const value = String(exec ?? '').trimStart();
  if (!value) return '';
  if (!value.startsWith('"')) return value.split(/\s/)[0];
  let text = '';
  for (let index = 1; index < value.length; index++) {
    const char = value[index];
    if (char === '\\' && index + 1 < value.length) { text += value[++index]; continue; }
    if (char === '"') return text;
    text += char;
  }
  return '';
}

// Every desktop file of the folders as [name, text], in folder order. One list per 60 s, the TTL of the opencode-rune reader.
const desktopLists = new Map();
const TTL_MS = 60_000;

async function readDesktopFiles({ env, homeDir, readDir, readFile }) {
  const files = [];
  for (const folder of applicationFolders(env, homeDir)) {
    for (const name of await readDir(folder).catch(() => [])) {
      if (!name.endsWith('.desktop')) continue;
      const text = await readFile(path.join(folder, name), 'utf8').catch(() => '');
      if (/^Hidden=true$/m.test(text)) continue;
      files.push([name, text]);
    }
  }
  return files;
}

function desktopFiles(options) {
  // A test's own readers are their own list, never a real folder's: read with them and keep nothing.
  if (options.readDir || options.readFile) return readDesktopFiles(options);
  const root = options.env.XDG_DATA_HOME || `${options.homeDir}/.local/share`;
  const kept = desktopLists.get(root);
  const now = options.nowMs ?? Date.now();
  if (kept && now >= kept.atMs && now - kept.atMs < TTL_MS) return kept.result;
  const entry = { atMs: now, result: readDesktopFiles(options) };
  desktopLists.set(root, entry);
  return entry.result;
}

export function invalidateDesktopApps() {
  desktopLists.clear();
}

const hasMime = (text, mime) => [...text.matchAll(MIME_LINE)]
  .some(([, value]) => value.toLowerCase().split(';').some((type) => type.trim() === mime));

// The folders of the XDG MIME Applications spec order: the config folders, then the application folders. A relative path is ignored.
export function mimeAppsFolders(env = {}, homeDir = os.homedir()) {
  return [env.XDG_CONFIG_HOME || path.join(homeDir, '.config'),
    ...String(env.XDG_CONFIG_DIRS || '/etc/xdg').split(':')]
    .concat(applicationFolders(env, homeDir))
    .filter((dir) => path.isAbsolute(dir));
}

// The `[Default Applications]` value of a mimeapps.list text for the type, or undefined when the file has no key for it. A key of
// another section (for example `[Added Associations]`) does not count.
export function defaultApplication(text, mime) {
  let section = false;
  for (const line of String(text ?? '').split(/\r?\n/)) {
    const value = line.trim();
    if (value.startsWith('[')) { section = value === '[Default Applications]'; continue; }
    const index = section ? value.indexOf('=') : -1;
    if (index > 0 && value.slice(0, index).trim() === mime) return value.slice(index + 1);
  }
  return undefined;
}

// The first id of the user's default handler for the type that is one of the matched files, or null. The first file that has a key
// for the type decides, in the spec order: each `<desktop>-mimeapps.list` of `$XDG_CURRENT_DESKTOP` (split on `:`, lower case),
// then `mimeapps.list`, in each folder. Reads the few small files on each two-match lookup, with no process and no cache.
async function defaultHandler({ ids, mime, env, homeDir, readFile }) {
  const desktops = String(env.XDG_CURRENT_DESKTOP || '').toLowerCase().split(':').filter(Boolean);
  const names = [...desktops.map((name) => `${name}-mimeapps.list`), 'mimeapps.list'];
  for (const folder of mimeAppsFolders(env, homeDir)) {
    for (const name of names) {
      const text = await readFile(path.join(folder, name), 'utf8').catch(() => null);
      if (text === null) continue;
      const value = defaultApplication(text, mime);
      if (value === undefined) continue;
      // An id that is not one of the matched files is skipped; with none left, the next file decides (the spec's installed rule).
      const id = value.split(';').map((item) => item.trim()).find((item) => ids.has(item));
      if (id) return id;
    }
  }
  return null;
}

// The one `.desktop` id of an app open, or null (brief OR item 1a). A source with a launcher names the file whose Exec first word is
// the launcher; a builtin source, or a given link type (an OpenCode Rune scheme), names the file that registers that link type. Two or more files that claim the link type use the
// user's default handler from the mimeapps.list files; with no default, or a default that is not one of them, null: the wrong app
// is worse than none.
export async function findDesktopAppId({ launcher, provider, linkType } = {}, { env = {}, homeDir = os.homedir(),
  platform = process.platform, readDir = fs.readdir, readFile = fs.readFile, nowMs } = {}) {
  if (platform !== 'linux') return null;
  const mime = linkType || LINK_MIME[provider];
  if (!launcher && !mime) return null;
  const ids = new Set();
  for (const [name, text] of await desktopFiles({ env, homeDir, readDir, readFile, nowMs })) {
    if (launcher ? execProgram(text.match(EXEC_LINE)?.[1]) === launcher : hasMime(text, mime)) ids.add(name);
  }
  if (ids.size === 0) return null;
  const id = ids.size === 1 ? [...ids][0] : await defaultHandler({ ids, mime, env, homeDir, readFile });
  return id && APP_ID.test(id) ? id : null;
}
