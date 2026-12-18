import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { readRecord } from '../src/antigravity-data.mjs';
import { MCODE_SESSION_ID } from '../src/mcode-data.mjs';
import { mcodeAskFile, mcodeProcess, mcodeRecordsDir, mcodeWindowsProcess, mcodeWtFile } from '../src/mcode-live.mjs';
import { mcodeMailboxDir, takeMcodeMailbox } from '../src/mcode-mailbox.mjs';
import { checkedApproval, checkedQuestions } from '../src/claude-questions.mjs';
import { readServiceRuntime, requestInstance } from './asb-instance.mjs';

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

const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };

export async function writeMcodeRecord(hook, { env = process.env, homeDir = os.homedir(), nowMs = Date.now(),
  parentPid = process.pid, platform = process.platform, read, run, isAlive = alive, dir = mcodeRecordsDir(env, homeDir, platform) } = {}) {
  const next = mcodeNextState(hook), id = hook.session_id;
  if (!next || typeof id !== 'string' || !MCODE_SESSION_ID.test(id) || typeof hook.cwd !== 'string' || !path.isAbsolute(hook.cwd)) return null;
  const file = path.join(dir, id + '.json');
  const previous = await readRecord(file, platform);
  // Look the process up on each event: a resumed session runs in a new mcode process. A Windows lookup starts PowerShell, so it
  // runs only at SessionStart or when the recorded process is gone; Windows has no kitty fields.
  const windows = platform === 'win32';
  const found = !windows ? await mcodeProcess(parentPid, read)
    : next.event === 'SessionStart' || !previous?.agyPid || !isAlive(previous.agyPid) ? await mcodeWindowsProcess(parentPid, run)
      : { agyPid: previous.agyPid, agyStartTicks: previous.agyStartTicks };
  const kitty = windows ? {} : found || previous || {};
  const record = { conversationId: id, workspace: hook.cwd, state: next.state, stateAtMs: nowMs, event: next.event,
    createdAtMs: previous?.createdAtMs || nowMs, ...(found ? { agyPid: found.agyPid, agyStartTicks: found.agyStartTicks } : {}),
    ...(kitty.kittyWindowId ? { kittyWindowId: kitty.kittyWindowId } : {}),
    ...(kitty.kittyPid ? { kittyPid: kitty.kittyPid } : {}),
    ...(kitty.kittyListenOn ? { kittyListenOn: kitty.kittyListenOn } : {}) };
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  await writePrivate(file, record);
  // The time of this `ask_user` call, before the question goes to the engine: a phone answer of an older request types nothing.
  if (hook.hook_event_name === 'PreToolUse' && hook.tool_name === 'ask_user') await writePrivate(mcodeAskFile(dir, id), { askAtMs: nowMs });
  return record;
}

async function writePrivate(file, value) {
  const temporary = file + '.' + randomUUID() + '.tmp';
  try {
    await fs.writeFile(temporary, JSON.stringify(value), { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, file);
  } finally { await fs.rm(temporary, { force: true }).catch(() => {}); }
}

const object = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);

// The ASB question of an mcode `ask_user` call (NM line 3955 schema), or null when the input does not fit the limits.
export function mcodeQuestionPayload(hook) {
  const input = hook.tool_input;
  if (!MCODE_SESSION_ID.test(hook.session_id) || !object(input) || (input.mode !== undefined && input.mode !== 'questionnaire')
    || !Array.isArray(input.steps)) return null;
  const questions = [];
  for (const step of input.steps) {
    if (!object(step) || typeof step.question !== 'string' || !Array.isArray(step.options)
      || step.options.length < 2 || step.options.length > 4) return null;
    const options = [];
    for (const option of step.options) {
      if (!object(option) || typeof option.label !== 'string') return null;
      const description = typeof option.description === 'string' ? option.description.trim() : '';
      options.push({ label: option.label.trim(), ...(description ? { description } : {}) });
    }
    // mcode trims each text before it shows it (NM line 8583); the header is cut to the ASB limit.
    const header = typeof step.header === 'string' ? step.header.trim().slice(0, 100) : '';
    questions.push({ question: step.question.trim(), ...(header ? { header } : {}), options, multiSelect: step.selectionMode === 'multiple' });
  }
  return checkedQuestions(questions) ? { provider: 'mcode', sessionKey: hook.session_id, question: { questions } } : null;
}

// The ASB approval of a PermissionRequest: the tool name, and the command or the file when the input has one. No deny note.
export async function mcodeApprovalPayload(hook) {
  const name = hook.tool_name, input = object(hook.tool_input) ? hook.tool_input : {};
  if (!MCODE_SESSION_ID.test(hook.session_id) || typeof name !== 'string' || !/^[A-Za-z0-9_.:-]{1,100}$/.test(name)) return null;
  const { whole } = await import('./asb-agent.mjs');
  const display = [{ label: 'Tool', text: name, mono: true }];
  const file = typeof input.path === 'string' ? input.path : input.file_path;
  if (typeof input.command === 'string') {
    if (!whole(input.command) || !input.command) return null;
    display.push({ label: 'Command', text: input.command, mono: true });
  } else if (typeof file === 'string') {
    if (!whole(file) || !file) return null;
    display.push({ label: 'File', text: file, mono: true });
  }
  // The ASB Allow sends mcode's key 2, which saves a permanent mcode rule: the clients show that true label.
  const approval = checkedApproval({ kind: 'tool', title: `Allow ${name}?`, display, note: false, allowLabel: 'Always allow matching actions' });
  return approval ? { provider: 'mcode', sessionKey: hook.session_id, approval } : null;
}

// mcode strips XDG variables from hook environments, so the engine runtime file uses the mailbox fallback folder.
// Windows keeps it in LOCALAPPDATA, which the hook env keeps.
async function postMcodeWait(body, { env = process.env, platform = process.platform } = {}) {
  const runtime = await readServiceRuntime(platform === 'win32' ? env : { ...env, XDG_RUNTIME_DIR: path.dirname(mcodeMailboxDir(env)) }, platform);
  if (!runtime) return;
  await requestInstance(runtime, '/api/agent/wait', { method: 'POST', maxBytes: 4096, timeoutMs: 1500, body });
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
    // A subagent tool event has agent_id and the child's session_id (mcode 0.8.9 runEvent chunk-NMEGD435 line 4581, M8a line 4580): no record, no request.
    const subagent = hook.agent_id !== undefined && hook.agent_id !== null;
    if (event === 'SessionEnd') {
      // mcode 0.8.9 D8a (chunk-NMEGD435 line 4580) sends idle_timeout (TUI still open) and archive as "other"; keep the record unless logout or archive.
      if (['archive', 'logout'].includes(hook.reason) && typeof hook.session_id === 'string' && MCODE_SESSION_ID.test(hook.session_id)) {
        const dir = options.dir || mcodeRecordsDir(env);
        for (const file of [path.join(dir, hook.session_id + '.json'), mcodeWtFile(dir, hook.session_id), mcodeAskFile(dir, hook.session_id)]) {
          await fs.rm(file, { force: true });
        }
      }
    } else if (!subagent) {
      await (options.writeRecord || writeMcodeRecord)(hook, { ...options, env });
      const payload = event === 'PreToolUse' && hook.tool_name === 'ask_user' ? mcodeQuestionPayload(hook)
        : event === 'PermissionRequest' ? await mcodeApprovalPayload(hook) : null;
      if (payload) await (options.postWait || postMcodeWait)(payload, { env, platform: options.platform }).catch(() => {});
    }
    if (event === 'Stop' && !subagent) {
      const continuation = await takeMcodeMailbox(hook, env);
      if (continuation !== null) output = JSON.stringify({ decision: 'block', reason: continuation });
    }
  } catch { /* Hooks must not block the agent. */ }
  write(output + '\n');
  return 0;
}
