// Peer driver for the live 1.26.0 agy and mcode MCP stdio comparison oracle.
// Runs baseline-1.26's real bindAgy / bindMcode + McpServer over stdin/stdout with scripted hook records,
// so the Rust test can compare every single JSON-RPC line byte for byte.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const baseline = process.argv[2];
const provider = process.argv[3]; // 'agy' | 'mcode'
const home = process.argv[4];
const recordsFile = process.argv[5];
const convId = process.argv[6];

const nodeModules = join(baseline, 'bridge/node_modules');
const { McpServer } = await import(pathToFileURL(join(nodeModules, '@modelcontextprotocol/sdk/dist/esm/server/mcp.js')).href);
const { StdioServerTransport } = await import(pathToFileURL(join(nodeModules, '@modelcontextprotocol/sdk/dist/esm/server/stdio.js')).href);
const { z } = await import(pathToFileURL(join(nodeModules, 'zod/index.js')).href);

const bridgeMod = await import(pathToFileURL(join(baseline, 'bridge/src/bridge.ts')).href);
const toolsMod = await import(pathToFileURL(join(baseline, 'bridge/src/tools.ts')).href);
const versionMod = await import(pathToFileURL(join(baseline, 'bridge/src/version.ts')).href);
const agyMod = await import(pathToFileURL(join(baseline, 'bridge/src/agy.ts')).href);
const mcodeMod = await import(pathToFileURL(join(baseline, 'bridge/src/mcode.ts')).href);

const identity = { agyPid: process.pid, agyStartTicks: '777' };
const read = async () => {
  try {
    return JSON.parse(readFileSync(recordsFile, 'utf8'));
  } catch {
    return [];
  }
};

const env = process.env;
const binding = provider === 'agy'
  ? agyMod.bindAgy({
      identity,
      env,
      home,
      kittyDelivery: false,
      read,
      startOf: async () => '777',
    })
  : mcodeMod.bindMcode({
      identity,
      env,
      home,
      kittyDelivery: false,
      windows: false,
      recordsDir: join(home, 'records'),
      read,
      startOf: async () => '777',
    });

await binding.tick();

const server = new McpServer({ name: 'asb-bridge', version: versionMod.version }, { instructions: 'Message other agents.' });
const result = (value) => ({ content: [{ type: 'text', text: JSON.stringify(value) }] });
const changedNothing = provider === 'agy'
  ? 'The agy conversation changed. Nothing sent.'
  : 'The MiniMax Code session changed. Nothing sent.';
const noElicit = provider === 'agy'
  ? 'This agy client cannot show an ASB inbox policy dialog.'
  : 'This mcode client cannot show an ASB inbox policy dialog.';
const changedNoPolicy = provider === 'agy'
  ? 'The agy conversation changed. No policy changed.'
  : 'The MiniMax Code session changed. No policy changed.';

const current = async (meta) => {
  const initial = binding.current(meta);
  await binding.tick();
  const bridge = binding.current(meta);
  if (bridge !== initial) throw new Error(changedNothing);
  return bridge;
};

server.registerTool('list_sessions', {
  description: 'List ASB peers here and on other machines. Send by reference or by sessionId.',
  inputSchema: toolsMod.listSessionsInput,
  annotations: { readOnlyHint: true, openWorldHint: false },
}, async ({ nameContains }, extra) => {
  const bridge = await current(extra._meta);
  return result(await toolsMod.listSessions(bridge.threadId, bridge.configDir, nameContains));
});

server.registerTool('send_message', {
  description: 'Send plain text to one ASB peer by reference or sessionId. notify_when_idle alone asks for an idle notice.',
  inputSchema: toolsMod.sendMessageInput,
  annotations: { openWorldHint: true },
}, async (args, extra) => {
  const bridge = await current(extra._meta);
  return result(await toolsMod.sendMessage(args, () => bridge));
});

server.registerTool('status', {
  description: 'Show the ASB receiver and recent outcomes. Check unknown outcomes before resending.',
  inputSchema: {},
  annotations: { readOnlyHint: true, openWorldHint: false },
}, async (_args, extra) => result(toolsMod.statusBrief(await current(extra._meta))));

server.registerTool('inbox', {
  description: 'Check the held count or ask the user to change the inbox policy. Held text stays out of context.',
  inputSchema: { view: z.enum(['policy', 'held']) },
  annotations: { openWorldHint: false },
}, async ({ view }, extra) => {
  const bridge = await current(extra._meta);
  if (view === 'held') return result({ heldCount: bridge.held().length });
  if (!server.server.getClientCapabilities()?.elicitation) throw new Error(noElicit);
  const answer = await server.server.elicitInput({
    mode: 'form',
    message: `ASB Bridge inbox policy. Currently: ${bridge.policy()}.`,
    requestedSchema: {
      type: 'object',
      properties: { policy: { type: 'string', title: 'Inbox', enum: ['default', 'accept', 'hold', 'refuse'] } },
      required: ['policy'],
    },
  });
  const active = binding.current(extra._meta);
  if (active !== bridge) throw new Error(changedNoPolicy);
  if (answer.action === 'accept') await active.setPolicy(bridgeMod.policySchema.parse(answer.content?.policy));
  return result({ action: answer.action, ...toolsMod.brief(active.status()) });
});

let closing = false;
const shutdown = () => {
  if (closing) return;
  closing = true;
  void binding.close().finally(() => server.close());
};
server.server.onclose = shutdown;
process.stdin.once('end', shutdown);
await server.connect(new StdioServerTransport());
void convId;
