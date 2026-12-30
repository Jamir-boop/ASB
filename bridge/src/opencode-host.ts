// What the plugin reads from an OpenCode session: its ID in the Bridge and its permission mode.
import { createHash } from 'node:crypto';

// Fixed namespace for the bridge UUID of an OpenCode session. UUID v5 of `opencode:<ses_...>` is stable across restarts.
export const OPENCODE_NAMESPACE = 'a5b8c9d0-1e2f-4a3b-8c7d-9e0f1a2b3c4d';

export function uuidV5(name: string, namespace: string = OPENCODE_NAMESPACE) {
  const ns = Buffer.from(namespace.replace(/-/g, ''), 'hex');
  const hash = createHash('sha1').update(ns).update(name, 'utf8').digest();
  hash[6] = (hash[6]! & 0x0f) | 0x50;
  hash[8] = (hash[8]! & 0x3f) | 0x80;
  const hex = hash.subarray(0, 16).toString('hex');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function opencodeBridgeId(openCodeSessionId: string) {
  return uuidV5(`opencode:${openCodeSessionId}`);
}

// V27: mode is only for the outgoing `from-mode` of frames that OpenCode sends.
// The last matching rule wins, as in OpenCode.
export function modeFromRules(permissions: unknown): 'prompting' | 'bypass' | 'unknown' {
  const parsed = Array.isArray(permissions) ? permissions : null;
  if (!parsed) return 'unknown';
  const effective = (action: string) => {
    let answer: string | undefined;
    for (const row of parsed) {
      const rule = row as { action?: unknown; resource?: unknown; pattern?: unknown; effect?: unknown; permission?: unknown };
      const resource = typeof rule.resource === 'string' ? rule.resource : rule.pattern;
      const effect = typeof rule.effect === 'string' ? rule.effect : rule.permission;
      if ((rule.action !== action && rule.action !== '*') || resource !== '*') continue;
      if (effect === 'allow' || effect === 'ask' || effect === 'deny') answer = effect;
    }
    return answer;
  };
  const shell = effective('shell');
  const edit = effective('edit');
  if (shell === 'allow' && edit === 'allow') return 'bypass';
  if (shell === 'ask' || edit === 'ask') return 'prompting';
  return 'unknown';
}

// The OpenCode plugin client wraps HTTP results as { data }. A plain array or object is also accepted.
export function unwrap<T>(value: unknown): T {
  if (value && typeof value === 'object' && 'data' in (value as Record<string, unknown>)) return (value as { data: T }).data;
  return value as T;
}

// OpenCode 2.1.4 fields: session.agent is an agent id (no key for the default agent), session.permissions is optional, and agent.list() entries have id, name, and permissions.
export async function sessionPermissions(ctx: { session: { get(input: { sessionID: string }): Promise<unknown> }; agent: { list(): Promise<unknown[]> } },
  sessionID: string) {
  try {
    const session = unwrap<{ agent?: unknown; permissions?: unknown } | undefined>(await ctx.session.get({ sessionID }));
    const list = unwrap<Array<{ id?: unknown; permissions?: unknown }>>(await ctx.agent.list());
    if (!Array.isArray(list)) return undefined;
    const id = session?.agent;
    const agent = typeof id === 'string' && id ? list.find(entry => entry?.id === id) : list[0];
    if (!Array.isArray(agent?.permissions)) return undefined;
    return Array.isArray(session?.permissions) ? [...agent.permissions, ...session.permissions] : agent.permissions;
  } catch { return undefined; }
}
