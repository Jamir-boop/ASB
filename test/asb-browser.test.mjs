import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

const source = await readFile(new URL('../public/switchboard.js', import.meta.url), 'utf8');
const epoch = Date.parse('2026-10-09T12:00:00Z');
const settle = () => new Promise(setImmediate);
const providers = [{ id: 'codex', label: 'Codex' }, { id: 'claude-desktop-code', label: 'Claude Desktop Code' }];
function board(size = 3) {
  return { generatedAtMs: epoch, refreshIntervalMs: 5_000, providers,
    threads: Array.from({ length: size }, (_, index) => ({
      id: `synthetic-${index}`, title: `Synthetic session ${index}`, provider: 'codex', providerLabel: 'Codex',
      projectName: 'Synthetic project', cwd: '/synthetic/project', state: 'idle', reason: 'Synthetic fixture',
      updatedAtMs: epoch - index * 1_000, canOpen: true, archived: false, pinned: false,
    })) };
}
function response(data, etag = '"synthetic-1"', status = 200) {
  return { status, ok: status >= 200 && status < 300, headers: { get: () => etag },
    async json() { assert.notEqual(status, 304, 'A 304 has no JSON body'); return structuredClone(data); } };
}

function harness(initial = board(), script = source, globals = {}) {
  let now = epoch;
  const counts = { rows: 0, elements: 0, listeners: 0, insertions: 0, removals: 0, replacements: 0, textChanges: 0 };
  class Events {
    events = new Map();
    addEventListener(type, callback) {
      if (!this.events.has(type)) this.events.set(type, []);
      this.events.get(type).push(callback);
    }
    async emit(type) { await Promise.all((this.events.get(type) || []).map((callback) => callback())); }
  }
  class Node extends Events {
    constructor(tag) {
      super();
      this.tag = tag;
      this.children = [];
      this.dataset = {};
      this.attributes = {};
      this.parentNode = null;
      this._text = '';
      this.className = '';
      this.value = '';
      this.checked = false;
      this.open = false;
      this.scrollTop = 0;
      this.classList = {
        add: (value) => { if (!this.classList.contains(value)) this.className = `${this.className} ${value}`.trim(); },
        remove: (value) => { this.className = this.className.split(' ').filter((item) => item !== value).join(' '); },
        contains: (value) => this.className.split(' ').includes(value),
      };
    }
    get firstChild() { return this.children[0] || null; }
    get nextSibling() { return this.parentNode?.children[this.parentNode.children.indexOf(this) + 1] || null; }
    get isConnected() { return this === root || Boolean(this.parentNode?.isConnected); }
    get textContent() { return this._text + this.children.map((child) => child.textContent).join(''); }
    set textContent(value) {
      counts.textChanges += 1;
      for (const child of [...this.children]) child.remove();
      this._text = String(value);
    }
    setAttribute(key, value) { this.attributes[key] = value; }
    append(...children) { for (const child of children) this.insertBefore(child, null); }
    insertBefore(child, before) {
      if (child.fragment) { for (const node of [...child.children]) this.insertBefore(node, before); return; }
      if (before !== null) assert.equal(before.parentNode, this);
      if (child.isConnected && window.shiftScrollOnMove) window.scrollY = 0;
      child.remove();
      this.children.splice(before === null ? this.children.length : this.children.indexOf(before), 0, child);
      child.parentNode = this;
      counts.insertions += 1;
    }
    remove() {
      if (!this.parentNode) return;
      if (this.contains(document.activeElement)) document.activeElement = null;
      this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
      this.parentNode = null;
      counts.removals += 1;
    }
    replaceChildren(...children) {
      counts.replacements += 1;
      for (const child of [...this.children]) child.remove();
      this._text = '';
      this.append(...children);
    }
    contains(node) { return node === this || this.children.some((child) => child.contains(node)); }
    querySelectorAll(selector) {
      const matches = [];
      for (const child of this.children) {
        if (selector === '[data-focus-key]' && child.dataset.focusKey) matches.push(child);
        matches.push(...child.querySelectorAll(selector));
      }
      return matches;
    }
    addEventListener(type, callback) { super.addEventListener(type, callback); counts.listeners += 1; }
    focus() { if (!this.disabled) document.activeElement = this; }
  }
  const root = new Node('body');
  const document = Object.assign(new Events(), { hidden: false, activeElement: null });
  const controls = Object.fromEntries(['search', 'app', 'status', 'archive', 'refresh', 'count', 'updated', 'notice', 'sessions']
    .map((id) => [id, new Node(id)]));
  root.append(...Object.values(controls));
  controls.app.value = controls.status.value = 'all';
  const create = (tag) => { counts.elements += 1; if (tag === 'button') counts.rows += 1; return new Node(tag); };
  Object.assign(document, { getElementById: (id) => controls[id], createElement: create,
    createElementNS: (namespace, tag) => Object.assign(create(tag), { namespaceURI: namespace }),
    createDocumentFragment: () => Object.assign(new Node('fragment'), { fragment: true }),
  });
  const window = Object.assign(new Events(), { scrollX: 0, scrollY: 280,
    scrollTo(x, y) { this.scrollX = x; this.scrollY = y; } });
  const streams = [];
  class EventSource extends Events {
    constructor(url) { super(); this.url = url; streams.push(this); }
    close() { this.closed = true; }
  }
  const timers = new Set();
  const requests = [];
  const replies = [initial?.then ? initial : response(initial)];
  const context = vm.createContext({ document, window, EventSource,
    Date: class extends Date { static now() { return now; } },
    setTimeout(callback, delay) { const timer = { callback, delay }; timers.add(timer); return timer; },
    clearTimeout(timer) { timers.delete(timer); },
    fetch: async (url, options) => {
      requests.push({ url, ...options });
      assert.ok(replies.length, `Missing synthetic reply for ${url}`);
      return await replies.shift();
    },
    ...globals,
  });
  // Node 20 lacks Map.groupBy; supply it inside the vm realm only when absent so the page needs no fallback.
  vm.runInContext(`if (typeof Map.groupBy !== 'function') Map.groupBy = (items, key) => {
    const groups = new Map();
    for (const item of items) { const k = key(item); if (!groups.has(k)) groups.set(k, []); groups.get(k).push(item); }
    return groups;
  };`, context);
  vm.runInContext(script, context);
  return { controls, document, window, streams, counts, requests, timers,
    evaluate: (code) => vm.runInContext(code, context),
    resetCounts() { for (const key of Object.keys(counts)) counts[key] = 0; },
    rows: () => controls.sessions.querySelectorAll('[data-focus-key]').filter((node) => node.dataset.threadId),
    row(id = 'synthetic-0') { return this.rows().find((node) => node.dataset.threadId === id); },
    project: () => controls.sessions.children[0]?.children[1],
    setTime(value) { now = value; },
    queue(value) { replies.push(value); },
    async refresh(value, force = false) { replies.push(value); await vm.runInContext(`refresh(${force})`, context); },
    async runTimer() {
      const timer = [...timers][0];
      assert.ok(timer, 'Expected a refresh timer');
      timers.delete(timer);
      timer.callback();
      await settle();
    },
  };
}

test('a muted browser row shows the mark of a required action only for a request after the mute', async () => {
  const initial = board(1);
  Object.assign(initial.threads[0], { state: 'waiting', actionRequired: true, actionAttention: false });
  const h = harness(initial);
  await settle();
  const meaning = 'A user action is required in the original app.';
  for (const [muted, actionAttention, visible] of [[false, false, true], [true, false, false], [true, true, true]]) {
    Object.assign(initial.threads[0], { muted, actionAttention });
    await h.refresh(response(initial));
    const row = h.row();
    const mark = row.children.find((child) => child.classList.contains('attention'));
    assert.equal(Boolean(mark), visible);
    if (visible) assert.deepEqual([mark.className, mark.textContent], ['attention question', '?']);
    assert.equal(row.attributes['aria-label'].includes(meaning), visible);
  }
});

test('the browser row says Failed or Stopped and shows the stop square after a usage-limit reset', async () => {
  const initial = board(1);
  const h = harness(initial);
  await settle();
  for (const [state, lastOutcome, limitResetsAtMs, word, stop] of [['idle', 'failed', 0, 'Failed', false],
    ['idle', 'stopped', 0, 'Stopped', true], ['idle', 'limit', epoch + 3_600_000, 'Stopped', false],
    ['idle', 'limit', 0, 'Stopped', true], ['working', 'failed', 0, 'Working', false]]) {
    Object.assign(initial.threads[0], { state, lastOutcome, limitResetsAtMs });
    await h.refresh(response(initial));
    const row = h.row();
    assert.equal(row.children[0].children[1].children[0].textContent, word, `${state} ${lastOutcome}`);
    assert.equal(row.children.some((child) => child.className === 'attention stop'), stop, `${lastOutcome} ${limitResetsAtMs}`);
    assert.ok(row.attributes['aria-label'].includes(`. ${word}.`));
  }
});

test('keyed browser rows keep nodes, listeners, focus, collapse, and scroll after one title change', async () => {
  for (const size of [120, 5_000]) {
    const initial = board(size);
    const h = harness(initial);
    await settle();
    const rows = h.rows();
    const project = h.project();
    if (size === 120) { project.open = false; await project.emit('toggle'); }
    const focused = size === 120 ? project.children[0] : rows[1];
    focused.focus();
    h.controls.sessions.scrollTop = 160;
    const title = rows[0].children[0].children[0];
    initial.threads[0].title = 'Changed synthetic title';
    h.resetCounts();
    await h.refresh(response(initial, '"synthetic-2"'));
    assert.equal(h.counts.rows, 0);
    assert.equal(h.counts.elements, 0);
    assert.equal(h.counts.listeners, 0);
    assert.equal(h.counts.insertions, 0);
    assert.equal(h.counts.removals, 0);
    assert.equal(h.counts.replacements, 0);
    assert.deepEqual(h.rows(), rows);
    assert.equal(h.row().children[0].children[0], title);
    assert.equal(title.textContent, 'Changed synthetic title');
    assert.equal(h.document.activeElement, focused);
    assert.equal(h.project(), project);
    assert.equal(project.open, size !== 120);
    assert.equal(h.controls.sessions.scrollTop, 160);
    assert.equal(h.window.scrollY, 280);
  }
});

test('browser filters reuse rows, preserve labels and sort, move groups, and release removed IDs', async () => {
  const initial = board(4);
  Object.assign(initial.threads[1], { pinned: true, state: 'working' });
  Object.assign(initial.threads[2], { archived: true });
  Object.assign(initial.threads[3], { provider: providers[1].id, providerLabel: providers[1].label, cwd: '', projectName: 'No project' });
  const h = harness(initial);
  await settle();
  const row = h.row();
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-1', 'synthetic-0', 'synthetic-3']);
  assert.equal(h.controls.count.textContent, '3 sessions');
  const project = h.project();
  project.open = false;
  await project.emit('toggle');
  h.controls.search.value = 'synthetic session 0';
  await h.controls.search.emit('input');
  assert.equal(h.row(), row);
  assert.equal(h.project().open, true);
  h.controls.search.value = '';
  await h.controls.search.emit('input');
  assert.equal(h.project().open, false);
  h.project().open = false;
  await h.project().emit('toggle');
  h.controls.app.value = providers[1].id;
  await h.controls.app.emit('change');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-3']);
  h.controls.app.value = 'all';
  await h.controls.app.emit('change');
  assert.equal(h.row(), row);
  assert.equal(h.project().open, false);
  h.controls.status.value = 'working';
  await h.controls.status.emit('change');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-1']);
  h.controls.status.value = 'all';
  h.controls.archive.checked = true;
  await h.controls.archive.emit('change');
  assert.equal(h.rows().length, 4);
  const archived = h.row('synthetic-2');
  assert.equal(archived.children[0].children[1].children.at(-1).textContent, '· Archived');
  Object.assign(initial.threads[2], { pinned: true });
  await h.refresh(response(initial));
  assert.deepEqual(archived.children[0].children[1].children.slice(-2).map((node) => node.textContent), ['· Pinned', '· Archived']);
  row.focus();
  h.window.shiftScrollOnMove = true;
  Object.assign(initial.threads[0], { provider: providers[1].id, providerLabel: providers[1].label, cwd: '/synthetic/moved', projectName: 'Moved project' });
  await h.refresh(response(initial));
  assert.equal(h.row(), row);
  assert.equal(row.parentNode.children[0].children[0].textContent, 'Moved project');
  assert.ok(row.attributes['aria-label'].includes(providers[1].label));
  assert.equal(h.document.activeElement, row);
  assert.equal(h.window.scrollY, 280);
  initial.threads = initial.threads.filter((thread) => thread.id !== 'synthetic-0');
  await h.refresh(response(initial));
  assert.equal(h.row(), undefined);
  assert.equal(h.evaluate('rowCache.has("synthetic-0")'), false);
  assert.equal(h.evaluate('rowCache.size'), 3);
  assert.equal(row.isConnected, false);
  h.controls.search.value = 'missing';
  await h.controls.search.emit('input');
  assert.ok(h.controls.sessions.textContent.includes('No matching sessions'));
  initial.threads = [];
  await h.refresh(response(initial));
  assert.ok(h.controls.sessions.textContent.includes('No desktop sessions found'));
  assert.equal(h.evaluate('rowCache.size'), 0);
});

test('browser cache pruning detaches deleted rows from a hidden group', async () => {
  const initial = board(120);
  const h = harness(initial);
  await settle();
  const rows = h.rows();
  const project = h.project();
  h.controls.app.value = providers[1].id;
  await h.controls.app.emit('change');
  assert.equal(h.rows().length, 0);
  assert.equal(project.isConnected, false);
  assert.ok(rows.every((row) => row.parentNode === project));
  initial.threads = initial.threads.slice(0, 1);
  await h.refresh(response(initial));
  assert.ok(rows.slice(1).every((row) => row.parentNode === null));
  assert.equal(rows[0].parentNode, project);
  assert.equal(project.children.length, 2);
  assert.equal(h.evaluate('rowCache.size'), 1);
  assert.equal(h.evaluate('rowCache.has("synthetic-0")'), true);
  h.controls.app.value = 'all';
  await h.controls.app.emit('change');
  assert.equal(h.row(), rows[0]);
});

test('browser opens use current row data, remain busy during refresh, and queue a normal read', async () => {
  const initial = board();
  const h = harness(initial);
  await settle();
  Object.assign(initial.threads[0], { providerLabel: 'Current app', title: 'Current title' });
  await h.refresh(response(initial));
  const row = h.row();
  const open = Promise.withResolvers();
  h.queue(open.promise);
  const action = row.emit('click');
  assert.equal(h.controls.notice.textContent, 'Opening Current app…');
  assert.equal(h.requests.at(-1).url, '/api/threads/synthetic-0/open');
  assert.equal(h.requests.at(-1).method, 'POST');
  assert.equal(row.disabled, true);
  assert.equal(row.classList.contains('opening'), true);
  Object.assign(initial.threads[0], { title: 'Refreshed title', canOpen: false });
  await h.refresh(response(initial));
  assert.equal(h.row(), row);
  assert.equal(row.disabled, true);
  assert.equal(row.classList.contains('opening'), true);
  const load = Promise.withResolvers();
  h.queue(load.promise);
  const refresh = h.evaluate('refresh()');
  open.resolve(response({ opened: true }));
  await action;
  assert.equal(row.disabled, true);
  assert.equal(row.classList.contains('opening'), false);
  assert.equal(h.evaluate('refreshQueued'), true);
  assert.equal(h.evaluate('refreshQueuedForce'), false);
  load.resolve(response(initial));
  await refresh;
  assert.equal([...h.timers][0].delay, 250);
  h.queue(response(null, '', 304));
  await h.runTimer();
  assert.equal(h.requests.at(-1).url, '/api/dashboard');
  Object.assign(initial.threads[0], { canOpen: true });
  await h.refresh(response(initial));
  h.queue(response({ opened: false }));
  await row.emit('click');
  assert.equal(row.disabled, false);
  assert.ok(h.controls.notice.textContent.includes('The app did not open.'));
});

test('OpenCode rows show their app label, filter by app, and send no open request', async () => {
  const initial = board(2);
  initial.providers = [...providers, { id: 'opencode', label: 'OpenCode' }];
  Object.assign(initial.threads[1], { provider: 'opencode', providerLabel: 'OpenCode', canOpen: false, appDeepLink: '' });
  const h = harness(initial);
  await settle();
  const row = h.row('synthetic-1');
  assert.ok(row.attributes['aria-label'].includes('in OpenCode'));
  assert.equal(row.disabled, true);
  const requests = h.requests.length;
  await row.emit('click');
  assert.equal(h.requests.length, requests);
  assert.equal(row.classList.contains('opening'), false);
  h.controls.app.value = 'opencode';
  await h.controls.app.emit('change');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-1']);
});

test('an OpenCode row that opens in Rune shows its title and sends the open request', async () => {
  const initial = board(3);
  initial.providers.push({ id: 'opencode', label: 'OpenCode' });
  Object.assign(initial.threads[1], { provider: 'opencode', providerLabel: 'OpenCode', canOpen: true, opensInRune: true, appDeepLink: '' });
  const h = harness(initial);
  await settle();
  const row = h.row('synthetic-1');
  assert.equal(row.disabled, false);
  assert.equal(row.title, 'Opens in OpenCode Rune.');
  h.queue(response({ opened: true, method: 'opencode-rune' }));
  await row.emit('click');
  const open = h.requests.find((request) => request.url.endsWith('/api/threads/synthetic-1/open'));
  assert.deepEqual([open?.method, open?.body], ['POST', '{}']);
});

test('conditional browser reads skip list work on 304 and refresh relative ages each minute', async () => {
  const initial = board();
  initial.threads[0].updatedAtMs = epoch - 59_000;
  initial.providers = [{ ...providers[0], message: 'Synthetic source warning' }];
  const h = harness(initial);
  await settle();
  const row = h.row();
  const age = row.children[0].children[1].children[2];
  assert.equal(age.textContent, 'Just now');
  h.resetCounts();
  await h.refresh(response(null, '"synthetic-1"', 304));
  assert.equal(h.requests.at(-1).headers['If-None-Match'], '"synthetic-1"');
  assert.equal(h.counts.textChanges, 0);
  h.setTime(epoch + 60_000);
  await h.refresh(response(null, '"synthetic-1"', 304));
  assert.equal(age.textContent, '1m ago');
  assert.equal(h.counts.rows, 0);
  assert.equal(h.counts.elements, 0);
  assert.equal(h.counts.insertions, 0);
  assert.equal(h.counts.removals, 0);
  assert.equal(h.counts.listeners, 0);
  assert.equal(h.row(), row);
  assert.equal(h.controls.notice.textContent, 'Synthetic source warning');
  h.resetCounts();
  await h.refresh(response({ ...initial, generatedAtMs: epoch + 60_000 }, '"synthetic-1"'), true);
  assert.equal(h.requests.at(-1).url, '/api/dashboard?force=1');
  assert.equal(h.counts.elements, 0);
  assert.equal(h.counts.insertions, 0);
  assert.equal(h.counts.removals, 0);
});

test('browser errors clear the tag and retain rows, while forced queued reads retain force', async () => {
  const initial = board();
  const h = harness(initial);
  await settle();
  const row = h.row();
  await h.refresh(response(null, '', 500));
  assert.equal(h.row(), row);
  assert.equal(h.evaluate('dashboardEtag'), '');
  assert.equal(h.controls.refresh.disabled, false);
  assert.equal(h.controls.sessions.attributes['aria-busy'], 'false');
  assert.ok(h.controls.notice.textContent.includes('Cannot load sessions.'));
  await h.refresh(response(initial, '"synthetic-2"'));
  assert.equal(h.requests.at(-1).headers['If-None-Match'], undefined);
  assert.equal(h.controls.notice.textContent, '');
  await h.refresh({ ok: true, status: 200, headers: { get: () => '"bad"' }, json: async () => { throw new Error('Synthetic bad JSON'); } });
  assert.equal(h.evaluate('dashboardEtag'), '');
  const load = Promise.withResolvers();
  h.queue(load.promise);
  const active = h.evaluate('refresh()');
  await h.evaluate('refresh(true)');
  await h.evaluate('refresh()');
  assert.equal(h.evaluate('refreshQueuedForce'), true);
  load.resolve(response(initial));
  await active;
  assert.equal([...h.timers][0].delay, 250);
  h.queue(response(null, '', 304));
  await h.runTimer();
  assert.equal(h.requests.at(-1).url, '/api/dashboard?force=1');
  assert.equal(h.evaluate('refreshQueued'), false);
  const failing = harness(Promise.resolve(response(null, '', 503)));
  await settle();
  assert.equal(failing.controls.count.textContent, 'Sessions are not available');
  await failing.refresh(response(board()));
  assert.equal(failing.rows().length, 3);
});

test('browser refresh keeps adaptive polling and the hidden, visible, and pagehide stream lifecycle', async () => {
  const initial = board();
  initial.refreshIntervalMs = 2_000;
  const h = harness(initial);
  await settle();
  assert.equal([...h.timers][0].delay, 2_000);
  assert.equal(h.streams[0].url, '/api/events');
  h.queue(response(null, '', 304));
  await h.streams[0].emit('dashboard');
  await settle();
  assert.equal(h.requests.length, 2);
  h.document.hidden = true;
  await h.document.emit('visibilitychange');
  assert.equal(h.streams[0].closed, true);
  assert.equal(h.timers.size, 0);
  await h.streams[0].emit('dashboard');
  assert.equal(h.requests.length, 2);
  h.queue(response(null, '', 304));
  h.document.hidden = false;
  await h.document.emit('visibilitychange');
  await settle();
  assert.equal(h.streams.length, 2);
  assert.equal(h.requests.length, 3);
  assert.equal([...h.timers][0].delay, 2_000);
  await h.window.emit('pagehide');
  assert.equal(h.streams[1].closed, true);
  assert.equal(h.timers.size, 0);
});

test('CLI and remote rows say where they run, say why they do not open, and send no open request', async () => {
  const initial = board(3);
  Object.assign(initial.threads[1], { surface: 'cli', providerLabel: 'Claude Code CLI', canOpen: false, appDeepLink: '' });
  Object.assign(initial.threads[2], { surface: 'app', remote: true, machineName: 'homeLP', canOpen: false, appDeepLink: '' });
  const h = harness(initial);
  await settle();
  const cli = h.row('synthetic-1');
  const remote = h.row('synthetic-2');
  const meta = (row) => row.children[0].children[1].children.map((child) => child.textContent);
  assert.deepEqual(meta(cli).slice(1, 4), ['·', 'CLI', '·']);
  assert.deepEqual(meta(remote).slice(1, 4), ['·', 'homeLP', '·']);
  assert.equal(meta(h.row('synthetic-0')).length, 3);
  assert.equal(cli.title, 'CLI session. ASB does not open CLI sessions.');
  assert.equal(remote.title, 'On homeLP. Open it on homeLP.');
  assert.match(cli.attributes['aria-label'], /in Claude Code CLI\. \w+\. CLI session\. View only\.$/);
  assert.match(remote.attributes['aria-label'], /\. On homeLP\. View only\.$/);
  const requests = h.requests.length;
  for (const row of [cli, remote]) {
    assert.equal(row.disabled, true);
    await row.emit('click');
  }
  assert.equal(h.requests.length, requests);
  // The label follows the row: a row that is no longer view-only loses it.
  Object.assign(initial.threads[1], { surface: 'app', providerLabel: 'Codex' });
  await h.refresh(response(initial));
  assert.equal(meta(h.row('synthetic-1')).length, 3);
});

test('an OpenCode row in a terminal shows the CLI marker and opens, without the view-only words', async () => {
  const initial = board(3);
  initial.providers.push({ id: 'opencode', label: 'OpenCode' });
  Object.assign(initial.threads[1], { provider: 'opencode', providerLabel: 'OpenCode', inTerminal: true, opensInKitty: true, canOpen: true, appDeepLink: '' });
  const h = harness(initial);
  await settle();
  const row = h.row('synthetic-1');
  const meta = row.children[0].children[1].children.map((child) => child.textContent);
  assert.deepEqual(meta.slice(1, 4), ['·', 'CLI', '·']);
  assert.equal(row.title, 'CLI session. Opens in kitty.');
  assert.equal(row.disabled, false);
  assert.match(row.attributes['aria-label'], /in OpenCode\. \w+\. CLI session\.$/);
  assert.doesNotMatch(row.attributes['aria-label'], /View only/);
});

test('a focusable agy row says it opens its kitty window and is not disabled', async () => {
  const initial = board(3);
  Object.assign(initial.threads[1], { surface: 'cli', providerLabel: 'Antigravity CLI', canOpen: true, canFocus: true, appDeepLink: '' });
  const h = harness(initial);
  await settle();
  const row = h.row('synthetic-1');
  assert.equal(row.title, 'CLI session. Opens its kitty window.');
  assert.equal(row.disabled, false);
});

test('app filter options come from dashboard.providers, keep selection across refresh, and fall back to all on unknown values', async () => {
  const baseProviders = [{ id: 'codex', label: 'Codex' }, { id: 'claude-desktop-code', label: 'Claude Desktop Code' }];
  const initial = board(3);
  initial.providers = [...baseProviders, { id: 'agy', label: 'Antigravity CLI' }];
  Object.assign(initial.threads[1], { provider: 'claude-desktop-code', providerLabel: 'Claude Desktop Code' });
  Object.assign(initial.threads[2], { provider: 'agy', providerLabel: 'Antigravity CLI', surface: 'cli', canOpen: false });
  const h = harness(initial);
  await settle();
  assert.deepEqual(h.controls.app.children.map((option) => [option.value, option.textContent]), [
    ['all', 'All apps'], ['codex', 'Codex'], ['claude-desktop-code', 'Claude Desktop Code'], ['agy', 'Antigravity CLI'],
  ]);
  h.controls.app.value = 'agy';
  await h.controls.app.emit('change');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-2']);
  const section = h.controls.sessions.children[0];
  assert.equal(section.attributes['aria-labelledby'], 'provider-agy');
  assert.equal(section.children[0].id, 'provider-agy');
  // Selection survives a refresh while the provider stays present.
  initial.threads[2].title = 'Updated agy title';
  await h.refresh(response(initial, '"synthetic-2"'));
  assert.equal(h.controls.app.value, 'agy');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-2']);
  // Removing the selected provider falls back to all.
  initial.providers = [...baseProviders];
  initial.threads = initial.threads.slice(0, 2);
  await h.refresh(response(initial, '"synthetic-3"'));
  assert.equal(h.controls.app.value, 'all');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-0', 'synthetic-1']);
  // An unknown filter value also falls back to all.
  h.controls.app.value = 'unknown-app';
  await h.controls.app.emit('change');
  assert.equal(h.controls.app.value, 'all');
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-0', 'synthetic-1']);
});

test('fetches use 30 s timeout for dashboard, 10 s for open, low priority on timer polls, and still work without AbortSignal', async () => {
  const timeouts = [];
  class FakeAbortSignal {
    static timeout(ms) { const token = { kind: 'timeout', ms }; timeouts.push(ms); return token; }
  }
  const h = harness(board(1), source, { AbortSignal: FakeAbortSignal });
  await settle();
  assert.deepEqual(h.requests[0].signal, { kind: 'timeout', ms: 30_000 });
  assert.equal(h.requests[0].priority, undefined);
  // Background timer poll sets priority: 'low' and attaches the 30 s timeout signal.
  h.queue(response(null, '"synthetic-1"', 304));
  await h.runTimer();
  assert.equal(h.requests.at(-1).priority, 'low');
  assert.deepEqual(h.requests.at(-1).signal, { kind: 'timeout', ms: 30_000 });
  // Forced refresh does not send low priority.
  await h.refresh(response(board(1), '"synthetic-2"'), true);
  assert.equal(h.requests.at(-1).priority, undefined);
  assert.deepEqual(h.requests.at(-1).signal, { kind: 'timeout', ms: 30_000 });
  // Open action uses the 10 s timeout signal (and triggers a follow-up 30 s dashboard refresh).
  h.queue(response({ opened: true }));
  h.queue(response(null, '"synthetic-2"', 304));
  await h.row().emit('click');
  const openReq = h.requests.find((request) => request.url === '/api/threads/synthetic-0/open');
  assert.deepEqual(openReq?.signal, { kind: 'timeout', ms: 10_000 });
  assert.deepEqual(timeouts, [30_000, 30_000, 30_000, 10_000, 30_000]);
  // Without AbortSignal in the realm, both fetches omit signal and succeed.
  const plain = harness(board(1));
  await settle();
  assert.equal('signal' in plain.requests[0], false);
  plain.queue(response({ opened: true }));
  plain.queue(response(null, '"synthetic-1"', 304));
  await plain.row().emit('click');
  const plainOpen = plain.requests.find((request) => request.url === '/api/threads/synthetic-0/open');
  assert.equal('signal' in plainOpen, false);
});

test('a dashboard reply after 12 s renders the list and a slow or timed-out refresh keeps the shown list', async () => {
  const signals = [];
  class ClockAbortSignal {
    constructor(ms) { this.ms = ms; this.aborted = false; signals.push(this); }
    static timeout(ms) { return new ClockAbortSignal(ms); }
  }
  const initialLoad = Promise.withResolvers();
  const h = harness(initialLoad.promise, source, { AbortSignal: ClockAbortSignal });
  // Advance 12 s: still well under the 30 s dashboard timeout, so the reply renders the list.
  h.setTime(epoch + 12_000);
  assert.equal(signals[0].ms, 30_000);
  assert.equal(signals[0].aborted, false);
  initialLoad.resolve(response(board(3), '"slow-1"'));
  await settle();
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-0', 'synthetic-1', 'synthetic-2']);
  // A slow subsequent refresh keeps the shown list while in flight and if it later times out at 30 s.
  const slowRefresh = Promise.withResolvers();
  h.queue(slowRefresh.promise);
  const active = h.evaluate('refresh()');
  h.setTime(epoch + 24_000);
  assert.equal(h.rows().length, 3);
  h.setTime(epoch + 42_000);
  signals[1].aborted = true;
  slowRefresh.reject(new DOMException('The operation was aborted due to timeout', 'TimeoutError'));
  await active;
  assert.deepEqual(h.rows().map((node) => node.dataset.threadId), ['synthetic-0', 'synthetic-1', 'synthetic-2']);
  assert.ok(h.controls.notice.textContent.includes('timeout'));
});

test('Map.groupBy preserves provider, project, and sorted row order across 3 providers and 5 projects', async () => {
  const threeProviders = [
    { id: 'codex', label: 'Codex' },
    { id: 'claude-desktop-code', label: 'Claude Desktop Code' },
    { id: 'agy', label: 'Antigravity CLI' },
  ];
  const make = (id, provider, cwd, projectName, updatedAtMs, pinned = false) => ({
    id, title: id, provider, providerLabel: threeProviders.find((p) => p.id === provider).label,
    projectName, cwd, state: 'idle', reason: 'Synthetic', updatedAtMs, canOpen: true, archived: false, pinned,
  });
  const initial = {
    generatedAtMs: epoch,
    refreshIntervalMs: 5_000,
    providers: threeProviders,
    threads: [
      make('ag-b1', 'agy', '/p/five', 'Five', epoch - 5_000),
      make('cl-b1', 'claude-desktop-code', '/p/four', 'Four', epoch - 4_000),
      make('cx-b1', 'codex', '/p/two', 'Two', epoch - 2_000),
      make('cx-a1', 'codex', '/p/one', 'One', epoch - 10_000, true),
      make('cl-a1', 'claude-desktop-code', '/p/three', 'Three', epoch - 1_000),
      make('cx-a2', 'codex', '/p/one', 'One', epoch - 3_000),
      make('cx-b2', 'codex', '/p/two', 'Two', epoch - 1_500),
      make('ag-a1', 'agy', '', 'No project', epoch - 500),
    ],
  };
  const h = harness(initial);
  await settle();
  const structure = h.controls.sessions.children.map((section) => ({
    sectionId: section.children[0].id,
    projects: section.children.slice(1).map((details) => ({
      name: details.children[0].children[0].textContent,
      rows: details.children.slice(1).map((row) => row.dataset.threadId),
    })),
  }));
  assert.deepEqual(structure, [
    { sectionId: 'provider-codex', projects: [
      { name: 'One', rows: ['cx-a1', 'cx-a2'] },
      { name: 'Two', rows: ['cx-b2', 'cx-b1'] },
    ] },
    { sectionId: 'provider-claude-desktop-code', projects: [
      { name: 'Three', rows: ['cl-a1'] },
      { name: 'Four', rows: ['cl-b1'] },
    ] },
    { sectionId: 'provider-agy', projects: [
      { name: 'No project', rows: ['ag-a1'] },
      { name: 'Five', rows: ['ag-b1'] },
    ] },
  ]);
});
