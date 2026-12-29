// Two-way Bun peer for Part 5D Step 1 oracles against baseline 1.26.0 `bridge/src/agy-host.ts`:
// - `screen`: evaluates promptZone, promptLayout, sameAboveTail
// - `host_seq`: runs one full seeded sequence of deliver/poll/inputs/close/mailbox/kitty/console operations
// Reads NDJSON commands on stdin, writes NDJSON responses on stdout.
// ASB_BASELINE is a copy of 1.26.0 whose `bridge/src/agy-host.ts` is the one of commit f7429168, which the port follows.

import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE');
  process.exit(1);
}

const agyHost = await import(path.resolve(baseline, 'bridge/src/agy-host.ts'));
const { promptZone, promptLayout, sameAboveTail, createAgyHost, agyRuntime, cleanAgyMailbox } = agyHost;

function snapshotDir(dir) {
  if (!dir) return {};
  let entries;
  try {
    entries = readdirSync(dir).sort();
  } catch {
    return {};
  }
  const out = {};
  for (const name of entries) {
    try {
      out[name] = readFileSync(path.join(dir, name), 'utf8');
    } catch {
      out[name] = '<unreadable>';
    }
  }
  return out;
}

async function runHostSeq(spec) {
  const root = mkdtempSync(path.join(tmpdir(), 'asb-th-ts-'));
  const stateDir = spec.hasStateDir ? path.join(root, 'state') : undefined;
  if (stateDir) mkdirSync(stateDir, { mode: 0o700 });
  let mailbox = null;
  if (spec.mailboxKind === 'private') {
    mailbox = path.join(root, 'mailbox');
    mkdirSync(mailbox, { mode: 0o700 });
  } else if (spec.mailboxKind === 'missing_child') {
    mailbox = path.join(root, 'mailbox');
  } else if (spec.mailboxKind === 'bad_mode') {
    mailbox = path.join(root, 'mailbox');
    mkdirSync(mailbox, { mode: 0o755 });
  } else if (spec.mailboxKind === 'missing_parent') {
    mailbox = path.join(root, 'no-parent', 'mailbox');
  }

  let clock = spec.startNow;
  let currentRecord = spec.initialRecord ?? undefined;
  let readErr = false;
  let focusTarget = spec.initialFocus ?? null;
  const execQueue = [...(spec.execQueue ?? [])];
  const consoleQueue = [...(spec.consoleQueue ?? [])];
  const execCalls = [];
  const consoleCalls = [];
  const checkpoints = [];
  const waits = [];
  const stepResults = [];
  let checkpointCalls = 0;
  const checkpointFailAt = spec.checkpointFailAt ?? null;

  const focus = async () => focusTarget;
  const exec = async (args, input) => {
    execCalls.push({ args, input: input ?? null });
    const next = execQueue.shift() ?? { ok: true, out: '' };
    if (next.advanceMs) clock += next.advanceMs;
    if (next.setRecord !== undefined) currentRecord = next.setRecord;
    if (next.setFocus !== undefined) focusTarget = next.setFocus;
    if (!next.ok) throw new Error(next.err ?? 'exec failed');
    return next.out ?? '';
  };
  const wait = async (ms) => {
    waits.push(ms);
    clock += ms;
  };
  const read = async () => {
    if (readErr) throw new Error('read failed');
    return currentRecord;
  };
  const consoleInput = spec.useConsole
    ? async (rec, text) => {
        consoleCalls.push({ id: rec.conversationId, pid: rec.agyPid ?? null, text });
        const next = consoleQueue.shift() ?? { ok: true, typed: false, complete: false };
        if (next.advanceMs) clock += next.advanceMs;
        if (!next.ok) throw new Error('console helper failed');
        return { ok: Boolean(next.complete), reason: next.reason ?? 'ok', typed: Boolean(next.typed), complete: Boolean(next.complete), after: null };
      }
    : undefined;

  const host = createAgyHost({
    id: spec.id,
    pid: spec.pid,
    state: stateDir,
    mailbox,
    read,
    kittyDelivery: spec.kittyDelivery,
    focus,
    exec,
    wait,
    now: () => clock,
    provider: spec.provider,
    consoleInput,
  });

  try {
    for (const step of spec.steps) {
      if (step.op === 'advance') {
        clock += step.ms;
      } else if (step.op === 'set_record') {
        currentRecord = step.record ?? undefined;
        if (currentRecord && step.afterClock !== undefined) currentRecord = { ...currentRecord, stateAtMs: clock + step.afterClock };
        readErr = Boolean(step.readErr);
      } else if (step.op === 'set_focus') {
        focusTarget = step.target ?? null;
      } else if (step.op === 'push_exec') {
        execQueue.push(...step.items);
      } else if (step.op === 'push_console') {
        consoleQueue.push(...step.items);
      } else if (step.op === 'write_taken') {
        if (mailbox && existsSync(mailbox)) {
          const p = path.join(mailbox, `${spec.id}.taken`);
          writeFileSync(p, step.inputId, { mode: 0o600 });
          const t = new Date(step.atMs);
          utimesSync(p, t, t);
          if (step.removeMsg) {
            try { rmSync(path.join(mailbox, `${spec.id}.msg`)); } catch {}
          }
        }
      } else if (step.op === 'remove_msg') {
        if (mailbox) {
          try { rmSync(path.join(mailbox, `${spec.id}.msg`)); } catch {}
        }
      } else if (step.op === 'write_existing_msg') {
        if (mailbox && existsSync(mailbox)) {
          writeFileSync(path.join(mailbox, `${spec.id}.msg`), step.body, { mode: 0o600 });
        }
      } else if (step.op === 'runtime') {
        try {
          stepResults.push({ op: 'runtime', ok: await host.runtime() });
        } catch (err) {
          stepResults.push({ op: 'runtime', err: String(err?.message ?? err) });
        }
      } else if (step.op === 'deliver') {
        const queue = step.hasQueue
          ? {
              createdAt: step.createdAt,
              expiresAt: step.expiresAt,
              checkpoint: (deadline) => {
                checkpointCalls++;
                checkpoints.push([step.inputId, deadline]);
                if (checkpointFailAt !== null && checkpointCalls === checkpointFailAt) {
                  throw new Error('checkpoint failed');
                }
              },
            }
          : undefined;
        try {
          const ok = await host.deliver(step.inputId, step.text, step.message, queue, step.phone);
          stepResults.push({ op: 'deliver', ok });
        } catch (err) {
          stepResults.push({
            op: 'deliver',
            refused: err?.constructor?.name === 'DeliveryRefused',
            err: String(err?.message ?? err),
          });
        }
      } else if (step.op === 'poll') {
        try {
          await host.poll(step.useCurrent ? currentRecord : (step.record ?? undefined));
        } catch (err) {
          stepResults.push({ op: 'poll_err', err: String(err?.message ?? err) });
        }
      } else if (step.op === 'inputs') {
        const res = await host.inputs(step.awaiting);
        stepResults.push({ op: 'inputs', ok: res });
      } else if (step.op === 'close') {
        try {
          await host.close();
        } catch (err) {
          stepResults.push({ op: 'close_err', err: String(err?.message ?? err) });
        }
      } else if (step.op === 'clean_mailbox') {
        await cleanAgyMailbox(mailbox, spec.id);
      }
    }

    const logContent = stateDir
      ? (() => {
          try { return readFileSync(path.join(stateDir, 'kitty-verify.log'), 'utf8'); } catch { return null; }
        })()
      : null;

    return {
      stepResults,
      execCalls,
      consoleCalls,
      checkpoints,
      waits,
      mailboxFiles: snapshotDir(mailbox),
      logContent,
    };
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const decoder = new TextDecoder();
let buf = '';
for await (const chunk of Bun.stdin.stream()) {
  buf += decoder.decode(chunk, { stream: true });
  let idx;
  while ((idx = buf.indexOf('\n')) !== -1) {
    const line = buf.slice(0, idx);
    buf = buf.slice(idx + 1);
    if (!line.trim()) continue;
    const req = JSON.parse(line);
    if (req.cmd === 'quit') {
      process.stdout.write('{"ok":true}\n');
      process.exit(0);
    } else if (req.cmd === 'screen_batch') {
      const results = req.items.map((item) => ({
        zone: promptZone(item.screen, item.provider),
        layout: promptLayout(item.screen, item.provider),
        sameAbove: sameAboveTail(item.before, item.after),
      }));
      process.stdout.write(`${JSON.stringify({ results })}\n`);
    } else if (req.cmd === 'host_seq') {
      const result = await runHostSeq(req.spec);
      process.stdout.write(`${JSON.stringify(result)}\n`);
    } else if (req.cmd === 'runtime_batch') {
      const results = req.items.map((rec) => agyRuntime(rec ?? undefined));
      process.stdout.write(`${JSON.stringify({ results })}\n`);
    }
  }
}
