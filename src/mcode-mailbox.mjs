import { randomUUID } from 'node:crypto';
import { constants, promises as fs } from 'node:fs';
import path from 'node:path';
import { MCODE_SESSION_ID } from './mcode-data.mjs';

// Space for 6000 UTF-8 code points and the JSON wrapper.
const MAX_BYTES = 24 * 1024;
export const MCODE_MAILBOX_TTL_MS = 60 * 60_000;
// The one size rule of a framed mcode message: a full phone message (4000 code points, files, and the Bridge header) fits.
export const MCODE_TEXT_MAX_CHARS = 6000;
export const MCODE_TEXT_MAX_LINES = 60;

export function safeMcodeText(text) {
  return typeof text === 'string' && text.length > 0 && (text.length <= MCODE_TEXT_MAX_CHARS || [...text].length <= MCODE_TEXT_MAX_CHARS)
    && text.split('\n').length <= MCODE_TEXT_MAX_LINES && !/[\x00-\x08\x0b-\x1f\x7f-\x9f]/.test(text);
}

// The text of a message to mcode, typeable and storable: CR and CRLF become LF, every control character except tab and newline
// (including ESC) is removed. A peer message that starts with /, !, or ? gets a plain first line so it cannot open an mcode
// command, shell input, or the help overlay; authenticated phone input is typed unchanged after cleanup.
export const typedMcodeText = (text, phone = false) => {
  const clean = String(text).replace(/\r\n?/g, '\n').replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, '');
  return !phone && /^\s*[/!?]/.test(clean) ? `Message:\n${clean}` : clean;
};

// mcode strips XDG variables from hook environments, so Linux falls back to the standard runtime folder.
export const mcodeMailboxDir = (env = process.env) => path.isAbsolute(env.XDG_RUNTIME_DIR || '')
  ? path.join(env.XDG_RUNTIME_DIR, 'asb-mcode-mailbox')
  : process.platform === 'win32' ? null : path.join('/run/user', String(process.getuid()), 'asb-mcode-mailbox');

export async function privateMcodeMailbox(dir) {
  const entry = dir && await fs.lstat(dir).catch(() => null);
  return Boolean(entry && entry.isDirectory() && entry.uid === process.getuid?.() && (entry.mode & 0o7777) === 0o700);
}

export async function readMcodeMailboxFile(file) {
  let handle;
  try {
    handle = await fs.open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    const entry = await handle.stat();
    if (!entry.isFile() || entry.uid !== process.getuid?.() || entry.size > MAX_BYTES || (entry.mode & 0o7777) !== 0o600) return null;
    const data = Buffer.alloc(MAX_BYTES + 1);
    const { bytesRead } = await handle.read(data);
    return bytesRead === entry.size ? { text: data.toString('utf8', 0, bytesRead), at: entry.mtimeMs } : null;
  } catch { return null; } finally { await handle?.close().catch(() => {}); }
}

// The rename is the claim. If the host withdrew first, the hook cannot read or continue the message.
export async function takeMcodeMailbox(hook, env = process.env) {
  const id = hook.session_id;
  if (typeof id !== 'string' || !MCODE_SESSION_ID.test(id)) return null;
  const dir = mcodeMailboxDir(env);
  if (!dir || !await privateMcodeMailbox(dir)) return null;
  const base = path.join(dir, id.toLowerCase());
  const guard = `${base}.continued`;
  try { await fs.unlink(guard); return null; }
  catch (error) { if (error.code !== 'ENOENT') throw error; }
  if (hook.continuationActive === true) return null;
  const claim = `${base}.msg.${process.pid}`;
  try { await fs.rename(`${base}.msg`, claim); }
  catch (error) { if (error.code === 'ENOENT') return null; throw error; }
  let value;
  try {
    const file = await readMcodeMailboxFile(claim);
    if (!file || Date.now() - file.at >= MCODE_MAILBOX_TTL_MS) return null;
    value = JSON.parse(file.text);
    if (typeof value?.id !== 'string' || !MCODE_SESSION_ID.test(value.id) || !safeMcodeText(value.text)) return null;
  } finally { await fs.unlink(claim); }
  await fs.writeFile(guard, '', { flag: 'wx', mode: 0o600 });
  const temporary = `${base}.msg.${randomUUID()}.tmp`;
  try {
    await fs.writeFile(temporary, value.id, { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, `${base}.taken`);
  } catch (error) {
    await fs.unlink(guard).catch(() => {});
    throw error;
  } finally { await fs.unlink(temporary).catch(() => {}); }
  return value.text;
}
