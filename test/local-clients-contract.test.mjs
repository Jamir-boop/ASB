import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { createAsbServer } from '../src/asb-server.mjs';
import { buildSwitchboardDashboard, createSwitchboardServer } from '../src/switchboard.mjs';

const ROW_FIELDS = [
  ['id', 'string'], ['title', 'string'], ['projectName', 'string'], ['machineName', 'string'],
  ['providerLabel', 'string'], ['provider', 'string'], ['surface', 'string'], ['state', 'string'],
  ['updatedAtMs', 'number'], ['workingSinceMs', 'number'], ['limitResetsAtMs', 'number'],
  ['pinned', 'boolean'], ['pinIndex', 'number'], ['muted', 'boolean'], ['mutedAtMs', 'number'],
  ['mutedUntilMs', 'number'], ['unread', 'boolean'], ['pending', 'boolean'], ['alert', 'boolean'],
  ['archived', 'boolean'], ['drawer', 'boolean'], ['drawerUntilMs', 'number'], ['remote', 'boolean'], ['canOpen', 'boolean'],
  ['canResume', 'boolean'], ['openChoice', 'boolean'], ['discardResult', 'boolean'], ['lastOutcome', 'string'],
  ['questionPending', 'boolean'], ['questionAttention', 'boolean'], ['actionRequired', 'boolean'], ['actionAttention', 'boolean'],
];

async function serve(t, create, options) {
  const server = create({ dashboardWatchPaths: [], ...options });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  return { server, base: `http://127.0.0.1:${server.address().port}` };
}

async function board(t) {
  const cwd = await mkdtemp(path.join(os.tmpdir(), 'asb-local-clients-'));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  const threads = [
    { id: 'ses_one', externalId: 'ses_one', provider: 'opencode', source: 'opencode-db', title: 'One', cwd, updatedAtMs: 100 },
    { id: 'two', externalId: 'two', provider: 'codex', source: 'cli', title: 'Two', cwd, updatedAtMs: 200 },
  ];
  const activity = { report: async (period) => ({ period }) };
  const { server, base } = await serve(t, createSwitchboardServer, {
    pendingStatePath: path.join(cwd, 'pending.json'), palettePath: path.join(cwd, 'palette.json'),
    machineIdentity: () => ({ machineId: 'local', machineName: 'Local' }),
    sessionResume: { platform: 'linux', findExecutable: (name) => path.join(cwd, name) },
    loadDashboard: async ({ machine, workingStarts, rowCache }) => buildSwitchboardDashboard(threads, [], Date.now(),
      machine, workingStarts, rowCache, { kitty: 'kitty', opencode: 'opencode' }, 'opencode'),
    activityUsage: activity, activityMessages: activity,
  });
  const get = async (route) => {
    const response = await fetch(base + route, { signal: AbortSignal.timeout(5000) });
    assert.equal(response.status, 200, route);
    return response;
  };
  const dashboard = await (await get('/api/dashboard')).json();
  return { dashboard, get, server };
}

test('local clients read the dashboard row fields, activity reports, inbox summary and panel without credentials', async (t) => {
  const { dashboard, get } = await board(t);
  for (const [field, type] of ROW_FIELDS) {
    const rows = dashboard.threads.filter((row) => Object.hasOwn(row, field));
    assert.ok(rows.length, `Missing dashboard field: ${field}`);
    for (const row of rows) assert.equal(typeof row[field], type, `${row.id}.${field}`);
  }
  assert.ok(Array.isArray((await (await get('/api/connector/inbox')).json()).accounts));
  for (const route of ['/api/activity/usage?period=91d', '/api/activity/messages?period=30d&text=0', '/api/panel']) {
    await (await get(route)).json();
  }
});

test('a plain local events listener gets a panel tag after a dashboard change', async (t) => {
  const { get, server } = await board(t);
  const response = await get('/api/events');
  assert.match(response.headers.get('content-type'), /^text\/event-stream\b/);
  let text = '';
  let connected = false;
  for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
    text += chunk;
    if (text.includes('\n\n') && !connected) {
      assert.match(text, /event: connected\ndata: .+\n\n/);
      text = '';
      connected = true;
      (await server.dashboardForRequest()).threads[0].title = 'Changed';
      server.invalidateDashboard('title', { hard: false, dirty: false });
      continue;
    }
    const event = text.match(/event: dashboard\ndata: (.+)\n\n/);
    if (event) {
      const { panel } = JSON.parse(event[1]);
      assert.equal(typeof panel, 'string');
      assert.ok(panel.length);
      return;
    }
  }
  assert.fail('The event stream closed before the dashboard event');
});

test('local clients can post session and engine actions but cannot open from another origin', async (t) => {
  const { dashboard } = await board(t);
  const sourceToken = 'made-up';
  const noop = async () => {};
  const { base } = await serve(t, createAsbServer, {
    sourceToken, loadDashboard: async () => dashboard, onStop: noop,
    openThread: async () => ({ opened: true, method: 'mock' }), markReadThread: noop, markUnreadThread: noop,
    pinThread: async () => [], muteThread: noop, drawerThread: noop, discardThread: noop,
    // No UI client is registered. The show-window handler reports shown: false.
  });
  const post = (route, body = {}, origin = base) => fetch(base + route, {
    method: 'POST', headers: { Origin: origin, 'X-ASB-Source-Token': sourceToken }, body: JSON.stringify(body),
  });
  const one = '/api/threads/ses_one/';
  const two = '/api/threads/two/';
  assert.equal((await post(one + 'open', {}, 'http://127.0.0.1:1')).ok, false);
  for (const [route, body] of [
    [one + 'open'], [two + 'open', { via: 'resume' }], [one + 'open', { via: 'cli' }],
    [one + 'mark-read'], [one + 'mark-unread'], [one + 'pin'], [two + 'pin'],
    [one + 'move-pin', { targetId: 'two', placement: 'before' }], [one + 'unpin'],
    [one + 'mute', { durationMs: 1_800_000 }], [one + 'unmute'], [one + 'drawer-in'], [one + 'drawer-in', { durationMs: 3_600_000 }], [one + 'drawer-out'],
    [one + 'discard-result'], [one + 'keep-result'], [one + 'discard-result', { next: true }],
    ['/api/engine/show-window', { window: 'board' }], ['/api/engine/show-window', { window: 'search' }], ['/api/engine/stop'],
  ]) {
    const response = await post(route, body);
    assert.ok(response.ok, `${route} ${JSON.stringify(body)}: ${response.status} ${await response.text()}`);
  }
});
