// The helper process of one session: a private copy of the asb program that holds the Bridge receiver, for an extension inside Pi or OpenCode.
import type { ChildProcess, spawn as spawnChild } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { encode, readLines, unavailable, type ToExtension, type ToHost } from './pi-protocol';

export type Result = { ok: boolean; text: string };
export type Sidecar = ReturnType<typeof startSidecar>;

export const CALL_MS = 60_000;
const END_MS = 3_000;
// The env of the app can hold model API keys: the sidecar gets only the folders and paths, and the names that the sidecar reads.
const SIDECAR_ENV = new Set(['HOME', 'USERPROFILE', 'PATH', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'LOCALAPPDATA', 'APPDATA', 'TMP', 'TEMP', 'TMPDIR',
  'SystemRoot', 'windir']);

export const sidecarEnv = (env: NodeJS.ProcessEnv) =>
  Object.fromEntries(Object.entries(env).filter(([name]) => SIDECAR_ENV.has(name) || name.startsWith('XDG_')));

// Throws when the program cannot start. `name` is the program in the texts. `onDown` comes once, also after `stop`.
export function startSidecar({ spawn, program, file, env, name, callMs = CALL_MS, onMessage, onDown }: {
  spawn: typeof spawnChild; program: string; file: string; env: NodeJS.ProcessEnv; name: string; callMs?: number;
  onMessage(value: ToExtension): void; onDown(reason: string): void;
}) {
  const cannotStart = (error: unknown) => `${name} cannot start: ${error instanceof Error ? error.message : String(error)}`;
  const calls = new Map<string, (result: Result) => void>();
  let downReason = '';
  let ended = () => {};
  const end = new Promise<void>((resolve) => { ended = resolve; });
  let item: ChildProcess;
  try {
    item = spawn(program, [file], { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true, env: sidecarEnv(env) });
  } catch (error) { throw new Error(cannotStart(error)); }

  function down(why: string) {
    if (downReason) return;
    downReason = why;
    ended();
    for (const done of [...calls.values()]) done({ ok: false, text: unavailable(why) });
    onDown(why);
  }
  item.on('error', (error: NodeJS.ErrnoException) => down(error.code === 'ENOENT' ? `${name} was not found` : cannotStart(error)));
  item.on('exit', () => down('The ASB Bridge sidecar stopped'));
  item.stdin?.on('error', () => {});
  if (item.stdout) readLines<ToExtension>(item.stdout, (value) => {
    if (value.t === 'result') calls.get(String(value.id))?.({ ok: value.ok === true, text: String(value.text) });
    else try { onMessage(value); } catch { /* Never reaches the app. */ }
  });
  // The sidecar never keeps the app from exiting.
  item.unref();
  for (const stream of [item.stdin, item.stdout]) (stream as { unref?(): void } | null)?.unref?.();

  const send = (value: ToHost) => {
    try { item.stdin?.write(encode(value)); } catch { /* The exit handler marks it down. */ }
  };

  // A call with a signal waits for the user, so only the signal ends it.
  function call(tool: string, args: unknown, signal?: AbortSignal): Promise<Result> {
    if (downReason) return Promise.resolve({ ok: false, text: unavailable(downReason) });
    return new Promise((resolve) => {
      const id = randomUUID();
      const timer = signal ? undefined
        : setTimeout(() => finish({ ok: false, text: 'ASB Bridge did not answer. Check status before you send again.' }), callMs);
      (timer as { unref?(): void } | undefined)?.unref?.();
      const cancel = () => { send({ t: 'cancel', id }); finish({ ok: false, text: 'The call was cancelled.' }); };
      function finish(result: Result) {
        clearTimeout(timer);
        signal?.removeEventListener('abort', cancel);
        calls.delete(id);
        resolve(result);
      }
      calls.set(id, finish);
      send({ t: 'call', id, tool, args });
      if (signal?.aborted) cancel(); else signal?.addEventListener('abort', cancel, { once: true });
    });
  }

  function stop() {
    send({ t: 'shutdown' });
    try { item.stdin?.end(); } catch { /* Gone. */ }
  }

  // The files of the receiver are gone after this. A sidecar that hangs is killed.
  async function stopAndWait() {
    stop();
    const timer = setTimeout(() => item.kill('SIGKILL'), END_MS);
    await end;
    clearTimeout(timer);
  }

  return { send, call, stop, stopAndWait };
}
