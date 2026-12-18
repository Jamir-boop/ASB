import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { readRecord } from '../src/antigravity-data.mjs';
import { MCODE_SESSION_ID } from '../src/mcode-data.mjs';
import { mcodeProcess, mcodeRecordsDir } from '../src/mcode-live.mjs';
import { takeMcodeMailbox } from '../src/mcode-mailbox.mjs';

const MAX_STDIN = 256 * 1024;
async function readStdin(stdin) {
  const chunks = [];
  let size = 0;
  for await (const chunk of stdin) {
    chunks.push(chunk);
    size += chunk.length;
    if (size > MAX_STDIN) return null;
  }
  return Buffer.concat(chunks).toString('utf8');
}

export function mcodeNextState(hook) {
  const event = hook.hook_event_name;
  if (event === 'SessionStart') return { state: 'idle', event };
  if (['UserPromptSubmit', 'PreToolUse'].includes(event)) return { state: 'working', event: 'PreInvocation' };
  if (event === 'PermissionRequest') return { state: 'question', event: 'PreToolUse' };
  if (event === 'PostToolUse') return { state: 'working', event };
  if (event === 'Stop') return { state: 'done', event };
  return null;
}

export async function writeMcodeRecord(hook, { env = process.env, homeDir = os.homedir(), nowMs = Date.now(),
  parentPid = process.pid, platform = process.platform, read, dir = mcodeRecordsDir(env, homeDir, platform) } = {}) {
  const next = mcodeNextState(hook), id = hook.session_id;
  if (!next || typeof id !== 'string' || !MCODE_SESSION_ID.test(id) || typeof hook.cwd !== 'string' || !path.isAbsolute(hook.cwd)) return null;
  const file = path.join(dir, id + '.json');
  const previous = await readRecord(file, platform);
  // Look the process up on each event: a resumed session runs in a new mcode process.
  const found = platform === 'win32' ? null : await mcodeProcess(parentPid, read);
  const kitty = found || previous || {};
  const record = { conversationId: id, workspace: hook.cwd, state: next.state, stateAtMs: nowMs, event: next.event,
    createdAtMs: previous?.createdAtMs || nowMs, ...(found ? { agyPid: found.agyPid, agyStartTicks: found.agyStartTicks } : {}),
    ...(kitty.kittyWindowId ? { kittyWindowId: kitty.kittyWindowId } : {}),
    ...(kitty.kittyPid ? { kittyPid: kitty.kittyPid } : {}),
    ...(kitty.kittyListenOn ? { kittyListenOn: kitty.kittyListenOn } : {}) };
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  const temporary = file + '.' + randomUUID() + '.tmp';
  try {
    await fs.writeFile(temporary, JSON.stringify(record), { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, file);
  } finally { await fs.rm(temporary, { force: true }).catch(() => {}); }
  return record;
}

export async function mcodeHook(args, { stdin = process.stdin, write = (text) => process.stdout.write(text),
  env = process.env, ...options } = {}) {
  const event = args[0];
  let output = '{}';
  try {
    const text = await readStdin(stdin);
    if (text === null) return 0;
    const hook = JSON.parse(text);
    if (!hook || typeof hook !== 'object' || Array.isArray(hook) || hook.hook_event_name !== event) return 0;
    if (event === 'SessionEnd') {
      // mcode 0.8.9 D8a (chunk-NMEGD435 line 4580) sends idle_timeout (TUI still open) and archive as "other"; keep the record unless logout or archive.
      if (['archive', 'logout'].includes(hook.reason) && typeof hook.session_id === 'string' && MCODE_SESSION_ID.test(hook.session_id))
        await fs.rm(path.join(options.dir || mcodeRecordsDir(env), hook.session_id + '.json'), { force: true });
    } else await (options.writeRecord || writeMcodeRecord)(hook, { ...options, env });
    if (event === 'Stop') {
      const continuation = await takeMcodeMailbox(hook, env);
      if (continuation !== null) output = JSON.stringify({ decision: 'block', reason: continuation });
    }
  } catch { /* Hooks must not block the agent. */ }
  write(output + '\n');
  return 0;
}
