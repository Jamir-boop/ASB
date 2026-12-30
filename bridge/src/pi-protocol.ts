// The private stdio protocol between the ASB extension inside Pi or OpenCode and its sidecar: one JSON object per line.
import type { Readable } from 'node:stream';

// phone: the owner's plain text. peer: the text keeps its sender frame. connector: the text keeps its AI-account attribution.
export type PiKind = 'phone' | 'peer' | 'connector';
export type PiState = 'idle' | 'working';
// refused: nothing reached the session. failed: the app gave an error, so the message can be in the session.
// human: the last input of the session is this one, which no delivery put there. cancel: ends an open phone call.
export type ToHost = { t: 'hello'; sessionId: string; sessionFile?: string; cwd: string; title?: string; pid: number }
  | { t: 'state'; state: PiState; mode?: string; title?: string } | { t: 'human'; id: string }
  | { t: 'waits'; approvals: number; questions: number; approvalAt: number | null; questionAt: number | null }
  | { t: 'call'; id: string; tool: string; args: unknown } | { t: 'cancel'; id: string }
  | { t: 'delivered'; id: string; nativeId?: string } | { t: 'refused'; id: string; reason: string } | { t: 'failed'; id: string }
  | { t: 'shutdown' };
export type ToExtension = { t: 'ready' } | { t: 'deliver'; id: string; kind: PiKind; text: string }
  | { t: 'result'; id: string; ok: boolean; text: string } | { t: 'status'; receiver: boolean; reason: string };

export const unavailable = (reason: string) => `ASB Bridge is not available: ${reason.replace(/\.$/, '')}.`;
export const encode = (message: ToHost | ToExtension) => `${JSON.stringify(message)}\n`;

// Each line that is a JSON object with a `t` text; other lines are skipped. Only `\n` ends a line: JSON does not escape U+2028 and U+2029.
export function readLines<T extends { t: string }>(stream: Readable, onMessage: (message: T) => void) {
  let rest = '';
  stream.setEncoding('utf8').on('data', (chunk: string) => {
    const lines = (rest + chunk).split('\n');
    rest = lines.pop()!;
    for (const line of lines) {
      let message: unknown;
      try { message = JSON.parse(line); } catch { continue; }
      if (message && typeof message === 'object' && typeof (message as { t?: unknown }).t === 'string') onMessage(message as T);
    }
  });
}
