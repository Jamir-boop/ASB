import { execFile, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { link, lstat, mkdir, readdir, rename, unlink, utimes, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { AGY_LISTEN_ON, agyFocusTarget, type AgyRecord } from '../../src/antigravity-data.mjs';
import { AGY_MAILBOX_TTL_MS, privateAgyMailbox, readAgyMailboxFile, safeAgyText, typedAgyText } from '../../src/agy-mailbox.mjs';
import { bridgeNameBase } from './claude';
import type { AgyQueue, Host } from './bridge';
import type { Inputs } from './desktop-input';
import type { Runtime } from './desktop';
import { DeliveryRefused } from './delivery';
import { PROMPT_BORDER_ROW, MCODE_KEY_PANEL_ROW, mcodeConsoleText, type McodeConsoleOutcome } from '../../src/mcode-console.mjs';

const PROOF_MS = 5_000;
const CLAIM_MS = 10_000;
// agy took 18.7 s to draw 5,560 typed characters in 60 lines.
const TYPE_SETTLE_MS = 30_000;
const CONSOLE_RETRY_MS = 10_000;
const IGNORED = /[\s│┃>›❯]/g;
// The reasons of a withdrawn (never read) input: the sender learns why, not a generic refusal.
export type WithdrawnReason = 'agy-not-at-stop' | 'expired-in-mailbox' | 'paste-unverified' | 'receiver-closed';
// A long paste can display several adjacent placeholders followed by a plain tail.
// agy shows `[Pasted text #1 +12 lines]`; mcode shows `[paste #1 +24 lines]` and `[paste #1 2048 chars]`.
const PASTED_CHUNK = /^\s*\[(?:Pasted\s+text|paste)\s+#\d+\s+(?:(\d+)\s+chars?|\+(\d+)\s+lines?)\]/;
const PASTE_CHUNK_LIMIT = 2048;
export const agyReceiverError = 'This agy conversation has no active ASB receiver or another receiver already registered it.';
export const mcodeReceiverError = 'This MiniMax Code session has no active ASB receiver or another receiver already registered it.';

export function agyRuntime(record: AgyRecord | undefined): Runtime {
  return { status: !record ? 'unknown' : record.background || record.state === 'working' || record.state === 'question' ? 'busy' : 'idle', mode: 'unknown' };
}

const PROMPT_BORDER = new RegExp(`^(?:${PROMPT_BORDER_ROW})$`);
const isPromptBorder = (line: string) => PROMPT_BORDER.test(line);
// A long mcode prompt shows the count of hidden lines in its top border.
const MCODE_MORE_BORDER = /^\s*─+ ↑ (\d+) more ─+\s*$/;
type Provider = 'agy' | 'mcode';
// The mcode panels that take keys (the Ask panel and the approval dialog with their sub-steps): a message would answer them.
const MCODE_KEY_PANEL = new RegExp(`^${MCODE_KEY_PANEL_ROW}`, 'm');

function promptBox(screen: string, provider: Provider) {
  const lines = screen.trimEnd().split('\n');
  const borders = lines.flatMap((line, i) => isPromptBorder(line) || provider === 'mcode' && MCODE_MORE_BORDER.test(line) ? [i] : []);
  const top = borders.at(-2), bottom = borders.at(-1);
  if (top === undefined || bottom === undefined || bottom - top < 2 || /allow calling this tool\?/i.test(screen)
    || provider === 'mcode' && MCODE_KEY_PANEL.test(screen)
    || /allow once|permission required|run this command\?|submit answers|select an option/i.test(lines.slice(top).join('\n'))) {
    return { lines, top: undefined, zone: null };
  }
  const zone = lines.slice(top + 1, bottom).map(line => line.replace(/^[ │┃>›❯]+/, '').replace(/[ │┃]+$/, ''));
  if (provider !== 'mcode') return { lines, top, zone };
  const more = MCODE_MORE_BORDER.exec(lines[top]!);
  // The `↑ N more lines` head lets typedAsOne verify a long text by its tail.
  if (more) return { lines, top, zone: [`↑ ${more[1]} more lines`, ...zone] };
  return { lines, top, zone: zone.length === 1 && zone[0] === 'Ask Mcode to do anything' ? [''] : zone };
}

export function promptZone(screen: string, provider: Provider = 'agy'): string[] | null {
  return promptBox(screen, provider).zone;
}

// The prompt lines and the screen above the prompt border (a new turn that started there changes it).
export function promptLayout(screen: string, provider: Provider = 'agy'): { zone: string[] | null; above: string } {
  const { lines, top, zone } = promptBox(screen, provider);
  if (!zone || top === undefined) return { zone, above: lines.join('\n') };
  // mcode shows a hint line above the top border that changes while you type.
  const hint = provider === 'mcode' ? 1 : 0;
  return { zone, above: lines.slice(0, top - hint).join('\n') };
}

const oldEnough = (record: AgyRecord | undefined, now: number) => record && (record.event === 'Stop' || record.event === 'SessionStart')
  && agyRuntime(record).status === 'idle' && now - record.stateAtMs >= 1000;
const sameEvent = (a: AgyRecord, b: AgyRecord | undefined) => a.event === b?.event && a.stateAtMs === b?.stateAtMs;
const sameTarget = (a: AgyRecord, b: AgyRecord | undefined) => b && a.kittyPid === b.kittyPid
  && a.kittyWindowId === b.kittyWindowId && a.kittyListenOn === b.kittyListenOn;
const proof = (record: AgyRecord | undefined, after: number) => record?.event === 'PreInvocation'
  && record.stateAtMs > after && record.stateAtMs <= after + PROOF_MS;
const remove = (file: string) => unlink(file).catch(() => {});
// A record with a kitty file socket (unix:/...) can be typed; any other agy session gets the mailbox and its Stop hook.
const kittySession = (record: AgyRecord | undefined) => Boolean(record && typeof record.kittyListenOn === 'string'
  && record.kittyListenOn.startsWith('unix:/') && AGY_LISTEN_ON.test(record.kittyListenOn));
const collapse = (text: string) => text.replace(IGNORED, '');
// The screen above the prompt shows no new turn: its last lines are the same. A growing prompt box scrolls a full
// screen up, so the top lines can leave; only new text right above the prompt means that a turn started.
const ABOVE_TAIL = 6;
export function sameAboveTail(before: string, after: string) {
  const lines = (text: string) => text.split('\n').map(collapse).filter(Boolean);
  const a = lines(before), b = lines(after);
  const n = Math.min(ABOVE_TAIL, a.length);
  return b.length >= n && a.slice(-n).join('\n') === b.slice(-n).join('\n');
}

export async function cleanAgyMailbox(dir: string | null, id: string) {
  if (!dir || !await privateAgyMailbox(dir)) return;
  for (const name of await readdir(dir).catch(() => [])) {
    if (name === `${id}.msg` || name === `${id}.taken` || name === `${id}.continued` || name.startsWith(`${id}.msg.`)) {
      await remove(join(dir, name));
    }
  }
}

// A kitty @ call. A text travels on stdin: kitty 0.41 parses Python escapes in positional arguments (a literal \e[201~ would
// become a real paste end marker) and leaves them in the process command line.
export function kitty(args: string[], input?: string): Promise<string> {
  return new Promise<string>((resolve, reject) => {
    if (input === undefined) return execFile('kitty', args, { timeout: 3000, maxBuffer: 512 * 1024 },
      (error, stdout) => error ? reject(error) : resolve(stdout));
    const child = spawn('kitty', args, { stdio: ['pipe', 'pipe', 'pipe'] });
    let stdout = '';
    const timer = setTimeout(() => child.kill(), 3000);
    child.stdout.on('data', (chunk) => { stdout += chunk; });
    child.on('error', (error) => { clearTimeout(timer); reject(error); });
    child.on('close', (code) => { clearTimeout(timer); code === 0 ? resolve(stdout) : reject(new Error(`kitty exited ${code}`)); });
    child.stdin.on('error', reject);
    child.stderr.resume();
    child.stdin.end(input, 'utf8');
  });
}

type AgyHostParts = {
  id: string;
  pid: number;
  mailbox: string | null;
  read(): Promise<AgyRecord | undefined>;
  kittyDelivery: boolean;
  focus?: typeof agyFocusTarget;
  exec?: typeof kitty;
  wait?: (ms: number) => Promise<unknown>;
  now?: () => number;
  provider?: Provider;
  // Windows: one console helper run types a message into the live mcode (no kitty there).
  consoleInput?: (record: AgyRecord, text: string) => Promise<McodeConsoleOutcome>;
};
type Waiting = { id: string; text: string; message: boolean; expires: number; checkpoint?: AgyQueue['checkpoint'];
  published?: true; typingStarted?: true; goneAt?: number; takenAt?: number; returnedAt?: number; retryAt?: number };
type Outcome = 'consumed' | 'lost' | 'withdrawn';
type Settled = { id: string; clientId: string; reason?: WithdrawnReason };

export function createAgyHost({ id, pid, mailbox, read, kittyDelivery, focus = agyFocusTarget, exec = kitty,
  wait = Bun.sleep, now = Date.now, provider = 'agy', consoleInput }: AgyHostParts): Host & { poll(record: AgyRecord | undefined): Promise<void>; close(): Promise<void> } {
  const base = mailbox && join(mailbox, id);
  const waiting: Waiting[] = [];
  const results: Record<Outcome, Settled[]> = { consumed: [], lost: [], withdrawn: [] };
  const known = new Set<string>();
  let latest: Inputs['latest'] = null;
  let lastInvocation = 0;
  let closed = false;
  let firstRead = true;

  const settle = (item: Waiting, outcome: Outcome, reason?: WithdrawnReason) => {
    waiting.splice(waiting.indexOf(item), 1);
    const input = { id: item.id, clientId: item.id, ...(outcome === 'withdrawn' && reason ? { reason } : {}) };
    results[outcome].push(input);
    if (outcome === 'consumed') latest = { id: item.id, clientId: item.id };
  };

  async function withdraw() {
    if (!base || !await privateAgyMailbox(mailbox)) return false;
    const claim = `${base}.msg.${randomUUID()}.tmp`;
    try { await rename(`${base}.msg`, claim); }
    catch { return false; }
    await remove(claim);
    return true;
  }

  async function publish(item: Waiting) {
    if (!base || !mailbox) return;
    try { await mkdir(mailbox, { mode: 0o700 }); }
    catch (error) { if ((error as NodeJS.ErrnoException).code !== 'EEXIST') return; }
    if (!await privateAgyMailbox(mailbox)) return;
    const temp = `${base}.msg.${randomUUID()}.tmp`;
    try {
      await writeFile(temp, JSON.stringify({ id: item.id, text: item.text }), { flag: 'wx', mode: 0o600 });
      const queued = new Date(item.expires - AGY_MAILBOX_TTL_MS);
      await utimes(temp, queued, queued);
      // After publication the Stop hook can claim the file. Do not replay it without a successful withdrawal.
      item.checkpoint?.(null);
      try { await link(temp, `${base}.msg`); }
      catch { item.checkpoint?.(item.expires); return; }
      item.published = true;
    } catch { /* Another file or an unavailable mailbox: keep waiting. */ }
    finally { await remove(temp); }
  }

  async function command(record: AgyRecord, action: string, args: string[], before?: () => Promise<boolean>, input?: string) {
    const target = await focus(record);
    if (!target?.listenOn.startsWith('unix:/') || (before && !await before()) || closed) throw new Error('agy kitty target changed');
    return exec(['@', '--to', target.listenOn, action, '--match', `id:${target.windowId}`, ...args], input);
  }

  // The gate read of a kitty prompt: the screen, the unchanged check, and whether the prompt is empty and idle.
  function prompt(gate: AgyRecord) {
    const screen = () => command(gate, 'get-text', ['--extent', 'screen']);
    const unchanged = async () => {
      const current = await read();
      return !closed && sameEvent(gate, current) && Boolean(sameTarget(gate, current)) && Boolean(oldEnough(current, now()));
    };
    // `layout`: the prompt lines and the lines above the prompt border (a turn started there).
    const layout = (text: string) => ({ ...promptLayout(text, provider) });
    // The prompt layout now when it is empty and idle and the session is unchanged, else null.
    const ready = async () => {
      try {
        const current = layout(await screen());
        return current.zone && !current.zone.some(Boolean) && await unchanged() ? current : null;
      } catch { return null; }
    };
    return { screen, unchanged, ready, layout };
  }

  function typedAsOne(text: string, zone: string[]) {
    const flat = collapse(text);
    const joined = collapse(zone.join(''));
    if (!joined) return false;
    if (flat === joined) return true;
    if (/^↑\s*\d+\s+more\s+lines?$/.test(zone[0] ?? '')) {
      const tail = collapse(zone.slice(1).join(''));
      return Boolean(tail) && flat.endsWith(tail);
    }

    let rest = zone.join('\n');
    let chunks = 0, chars = 0, lines = 0;
    let token;
    while ((token = PASTED_CHUNK.exec(rest))) {
      const count = Number(token[1] ?? token[2]);
      if (!Number.isSafeInteger(count) || count < 1) return false;
      if (token[1]) chars += count;
      else lines += count;
      chunks++;
      rest = rest.slice(token[0].length);
    }
    if (!chunks) return false;
    const tail = collapse(rest);
    const raw = rest.replaceAll('\n', ''); // Screen wraps do not add characters to the paste.
    if (lines) {
      const tailLines = tail ? rest.trim().split('\n').length : 0;
      return raw.length <= PASTE_CHUNK_LIMIT && flat.endsWith(tail)
        && Math.abs(lines + tailLines - text.split('\n').length) <= chunks;
    }

    // The counter can be UTF-16 code units, Go runes, or UTF-8 bytes. Slice at a boundary in the same unit.
    const points = [...text];
    const byteOffsets = new Map([[0, 0]]);
    let bytes = 0, offset = 0;
    for (const point of points) {
      bytes += Buffer.byteLength(point);
      offset += point.length;
      byteOffsets.set(bytes, offset);
    }
    const tailPoints = [...raw].length, tailBytes = Buffer.byteLength(raw);
    for (let n = Math.max(0, chars - chunks); n <= chars + chunks && n <= bytes; n++) {
      const byteOffset = byteOffsets.get(n);
      if ((n <= text.length && chars + raw.length + chunks >= text.length && collapse(text.slice(n)) === tail)
        || (n <= points.length && chars + tailPoints + chunks >= points.length && collapse(points.slice(n).join('')) === tail)
        || (byteOffset !== undefined && chars + tailBytes + chunks >= bytes && collapse(text.slice(byteOffset)) === tail)) return true;
    }
    return false;
  }

  async function typeText(gate: AgyRecord, text: string, p: ReturnType<typeof prompt>, before: () => Promise<boolean>,
    returned?: () => void, above = '') {
    const typed = text.replaceAll('\t', '    ');
    const args = ['--bracketed-paste=disable', '--stdin'];
    await command(gate, 'send-text', args, before, typed);
    const verified = ({ zone, above: currentAbove }: ReturnType<typeof promptLayout>) =>
      zone && sameAboveTail(above, currentAbove) && typedAsOne(typed, zone);
    const fileListOpen = (screen: string) => {
      const lines = screen.split('\n');
      return /enter Select/.test(lines.slice(lines.findLastIndex(isPromptBorder) + 1).join('\n'));
    };
    // agy can take several seconds to draw the typed text. Verify only after the layout stops changing.
    const deadline = now() + TYPE_SETTLE_MS;
    let previous: ReturnType<typeof promptLayout> | undefined;
    let stable: { screen: string; layout: ReturnType<typeof promptLayout> } | undefined;
    for (let elapsed = 0; elapsed < TYPE_SETTLE_MS && now() + 150 <= deadline; elapsed += 150) {
      await wait(150);
      const screen = await p.screen();
      const layout = p.layout(screen);
      if (now() > deadline) break;
      if (previous?.above === layout.above && previous.zone?.join('\n') === layout.zone?.join('\n') && verified(layout)) {
        stable = { screen, layout };
        break;
      }
      previous = layout;
    }
    if (!stable || !verified(stable.layout)) throw new Error('agy typed text could not be verified');
    if (fileListOpen(stable.screen)) {
      await command(gate, 'send-text', args, p.unchanged, ' ');
      await wait(300);
      const screen = await p.screen();
      if (!verified(p.layout(screen)) || fileListOpen(screen)) throw new Error('agy typed text could not be verified');
    }
    await command(gate, 'send-key', ['enter'], async () => {
      if (!await p.unchanged()) return false;
      returned?.();
      return true;
    });
  }

  // Windows: the helper types only on a positive match of the empty prompt (advisor W3); no match leaves the message queued, and
  // the next try waits CONSOLE_RETRY_MS, because each run starts PowerShell. Text that did not verify stays in the prompt box.
  async function typeInConsole(item: Waiting, gate: AgyRecord): Promise<boolean> {
    if (!item.message || !oldEnough(gate, now()) || now() < (item.retryAt ?? 0) || gate.agyPid === undefined) return false;
    const current = await read();
    if (closed || !current || !sameEvent(gate, current) || !oldEnough(current, now())) return false;
    const result = await consoleInput!(gate, item.text);
    if (!result.typed) {
      item.retryAt = now() + CONSOLE_RETRY_MS;
      return false;
    }
    item.checkpoint?.(null);
    item.typingStarted = true;
    if (result.complete) item.returnedAt = now(); // Enter went out: the PreInvocation proof decides.
    else settle(item, 'withdrawn', 'paste-unverified');
    return true;
  }

  // A failure before typing leaves the message queued. If the text does not verify, it stays unsent in the prompt box,
  // without a retry.
  async function paste(item: Waiting, gate: AgyRecord): Promise<boolean> {
    if (consoleInput) return typeInConsole(item, gate);
    if (!kittyDelivery || !item.message || !oldEnough(gate, now())) return false;
    const p = prompt(gate);
    const before = await p.ready();
    if (!before) return false;
    // If the session gained kitty control after the mailbox write, the hook's claim still wins.
    if (item.published) {
      if (!await withdraw()) return false;
      item.published = undefined;
      item.checkpoint?.(item.expires);
    }
    try {
      await typeText(gate, item.text, p, async () => {
        if (!await p.unchanged()) return false;
        item.checkpoint?.(null);
        item.typingStarted = true;
        return true;
      }, () => { item.returnedAt = now(); }, before.above);
    } catch {
      if (!item.typingStarted) return false;
      if (closed || item.returnedAt !== undefined) return true; // Return may already have reached the prompt.
      settle(item, 'withdrawn', 'paste-unverified');
    }
    return true;
  }

  async function followMailbox(item: Waiting, record: AgyRecord | undefined) {
    if (!base || !await privateAgyMailbox(mailbox)) {
      item.goneAt ??= now();
    } else {
      const taken = await readAgyMailboxFile(`${base}.taken`);
      if (taken?.text === item.id) {
        item.takenAt = taken.at;
        await remove(`${base}.taken`);
      }
      if (!item.takenAt && !await lstat(`${base}.msg`).catch(() => null)) item.goneAt ??= now();
    }
    if (item.takenAt !== undefined) {
      if (proof(record, item.takenAt)) settle(item, 'consumed');
      else if (now() >= item.takenAt + PROOF_MS) settle(item, 'lost');
      return true;
    }
    if (item.goneAt === undefined) return false;
    if (now() >= item.goneAt + CLAIM_MS) settle(item, 'lost');
    return true;
  }

  return {
    entrypoint: provider === 'mcode' ? 'mcode-asb-bridge' : 'agy-asb-bridge', transport: provider, remoteAgent: 'claude',
    identity: { pid }, nameBase: cwd => bridgeNameBase(provider, undefined, cwd),
    extraRow: provider === 'mcode' ? { mcodeSessionId: id } : { agyConversationId: id },
    receiverError: provider === 'mcode' ? mcodeReceiverError : agyReceiverError,
    async runtime() { return agyRuntime(await read()); },
    async deliver(inputId, text, message = false, queue, phone = false) {
      let clean = typedAgyText(text, phone);
      if (closed || !safeAgyText(clean)) throw new DeliveryRefused(`${provider} accepts at most 6000 characters and 60 lines after control characters are removed.`);
      if (consoleInput) {
        // Shift+Enter arrives as Enter in a Windows console, and the screen read cannot show characters outside the BMP.
        const line = mcodeConsoleText(clean);
        if (!line) throw new DeliveryRefused('MiniMax Code on Windows takes one line of text with no emoji.');
        clean = line;
      }
      known.add(inputId);
      if (queue?.expiresAt != null && now() >= queue.expiresAt) {
        results.withdrawn.push({ id: inputId, clientId: inputId, reason: 'receiver-closed' });
      } else {
        const expires = queue?.expiresAt ?? now() + AGY_MAILBOX_TTL_MS;
        queue?.checkpoint(expires);
        waiting.push({ id: inputId, text: clean, message, expires, checkpoint: queue?.checkpoint });
      }
      return { status: 'accepted', turnId: null };
    },
    async inputs(awaiting) {
      // A row that was not restored may already have reached agy. Do not retry it.
      if (firstRead) for (const inputId of awaiting) if (!known.has(inputId)) results.lost.push({ id: inputId, clientId: inputId });
      firstRead = false;
      const { consumed, lost, withdrawn } = results;
      const drained = { latest, consumed: consumed.splice(0), lost: lost.splice(0), withdrawn: withdrawn.splice(0) };
      for (const input of [...drained.consumed, ...drained.lost, ...drained.withdrawn]) known.delete(input.id);
      return drained;
    },
    async poll(record) {
      if (closed) return;
      if (record?.event === 'PreInvocation' && record.stateAtMs !== lastInvocation) {
        lastInvocation = record.stateAtMs;
        latest = null;
      }
      const typed = consoleInput ? record?.agyPid !== undefined : kittyDelivery && kittySession(record);
      const usesKitty = (item: Waiting) => typed && item.message;
      const expiryReason = (item: Waiting): WithdrawnReason => usesKitty(item) ? 'agy-not-at-stop' : 'expired-in-mailbox';
      const head = waiting[0];
      if (!head) return;
      for (const queued of waiting.slice(1)) {
        if (queued.returnedAt === undefined && now() >= queued.expires) settle(queued, 'withdrawn', expiryReason(queued));
      }
      const pollItem = async (item: Waiting) => {
        if (item.returnedAt !== undefined) {
          if (proof(record, item.returnedAt)) settle(item, 'consumed');
          else if (now() >= item.returnedAt + PROOF_MS) settle(item, 'lost');
          return;
        }
        if (item.published && await followMailbox(item, record)) return;
        if (now() >= item.expires) {
          if (item.published && !await withdraw()) return; // The Stop claim can win this race.
          await cleanAgyMailbox(mailbox, id);
          settle(item, 'withdrawn', expiryReason(item));
          return;
        }
        if (!record) return;
        if (usesKitty(item)) await paste(item, record);
        else if (!item.published) await publish(item);
      };
      await pollItem(head);
      // A notice waits for Stop, but a later message can start the turn that reaches Stop.
      if (!head.message && head.published) {
        const message = waiting.find(item => item.message);
        if (message && (typed || message.returnedAt !== undefined)) await pollItem(message);
      }
    },
    async close() {
      closed = true;
      for (const item of [...waiting]) {
        if (item.typingStarted || (item.published && !await withdraw())) settle(item, 'lost');
        else if (item.published) item.checkpoint?.(item.expires);
      }
      waiting.length = 0;
      await cleanAgyMailbox(mailbox, id);
    },
  };
}
