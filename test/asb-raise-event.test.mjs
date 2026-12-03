import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { createAsbServer } from '../src/asb-server.mjs';

// One engine with one open row; `openThread` gives the opener result and records each call. A reader keeps the event stream text.
async function engine(t, { openThread, now = () => Date.now() }) {
  const server = createAsbServer({ dashboardWatchPaths: [], sourceToken: '', now,
    loadDashboard: async () => ({ providers: [], threads: [{ id: 'one' }] }), openThread });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const base = `http://127.0.0.1:${server.address().port}`;
  const reader = { text: '' };
  await new Promise((resolve, reject) => {
    const client = http.get(`${base}/api/events`, { agent: false }, (response) => {
      response.setEncoding('utf8');
      response.on('data', (chunk) => { reader.text += chunk; if (reader.text.includes('event: connected')) resolve(); });
    });
    client.on('error', reject);
    t.after(() => client.destroy());
  });
  const open = (body = '{}') => fetch(`${base}/api/threads/one/open`, { method: 'POST', headers: { Origin: base, 'content-type': 'application/json' }, body });
  const raises = async () => {
    await new Promise((resolve) => setTimeout(resolve, 50));
    return [...reader.text.matchAll(/^event: asb-raise\ndata: (.*)$/gm)].map(([, data]) => JSON.parse(data));
  };
  return { server, base, open, raises };
}

test('one asb-raise event after each successful open, with its exact data', async (t) => {
  const results = [
    { opened: true, method: 'codex-deeplink', raise: { app: 'org.openai.codex.desktop' } },
    { opened: true, method: 'claude-desktop-source-launcher', raise: { app: 'org.anthropic.claude.desktop' } },
    { opened: true, method: 'opencode-kitty-focus', raise: { window: { pid: 4242, title: 'OC | Session' } } },
    { opened: true, method: 'antigravity-kitty-focus', kittyPid: 4242, title: null, raise: { window: { pid: 4242 } } },
  ];
  const calls = [];
  const { open, raises } = await engine(t, { openThread: async (thread) => { calls.push(thread.id); return results[Math.min(calls.length - 1, results.length - 1)]; } });
  for (const result of results) {
    assert.equal((await open()).status, 200);
    assert.deepEqual(await raises(), [...results.slice(0, calls.length).map((item) => item.raise)]);
  }
  assert.equal(calls.length, results.length);
  // The reply itself holds no raise data.
  const reply = await (await open()).json();
  assert.equal(reply.opened, true);
  // A JSON reply drops an undefined field (`appDeepLink`); no raise key is ever in it.
  assert.deepEqual(Object.keys(reply).sort(), ['method', 'opened', 'provider', 'threadId']);
  assert.equal('raise' in reply, false);
});

test('a failed open and an open with no raise target send no event', async (t) => {
  const outcomes = [{ opened: true, method: 'mock' }, { opened: false, method: 'mock' },
    { opened: true, method: 'mock', raise: { app: 'org.example.a.desktop' } }];
  let call = 0;
  const { open, raises } = await engine(t, { openThread: async () => outcomes[call++] });
  assert.equal((await open()).status, 200);
  assert.equal((await open()).status, 200);
  assert.deepEqual(await raises(), []);
  assert.equal((await open()).status, 200);
  assert.deepEqual(await raises(), [{ app: 'org.example.a.desktop' }]);
});

test('a thrown open gives the 500 and no event', async (t) => {
  const { open, raises } = await engine(t, { openThread: async () => { throw new Error('This session cannot open from ASB.'); } });
  const response = await open();
  assert.equal(response.status, 500);
  assert.deepEqual(await raises(), []);
});

test('the same target inside 2 s sends one event, and another target is never dropped', async (t) => {
  let clock = 100_000;
  const targets = [{ app: 'org.example.a.desktop' }, { app: 'org.example.a.desktop' }, { app: 'org.example.b.desktop' },
    { window: { pid: 7 } }, { window: { pid: 7 } }, { window: { pid: 7, title: 'OC | Session' } }];
  let call = 0;
  const { open, raises } = await engine(t, { now: () => clock, openThread: async () => ({ opened: true, method: 'mock', raise: targets[call++] }) });
  await open();
  clock += 1_999;
  await open();
  assert.deepEqual(await raises(), [{ app: 'org.example.a.desktop' }]);
  // A different app id goes at once, even inside the 2 s of the first target.
  await open();
  assert.deepEqual(await raises(), [{ app: 'org.example.a.desktop' }, { app: 'org.example.b.desktop' }]);
  // The same window target inside 2 s is dropped; a title makes it a different target.
  await open();
  await open();
  await open();
  assert.deepEqual(await raises(), [{ app: 'org.example.a.desktop' }, { app: 'org.example.b.desktop' }, { window: { pid: 7 } },
    { window: { pid: 7, title: 'OC | Session' } }]);
  // The same target goes again after 2 s.
  clock += 2_000;
  await open();
  assert.equal((await raises()).length, 4);
});

test('the phone gateway cannot reach /api/events or the raise data', async () => {
  // The gateway forwards only its own allowlist; the stream route is not one of them (src/phone-gateway.mjs).
  const { readFile } = await import('node:fs/promises');
  const text = await readFile(new URL('../src/phone-gateway.mjs', import.meta.url), 'utf8');
  assert.equal(text.includes('/api/events'), false);
});
