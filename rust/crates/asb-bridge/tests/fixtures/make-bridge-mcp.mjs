// Records exact byte-for-byte stdio MCP exchanges from baseline 1.26.0 `bridge/src/server.ts`
// into `tests/fixtures/bridge-mcp.json`.
// Usage: ASB_BASELINE=/path/to/baseline-1.26 bun tests/fixtures/make-bridge-mcp.mjs

import { Database } from 'bun:sqlite';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const baseline = process.env.ASB_BASELINE;
if (!baseline) {
  console.error('Set ASB_BASELINE');
  process.exit(1);
}

const serverEntry = path.resolve(baseline, 'bridge/src/server.ts');
const { Bridge } = await import(path.resolve(baseline, 'bridge/src/bridge.ts'));

const THREAD_A = '11111111-2222-4333-8444-555555555555';
const THREAD_B = '22222222-3333-4444-8555-666666666666';
const PEER_A = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const VALID_REF = `asb:1/${'a'.repeat(16)}/codex/${'ab'.repeat(16)}/codex:${PEER_A}`;

async function runSession(name, setupFn, steps) {
  const root = mkdtempSync(path.join(tmpdir(), `asb-mcp-rec-${name}-`));
  const codexHome = path.join(root, '.codex');
  const claudeDir = path.join(root, '.claude');
  const stateDir = path.join(codexHome, 'plugin-state', 'asb-bridge');
  mkdirSync(path.join(claudeDir, 'sessions'), { recursive: true, mode: 0o700 });
  mkdirSync(stateDir, { recursive: true, mode: 0o700 });

  if (setupFn) await setupFn({ root, codexHome, claudeDir, stateDir });

  const child = Bun.spawn([process.execPath, serverEntry], {
    stdin: 'pipe',
    stdout: 'pipe',
    stderr: 'pipe',
    env: {
      PATH: process.env.PATH ?? '',
      HOME: root,
      CODEX_HOME: codexHome,
      CLAUDE_CONFIG_DIR: claudeDir,
      XDG_STATE_HOME: path.join(root, 'xdg-state'),
      XDG_RUNTIME_DIR: path.join(root, 'xdg-run'),
    },
  });

  const reader = child.stdout.getReader();
  const decoder = new TextDecoder();
  let buf = '';
  const lineQueue = [];
  let lineWaiter = null;

  const pump = (async () => {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      let idx;
      while ((idx = buf.indexOf('\n')) !== -1) {
        const line = buf.slice(0, idx);
        buf = buf.slice(idx + 1);
        if (lineWaiter) {
          const resolve = lineWaiter;
          lineWaiter = null;
          resolve(line);
        } else {
          lineQueue.push(line);
        }
      }
    }
    if (lineWaiter) {
      const resolve = lineWaiter;
      lineWaiter = null;
      resolve(null);
    }
  })();

  const nextLine = (timeoutMs = 3000) => {
    if (lineQueue.length > 0) return Promise.resolve(lineQueue.shift());
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (lineWaiter === resolve) lineWaiter = null;
        resolve(null);
      }, timeoutMs);
      lineWaiter = (line) => {
        clearTimeout(timer);
        resolve(line);
      };
    });
  };

  const recorded = [];
  try {
    for (const step of steps) {
      if (step.writes) {
        for (const chunk of step.writes) {
          child.stdin.write(chunk);
          if (step.delayBetweenWritesMs) await Bun.sleep(step.delayBetweenWritesMs);
        }
      } else if (step.sendBytes) {
        child.stdin.write(step.sendBytes);
      } else if (step.sendRepeat) {
        const { prefix, fill, count, suffix } = step.sendRepeat;
        child.stdin.write(`${prefix}${fill.repeat(count)}${suffix}`);
      } else {
        child.stdin.write(step.send);
      }
      await child.stdin.flush();

      const expectCount = step.expectLines ?? 1;
      const lines = [];
      for (let i = 0; i < expectCount; i++) {
        const line = await nextLine(step.timeoutMs ?? 2000);
        if (line !== null) lines.push(line);
      }
      if (expectCount === 0) {
        // Brief pause to confirm no stray stdout line is emitted.
        const stray = await nextLine(step.quietMs ?? 80);
        if (stray !== null) lines.push(stray);
      }
      const entry = { label: step.label, expectLines: lines };
      if (step.writes) entry.writes = step.writes;
      else if (step.sendBytes) entry.sendBase64 = Buffer.from(step.sendBytes).toString('base64');
      else if (step.sendRepeat) entry.sendRepeat = step.sendRepeat;
      else entry.send = step.send;
      recorded.push(entry);
    }
  } finally {
    child.stdin.end();
    const killTimer = setTimeout(() => child.kill(), 300);
    await child.exited;
    clearTimeout(killTimer);
    await pump;
    rmSync(root, { recursive: true, force: true });
  }

  return { name, steps: recorded };
}

const msg = (obj) => `${JSON.stringify(obj)}\n`;
const rpc = (o) => `${JSON.stringify({ jsonrpc: '2.0', ...o })}\n`;
const init = (capabilities = {}, more = {}) =>
  rpc({
    id: 1,
    method: 'initialize',
    params: { protocolVersion: '2025-06-18', capabilities, clientInfo: { name: 't', version: '1' }, ...more },
  });
const call = (id, params) => rpc({ id, method: 'tools/call', params });
const statusCall = (id, more = {}) => call(id, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A }, ...more });
const policyCall = (id) => call(id, { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } });
const rawBytes = (...parts) => Buffer.concat(parts.map((p) => (typeof p === 'string' ? Buffer.from(p) : Buffer.from(p))));

const sessions = [];

// Session 1: Unknown protocolVersion, empty capabilities, tools/list, ping, unknown method,
// missing arguments, bad arguments, caller metadata, list_sessions across two threads, no elicitation.
sessions.push(
  await runSession('basic_and_validation', null, [
    {
      label: 'initialize_unknown_version',
      send: msg({
        jsonrpc: '2.0', id: 1, method: 'initialize',
        params: { protocolVersion: '1999-01-01', capabilities: {}, clientInfo: { name: 'test', version: '1.0' } },
      }),
    },
    {
      label: 'notifications_initialized',
      send: msg({ jsonrpc: '2.0', method: 'notifications/initialized' }),
      expectLines: 0,
    },
    {
      label: 'ping',
      send: msg({ jsonrpc: '2.0', id: 2, method: 'ping' }),
    },
    {
      label: 'unknown_method',
      send: msg({ jsonrpc: '2.0', id: 3, method: 'resources/list', params: {} }),
    },
    {
      label: 'tools_list',
      send: msg({ jsonrpc: '2.0', id: 4, method: 'tools/list', params: {} }),
    },
    {
      label: 'unknown_tool',
      send: msg({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'nope', arguments: {} } }),
    },
    {
      label: 'missing_arguments_status',
      send: msg({ jsonrpc: '2.0', id: 6, method: 'tools/call', params: { name: 'status', _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'missing_arguments_list_sessions',
      send: msg({ jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'list_sessions', _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_list_sessions_empty',
      send: msg({ jsonrpc: '2.0', id: 8, method: 'tools/call', params: { name: 'list_sessions', arguments: { nameContains: '' }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_list_sessions_too_long',
      send: msg({ jsonrpc: '2.0', id: 9, method: 'tools/call', params: { name: 'list_sessions', arguments: { nameContains: 'x'.repeat(129) }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_list_sessions_type',
      send: msg({ jsonrpc: '2.0', id: 10, method: 'tools/call', params: { name: 'list_sessions', arguments: { nameContains: 5 }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'list_sessions_extra_key_ignored_thread_a',
      send: msg({ jsonrpc: '2.0', id: 11, method: 'tools/call', params: { name: 'list_sessions', arguments: { extra: 1 }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'list_sessions_thread_b_does_not_bind',
      send: msg({ jsonrpc: '2.0', id: 12, method: 'tools/call', params: { name: 'list_sessions', arguments: {}, _meta: { threadId: THREAD_B } } }),
    },
    {
      label: 'bad_arg_session_start_relative_cwd',
      send: msg({ jsonrpc: '2.0', id: 13, method: 'tools/call', params: { name: 'session_start', arguments: { cwd: 'rel' }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_session_start_missing_cwd',
      send: msg({ jsonrpc: '2.0', id: 14, method: 'tools/call', params: { name: 'session_start', arguments: {}, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_inbox_enum',
      send: msg({ jsonrpc: '2.0', id: 15, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'other' }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_send_message_empty_text',
      send: msg({ jsonrpc: '2.0', id: 16, method: 'tools/call', params: { name: 'send_message', arguments: { sessionId: PEER_A, text: '' }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'bad_arg_send_message_no_target',
      send: msg({ jsonrpc: '2.0', id: 17, method: 'tools/call', params: { name: 'send_message', arguments: { text: 'hello' } } }),
    },
    {
      label: 'bad_arg_send_message_both_targets',
      send: msg({ jsonrpc: '2.0', id: 18, method: 'tools/call', params: { name: 'send_message', arguments: { sessionId: PEER_A, reference: VALID_REF, text: 'hello' } } }),
    },
    {
      label: 'bad_arg_send_message_bad_session_id',
      send: msg({ jsonrpc: '2.0', id: 19, method: 'tools/call', params: { name: 'send_message', arguments: { sessionId: 'not-a-uuid', text: 'hello' } } }),
    },
    {
      label: 'bad_arg_send_message_bad_reference',
      send: msg({ jsonrpc: '2.0', id: 20, method: 'tools/call', params: { name: 'send_message', arguments: { reference: 'asb:1/ x', text: 'hello' } } }),
    },
    {
      label: 'caller_missing_meta',
      send: msg({ jsonrpc: '2.0', id: 21, method: 'tools/call', params: { name: 'status', arguments: {} } }),
    },
    {
      label: 'caller_bad_uuid',
      send: msg({ jsonrpc: '2.0', id: 22, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { threadId: 'zz' } } }),
    },
    {
      label: 'caller_bad_threadId_no_fallback_to_thread_id',
      send: msg({ jsonrpc: '2.0', id: 23, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { threadId: 'zz', thread_id: THREAD_A } } }),
    },
    {
      label: 'caller_rejected_alias',
      send: msg({ jsonrpc: '2.0', id: 24, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { 'openai/threadId': THREAD_A } } }),
    },
    {
      label: 'caller_null_threadId_falls_back_to_thread_id',
      send: msg({ jsonrpc: '2.0', id: 25, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { threadId: null, thread_id: THREAD_A } } }),
    },
    {
      label: 'caller_turn_metadata_string',
      send: msg({ jsonrpc: '2.0', id: 26, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { 'x-codex-turn-metadata': JSON.stringify({ thread_id: THREAD_A }) } } }),
    },
    {
      label: 'caller_turn_metadata_object',
      send: msg({ jsonrpc: '2.0', id: 27, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { 'x-codex-turn-metadata': { thread_id: THREAD_A } } } }),
    },
    {
      label: 'caller_foreign_thread_rejected',
      send: msg({ jsonrpc: '2.0', id: 28, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { threadId: THREAD_B } } }),
    },
    {
      label: 'inbox_held_zero',
      send: msg({ jsonrpc: '2.0', id: 29, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'held' }, _meta: { threadId: THREAD_A } } }),
    },
    {
      label: 'inbox_policy_without_elicitation_capability',
      send: msg({ jsonrpc: '2.0', id: 30, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } } }),
    },
  ]),
);

// Session 2: Known protocolVersion, form elicitation capability, seeded status rows + 1 held row,
// elicitation decline / cancel / invalid enum / missing content, split writes, invalid JSON, cancelled.
sessions.push(
  await runSession(
    'elicitation_and_framing',
    async ({ root, claudeDir, stateDir }) => {
      const bridge = new Bridge(THREAD_A, claudeDir, stateDir, path.join(root, 'unavailable.sock'));
      await bridge.close();
      const db = new Database(path.join(stateDir, `${THREAD_A}.sqlite`));
      for (let i = 0; i < 6; i++) {
        db.run(
          "INSERT INTO messages (id,peer_id,direction,text,status,created_at) VALUES (?,?,'out','t','unknown',?)",
          [`m-${i}`, PEER_A, i],
        );
      }
      db.run(
        "INSERT INTO messages (id,peer_id,direction,text,status,created_at) VALUES ('h-1',?,'in','secret','held',100)",
        [PEER_A],
      );
      db.close();
    },
    [
      {
        label: 'initialize_known_version_with_elicitation',
        send: msg({
          jsonrpc: '2.0', id: 1, method: 'initialize',
          params: {
            protocolVersion: '2025-06-18',
            capabilities: { elicitation: { form: {} } },
            clientInfo: { name: 'test', version: '1.0' },
          },
        }),
      },
      {
        label: 'status_five_latest_no_nulls',
        send: msg({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'status', arguments: {}, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_held_nonzero',
        send: msg({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'held' }, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_policy_request_decline',
        send: msg({ jsonrpc: '2.0', id: 4, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_policy_reply_decline',
        send: msg({ jsonrpc: '2.0', id: 0, result: { action: 'decline' } }),
      },
      {
        label: 'inbox_policy_request_cancel',
        send: msg({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_policy_reply_cancel',
        send: msg({ jsonrpc: '2.0', id: 1, result: { action: 'cancel' } }),
      },
      {
        label: 'inbox_policy_request_bad_enum',
        send: msg({ jsonrpc: '2.0', id: 6, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_policy_reply_bad_enum',
        send: msg({ jsonrpc: '2.0', id: 2, result: { action: 'accept', content: { policy: 'zz' } } }),
      },
      {
        label: 'inbox_policy_request_missing_content',
        send: msg({ jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'inbox', arguments: { view: 'policy' }, _meta: { threadId: THREAD_A } } }),
      },
      {
        label: 'inbox_policy_reply_missing_content',
        send: msg({ jsonrpc: '2.0', id: 3, result: { action: 'accept' } }),
      },
      {
        label: 'cut_partial_line_ping',
        writes: ['{"jsonrpc":"2.0","id":8,"me', 'thod":"ping"}\n'],
        delayBetweenWritesMs: 15,
      },
      {
        label: 'invalid_json_line_ignored_then_ping',
        send: `not json at all\n${msg({ jsonrpc: '2.0', id: 9, method: 'ping' })}`,
      },
      {
        label: 'string_id_ping',
        send: msg({ jsonrpc: '2.0', id: 'req-str', method: 'ping' }),
      },
      {
        label: 'notifications_cancelled_ignored',
        send: msg({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: 999, reason: 'client cancelled' } }),
        expectLines: 0,
      },
    ],
  ),
);

// Session 3: Strict JSONRPCMessageSchema forms, whitespace, UTF-8 lossy, tools/list cursor.
sessions.push(
  await runSession('forms', null, [
    { label: 'init', send: init({}) },
    { label: 'batch', send: `${JSON.stringify([{ jsonrpc: '2.0', id: 2, method: 'ping' }, { jsonrpc: '2.0', id: 3, method: 'ping' }])}\n`, expectLines: 0 },
    { label: 'no jsonrpc', send: '{"id":4,"method":"ping"}\n', expectLines: 0 },
    { label: 'jsonrpc 1.0', send: '{"jsonrpc":"1.0","id":4,"method":"ping"}\n', expectLines: 0 },
    { label: 'id null', send: '{"jsonrpc":"2.0","id":null,"method":"ping"}\n', expectLines: 0 },
    { label: 'id 1.5', send: '{"jsonrpc":"2.0","id":1.5,"method":"ping"}\n', expectLines: 0 },
    { label: 'id true', send: '{"jsonrpc":"2.0","id":true,"method":"ping"}\n', expectLines: 0 },
    { label: 'id 1e3', send: '{"jsonrpc":"2.0","id":1e3,"method":"ping"}\n' },
    { label: 'id big', send: '{"jsonrpc":"2.0","id":9007199254740993,"method":"ping"}\n', expectLines: 0 },
    { label: 'id empty text', send: '{"jsonrpc":"2.0","id":"","method":"ping"}\n' },
    { label: 'id half emoji', send: '{"jsonrpc":"2.0","id":"\\ud83d","method":"ping"}\n' },
    { label: 'extra key', send: '{"jsonrpc":"2.0","id":5,"method":"ping","extra":1}\n', expectLines: 0 },
    { label: 'params null', send: '{"jsonrpc":"2.0","id":5,"method":"ping","params":null}\n', expectLines: 0 },
    { label: 'params list', send: '{"jsonrpc":"2.0","id":5,"method":"ping","params":[]}\n', expectLines: 0 },
    { label: 'params meta number', send: '{"jsonrpc":"2.0","id":5,"method":"ping","params":{"_meta":1}}\n', expectLines: 0 },
    { label: 'method number', send: '{"jsonrpc":"2.0","id":5,"method":5}\n', expectLines: 0 },
    { label: 'method missing', send: '{"jsonrpc":"2.0","id":5}\n', expectLines: 0 },
    { label: 'crlf', send: '{"jsonrpc":"2.0","id":6,"method":"ping"}\r\n' },
    { label: 'cr cr lf', send: '{"jsonrpc":"2.0","id":6,"method":"ping"}\r\r\n' },
    { label: 'spaces', send: ' \t{"jsonrpc":"2.0","id":6,"method":"ping"} \n' },
    { label: 'nbsp', send: '\u00a0{"jsonrpc":"2.0","id":6,"method":"ping"}\n', expectLines: 0 },
    { label: 'bom', send: '\ufeff{"jsonrpc":"2.0","id":6,"method":"ping"}\n', expectLines: 0 },
    { label: 'empty lines', send: '\n\r\n \n', expectLines: 0 },
    { label: 'bad utf-8 id', sendBytes: rawBytes('{"jsonrpc":"2.0","id":"a', [0xff, 0xe2, 0x82], '","method":"ping"}\n') },
    { label: 'unknown notification', send: rpc({ method: 'notifications/other' }), expectLines: 0 },
    { label: 'request form of initialized', send: rpc({ id: 9, method: 'notifications/initialized' }) },
    { label: 'tools/list cursor', send: rpc({ id: 10, method: 'tools/list', params: { cursor: 5 } }) },
    { label: 'tools/list no params', send: rpc({ id: 10, method: 'tools/list' }) },
    { label: 'ping no-object', send: '5\n"x"\nnull\n', expectLines: 0 },
    { label: 'response unknown id', send: rpc({ id: 77, result: {} }), expectLines: 0 },
  ]),
);

// Session 4: tools/call parameter validation, task errors, meta edge cases, multi-error formatting.
sessions.push(
  await runSession('calls', null, [
    { label: 'init', send: init({}) },
    { label: 'no params', send: rpc({ id: 2, method: 'tools/call' }) },
    { label: 'no name', send: call(3, { arguments: {} }) },
    { label: 'name number', send: call(3, { name: 5, arguments: {} }) },
    { label: 'name null', send: call(3, { name: null }) },
    { label: 'arguments null', send: call(4, { name: 'status', arguments: null, _meta: { threadId: THREAD_A } }) },
    { label: 'arguments list', send: call(4, { name: 'status', arguments: [], _meta: { threadId: THREAD_A } }) },
    { label: 'arguments text', send: call(4, { name: 'status', arguments: '{}', _meta: { threadId: THREAD_A } }) },
    { label: 'arguments number', send: call(4, { name: 'status', arguments: 1, _meta: { threadId: THREAD_A } }) },
    { label: 'meta null', send: call(5, { name: 'status', arguments: {}, _meta: null }), expectLines: 0 },
    { label: 'meta text', send: call(5, { name: 'status', arguments: {}, _meta: 'x' }), expectLines: 0 },
    { label: 'progress token', send: call(5, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A, progressToken: 1 } }) },
    { label: 'progress token bad', send: call(5, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A, progressToken: {} } }), expectLines: 0 },
    { label: 'extra param', send: call(6, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A }, other: 1 }) },
    { label: 'name and arguments bad', send: call(6, { name: 5, arguments: 5 }) },
    { label: 'task', send: call(6, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A }, task: { ttl: 5 } }) },
    { label: 'task bad', send: call(6, { name: 'status', arguments: {}, _meta: { threadId: THREAD_A }, task: 5 }) },
    { label: 'tool empty', send: call(7, { name: '', arguments: {} }) },
    {
      label: 'proto arguments',
      send: `{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_sessions","arguments":{"__proto__":{"nameContains":5}},"_meta":{"threadId":"${THREAD_A}"}}}\n`,
    },
    { label: 'meta turn text not json', send: call(9, { name: 'status', arguments: {}, _meta: { 'x-codex-turn-metadata': '{', threadId: THREAD_A } }) },
    { label: 'meta turn wins', send: call(9, { name: 'status', arguments: {}, _meta: { 'x-codex-turn-metadata': { thread_id: THREAD_A }, threadId: 'zz' } }) },
    { label: 'meta threadId number', send: call(9, { name: 'status', arguments: {}, _meta: { threadId: 5 } }) },
    { label: 'meta empty threadId', send: call(9, { name: 'status', arguments: {}, _meta: { threadId: '', thread_id: THREAD_A } }) },
    {
      label: 'sent text half emoji',
      send: `{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"list_sessions","arguments":{"nameContains":"\\ud83d"},"_meta":{"threadId":"${THREAD_A}"}}}\n`,
    },
    { label: 'view missing', send: call(11, { name: 'inbox', arguments: {}, _meta: { threadId: THREAD_A } }) },
    { label: 'notify text', send: call(11, { name: 'send_message', arguments: { notify_when_idle: 'x' }, _meta: { threadId: THREAD_A } }) },
    { label: 'three wrong', send: call(11, { name: 'send_message', arguments: { sessionId: 1, reference: 2, text: 3, notify_when_idle: 4 }, _meta: { threadId: THREAD_A } }) },
  ]),
);

// Session 5: initialize validation, calls before initialize, capabilities preserved on error.
sessions.push(
  await runSession('initialize', null, [
    { label: 'no params', send: rpc({ id: 1, method: 'initialize' }) },
    { label: 'no version', send: rpc({ id: 1, method: 'initialize', params: { capabilities: {}, clientInfo: { name: 't', version: '1' } } }) },
    { label: 'no capabilities', send: rpc({ id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', clientInfo: { name: 't', version: '1' } } }) },
    { label: 'no client', send: rpc({ id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {} } }) },
    { label: 'before initialize', send: statusCall(2) },
    { label: 'policy before initialize', send: policyCall(2) },
    { label: 'elicitation null', send: init({ elicitation: null }) },
    { label: 'elicitation true', send: init({ elicitation: true }) },
    { label: 'elicitation list', send: init({ elicitation: [] }) },
    { label: '2024-10-07', send: init({}, { protocolVersion: '2024-10-07' }) },
  ]),
);

// Sessions 6..13: elicitation capability matrix.
for (const [label, elicitation] of [
  ['empty', {}],
  ['url', { url: {} }],
  ['form', { form: {} }],
  ['defaults', { form: { applyDefaults: true } }],
  ['other', { other: 1 }],
  ['both', { form: {}, url: {} }],
  ['form null', { form: null }],
  ['form list', { form: [] }],
]) {
  sessions.push(
    await runSession(`capability_${label.replace(/\s+/g, '_')}`, null, [
      { label: 'init', send: init({ elicitation }) },
      { label: 'policy', send: policyCall(2) },
    ]),
  );
}

// Session 14: elicitation answer validation, Ajv allErrors, string/spaced response IDs, bad frames.
sessions.push(
  await runSession('answers', null, [
    { label: 'init', send: init({ elicitation: {} }) },
    ...[
      { action: 'accept', content: { policy: 5 } },
      { action: 'accept', content: { policy: null } },
      { action: 'accept', content: {} },
      { action: 'accept', content: null },
      { action: 'accept', content: [] },
      { action: 'accept', content: 'x' },
      { action: 'accept', content: { policy: ['a'] } },
      { action: 'accept', content: { policy: ['a', 5] } },
      { action: 'accept', content: { policy: { a: 1 } } },
      { action: 'accept', content: { policy: 'zz', other: 'x' } },
      { action: 'maybe' },
      { action: 5 },
      {},
      { action: 'decline', content: { policy: 5 } },
      { action: 'cancel', content: null },
      { action: 'accept', content: { policy: 'hold', other: 5 }, more: 1 },
      { action: 'accept', content: { policy: 'default' } },
    ].flatMap((result, index) => [
      { label: `ask ${index}`, send: policyCall(100 + index) },
      { label: `answer ${JSON.stringify(result)}`, send: rpc({ id: index, result }) },
    ]),
    { label: 'ask error', send: policyCall(200) },
    { label: 'error', send: rpc({ id: 17, error: { code: -32000, message: 'no dialog' } }) },
    { label: 'ask error bad', send: policyCall(202) },
    { label: 'error without message', send: rpc({ id: 18, error: { code: 1 } }), expectLines: 0 },
    { label: 'error text id', send: rpc({ id: '18', error: { code: 1, message: 'text id' } }) },
    { label: 'ask result list', send: policyCall(203) },
    { label: 'result list', send: rpc({ id: 19, result: [] }), expectLines: 0 },
    { label: 'both', send: rpc({ id: 19, result: { action: 'decline' }, error: { code: 1, message: 'x' } }), expectLines: 0 },
    { label: 'result text id', send: rpc({ id: ' 19 ', result: { action: 'decline' } }) },
  ]),
);

// Session 15: notifications/cancelled rules (drop reply, string vs number, 0 ignored, duplicate IDs).
sessions.push(
  await runSession('cancel', null, [
    { label: 'init', send: init({ elicitation: {} }) },
    { label: 'ask', send: policyCall(2) },
    { label: 'cancel it', send: rpc({ method: 'notifications/cancelled', params: { requestId: 2, reason: 'user' } }), expectLines: 0 },
    { label: 'answer after cancel', send: rpc({ id: 0, result: { action: 'decline' } }), expectLines: 0 },
    { label: 'ask text id', send: policyCall('q') },
    { label: 'cancel other form', send: rpc({ method: 'notifications/cancelled', params: { requestId: 3 } }), expectLines: 0 },
    { label: 'cancel no id', send: rpc({ method: 'notifications/cancelled', params: {} }), expectLines: 0 },
    { label: 'answer', send: rpc({ id: 1, result: { action: 'decline' } }) },
    { label: 'ask zero', send: policyCall(0) },
    { label: 'cancel zero', send: rpc({ method: 'notifications/cancelled', params: { requestId: 0 } }), expectLines: 0 },
    { label: 'answer zero', send: rpc({ id: 2, result: { action: 'decline' } }) },
    { label: 'ask same id twice', send: policyCall(5) + policyCall(5), expectLines: 2 },
    { label: 'cancel both', send: rpc({ method: 'notifications/cancelled', params: { requestId: 5 } }), expectLines: 0 },
    { label: 'answer first', send: rpc({ id: 3, result: { action: 'decline' } }) },
    { label: 'answer second', send: rpc({ id: 4, result: { action: 'decline' } }), expectLines: 0 },
    { label: 'ask timeout form', send: policyCall(6) },
    { label: 'cancel then ask', send: rpc({ method: 'notifications/cancelled', params: { requestId: '6' } }), expectLines: 0 },
    { label: 'answer six', send: rpc({ id: 5, result: { action: 'decline' } }) },
  ]),
);

// Session 16: limit prefix (init + ask; overflow steps are in their own Rust unit test).
sessions.push(
  await runSession('limit', null, [
    { label: 'init', send: init({ elicitation: {} }) },
    { label: 'ask', send: policyCall(2) },
  ]),
);

// Session 17: 9 MiB single line (compact repeat descriptor keeps fixture small).
sessions.push(
  await runSession('long_line', null, [
    { label: 'init', send: init({}) },
    {
      label: '9 MiB line',
      sendRepeat: { prefix: '{"jsonrpc":"2.0","id":2,"method":"ping","params":{"x":"', fill: 'x', count: 9 * 1024 * 1024, suffix: '"}}\n' },
      timeoutMs: 5000,
    },
    { label: 'ping after', send: rpc({ id: 3, method: 'ping' }) },
  ]),
);

// Session 18: `_meta` of params and results, the fields of `task`, and the `reason` of a cancel.
const RELATED_TASK = 'io.modelcontextprotocol/related-task';
sessions.push(
  await runSession('odd_meta', null, [
    { label: 'init', send: init({ elicitation: {} }) },
    { label: 'related task number', send: statusCall(3, { _meta: { threadId: THREAD_A, [RELATED_TASK]: 5 } }), expectLines: 0 },
    { label: 'related task without id', send: statusCall(3, { _meta: { threadId: THREAD_A, [RELATED_TASK]: {} } }), expectLines: 0 },
    { label: 'related task', send: statusCall(3, { _meta: { threadId: THREAD_A, [RELATED_TASK]: { taskId: 'x' } } }) },
    { label: 'task ttl text', send: statusCall(4, { task: { ttl: 'x' } }) },
    { label: 'task ttl null, name and arguments', send: call(4, { name: 5, arguments: 5, task: { ttl: null } }) },
    { label: 'ask', send: policyCall(5) },
    { label: 'answer with a meta number', send: rpc({ id: 0, result: { action: 'decline', _meta: 5 } }), expectLines: 0 },
    { label: 'answer with a bad token', send: rpc({ id: 0, result: { action: 'decline', _meta: { progressToken: {} } } }), expectLines: 0 },
    { label: 'answer with a meta', send: rpc({ id: 0, result: { action: 'decline', _meta: { x: 1 } } }) },
    { label: 'ask again', send: policyCall(6) },
    { label: 'cancel with a number as reason', send: rpc({ method: 'notifications/cancelled', params: { requestId: 6, reason: 5 } }), expectLines: 0 },
    { label: 'answer again', send: rpc({ id: 1, result: { action: 'decline' } }) },
  ]),
);

// Session 19: all `initialize` field validations (the 18 cases of init.mjs plus combinations, nulls, arrays, and list items).
const baseInfo = { name: 'c', version: '1' };
const initReq = (id, change) =>
  rpc({ id, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: baseInfo, ...change } });
sessions.push(
  await runSession('init_fields', null, [
    { label: 'good', send: initReq(1, {}) },
    { label: 'titleNull', send: initReq(2, { clientInfo: { ...baseInfo, title: null } }) },
    { label: 'titleText', send: initReq(3, { clientInfo: { ...baseInfo, title: 'T', extra: null } }) },
    { label: 'icons bad src', send: initReq(4, { clientInfo: { ...baseInfo, icons: [{ src: 5 }] } }) },
    { label: 'website null', send: initReq(5, { clientInfo: { ...baseInfo, websiteUrl: null } }) },
    { label: 'description num', send: initReq(6, { clientInfo: { ...baseInfo, description: 7 } }) },
    { label: 'samplingNull', send: initReq(7, { capabilities: { sampling: null } }) },
    { label: 'samplingTrue', send: initReq(8, { capabilities: { sampling: true } }) },
    { label: 'rootsTrue', send: initReq(9, { capabilities: { roots: true } }) },
    { label: 'rootsText', send: initReq(10, { capabilities: { roots: { listChanged: 'yes' } } }) },
    { label: 'tasks true', send: initReq(11, { capabilities: { tasks: true } }) },
    { label: 'experimental bad val', send: initReq(12, { capabilities: { experimental: { a: 1 } } }) },
    { label: 'experimentalTrue', send: initReq(13, { capabilities: { experimental: true } }) },
    { label: 'unknown cap', send: initReq(14, { capabilities: { other: 5 } }) },
    { label: 'meta num', send: initReq(15, { _meta: 5 }), expectLines: 0 },
    { label: 'progress obj', send: initReq(16, { _meta: { progressToken: {} } }), expectLines: 0 },
    { label: 'elicitation true', send: initReq(17, { capabilities: { elicitation: true } }) },
    { label: 'extensions bad val', send: initReq(18, { capabilities: { extensions: { a: 1 } } }) },
    { label: 'valid full init', send: initReq(19, {
      capabilities: {
        experimental: { a: {}, b: [] },
        sampling: { context: {}, tools: [] },
        elicitation: { form: { applyDefaults: true }, url: {} },
        roots: { listChanged: false },
        tasks: { list: {}, cancel: [], requests: { sampling: { createMessage: {} }, elicitation: { create: [] } } },
        extensions: { 'x/y': {} },
      },
      clientInfo: {
        ...baseInfo,
        title: 'Client',
        icons: [{ src: 'https://example/icon.png', mimeType: 'image/png', sizes: ['48x48', 'any'], theme: 'dark' }],
        websiteUrl: 'https://example',
        description: 'Desc',
      },
    }) },
    { label: 'all optional fields null', send: initReq(20, {
      capabilities: {
        experimental: null,
        sampling: null,
        elicitation: null,
        roots: null,
        tasks: null,
        extensions: null,
      },
      clientInfo: {
        ...baseInfo,
        title: null,
        icons: null,
        websiteUrl: null,
        description: null,
      },
    }) },
    { label: 'arrays in place of objects and records', send: initReq(21, {
      capabilities: {
        experimental: [],
        sampling: [],
        elicitation: [],
        roots: [],
        tasks: [],
        extensions: [],
      },
      clientInfo: [],
    }) },
    { label: 'nested bad fields and icon list issues', send: initReq(22, {
      capabilities: {
        experimental: { ok: [], bad1: null, bad2: 'x' },
        sampling: { context: false, tools: 42 },
        elicitation: { form: { applyDefaults: 'yes' }, url: null },
        roots: { listChanged: null },
        tasks: {
          list: 'no',
          cancel: 0,
          requests: {
            sampling: { createMessage: null },
            elicitation: { create: false },
          },
        },
        extensions: { k1: 1, k2: {}, k3: true },
      },
      clientInfo: {
        name: 1,
        title: false,
        icons: [
          5,
          { src: 1, mimeType: null, sizes: ['ok', 3, null], theme: 'blue' },
          { src: 's', sizes: 'not-array', theme: null },
        ],
        version: null,
        websiteUrl: {},
        description: [],
      },
    }) },
    { label: 'tasks nested non-object requests and elicitation form array', send: initReq(23, {
      capabilities: {
        elicitation: { form: [], url: [] },
        tasks: { requests: { sampling: [], elicitation: 5 } },
      },
    }) },
    { label: 'tasks requests itself null and capabilities array', send: initReq(24, {
      protocolVersion: 123,
      capabilities: [],
      clientInfo: { name: 'c', version: '1', icons: [{ src: 'a', theme: 'light' }, {}] },
    }) },
  ]),
);

const outPath = path.resolve(import.meta.dir, 'bridge-mcp.json');
writeFileSync(
  outPath,
  `${JSON.stringify({ threadA: THREAD_A, threadB: THREAD_B, peerA: PEER_A, validRef: VALID_REF, sessions }, null, 2)}\n`,
);
console.error(`Wrote ${sessions.length} MCP sessions to ${outPath}`);
