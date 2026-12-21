// The read-only lookup of a session reference in the rows that the engine already has (SYSTEM_OVERVIEW.md,
// "Session references"). No I/O: the server gives the cached rows, the registered sources, their scope tags,
// the local machine identity, and the machine group members.
import { sourceName } from './app-sources.mjs';
import { parseCompactReference, parseReference, parseShortReference, validMachineId } from './session-references.mjs';
import { opencodeBridgeId } from './opencode-data.mjs';
import { mcodeBridgeId } from './mcode-live.mjs';

export const CLI_SESSION_IDS = Symbol('ASB Claude CLI session IDs');

const MESSAGES = {
  'invalid-reference': 'This is not a valid session reference.',
  'unsupported-reference-version': 'This session reference has an unsupported version.',
  'scope-mismatch': 'The --source value is not the source in this full reference.',
  'scope-required': 'More than one source has this short reference. Give the source with --source, or use the full reference.',
  'no-machine-identity': 'This ASB has no machine identity, so it cannot resolve a full reference.',
  'unknown-machine': 'The machine in this reference is not this machine or a member of its machine group.',
  'stale-source': 'The source in this reference is not registered now.',
  'stale-source-scope': 'The folders of this source changed after ASB made this reference.',
  'ambiguous-identity': 'More than one session has this reference. ASB does not select one.',
  'ambiguous-compact-reference': 'More than one session has this short reference. Use the full reference.',
  'evidence-incomplete': 'The member machine has an older ASB that does not send full references.',
};
const fail = (code) => ({ apiVersion: 1, ok: false, code, message: MESSAGES[code] });
const ok = (form, identity, display, location, availability, extra = {}) =>
  ({ apiVersion: 1, ok: true, form, identity, display, location, availability, ...extra });
const identityOf = ({ machineId, sourceId, scopeTag, type, appId }, reference) => ({ reference, machineId, sourceId, scopeTag, type, appId });
const text = (value) => typeof value === 'string' ? value : null;
const locationOf = (row) => row.remote ? 'member' : row.remoteCache === true ? 'native-remote-observation' : 'local';
// A member row has only the source label; this gives the same name text as a local source.
const rowSourceName = (row) => text(row.sourceName)
  ?? (typeof row.sourceLabel === 'string' && typeof row.sourceId === 'string' ? sourceName({ label: row.sourceLabel, id: row.sourceId }) : null);

export function resolveSessionReference({ reference, sourceId } = {}, { threads = [], sources = [], tags = new Map(), machine = {}, members = [] } = {}) {
  if (typeof reference === 'string' && reference.startsWith('asb:')) {
    let compact = false;
    try { parseCompactReference(reference); compact = true; } catch {}
    if (compact) {
      const matches = threads.filter((row) => row.compactReference === reference);
      if (!matches.length) return ok('compact', null, null, null, 'not-found');
      if (matches.length > 1) return fail('ambiguous-compact-reference');
      const [row] = matches;
      if (typeof row.reference !== 'string') return fail('invalid-reference');
      return resolveFull(row.reference, sourceId, { threads, sources, tags, machine, members });
    }
    return resolveFull(reference, sourceId, { threads, sources, tags, machine, members });
  }
  try { parseShortReference(reference); } catch { return fail('invalid-reference'); }
  const rows = threads.filter((row) => !row.remote && row.sessionReference === reference && (sourceId === undefined || row.sourceId === sourceId));
  if (!rows.length) return ok('short', null, null, null, 'not-found');
  if (new Set(rows.map((row) => row.sourceId)).size > 1) return fail('scope-required');
  if (rows.length > 1) return fail('ambiguous-identity');
  const [row] = rows;
  const display = { machineName: text(machine.machineName), sourceName: rowSourceName(row), providerLabel: text(row.providerLabel) };
  if (typeof row.reference !== 'string') {
    return ok('short', null, display, locationOf(row), 'found', { referenceUnavailable: text(row.referenceUnavailable) ?? 'unknown-source' });
  }
  return ok('short', identityOf(parseReference(row.reference), row.reference), display, locationOf(row), 'found');
}

function resolveFull(reference, sourceId, { threads, sources, tags, machine, members }) {
  let parsed;
  try { parsed = parseReference(reference); } catch (error) { return fail(error.code); }
  // A full reference names its own source; --source cannot change it.
  if (sourceId !== undefined && sourceId !== parsed.sourceId) return fail('scope-mismatch');
  if (!validMachineId(machine.machineId)) return fail('no-machine-identity');
  const identity = identityOf(parsed, reference);
  const pick = (rows, display, onFound = 'found') => {
    const matches = rows.filter((row) => row.reference === reference);
    if (matches.length > 1) return fail('ambiguous-identity');
    if (!matches.length) return ok('full', identity, display, null, 'not-found');
    const [row] = matches;
    return ok('full', identity, { ...display, sourceName: display.sourceName ?? rowSourceName(row), providerLabel: text(row.providerLabel) },
      locationOf(row), onFound);
  };
  if (parsed.machineId === machine.machineId) {
    const source = sources.find((item) => item.id === parsed.sourceId);
    if (!source) return fail('stale-source');
    if (tags.get(source.id) !== parsed.scopeTag) return fail('stale-source-scope');
    const display = { machineName: text(machine.machineName), sourceName: sourceName(source), providerLabel: null };
    if (!source.enabled) return ok('full', identity, display, null, 'source-disabled');
    return pick(threads.filter((row) => !row.remote), display);
  }
  const member = members.find((item) => item.machineId === parsed.machineId && !item.isSelf);
  if (!member) return fail('unknown-machine');
  const rows = threads.filter((row) => row.remote === true && row.machineId === member.machineId);
  if (rows.some((row) => row.referenceUnavailable === 'old-peer')) return fail('evidence-incomplete');
  return pick(rows, { machineName: text(member.name), sourceName: null, providerLabel: null }, member.online ? 'found' : 'machine-offline');
}

export const NATIVE_UNAVAILABLE = 'This session cannot take typing from the phone. Send it on the PC.';
export const NATIVE_UNAVAILABLE_LINUX = NATIVE_UNAVAILABLE + ' Run the session in kitty or tmux to send from the phone.';

const BOUND_MESSAGES = {
  'member-target': 'This reference is for a session on another machine. This version of ASB Bridge cannot send to it.',
  'peer-upgrade-required': 'The member machine has an older ASB that cannot take a message for one exact session. Update ASB on that machine.',
  'local-target': 'This reference is for a session on this machine, not on another machine.',
  'unsupported-platform': 'ASB can send by reference only on Linux and Windows.',
  'bridge-upgrade-required': 'This version of ASB Bridge cannot send by reference on Windows. Update ASB Bridge.',
  'unsupported-type': 'ASB can send by reference only to Codex, Claude Code CLI, Claude Desktop Code, OpenCode, and Antigravity CLI sessions.',
  'host-check-required': 'This version of ASB Bridge cannot send by reference to a Claude Desktop Code session. Update ASB Bridge.',
  'source-disabled': 'The source of this session is disabled.',
  'not-found': 'ASB has no session with this reference.',
  'caller-unregistered': 'The sending task has no single live registration in its session registry.',
  'native-scope-unavailable': 'The target session is not in the session registry of the sending task.',
  'ambiguous-source': 'More than one source can have this session. ASB does not select one.',
  'not-live': 'The target session has no live receiver now.',
  'not-mapped': 'The live receiver of this session does not belong to the source in this reference.',
  'machine-offline': 'The member machine is not reachable now.',
  'capability-unknown': 'ASB cannot tell if the member machine can send to one exact session.',
  refused: 'The member machine refused the request.',
  'too-large': 'The message is too large for the member machine.',
  'rate-limited': 'Too many messages to this session just now. Wait, or send the text in one message.',
  'target-unavailable': 'The target session on the member machine is not available now.',
  'relay-unavailable': 'The message relay on the member machine is not available now.',
  'binding-expired': 'The time for this send ended before the write.',
  'native-unavailable': NATIVE_UNAVAILABLE,
  'target-changed': 'The target session changed after ASB found it.',
  'invalid-request': 'ASB cannot make a valid request for this message.',
};
const refuse = (code) => ({ apiVersion: 1, ok: false, code, message: BOUND_MESSAGES[code] });
const BINDING_LIFE_MS = 10_000;
const BOUND_TYPES = ['codex', 'claude-cli', 'claude-local', 'opencode', 'agy', 'pi', 'mcode'];
const CONTROLS = /[\x00-\x1f\x7f-\x9f]/g;
// A writer must prove its target before the first byte: Linux checks the socket owner, and on Windows ASB Bridge proves the pipe server.
const exactPlatform = (io) => io.platform === 'linux' || io.platform === 'win32';

// The message for a send that did not go out: the bound codes first, then the resolver codes.
export const notSentMessage = (code) => BOUND_MESSAGES[code] ?? MESSAGES[code];

// The one live registration of the sending task in its private registry, or null.
async function callerRecord(caller, io) {
  const registry = await io.registry(caller.configDir);
  const own = registry?.records.filter((record) => record.sessionId === caller.runtimeSessionId) ?? [];
  return own.length === 1 && ['codex-asb-bridge', 'opencode-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge'].includes(own[0].entrypoint) ? { registry, record: own[0] } : null;
}

export const ambiguousClaudeSource = (threads, sessionId, reference) => threads.some((row) => !row.remote
  && row.provider === 'claude-desktop-code' && row.externalId === sessionId && row.reference !== reference);

export const sessionCandidates = (records, sessionId, desktop = false) => records.filter((record) => record.entrypoint !== 'asb-relay'
  && (desktop ? record.hostSessionId : record.sessionId) === sessionId && typeof record.messagingSocketPath === 'string');

// The live receiver of the identity in the given registries. It never selects one of more candidates.
async function bindIn(identity, reference, context, io, registries, msgId, remainingMs) {
  const source = context.sources.find((item) => item.id === identity.sourceId);
  if (identity.type === 'codex') {
    if (context.threads.some((row) => !row.remote && row.provider === 'codex' && row.externalId === identity.appId
      && row.reference !== reference)) return refuse('ambiguous-source');
  } else if (['agy', 'pi', 'mcode'].includes(identity.type)) {
    // The external ID is the session ID of this provider's ASB Bridge record (for mcode, through mcodeBridgeId).
    const provider = identity.type === 'agy' ? 'antigravity' : identity.type;
    if (context.threads.some((row) => !row.remote && row.provider === provider && row.externalId === identity.appId
      && row.reference !== reference)) return refuse('ambiguous-source');
  } else if (identity.type === 'opencode') {
    if (context.threads.some((row) => !row.remote && row.provider === 'opencode' && row.externalId === identity.appId
      && row.reference !== reference)) return refuse('ambiguous-source');
  } else {
    if (ambiguousClaudeSource(context.threads, identity.appId, reference)) return refuse('ambiguous-source');
    const root = await io.claudeRoot(source);
    if (!registries.some((registry) => registry.root === root)) return refuse('native-scope-unavailable');
    if (identity.type === 'claude-cli' && registries.length > 1) {
      // Linked Claude homes can return the same registry more than once.
      registries = [...new Map(registries.map((registry) => [registry.root, registry])).values()];
    }
  }
  // An OpenCode or mcode receiver registers under the bridge ID of its session (opencodeBridgeId, mcodeBridgeId).
  const targetSessionId = identity.type === 'opencode' ? opencodeBridgeId(identity.appId)
    : identity.type === 'mcode' ? mcodeBridgeId(identity.appId) : identity.appId;
  let candidates = registries.flatMap((registry) => sessionCandidates(registry.records, targetSessionId, identity.type === 'claude-local')
    .map((record) => ({ registry, record })));
  const row = identity.type === 'claude-local' ? context.threads.find((item) => !item.remote && item.reference === reference) : null;
  const ids = new Set(row?.[CLI_SESSION_IDS] ?? []);
  if (!candidates.length && identity.type === 'claude-local') {
    // With no app record: the hidden process that ASB started for this row (src/desktop-wake.mjs). It has no hostSessionId, so only
    // its pid proves it; an sdk-cli record of another process is never a candidate.
    candidates = registries.flatMap((registry) => registry.records.filter((record) => record.entrypoint === 'sdk-cli'
      && ids.has(record.sessionId) && typeof record.messagingSocketPath === 'string' && io.ownedWake?.(record.sessionId)?.pid === record.pid)
      .map((record) => ({ registry, record })));
  }
  if (!candidates.length) return refuse('not-live');
  if (candidates.length > 1) return fail('ambiguous-identity');
  const [{ registry, record: target }] = candidates;
  if (identity.type === 'codex') {
    const claim = target.entrypoint === 'codex-asb-bridge' ? await io.receiverClaim(source, identity.appId) : null;
    if (claim?.pid !== target.pid || String(claim.proc_start) !== target.procStart) return refuse('not-mapped');
  } else if (identity.type === 'claude-local') {
    if (!['claude-desktop', 'claude-desktop-3p', 'sdk-cli'].includes(target.entrypoint) || !ids.has(target.sessionId)) return refuse('not-mapped');
    // A bind with time to send holds the hidden process until the delivery; a check (remainingMs 0) does not.
    if (target.entrypoint === 'sdk-cli' && remainingMs > 0) io.holdWake?.(target.sessionId);
  } else if (identity.type === 'mcode' ? target.entrypoint !== 'mcode-asb-bridge'
    : identity.type === 'agy' ? target.entrypoint !== 'agy-asb-bridge' : identity.type === 'pi' ? target.entrypoint !== 'pi-asb-bridge'
      : identity.type === 'opencode' ? target.entrypoint !== 'opencode-asb-bridge' : target.entrypoint !== 'cli') return refuse('not-mapped');
  return { apiVersion: 1, ok: true, pid: io.pid, binding: { registryHome: registry.root, runtimeSessionId: target.sessionId,
    pid: target.pid, procStart: target.procStart, messagingSocketPath: target.messagingSocketPath, msgId,
    // The relay checks hostSessionId against the record, and a hidden process record has none.
    ...(identity.type === 'claude-local' && target.entrypoint !== 'sdk-cli' ? { hostSessionId: identity.appId } : {}),
    expiresAtMs: io.now() + Math.min(remainingMs, BINDING_LIFE_MS) } };
}

// The live local process of one full reference, for one send by the ASB Bridge (SYSTEM_OVERVIEW.md, "Session references").
// Steps 1 to 6 use only the given rows; io reads the registries and the bridge receiver row. The first failure is the reply.
export async function bindLocalTarget({ reference, caller, msgId, remainingMs, pipeProof, hostCheck }, context, io) {
  if (typeof reference !== 'string' || !reference.startsWith('asb:')) return fail('invalid-reference');
  const resolved = resolveSessionReference({ reference }, context);
  if (!resolved.ok) return resolved.code === 'evidence-incomplete' ? refuse('peer-upgrade-required') : resolved;
  const { identity, availability } = resolved;
  if (!identity) return refuse('not-found');
  if (identity.machineId !== context.machine?.machineId) return refuse('member-target');
  if (!exactPlatform(io)) return refuse('unsupported-platform');
  if (io.platform === 'win32' && pipeProof !== true) return refuse('bridge-upgrade-required');
  if (!BOUND_TYPES.includes(identity.type)) return refuse('unsupported-type');
  // An older bridge gets no binding with an extra key its strict schema would refuse.
  if (identity.type === 'claude-local' && hostCheck !== true) return refuse('host-check-required');
  if (['source-disabled', 'not-found'].includes(availability)) return refuse(availability);
  const own = await callerRecord(caller, io);
  if (!own) return refuse('caller-unregistered');
  return bindIn(identity, identity.reference, context, io, [own.registry], msgId, remainingMs);
}

// The sending engine's checks for an exact send to a member (SYSTEM_OVERVIEW.md, "Exact member sends"). The member decides
// if the session exists, so the cached member rows are not used here. The first failure is the reply.
export async function memberTarget({ reference, caller }, context, io) {
  if (typeof reference !== 'string' || !reference.startsWith('asb:')) return fail('invalid-reference');
  const resolved = resolveSessionReference({ reference }, context);
  if (!resolved.ok) return resolved.code === 'evidence-incomplete' ? refuse('peer-upgrade-required') : resolved;
  const { identity } = resolved;
  if (!identity) return refuse('not-found');
  if (identity.machineId === context.machine?.machineId) return refuse('local-target');
  // No pipe proof here: the bridge writes no pipe in this path, and on Windows the relay proves the pipe of each receipt.
  if (!exactPlatform(io)) return refuse('unsupported-platform');
  if (!BOUND_TYPES.includes(identity.type)) return refuse('unsupported-type');
  const own = await callerRecord(caller, io);
  if (!own) return refuse('caller-unregistered');
  const name = typeof own.record.name === 'string' ? own.record.name.replace(CONTROLS, ' ').slice(0, 128) : '';
  // Internal: the receipts of the member go to the outbox of this receiver process only. No route reply has it.
  const { sessionId: runtimeSessionId, pid, procStart, messagingSocketPath } = own.record;
  return { ok: true, identity, name: name || ({ 'opencode-asb-bridge': 'OpenCode', 'agy-asb-bridge': 'Antigravity CLI', 'pi-asb-bridge': 'Pi', 'mcode-asb-bridge': 'MiniMax Code' }[own.record.entrypoint] || 'Codex'), returnTo: { runtimeSessionId, pid, procStart, messagingSocketPath, configDir: caller.configDir } };
}

const LIST_MAX = 256;
const LOCAL_TYPES = ['cli', 'codex-asb-bridge', 'agy-asb-bridge', 'pi-asb-bridge', 'mcode-asb-bridge', 'opencode-asb-bridge'];
// The session ID that a row's receiver registers under: OpenCode and mcode receivers use the bridge ID of the row's own ID.
const receiverIdOf = (entrypoint, row) => entrypoint === 'mcode-asb-bridge' ? row.provider === 'mcode' && mcodeBridgeId(row.externalId)
  : entrypoint === 'opencode-asb-bridge' ? row.provider === 'opencode' && opencodeBridgeId(row.externalId) : row.externalId;

// The references that a send of this caller accepts now, for list_sessions (SYSTEM_OVERVIEW.md, "Session references").
// The caller registry is read one time; each item is checked like a send, and only the reference or the reason code goes out.
export async function referencesForList({ caller, pipeProof, hostCheck, compact }, context, io, listed = []) {
  if (!exactPlatform(io)) return refuse('unsupported-platform');
  const own = await callerRecord(caller, io);
  if (!own) return refuse('caller-unregistered');
  const once = { ...io, registry: async () => own.registry };
  // One board row gives the reference to check, else the reason that it has none.
  const check = async (rows, target) => {
    if (!rows.length) return { referenceUnavailable: 'not-found' };
    if (rows.length > 1) return { referenceUnavailable: 'ambiguous-source' };
    const [row] = rows;
    if (typeof row.reference !== 'string') return { referenceUnavailable: text(row.referenceUnavailable) ?? 'unknown-source' };
    const result = await target(row.reference);
    return result.ok ? { reference: row.reference,
      ...(compact === true && typeof row.compactReference === 'string' ? { compactReference: row.compactReference } : {}) }
      : { referenceUnavailable: result.code };
  };
  const records = new Map();
  for (const record of own.registry.records) {
    if (record.entrypoint === 'asb-relay' || typeof record.messagingSocketPath !== 'string' || record.sessionId === caller.runtimeSessionId) continue;
    records.set(record.sessionId, [...records.get(record.sessionId) ?? [], record]);
  }
  const local = [];
  for (const [sessionId, same] of [...records].slice(0, LIST_MAX)) {
    const one = same.length === 1 ? same[0] : null;
    const desktop = one && ['claude-desktop', 'claude-desktop-3p'].includes(one.entrypoint);
    const item = same.length > 1 ? { referenceUnavailable: 'ambiguous-identity' }
      : desktop && typeof one.hostSessionId !== 'string' ? { referenceUnavailable: 'unsupported-type' }
        : desktop ? await check(context.threads.filter((row) => !row.remote && row.externalId === one.hostSessionId),
          (reference) => bindLocalTarget({ reference, caller, msgId: null, remainingMs: 0, pipeProof, hostCheck }, context, once))
          : !LOCAL_TYPES.includes(same[0].entrypoint) ? { referenceUnavailable: 'unsupported-type' }
            : await check(context.threads.filter((row) => !row.remote && receiverIdOf(same[0].entrypoint, row) === sessionId),
              (reference) => bindLocalTarget({ reference, caller, msgId: null, remainingMs: 0, pipeProof, hostCheck }, context, once));
    local.push({ sessionId, ...item });
  }
  const remote = [];
  const keys = new Set();
  for (const { machineId, sessionId } of listed) {
    if (remote.length >= LIST_MAX) break;
    if (typeof machineId !== 'string' || typeof sessionId !== 'string' || keys.has(`${machineId}:${sessionId}`)) continue;
    keys.add(`${machineId}:${sessionId}`);
    const item = await check(context.threads.filter((row) => row.remote === true && row.machineId === machineId && row.externalId === sessionId),
      (reference) => memberTarget({ reference, caller }, context, once));
    remote.push({ machineId, sessionId, ...item });
  }
  return { apiVersion: 1, ok: true, pid: io.pid, local, remote };
}

// The receiving engine's own binding for an exact send from a member: no caller registry, only the homes of the target source.
export async function bindMemberTarget({ reference, msgId, remainingMs }, context, io) {
  const resolved = resolveSessionReference({ reference }, context);
  if (!resolved.ok) return resolved;
  const { identity, availability } = resolved;
  if (!identity) return refuse('not-found');
  if (identity.machineId !== context.machine?.machineId) return fail('unknown-machine');
  // No pipe proof here: the write is deliverBound in relay.js of this ASB package, and its sendBound proves the pipe on Windows.
  if (!exactPlatform(io)) return refuse('unsupported-platform');
  if (!BOUND_TYPES.includes(identity.type)) return refuse('unsupported-type');
  if (['source-disabled', 'not-found'].includes(availability)) return refuse(availability);
  const source = context.sources.find((item) => item.id === identity.sourceId);
  const registries = (await Promise.all((await io.targetHomes(identity.type, source)).map((home) => io.registry(home)))).filter(Boolean);
  // No private registry to read: no live receiver can be checked.
  if (!registries.length) return refuse('not-live');
  return bindIn(identity, identity.reference, context, io, registries, msgId, remainingMs);
}
