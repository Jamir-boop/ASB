// OpenCode Rune opens one session from a link: <scheme>://session?id=<id>, with no confirm dialog.
// The scheme follows the Rune channel. ASB finds it in a desktop file of the user and never starts Rune to detect it.
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

// The scheme of each channel in the preference order, stable, beta, dev, local. It is also the only allowlist of the link.
export const RUNE_SCHEMES = ['opencode-rune-stable', 'opencode-rune-beta', 'opencode-rune', 'opencode-rune-dev'];
// The MimeType values of the four schemes, made from the one list above.
const HANDLER_MIMES = new Set(RUNE_SCHEMES.map((scheme) => `x-scheme-handler/${scheme}`));
const MIME_LINE = /^MimeType=(.+)$/gm;
const MAX_ID_BYTES = 256;

const linkScheme = (link) => /^([a-z0-9-]+):\/\//.exec(String(link || ''))?.[1] || '';

// The link of one session, or '' when the scheme is not a Rune scheme or the ID cannot make one:
// 1 to 256 UTF-8 bytes, well formed, and no control character. The ID is percent-encoded.
export function openCodeRuneLink(scheme, id) {
  if (!RUNE_SCHEMES.includes(scheme) || typeof id !== 'string' || !id || !id.isWellFormed()) return '';
  if (Buffer.byteLength(id, 'utf8') > MAX_ID_BYTES || /\p{Cc}/u.test(id)) return '';
  return `${scheme}://session?id=${encodeURIComponent(id)}`;
}

// True only for the canonical link of this ID on a Rune scheme, so a changed link cannot pass.
export function isOpenCodeRuneLink(link, id) {
  return typeof link === 'string' && openCodeRuneLink(linkScheme(link), id) === link && link !== '';
}

// $XDG_DATA_HOME/applications, then each folder of $XDG_DATA_DIRS + /applications. Relative values are ignored, as the spec says.
export const applicationFolders = (env, homeDir) => [env.XDG_DATA_HOME || path.join(homeDir, '.local', 'share'),
  ...String(env.XDG_DATA_DIRS || '/usr/local/share:/usr/share').split(':')]
  .filter((dir) => path.isAbsolute(dir)).map((dir) => path.join(dir, 'applications'));

// The scheme of the installed Rune, or '' when no desktop file registers one. Reads desktop files only, and no process starts.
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
          if (HANDLER_MIMES.has(type.trim())) found.add(type.trim().slice('x-scheme-handler/'.length));
        }
      }
    }
  }
  return RUNE_SCHEMES.find((scheme) => found.has(scheme)) || '';
}

// One lookup per engine for 60 s, also cleared with the other source checks (a profile save or a removed profile): a Rune install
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
