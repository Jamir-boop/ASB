// Persistent Bun worker driving baseline 1.26.0 desktop.ts, app-server.ts, and codex.ts
// for Step 1 two-way seeded differential oracles (500 sequences x 2 seeds x 2 transports).
// Protocol: one JSON command per line on stdin, one JSON reply per line on stdout.
// Usage: ASB_BASELINE=/path/to/baseline-1.26 bun tests/fixtures/codex-transport-peer.mjs

import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE');
  process.exit(1);
}

const load = (name) => import(path.resolve(baseline, 'bridge/src', name));
const desktop = await load('desktop.ts');
const appServerMod = await load('app-server.ts');
const codex = await load('codex.ts');
const { DeliveryRefused } = await load('delivery.ts');

function errShape(err) {
  if (!(err instanceof Error)) return { kind: 'other', message: String(err), code: null };
  const code = 'code' in err && err.code !== undefined ? String(err.code) : null;
  let kind = 'error';
  if (err instanceof DeliveryRefused) kind = 'refused';
  else if (err instanceof appServerMod.ThreadUnavailable) kind = 'thread_unavailable';
  else if (err instanceof appServerMod.AppServerDisconnected) kind = 'disconnected';
  return { kind, message: err.message, code };
}

function normRuntime(r) {
  return {
    status: r.status,
    mode: r.mode,
    approval: r.approval === undefined ? null : Boolean(r.approval),
  };
}

async function runDesktop(cmd) {
  const { op, path: sockPath, threadId, timeoutMs, messageId, text, waitMs } = cmd;
  const states = [];
  let disconnected = false;
  try {
    if (op === 'runtime') {
      const value = await desktop.readDesktopRuntime(sockPath, threadId);
      return { ok: true, value: normRuntime(value), states, disconnected };
    }
    if (op === 'cwd') {
      const value = await desktop.readDesktopCwd(sockPath, threadId, timeoutMs ?? undefined);
      return { ok: true, value, states, disconnected };
    }
    if (op === 'inputs') {
      const value = await desktop.readDesktopInputs(sockPath, threadId, timeoutMs ?? undefined);
      return {
        ok: true,
        value: {
          latest: value.latest === undefined ? 'unknown' : value.latest,
          consumed: value.consumed,
          lost: value.lost ?? [],
          withdrawn: value.withdrawn ?? [],
        },
        states,
        disconnected,
      };
    }
    if (op === 'deliver') {
      const value = await desktop.deliverToDesktop(sockPath, threadId, messageId, text);
      return { ok: true, value, states, disconnected };
    }
    if (op === 'watch') {
      let resolveDone;
      const done = new Promise((r) => { resolveDone = r; });
      const stop = await desktop.watchDesktop(
        sockPath,
        threadId,
        (st) => { states.push(normRuntime(st)); },
        () => { disconnected = true; resolveDone(); },
      );
      await Promise.race([done, Bun.sleep(waitMs ?? 60)]);
      stop();
      await Bun.sleep(10);
      return { ok: true, value: null, states, disconnected };
    }
    throw new Error(`unknown desktop op: ${op}`);
  } catch (err) {
    if (op === 'watch') await Bun.sleep(10);
    return { ok: false, error: errShape(err), states, disconnected };
  }
}

async function runAppServer(cmd) {
  const {
    op, path: sockPath, codexHome, ipcPath, threadId, timeoutMs,
    awaiting, inputId, text, phone, waitMs, questionReplies, lateRequestAfterClose,
  } = cmd;
  const states = [];
  const questionCards = [];
  let disconnected = false;
  let disconnectError = null;
  try {
    if (op === 'loaded') {
      const set = await appServerMod.loadedAppServerThreads(sockPath);
      return { ok: true, value: Array.from(set).sort(), states, disconnected, disconnectError, questionCards };
    }
    if (op === 'discover') {
      const target = await codex.discoverTarget(codexHome, ipcPath, threadId);
      return { ok: true, value: target, states, disconnected, disconnectError, questionCards };
    }
    if (op === 'runtime') {
      const value = await appServerMod.withAppServer(sockPath, threadId, (s) => s.runtime(), timeoutMs ?? undefined);
      return { ok: true, value: normRuntime(value), states, disconnected, disconnectError, questionCards };
    }
    if (op === 'cwd') {
      const value = await appServerMod.withAppServer(sockPath, threadId, (s) => s.cwd(), timeoutMs ?? undefined);
      return { ok: true, value, states, disconnected, disconnectError, questionCards };
    }
    if (op === 'inputs') {
      const value = await appServerMod.withAppServer(sockPath, threadId, (s) => s.inputs(awaiting ?? []), timeoutMs ?? undefined);
      return {
        ok: true,
        value: {
          latest: value.latest === undefined ? 'unknown' : value.latest,
          consumed: value.consumed,
          lost: value.lost ?? [],
          withdrawn: value.withdrawn ?? [],
        },
        states,
        disconnected,
        disconnectError,
        questionCards,
      };
    }
    if (op === 'submit') {
      const value = await appServerMod.withAppServer(
        sockPath,
        threadId,
        (s) => s.submit(inputId, text, Boolean(phone)),
        timeoutMs ?? undefined,
      );
      return { ok: true, value, states, disconnected, disconnectError, questionCards };
    }
    if (op === 'observe') {
      let resolveDone;
      const done = new Promise((r) => { resolveDone = r; });
      const server = new appServerMod.AppServer(
        sockPath,
        threadId,
        (err) => {
          disconnected = true;
          disconnectError = errShape(err);
          resolveDone();
        },
        timeoutMs ?? undefined,
      );
      let replyIdx = 0;
      const replies = questionReplies ?? [];
      const waitForQuestion = async (questions, signal) => {
        const idx = replyIdx++;
        const spec = replies[idx] ?? { kind: 'null', delayMs: 0 };
        questionCards.push(questions);
        if (spec.delayMs > 0) {
          await new Promise((res) => {
            const t = setTimeout(res, spec.delayMs);
            signal.addEventListener('abort', () => { clearTimeout(t); res(); }, { once: true });
          });
        }
        if (signal.aborted) return null;
        if (spec.kind === 'answers') return spec.answers;
        if (spec.kind === 'throw') throw new Error('phone failed');
        return null;
      };
      try {
        await server.connect();
        await server.observe((st) => { states.push(normRuntime(st)); }, waitForQuestion);
        await Promise.race([done, Bun.sleep(waitMs ?? 60)]);
        server.close();
        let lateError = null;
        if (lateRequestAfterClose) {
          await Bun.sleep(20);
          try {
            await server.request('thread/read', { threadId });
          } catch (e) {
            lateError = errShape(e);
          }
        }
        return { ok: true, value: { lateError }, states, disconnected, disconnectError, questionCards };
      } catch (err) {
        server.close();
        throw err;
      }
    }
    if (op === 'watch_codex') {
      let resolveDone;
      const done = new Promise((r) => { resolveDone = r; });
      const stop = await codex.watchCodex(
        { kind: 'app-server', path: sockPath },
        threadId,
        (st) => { states.push(normRuntime(st)); },
        () => { disconnected = true; resolveDone(); },
      );
      await Promise.race([done, Bun.sleep(waitMs ?? 80)]);
      stop();
      await Bun.sleep(10);
      return { ok: true, value: null, states, disconnected, disconnectError, questionCards };
    }
    throw new Error(`unknown app-server op: ${op}`);
  } catch (err) {
    return { ok: false, error: errShape(err), states, disconnected, disconnectError, questionCards };
  }
}

const decoder = new TextDecoder();
let buf = '';
for await (const chunk of Bun.stdin.stream()) {
  buf += decoder.decode(chunk, { stream: true });
  let nl;
  while ((nl = buf.indexOf('\n')) !== -1) {
    const line = buf.slice(0, nl);
    buf = buf.slice(nl + 1);
    if (!line.trim()) continue;
    let reply;
    try {
      const cmd = JSON.parse(line);
      if (cmd.cmd === 'desktop') reply = await runDesktop(cmd);
      else if (cmd.cmd === 'app_server') reply = await runAppServer(cmd);
      else if (cmd.cmd === 'quit') {
        process.stdout.write(JSON.stringify({ ok: true }) + '\n');
        process.exit(0);
      } else {
        throw new Error(`unknown cmd: ${cmd.cmd}`);
      }
    } catch (err) {
      reply = { ok: false, error: errShape(err) };
    }
    process.stdout.write(JSON.stringify(reply) + '\n');
  }
}
