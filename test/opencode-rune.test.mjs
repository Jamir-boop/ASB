import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { cachedOpenCodeRuneHandler, findOpenCodeRuneHandler, invalidateOpenCodeRune, isOpenCodeRuneLink, openCodeRuneLink,
  RUNE_SCHEMES } from '../src/opencode-rune.mjs';
import { openThreadInCodex, openThreadInRune } from '../src/session-opener.mjs';
import { buildSwitchboardDashboard, loadSwitchboardDashboard, openSwitchboardThread } from '../src/switchboard.mjs';
import { exportLocalSessions, mergePeerRows, validExport } from '../src/machine-peers.mjs';

const now = Date.parse('2026-11-28T10:00:00Z');

async function temp(t, prefix = 'asb-rune-') {
  const dir = await mkdtemp(path.join(os.tmpdir(), prefix));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

// A desktop file in one applications folder, with its MimeType lines.
async function desktopFile(t, root, name, mimeType, extra = '') {
  const folder = path.join(root, 'applications');
  await mkdir(folder, { recursive: true });
  await writeFile(path.join(folder, `${name}.desktop`), `[Desktop Entry]\nType=Application\nName=${name}\nExec=/made-up/${name} %u\n${mimeType}\n${extra}`);
  return folder;
}
const readDir = (folder) => import('node:fs/promises').then(({ readdir }) => readdir(folder));
const readFile = (file) => import('node:fs/promises').then(({ readFile: read }) => read(file, 'utf8'));

// Detection with made-up application folders only: no real folder and no real user data.
const detect = (env) => findOpenCodeRuneHandler({ env, homeDir: '/made-up/home', platform: 'linux', readDir, readFile });

test('detection finds each Rune channel scheme, prefers stable, beta, dev, local, and reads XDG_DATA_DIRS', async (t) => {
  const home = await temp(t);
  const system = await temp(t, 'asb-rune-system-');
  await desktopFile(t, path.join(home, 'data'), 'rune', 'MimeType=x-scheme-handler/opencode-rune;');
  assert.equal(await detect({ XDG_DATA_HOME: path.join(home, 'data'), XDG_DATA_DIRS: system }), 'opencode-rune');
  // Each channel alone, then all four together: the preference order is stable, beta, dev, local.
  for (const scheme of RUNE_SCHEMES) {
    const root = await temp(t);
    await desktopFile(t, root, 'rune', `MimeType=x-scheme-handler/${scheme};`);
    assert.equal(await detect({ XDG_DATA_HOME: root }), scheme);
  }
  const all = await temp(t);
  for (const scheme of RUNE_SCHEMES) await desktopFile(t, all, scheme, `MimeType=x-scheme-handler/${scheme};`);
  assert.equal(await detect({ XDG_DATA_HOME: all }), 'opencode-rune-stable');
  // A scheme only in XDG_DATA_DIRS counts, with the default joined folder.
  await desktopFile(t, system, 'system-rune', 'MimeType=x-scheme-handler/opencode-rune-beta;');
  assert.equal(await detect({ XDG_DATA_HOME: path.join(home, 'empty'), XDG_DATA_DIRS: system }), 'opencode-rune-beta');
  assert.deepEqual(RUNE_SCHEMES, ['opencode-rune-stable', 'opencode-rune-beta', 'opencode-rune', 'opencode-rune-dev']);
});

test('detection needs a desktop MimeType: no file, another handler, a Hidden file, and a relative XDG value give none', async (t) => {
  const root = await temp(t);
  assert.equal(await detect({ XDG_DATA_HOME: root }), '');
  await desktopFile(t, root, 'other', 'MimeType=x-scheme-handler/other;');
  await desktopFile(t, root, 'text', 'MimeType=text/plain;');
  assert.equal(await detect({ XDG_DATA_HOME: root }), '');
  await desktopFile(t, root, 'hidden', 'MimeType=x-scheme-handler/opencode-rune;', 'Hidden=true\n');
  assert.equal(await detect({ XDG_DATA_HOME: root }), '');
  // Another line of the MimeType key holds the handler, with a mixed case key and value.
  await desktopFile(t, root, 'multi', 'MimeType=text/plain;x-scheme-handler/OPENCODE-RUNE-DEV;');
  assert.equal(await detect({ XDG_DATA_HOME: root }), 'opencode-rune-dev');
  // A relative XDG_DATA_HOME is ignored, as the spec says, so the empty default folder gives no handler.
  assert.equal(await findOpenCodeRuneHandler({ env: { XDG_DATA_HOME: 'relative', XDG_DATA_DIRS: 'also-relative' }, homeDir: root,
    platform: 'linux', readDir, readFile }), '');
});

test('win32 and darwin never find a handler', async (t) => {
  const root = await temp(t);
  await desktopFile(t, root, 'rune', 'MimeType=x-scheme-handler/opencode-rune;');
  for (const platform of ['win32', 'darwin']) {
    let read = false;
    const handler = await findOpenCodeRuneHandler({ env: { XDG_DATA_HOME: root }, homeDir: '/made-up/home', platform,
      readDir: async () => { read = true; return []; }, readFile });
    assert.equal(handler, '');
    assert.equal(read, false);
  }
});

test('the handler is cached and the source checks clear the cache', async (t) => {
  const root = await temp(t);
  const env = { XDG_DATA_HOME: root };
  invalidateOpenCodeRune();
  assert.equal(await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up/home', readDir, readFile }), '');
  await desktopFile(t, root, 'rune', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  assert.equal(await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up/home', readDir, readFile }), '');
  invalidateOpenCodeRune();
  assert.equal(await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up/home', readDir, readFile }), 'opencode-rune-stable');
  invalidateOpenCodeRune();
});

test('a link needs a Rune scheme, 1 to 256 UTF-8 bytes, no control character, and a well-formed ID, and the ID is percent-encoded', () => {
  assert.equal(openCodeRuneLink('opencode-rune', 'ses_abc'), 'opencode-rune://session?id=ses_abc');
  assert.equal(openCodeRuneLink('opencode-rune-dev', 'a b/c?d&e=f#g'), 'opencode-rune-dev://session?id=a%20b%2Fc%3Fd%26e%3Df%23g');
  assert.equal(openCodeRuneLink('opencode-rune-stable', 'é'), 'opencode-rune-stable://session?id=%C3%A9');
  for (const scheme of RUNE_SCHEMES) assert.ok(openCodeRuneLink(scheme, 'x'));
  // The ID limits, by UTF-8 bytes.
  assert.equal(openCodeRuneLink('opencode-rune', 'a'.repeat(256)), `opencode-rune://session?id=${'a'.repeat(256)}`);
  assert.equal(openCodeRuneLink('opencode-rune', 'a'.repeat(257)), '');
  assert.equal(openCodeRuneLink('opencode-rune', 'é'.repeat(128)), `opencode-rune://session?id=${encodeURIComponent('é'.repeat(128))}`);
  assert.equal(openCodeRuneLink('opencode-rune', 'é'.repeat(129)), '');
  assert.equal(openCodeRuneLink('opencode-rune', '😀'.repeat(64)), `opencode-rune://session?id=${encodeURIComponent('😀'.repeat(64))}`);
  assert.equal(openCodeRuneLink('opencode-rune', '😀'.repeat(65)), '');
  // No ID, a control character, a lone surrogate, and a scheme that is not Rune give no link.
  for (const id of ['', '\u0000', 'ses\nabc', 'ses\tabc', '\u007f', '\ud800', 42, null]) assert.equal(openCodeRuneLink('opencode-rune', id), '', JSON.stringify(id));
  for (const scheme of ['opencode', 'opencode-rune-x', 'rune', '', null, 'OPENCODE-RUNE']) assert.equal(openCodeRuneLink(scheme, 'ses_a'), '', String(scheme));
  // Only the canonical link of this ID passes.
  assert.equal(isOpenCodeRuneLink('opencode-rune://session?id=ses_a', 'ses_a'), true);
  for (const [link, id] of [['opencode-rune://session?id=ses_b', 'ses_a'], ['opencode-rune://session?id=ses_a', 'ses_b'],
    ['opencode-rune://session?id=ses%5Fa', 'ses_a'], ['opencode-rune://session/id=ses_a', 'ses_a'], ['https://session?id=ses_a', 'ses_a'],
    ['opencode-rune://session?id=ses_a&x=1', 'ses_a'], ['', ''], [null, null]]) assert.equal(isOpenCodeRuneLink(link, id), false, String(link));
});

const openCodeThread = (id = 'ses_one', extra = {}) => ({ id, externalId: id, provider: 'opencode', source: 'opencode-db', title: id,
  cwd: '/made-up/work', createdAtMs: now - 60_000, updatedAtMs: now - 1_000, lifecycleRunning: false, ...extra });

test('a local OpenCode row gets canOpen and opensInRune only while a Rune handler is found; kitty stays first', () => {
  const build = (extra, runeScheme) => buildSwitchboardDashboard([openCodeThread('ses_one', extra)], [], now, undefined, new Map(), null,
    null, runeScheme).threads[0];
  for (const scheme of RUNE_SCHEMES) {
    const row = build({}, scheme);
    // A session that a GUI Rune shows is not a CLI session: no badge change.
    assert.deepEqual([row.canOpen, row.opensInRune === true, 'opensInKitty' in row, row.surface, 'inTerminal' in row], [true, true, false, 'app', false]);
  }
  // Without a handler every OpenCode row stays as today.
  for (const scheme of [null, '', undefined]) {
    const row = build({}, scheme);
    assert.deepEqual([row.canOpen, 'opensInRune' in row, row.appDeepLink], [false, false, '']);
  }
  // A remote row never gets it; an archived row opens in Rune as the kitty rule does not apply to an archive.
  assert.deepEqual([build({ remote: true }, 'opencode-rune').canOpen, 'opensInRune' in build({ remote: true }, 'opencode-rune')], [false, false]);
  assert.deepEqual([build({ archived: true }, 'opencode-rune').canOpen, build({ archived: true }, 'opencode-rune').opensInRune], [true, true]);
  // An ID that makes no link keeps the row as today.
  for (const externalId of ['', 'a'.repeat(257), 'ses_\u0001']) {
    const row = build({ externalId }, 'opencode-rune');
    assert.deepEqual([row.canOpen, 'opensInRune' in row], [false, false], externalId);
  }
  // Kitty first: with kitty and opencode, a row keeps the kitty path and gets no Rune flag.
  const programs = { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' };
  const kitty = buildSwitchboardDashboard([openCodeThread()], [], now, undefined, new Map(), null, programs, 'opencode-rune').threads[0];
  assert.deepEqual([kitty.canOpen, kitty.opensInKitty, 'opensInRune' in kitty], [true, true, false]);
  // A kitty row without an absolute folder falls back to Rune.
  const fallback = buildSwitchboardDashboard([openCodeThread('ses_one', { cwd: 'relative' })], [], now, undefined, new Map(), null, programs,
    'opencode-rune').threads[0];
  assert.deepEqual([fallback.canOpen, 'opensInKitty' in fallback, fallback.opensInRune], [true, false, true]);
});

test('the load gives rows the found scheme only for local OpenCode rows, and a cleared cache sees a new install', async (t) => {
  const root = await temp(t);
  await desktopFile(t, root, 'rune', 'MimeType=x-scheme-handler/opencode-rune-dev;');
  const sources = [{ id: 'opencode', provider: 'opencode', label: 'OpenCode', enabled: true, builtin: true, dataDir: root }];
  const load = (options = {}) => loadSwitchboardDashboard({ sources, nowMs: now, platform: 'linux',
    loadCodex: async () => ({ threads: [] }), loadClaude: async () => ({ threads: [] }),
    loadOpenCode: async () => ({ provider: { installed: true, status: 'ready' }, threads: [openCodeThread()] }), procDir: root,
    findPrograms: async () => null, ...options });
  let lookups = 0;
  const findRune = async () => { lookups += 1; return 'opencode-rune-dev'; };
  const first = await load({ findRune });
  assert.deepEqual([lookups, first.threads[0].canOpen, first.threads[0].opensInRune], [1, true, true]);
  const kept = await load({ findRune });
  assert.deepEqual([lookups, kept.threads[0].canOpen, kept.threads[0].opensInRune], [2, true, true]);
  // No local OpenCode row: no lookup.
  lookups = 0;
  await load({ findRune, loadOpenCode: async () => ({ threads: [] }) });
  assert.equal(lookups, 0);
  // The engine cache (not the injected lookup) reads once: a new install shows only after a source change clears it.
  invalidateOpenCodeRune();
  const env = { XDG_DATA_HOME: root };
  const before = await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up', readDir, readFile });
  assert.equal(before, 'opencode-rune-dev');
  await desktopFile(t, root, 'stable', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  assert.equal(await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up', readDir, readFile }), 'opencode-rune-dev');
  invalidateOpenCodeRune();
  assert.equal(await cachedOpenCodeRuneHandler({ platform: 'linux', env, homeDir: '/made-up', readDir, readFile }), 'opencode-rune-stable');
  invalidateOpenCodeRune();
});

test('the open runs xdg-open with exactly the link as one argv item, and refuses every other link', async () => {
  const row = openCodeThread('ses_open');
  for (const [scheme, link] of [['opencode-rune', 'opencode-rune://session?id=ses_open'],
    ['opencode-rune-stable', 'opencode-rune-stable://session?id=ses_open'],
    ['opencode-rune-dev', 'opencode-rune-dev://session?id=ses_open'], ['opencode-rune-beta', 'opencode-rune-beta://session?id=ses_open']]) {
    const calls = [];
    const result = await openThreadInRune(row, { scheme, platform: 'linux', runCommand: async (...args) => calls.push(args) });
    assert.deepEqual([result.opened, result.method], [true, 'opencode-rune']);
    assert.deepEqual(calls, [['xdg-open', [link], { timeout: 5000 }]]);
  }
  // A percent-encoded ID stays one argv item.
  const calls = [];
  await openThreadInRune({ ...row, externalId: 'a b/c' }, { scheme: 'opencode-rune', platform: 'linux', runCommand: async (...args) => calls.push(args) });
  assert.deepEqual(calls, [['xdg-open', ['opencode-rune://session?id=a%20b%2Fc'], { timeout: 5000 }]]);
  // The opener's scheme allowlist is exactly the four Rune schemes: another scheme, no scheme, an ID that makes no link.
  for (const [badScheme, id] of [['opencode', 'ses_a'], ['', 'ses_a'], [null, 'ses_a'], ['opencode-rune', ''], ['opencode-rune', 'a'.repeat(257)]]) {
    let count = 0;
    await assert.rejects(openThreadInRune({ ...row, externalId: id }, { scheme: badScheme, platform: 'linux', runCommand: async () => { count += 1; } }),
      { message: 'OpenCode cannot open one session from a link.' });
    assert.equal(count, 0);
  }
  // A row with no Rune flag keeps the old refusal and runs nothing.
  let count = 0;
  await assert.rejects(openSwitchboardThread({ ...openCodeThread('ses_one'), canOpen: false }, { runCommand: async () => { count += 1; },
    findPrograms: async () => null, findRune: async () => 'opencode-rune' }), { message: 'OpenCode cannot open one session from a link.' });
  assert.equal(count, 0);
  // Darwin and win32 keep their opener rules for a Rune link: `open`, and the Windows start line.
  const mac = [];
  await openThreadInRune(row, { scheme: 'opencode-rune', platform: 'darwin', runCommand: async (...args) => mac.push(args) });
  assert.deepEqual(mac, [['open', ['opencode-rune://session?id=ses_open'], { timeout: 5000 }]]);
  const windows = [];
  await openThreadInRune(row, { scheme: 'opencode-rune', platform: 'win32', runCommand: async (...args) => windows.push(args) });
  assert.deepEqual(windows, [['cmd', ['/c', 'start', '', 'opencode-rune://session?id=ses_open'], { timeout: 5000 }]]);
});

test('openSwitchboardThread opens a Rune row through the handler and keeps the kitty path first', async (t) => {
  const procDir = await temp(t);
  const row = buildSwitchboardDashboard([openCodeThread('ses_open', { cwd: procDir })], [], now, undefined, new Map(), null, null,
    'opencode-rune').threads[0];
  const calls = [];
  const result = await openSwitchboardThread(row, { platform: 'linux', procDir, findPrograms: async () => null, findRune: async () => 'opencode-rune',
    runCommand: async (...args) => calls.push(args) });
  assert.deepEqual([result.opened, result.method], [true, 'opencode-rune']);
  assert.deepEqual(calls, [['xdg-open', ['opencode-rune://session?id=ses_open'], { timeout: 5000 }]]);
  // The handler is looked up again: after a Rune uninstall the open is refused and nothing runs.
  calls.length = 0;
  await assert.rejects(openSwitchboardThread(row, { platform: 'linux', procDir, findPrograms: async () => null, findRune: async () => '',
    runCommand: async (...args) => calls.push(args) }), { message: 'OpenCode cannot open one session from a link.' });
  assert.deepEqual(calls, []);
  // A row that opens in kitty keeps the kitty path, and takes no Rune link.
  const kittyRow = buildSwitchboardDashboard([openCodeThread('ses_open', { cwd: procDir })], [], now, undefined, new Map(), null,
    { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }, 'opencode-rune').threads[0];
  const spawns = [];
  const spawn = (command, args, options) => {
    spawns.push([command, args, options]);
    const child = { once: (event, fn) => { if (event === 'spawn') fn(); return child; }, unref: () => {} };
    return child;
  };
  const kitty = await openSwitchboardThread(kittyRow, { platform: 'linux', procDir, findPrograms: async () => ({ kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }),
    findRune: async () => 'opencode-rune', spawn, exec: async () => { throw new Error('no kitty here'); }, runCommand: async (...args) => calls.push(args) });
  assert.deepEqual(kitty.method, 'opencode-kitty');
  assert.deepEqual(calls, []);
  assert.deepEqual(spawns, [['/usr/bin/kitty', ['--directory', procDir, '/usr/bin/opencode', '--session', 'ses_open'], { detached: true, stdio: 'ignore' }]]);
});

test('a member OpenCode row never gets canOpen or the Rune flag', () => {
  const local = buildSwitchboardDashboard([openCodeThread()], [], now, { machineId: 'a'.repeat(16), machineName: 'engine-a' },
    new Map(), null, null, 'opencode-rune');
  const exported = exportLocalSessions(local, { machineId: 'a'.repeat(16), name: 'engine-a' }, now);
  const member = { machineId: 'b'.repeat(16), name: 'engine-b', certFingerprint: 'b'.repeat(64) };
  const sessions = validExport(JSON.parse(JSON.stringify({ api: 1, machineId: member.machineId, name: member.name, generatedAtMs: now,
    refreshIntervalMs: 5000, rows: exported.rows, keys: {}, incoming: [] })), member);
  const merged = { threads: [] };
  mergePeerRows(merged, [{ member, online: true, lastOkAtMs: now, sessions }], { machineId: 'a'.repeat(16) });
  const remote = merged.threads.find((row) => row.provider === 'opencode');
  assert.deepEqual([remote.remote, remote.canOpen, 'opensInRune' in remote, remote.appDeepLink], [true, false, false, '']);
  // The export itself has no canOpen, no appDeepLink, and no opensInRune.
  assert.equal('canOpen' in exported.rows[0], false);
  assert.equal('appDeepLink' in exported.rows[0], false);
  assert.equal('opensInRune' in exported.rows[0], false);
});

test('a Codex row keeps its own opener with no Rune change', async () => {
  const calls = [];
  const thread = { id: 'x', provider: 'codex', appDeepLink: 'codex://threads/00000000-0000-4000-8000-000000000000' };
  await openThreadInCodex(thread, { platform: 'linux', runCommand: async (...args) => calls.push(args) });
  assert.deepEqual(calls, [['xdg-open', [thread.appDeepLink], { timeout: 5000 }]]);
});
