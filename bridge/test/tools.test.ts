import { test, expect } from 'bun:test';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import type { Bridge } from '../src/bridge';
import { inbox } from '../src/claude';
import { listSessions, sendMessage } from '../src/tools';
import { fakeEngine } from './engine-fixture';
// POSIX only on Windows CI, like the other tests that start the MCP server.
const posix = test.skipIf(process.platform === 'win32');
const linux = test.skipIf(process.platform !== 'linux');

type Tool = Awaited<ReturnType<Client['listTools']>>['tools'][number];

// What Codex reads: the real tools/list and the server instructions, over stdio.
async function advertised() {
  const root = mkdtempSync(join(tmpdir(), 'asb-tools-'));
  const client = new Client({ name: 'tools-test', version: '1.0.0' });
  try {
    await client.connect(new StdioClientTransport({ command: process.execPath, args: [join(import.meta.dir, '../src/server.ts')],
      env: { CODEX_HOME: root, CLAUDE_CONFIG_DIR: root } }));
    return { tools: (await client.listTools()).tools, instructions: client.getInstructions() ?? '' };
  } finally { await client.close(); rmSync(root, { recursive: true }); }
}
// A tool with an empty UI visibility list is not shown to the model.
const hidden = (tool: Tool) => (tool._meta?.ui as { visibility?: unknown[] } | undefined)?.visibility?.length === 0;
const visible = (tools: Tool[]) => tools.filter(tool => !hidden(tool));
const size = (tool: Tool) => Buffer.byteLength(JSON.stringify({ name: tool.name, description: tool.description, inputSchema: tool.inputSchema }));

// The budgets below count only these four. The hidden session_start tool is not shown to the model, so it is not counted.
posix('the model sees the four bridge tools, and session_start is hidden', async () => {
  const { tools } = await advertised();
  expect(visible(tools).map(tool => tool.name)).toEqual(['list_sessions', 'send_message', 'status', 'inbox']);
  expect(tools.filter(hidden).map(tool => tool.name)).toEqual(['session_start']);
});

posix('the advertised schemas have no pattern for sessionId and reference, and nameContains has its length limits', async () => {
  const { tools } = await advertised();
  const properties = (name: string) => (tools.find(tool => tool.name === name)?.inputSchema.properties ?? {}) as Record<string, unknown>;
  expect(properties('send_message').sessionId).toEqual({ type: 'string' });
  expect(properties('send_message').reference).toEqual({ type: 'string' });
  expect(properties('send_message').text).toEqual({ type: 'string', minLength: 1, maxLength: 1048576 });
  expect(properties('send_message').notify_when_idle).toEqual({ type: 'boolean', default: false });
  expect(properties('list_sessions').nameContains).toEqual({ type: 'string', minLength: 1, maxLength: 128 });
  expect(JSON.stringify(visible(tools).map(tool => tool.inputSchema))).not.toMatch(/pattern|format/);
});

// No tokenizer package is a dependency, so a byte budget (the size on 2026-10-20 plus 10%) stands in for the token budget (o200k_base): 480 tokens for the four tools.
posix('each visible tool, the four together, and the server instructions stay under their byte budgets', async () => {
  const { tools, instructions } = await advertised();
  const shown = visible(tools);
  const limits: Record<string, number> = { list_sessions: 544, send_message: 791, status: 409, inbox: 462 };
  for (const tool of shown) expect(size(tool)).toBeLessThanOrEqual(limits[tool.name]!);
  expect(shown.reduce((sum, tool) => sum + size(tool), 0)).toBeLessThanOrEqual(2205);
  expect(Buffer.byteLength(instructions)).toBeLessThanOrEqual(24);
});

linux('listSessions shows compact reference and fullReference, and falls back to full reference on HTTP 400', async () => {
  const root = mkdtempSync(join(tmpdir(), 'asb-tools-compact-'));
  const configDir = join(root, 'claude');
  const sockDir = join(root, 'socks');
  const runtimeDir = join(root, 'run');
  mkdirSync(join(configDir, 'sessions'), { recursive: true, mode: 0o700 });
  chmodSync(join(configDir, 'sessions'), 0o700);
  mkdirSync(sockDir, { recursive: true, mode: 0o700 });
  chmodSync(sockDir, 0o700);
  mkdirSync(runtimeDir, { recursive: true, mode: 0o700 });
  chmodSync(runtimeDir, 0o700);
  const caller = randomUUID();
  const localId = randomUUID();
  const remoteId = randomUUID();
  const machineId = 'b'.repeat(16);
  const localFull = `asb:1/${'a'.repeat(16)}/codex/${'ab'.repeat(16)}/codex:${localId}`;
  const localCompact = 'asb:aaaa/abcdefgh';
  const remoteFull = `asb:1/${machineId}/codex/${'cd'.repeat(16)}/codex:${remoteId}`;
  const remoteCompact = 'asb:bbbb/23456723';
  const box = await inbox(sockDir, () => {}, 'peer.sock');
  writeFileSync(join(configDir, 'sessions', `${process.pid}.json`), JSON.stringify({
    pid: process.pid, sessionId: localId, cwd: '/tmp', name: 'codex-local-aa',
    peerProtocol: 1, entrypoint: 'codex-asb-bridge', messagingSocketPath: box.address.replace(/^uds:/, ''), status: 'idle',
  }));
  let rejectCompact = false;
  const engine = fakeEngine(runtimeDir, (route, body) => {
    if (route === '/api/relay/remote-peers') {
      return { peers: [{ machineId, machineName: 'beta', online: true, sessionId: remoteId, name: 'task', agent: 'codex', status: 'idle' }] };
    }
    if (route === '/api/agent/list-references') {
      const request = body as { compact?: boolean } | undefined;
      if (rejectCompact && request?.compact !== undefined) return new Response('{}', { status: 400 });
      const withCompact = request?.compact === true;
      return {
        apiVersion: 1, ok: true, pid: process.pid,
        local: [{ sessionId: localId, reference: localFull, ...(withCompact ? { compactReference: localCompact } : {}) }],
        remote: [{ machineId, sessionId: remoteId, reference: remoteFull, ...(withCompact ? { compactReference: remoteCompact } : {}) }],
      };
    }
    return new Response('{}', { status: 404 });
  });
  const saved = { XDG_RUNTIME_DIR: process.env.XDG_RUNTIME_DIR, XDG_STATE_HOME: process.env.XDG_STATE_HOME, HOME: process.env.HOME };
  process.env.XDG_RUNTIME_DIR = runtimeDir;
  process.env.XDG_STATE_HOME = join(root, 'state');
  process.env.HOME = root;
  try {
    const listed = await listSessions(caller, configDir);
    expect(listed).toEqual([
      { sessionId: localId, name: 'codex-local-aa', agent: 'codex', cwd: '/tmp', status: 'idle', reference: localCompact, fullReference: localFull },
      { sessionId: remoteId, name: 'beta-task', agent: 'codex', status: 'idle', remote: true, machine: 'beta', reference: remoteCompact, fullReference: remoteFull },
    ]);
    expect(engine.calls.filter(call => call.route === '/api/agent/list-references').map(call => call.body)).toEqual([
      { caller: { runtimeSessionId: caller, configDir: resolve(configDir) }, hostCheck: true, compact: true },
    ]);

    engine.calls.length = 0;
    rejectCompact = true;
    const fallback = await listSessions(caller, configDir);
    expect(fallback).toEqual([
      { sessionId: localId, name: 'codex-local-aa', agent: 'codex', cwd: '/tmp', status: 'idle', reference: localFull },
      { sessionId: remoteId, name: 'beta-task', agent: 'codex', status: 'idle', remote: true, machine: 'beta', reference: remoteFull },
    ]);
    expect(engine.calls.filter(call => call.route === '/api/agent/list-references').map(call => call.body)).toEqual([
      { caller: { runtimeSessionId: caller, configDir: resolve(configDir) }, hostCheck: true, compact: true },
      { caller: { runtimeSessionId: caller, configDir: resolve(configDir) }, hostCheck: true },
    ]);
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    engine.close();
    await box.close().catch(() => {});
    rmSync(root, { recursive: true, force: true });
  }
});

test('sendMessage accepts a compact reference and rejects a malformed reference', async () => {
  const sent: Array<{ reference: string; text: string | undefined; notifyWhenIdle: boolean }> = [];
  const reply = { messageId: '11111111-1111-4111-8111-111111111111', subscriptionId: null, status: 'socket-written' };
  const stub = {
    sendReference: async (reference: string, text?: string, notifyWhenIdle = false) => {
      sent.push({ reference, text, notifyWhenIdle });
      return reply;
    },
  } as unknown as Bridge;
  const compact = 'asb:0123/abcdefgh';
  await expect(sendMessage({ reference: compact, text: 'hello' }, () => stub)).resolves.toEqual(reply);
  expect(sent).toEqual([{ reference: compact, text: 'hello', notifyWhenIdle: false }]);
  let bound = false;
  for (const bad of ['not-a-ref', 'asb:0123/abcd ef', `asb:${'x'.repeat(381)}`]) {
    await expect(sendMessage({ reference: bad, text: 'hello' }, () => { bound = true; return stub; })).rejects.toThrow(
      'Input validation error: reference must be a session reference (asb:<m>/<h> or asb:1/...). Nothing sent.');
  }
  expect(bound).toBe(false);
});
