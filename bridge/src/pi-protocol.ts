// The private stdio protocol between the ASB Pi extension (Node, inside Pi) and its Bun sidecar: one JSON object per line.
// It imports only Node modules, so both builds can use it.
import type { Readable } from 'node:stream';

// phone: the owner's plain text. peer: the text keeps its sender frame. connector: the text keeps its AI-account attribution.
export type PiKind = 'phone' | 'peer' | 'connector';
export type PiState = 'idle' | 'working';
export type ToHost = { t: 'hello'; sessionId: string; sessionFile?: string; cwd: string; title?: string; pid: number }
  | { t: 'state'; state: PiState } | { t: 'call'; id: string; tool: string; args: unknown }
  | { t: 'delivered'; id: string } | { t: 'refused'; id: string; reason: string } | { t: 'shutdown' };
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
