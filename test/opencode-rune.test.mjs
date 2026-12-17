import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { openCodeRuneSessions, cachedOpenCodeRuneHandler, findOpenCodeRuneHandler, invalidateOpenCodeRune, isOpenCodeRuneLink, openCodeRuneLink,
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
// XDG_DATA_DIRS is a ':' list, so on the Windows CI it can name a temp folder only without its drive ('C:'); the readers put the
// temp drive back. On Linux the root is '/' and both are no-ops.
const tempRoot = path.parse(os.tmpdir()).root;
const withoutDrive = (dir) => path.sep + path.relative(tempRoot, dir);
const readDir = (folder) => import('node:fs/promises').then(({ readdir }) => readdir(path.resolve(tempRoot, folder)));
const readFile = (file) => import('node:fs/promises').then(({ readFile: read }) => read(path.resolve(tempRoot, file), 'utf8'));

// Detection with made-up application folders only: no real folder and no real user data.
const detect = (env) => findOpenCodeRuneHandler({ env, homeDir: '/made-up/home', platform: 'linux', readDir, readFile });

// The one extra line that the desktop file of the official OpenCode app (its dev channel) needs for the scheme `opencode`.
const officialApp = 'StartupWMClass=ai.opencode.desktop.dev\n';

test('detection finds each app scheme, prefers the official app, then stable, beta, dev, local, and reads XDG_DATA_DIRS', async (t) => {
  const home = await temp(t);
  const system = await temp(t, 'asb-rune-system-');
  await desktopFile(t, path.join(home, 'data'), 'rune', 'MimeType=x-scheme-handler/opencode-rune;');
  assert.equal(await detect({ XDG_DATA_HOME: path.join(home, 'data'), XDG_DATA_DIRS: withoutDrive(system) }), 'opencode-rune');
  // Each scheme alone, then all five together: the preference order is the official app, stable, beta, dev, local.
  const windowClass = (scheme) => (scheme === 'opencode' ? officialApp : '');
  for (const scheme of RUNE_SCHEMES) {
    const root = await temp(t);
    await desktopFile(t, root, 'rune', `MimeType=x-scheme-handler/${scheme};`, windowClass(scheme));
    assert.equal(await detect({ XDG_DATA_HOME: root }), scheme);
  }
  const all = await temp(t);
  for (const scheme of RUNE_SCHEMES) await desktopFile(t, all, scheme, `MimeType=x-scheme-handler/${scheme};`, windowClass(scheme));
  assert.equal(await detect({ XDG_DATA_HOME: all }), 'opencode');
  // Without the official app, stable is first.
  await rm(path.join(all, 'applications', 'opencode.desktop'));
  assert.equal(await detect({ XDG_DATA_HOME: all }), 'opencode-rune-stable');
  // A scheme only in XDG_DATA_DIRS counts, with the default joined folder.
  await desktopFile(t, system, 'system-rune', 'MimeType=x-scheme-handler/opencode-rune-beta;');
  assert.equal(await detect({ XDG_DATA_HOME: path.join(home, 'empty'), XDG_DATA_DIRS: withoutDrive(system) }), 'opencode-rune-beta');
  assert.deepEqual(RUNE_SCHEMES, ['opencode', 'opencode-rune-stable', 'opencode-rune-beta', 'opencode-rune', 'opencode-rune-dev']);
});

test('the scheme opencode counts only with the window class of the official app, and the Rune schemes need none', async (t) => {
  // The dev channel and the stable channel of the official app.
  for (const windowClass of ['ai.opencode.desktop.dev', 'ai.opencode.desktop']) {
    const root = await temp(t);
    await desktopFile(t, root, 'opencode', 'MimeType=x-scheme-handler/opencode;', `StartupWMClass=${windowClass}\n`);
    assert.equal(await detect({ XDG_DATA_HOME: root }), 'opencode', windowClass);
  }
  // Another app can claim the generic scheme: no window class, another class, and near misses give no handler.
  for (const extra of ['', 'StartupWMClass=other.app\n', 'StartupWMClass=ai.opencode.desktopx\n', 'StartupWMClass=ai.opencode.desktop.\n',
    'StartupWMClass=ai.opencode.desktop.dev.x\n', 'StartupWMClass=xai.opencode.desktop\n', 'Comment=StartupWMClass=ai.opencode.desktop\n']) {
    const root = await temp(t);
    await desktopFile(t, root, 'opencode', 'MimeType=x-scheme-handler/opencode;', extra);
    assert.equal(await detect({ XDG_DATA_HOME: root }), '', JSON.stringify(extra));
  }
  // The window class does not rescue a Hidden file.
  const hidden = await temp(t);
  await desktopFile(t, hidden, 'opencode', 'MimeType=x-scheme-handler/opencode;', 'StartupWMClass=ai.opencode.desktop\nHidden=true\n');
  assert.equal(await detect({ XDG_DATA_HOME: hidden }), '');
  // A Rune scheme keeps its rule: no window class check, so another class does not matter.
  const rune = await temp(t);
  await desktopFile(t, rune, 'rune', 'MimeType=x-scheme-handler/opencode-rune-dev;', 'StartupWMClass=other.app\n');
  assert.equal(await detect({ XDG_DATA_HOME: rune }), 'opencode-rune-dev');
  // A generic claim does not hide a Rune scheme that the same file registers.
  const same = await temp(t);
  await desktopFile(t, same, 'both', 'MimeType=x-scheme-handler/opencode;x-scheme-handler/opencode-rune-beta;');
  assert.equal(await detect({ XDG_DATA_HOME: same }), 'opencode-rune-beta');
  // The official app and a Rune scheme both installed: the official app wins. A generic claim of another app does not outrank Rune.
  const both = await temp(t);
  await desktopFile(t, both, 'opencode-dev', 'MimeType=x-scheme-handler/opencode;', officialApp);
  await desktopFile(t, both, 'rune', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  assert.equal(await detect({ XDG_DATA_HOME: both }), 'opencode');
  const other = await temp(t);
  await desktopFile(t, other, 'other', 'MimeType=x-scheme-handler/opencode;', 'StartupWMClass=other.app\n');
  await desktopFile(t, other, 'rune', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  assert.equal(await detect({ XDG_DATA_HOME: other }), 'opencode-rune-stable');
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

test('the handler is cached for 60 s, the clock expires it, and the source checks clear the cache', async (t) => {
  const root = await temp(t);
  const env = { XDG_DATA_HOME: root };
  const clock = (nowMs) => cachedOpenCodeRuneHandler({ platform: 'linux', nowMs, env, homeDir: '/made-up/home', readDir, readFile });
  invalidateOpenCodeRune();
  assert.equal(await clock(0), '');
  await desktopFile(t, root, 'rune', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  // The cached miss holds for the 60 s: the new install shows only after the TTL, with a readdir pass each 60 s at most.
  assert.equal(await clock(59_999), '');
  assert.equal(await clock(60_000), 'opencode-rune-stable');
  // A cached hit also expires: a removed handler shows within a minute.
  await rm(path.join(root, 'applications'), { recursive: true, force: true });
  assert.equal(await clock(119_999), 'opencode-rune-stable');
  assert.equal(await clock(120_000), '');
  // The source checks clear it at once, whatever the clock.
  await desktopFile(t, root, 'rune', 'MimeType=x-scheme-handler/opencode-rune-dev;');
  assert.equal(await clock(120_001), '');
  invalidateOpenCodeRune();
  assert.equal(await clock(120_001), 'opencode-rune-dev');
  invalidateOpenCodeRune();
});

test('a link needs an OpenCode app scheme, 1 to 256 UTF-8 bytes, no control character, and a well-formed ID, and the ID is percent-encoded', () => {
  assert.equal(openCodeRuneLink('opencode', 'ses_x'), 'opencode://session?id=ses_x');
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
  // No ID, a control character, a lone surrogate, and a scheme that is not an OpenCode app scheme give no link.
  for (const id of ['', '\u0000', 'ses\nabc', 'ses\tabc', '\u007f', '\ud800', 42, null]) assert.equal(openCodeRuneLink('opencode-rune', id), '', JSON.stringify(id));
  for (const id of ['', '\u0000', 'a'.repeat(257)]) assert.equal(openCodeRuneLink('opencode', id), '', JSON.stringify(id));
  for (const scheme of ['opencodex', 'opencode-rune-x', 'opencode-x', 'rune', '', null, 'OPENCODE-RUNE', 'OPENCODE']) assert.equal(openCodeRuneLink(scheme, 'ses_a'), '', String(scheme));
  // Only the canonical link of this ID passes.
  assert.equal(isOpenCodeRuneLink('opencode-rune://session?id=ses_a', 'ses_a'), true);
  assert.equal(isOpenCodeRuneLink('opencode://session?id=ses_x', 'ses_x'), true);
  for (const [link, id] of [['opencode-rune://session?id=ses_b', 'ses_a'], ['opencode-rune://session?id=ses_a', 'ses_b'],
    ['opencode-rune://session?id=ses%5Fa', 'ses_a'], ['opencode-rune://session/id=ses_a', 'ses_a'], ['https://session?id=ses_a', 'ses_a'],
    ['opencode-rune://session?id=ses_a&x=1', 'ses_a'], ['', ''], [null, null],
    ['opencodex://session?id=ses_x', 'ses_x'], ['opencode-rune-x://session?id=ses_x', 'ses_x'], ['opencode://session?id=ses_y', 'ses_x'],
    ['opencode://session?id=ses_x&x=1', 'ses_x'], ['opencode:session?id=ses_x', 'ses_x'], ['OPENCODE://session?id=ses_x', 'ses_x']]) {
    assert.equal(isOpenCodeRuneLink(link, id), false, String(link));
  }
});

const openCodeThread = (id = 'ses_one', extra = {}) => ({ id, externalId: id, provider: 'opencode', source: 'opencode-db', title: id,
  cwd: '/made-up/work', createdAtMs: now - 60_000, updatedAtMs: now - 1_000, lifecycleRunning: false, ...extra });

test('live Rune windows contribute sessions independently, with an absolute data home or the default', { skip: process.platform !== 'linux' }, async (t) => {
  const procDir = await temp(t);
  const dataHome = path.join(procDir, '.local', 'share');
  const dir = path.join(dataHome, 'rune-opencode');
  await mkdir(dir, { recursive: true });
  const options = { procDir, homeDir: procDir, env: { XDG_DATA_HOME: dataHome }, platform: 'linux', nowMs: now };
  const scan = async () => {
    options.nowMs += 5000;
    return [...await openCodeRuneSessions(options)];
  };
  const db = new DatabaseSync(path.join(dir, 'opencode.sqlite'));
  t.after(() => db.close());
  await mkdir(path.join(procDir, '42'));
  const comm = path.join(procDir, '42', 'comm');
  await writeFile(comm, 'opencode-rune\n');
  assert.deepEqual(await scan(), []);
  db.exec('CREATE TABLE state(name TEXT, key TEXT, value TEXT, PRIMARY KEY(name,key))');
  const put = db.prepare('INSERT OR REPLACE INTO state VALUES(?,?,?)');
  const setWindows = (value) => put.run('opencode.settings', 'windowIds', value);
  const setUrl = (value) => put.run('opencode.window.ab12.dat', 'lastActiveUrl', value);
  put.run('opencode.window.ab12.dat', 'prompt-history', '"/session/ses_wrong"');
  setWindows('["ab12"]');
  setUrl('"/server/example/session/ses_one"');
  assert.deepEqual(await scan(), ['ses_one']);
  const board = await loadSwitchboardDashboard({ ...options, sources: [{ id: 'opencode', provider: 'opencode', label: 'OpenCode', enabled: true, builtin: true, dataDir: dir }],
    loadOpenCode: async () => ({ threads: [openCodeThread(), openCodeThread('ses_two')] }), findRune: async () => 'opencode-rune',
    findPrograms: async () => ({ kitty: '/fake/kitty', opencode: '/fake/opencode' }) });
  const [active, choice] = board.threads.sort((a, b) => a.id.localeCompare(b.id));
  assert.deepEqual([active.inRune, active.opensInRune, active.openChoice], [true, true, undefined]);
  assert.deepEqual([choice.inRune, choice.opensInRune, choice.openChoice], [undefined, true, true]);
  await writeFile(comm, 'other');
  assert.deepEqual([...await openCodeRuneSessions(options)], ['ses_one']);
  assert.deepEqual(await scan(), []);
  await writeFile(comm, 'opencode-rune');
  options.env.XDG_DATA_HOME = 'relative';
  assert.deepEqual(await scan(), ['ses_one']);
  setWindows('["ab12","other"]');
  assert.deepEqual(await scan(), ['ses_one']);
  for (const value of ['"/server/x/home"', 'bad', null, '42', JSON.stringify('x'.repeat(4096) + '/session/ses_two')]) {
    put.run('opencode.window.other.dat', 'lastActiveUrl', value);
    assert.deepEqual(await scan(), ['ses_one']);
  }
  for (const value of ['bad', '["bad-id"]', JSON.stringify(Array(17).fill('ab12'))]) {
    setWindows(value);
    assert.deepEqual(await scan(), []);
  }
  setWindows('["ab12"]');
  for (const value of ['bad', '"/session/ses_one?x"', JSON.stringify('a'.repeat(4096) + '/session/ses_one')]) {
    setUrl(value);
    assert.deepEqual(await scan(), []);
  }
});

// A made-up UI store of one app folder whose one window shows `id`.
function appStore(dataHome, folder, id) {
  return mkdir(path.join(dataHome, folder), { recursive: true }).then(() => {
    const db = new DatabaseSync(path.join(dataHome, folder, 'opencode.sqlite'));
    db.exec('CREATE TABLE state(name TEXT, key TEXT, value TEXT, PRIMARY KEY(name,key))');
    db.prepare('INSERT INTO state VALUES(?,?,?)').run('opencode.settings', 'windowIds', '["w1"]');
    db.prepare('INSERT INTO state VALUES(?,?,?)').run('opencode.window.w1.dat', 'lastActiveUrl', JSON.stringify(`/server/eA/session/${id}`));
    db.close();
  });
}

// A made-up process: an exe link and a comm file under the fake proc folder.
async function fakeProcess(procDir, pid, { exe, comm = 'other\n' } = {}) {
  await mkdir(path.join(procDir, pid), { recursive: true });
  await writeFile(path.join(procDir, pid, 'comm'), comm);
  if (exe) await symlink(exe, path.join(procDir, pid, 'exe'));
}

test('the official app counts only with its bundled CLI beside it, and each running app adds its own store', { skip: process.platform !== 'linux' }, async (t) => {
  const tmp = await temp(t);
  const dataHome = path.join(tmp, 'data');
  for (const [folder, id] of [['rune-opencode.stable', 'ses_stable'], ['rune-opencode', 'ses_dev']]) await appStore(dataHome, folder, id);
  const root = path.join(tmp, 'root');
  await mkdir(path.join(root, 'bin'), { recursive: true });
  let clock = now;
  const scan = async (procDir) => [...await openCodeRuneSessions({ procDir, homeDir: tmp, env: { XDG_DATA_HOME: dataHome }, platform: 'linux', nowMs: clock += 5000 })].sort();
  const procs = async (name) => {
    const dir = path.join(tmp, name);
    await mkdir(dir);
    return dir;
  };
  // The standalone CLI: the same exe path, but no `share/opencode/opencode-cli`.
  const standalone = await procs('proc-standalone');
  await fakeProcess(standalone, '50', { exe: path.join(root, 'bin', 'opencode') });
  assert.deepEqual(await scan(standalone), []);
  // The background server of the app outlives the window and never counts.
  const server = await procs('proc-server');
  await fakeProcess(server, '51', { exe: path.join(dataHome, 'rune-opencode.stable', 'cli', 'x', 'opencode-cli'), comm: 'opencode-cli\n' });
  assert.deepEqual(await scan(server), []);
  // The stable app with its bundled CLI reads `rune-opencode.stable`.
  await mkdir(path.join(root, 'share', 'opencode'), { recursive: true });
  await writeFile(path.join(root, 'share', 'opencode', 'opencode-cli'), '');
  const stable = await procs('proc-stable');
  await fakeProcess(stable, '50', { exe: path.join(root, 'bin', 'opencode') });
  assert.deepEqual(await scan(stable), ['ses_stable']);
  // A replaced binary (`(deleted)` link) still counts.
  const deleted = await procs('proc-deleted');
  await fakeProcess(deleted, '52', { exe: `${path.join(root, 'bin', 'opencode')} (deleted)` });
  assert.deepEqual(await scan(deleted), ['ses_stable']);
  // The dev slug reads `rune-opencode`.
  await mkdir(path.join(root, 'share', 'opencode-dev'), { recursive: true });
  await writeFile(path.join(root, 'share', 'opencode-dev', 'opencode-cli'), '');
  const dev = await procs('proc-dev');
  await fakeProcess(dev, '53', { exe: path.join(root, 'bin', 'opencode-dev') });
  assert.deepEqual(await scan(dev), ['ses_dev']);
  // The stable app and the old Rune (comm) both live: the union of both stores.
  const both = await procs('proc-both');
  await fakeProcess(both, '50', { exe: path.join(root, 'bin', 'opencode') });
  await fakeProcess(both, '60', { comm: 'opencode-rune\n' });
  assert.deepEqual(await scan(both), ['ses_dev', 'ses_stable']);
  // A broken stable store gives no IDs for that store only.
  await writeFile(path.join(dataHome, 'rune-opencode.stable', 'opencode.sqlite'), 'not a database');
  assert.deepEqual(await scan(both), ['ses_dev']);
});

test('a local OpenCode row opens in Rune, or in kitty only when it runs in a terminal now or Rune cannot open it', () => {
  const build = (extra, runeScheme, programs = null) => buildSwitchboardDashboard([openCodeThread('ses_one', extra)], [], now, undefined,
    new Map(), null, programs, runeScheme).threads[0];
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
  const programs = { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' };
  // b: a local row that does not run in a terminal now opens in Rune, even with kitty and opencode on PATH.
  const rune = build({}, 'opencode-rune', programs);
  assert.deepEqual([rune.canOpen, rune.opensInRune, 'opensInKitty' in rune], [true, true, false]);
  assert.equal(rune.openChoice, true);
  // a: a row with a live terminal keeps today's kitty path and takes no Rune flag.
  const terminal = build({ inTerminal: true }, 'opencode-rune', programs);
  assert.deepEqual([terminal.canOpen, terminal.opensInKitty, 'opensInRune' in terminal], [true, true, false]);
  // The same row flips from b to a when a live TUI starts.
  assert.deepEqual([build({}, 'opencode-rune', programs).opensInRune, build({ inTerminal: true }, 'opencode-rune', programs).opensInKitty], [true, true]);
  // c: with no Rune handler, a local row opens in a new kitty window.
  const kitty = build({}, null, programs);
  assert.deepEqual([kitty.canOpen, kitty.opensInKitty, 'opensInRune' in kitty], [true, true, false]);
  // c: with a handler but a relative folder, the row has only the Rune path; without either program it has only Rune too.
  const noFolder = build({ cwd: 'relative' }, 'opencode-rune', programs);
  assert.deepEqual([noFolder.canOpen, 'opensInKitty' in noFolder, noFolder.opensInRune], [true, false, true]);
  const noPrograms = build({}, 'opencode-rune', null);
  assert.deepEqual([noPrograms.canOpen, 'opensInKitty' in noPrograms, noPrograms.opensInRune], [true, false, true]);
  // A kitty row with an archive flag falls back to Rune; a terminal row without an absolute folder takes the Rune path too.
  const archivedTerminal = build({ inTerminal: true, archived: true }, 'opencode-rune', programs);
  assert.deepEqual([archivedTerminal.opensInRune, 'opensInKitty' in archivedTerminal], [true, false]);
  const terminalNoFolder = build({ inTerminal: true, cwd: 'relative' }, 'opencode-rune', programs);
  assert.deepEqual([terminalNoFolder.canOpen, 'opensInKitty' in terminalNoFolder, terminalNoFolder.opensInRune], [true, false, true]);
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
  // The engine cache (not the injected lookup) reads once per 60 s: a new install shows after the TTL, not on a source change only.
  invalidateOpenCodeRune();
  const env = { XDG_DATA_HOME: root };
  const clock = (nowMs) => cachedOpenCodeRuneHandler({ platform: 'linux', nowMs, env, homeDir: '/made-up', readDir, readFile });
  assert.equal(await clock(0), 'opencode-rune-dev');
  await desktopFile(t, root, 'stable', 'MimeType=x-scheme-handler/opencode-rune-stable;');
  assert.equal(await clock(59_999), 'opencode-rune-dev');
  assert.equal(await clock(60_000), 'opencode-rune-stable');
  invalidateOpenCodeRune();
});

test('the open runs xdg-open with exactly the link as one argv item, and refuses every other link', async () => {
  const row = openCodeThread('ses_open');
  for (const [scheme, link] of [['opencode', 'opencode://session?id=ses_open'], ['opencode-rune', 'opencode-rune://session?id=ses_open'],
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
  // The opener's scheme allowlist is exactly the official app scheme and the four Rune schemes: another scheme, no scheme, an ID that makes no link.
  for (const [badScheme, id] of [['opencodex', 'ses_a'], ['opencode-rune-x', 'ses_a'], ['', 'ses_a'], [null, 'ses_a'], ['opencode-rune', ''],
    ['opencode-rune', 'a'.repeat(257)], ['opencode', '']]) {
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

test('openSwitchboardThread opens a Rune row through the handler, a terminal row in kitty, and a Rune row in kitty only without a handler', async (t) => {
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
  const spawns = [];
  const spawn = (command, args, options) => {
    spawns.push([command, args, options]);
    const child = { once: (event, fn) => { if (event === 'spawn') fn(); return child; }, unref: () => {} };
    return child;
  };
  const openOptions = { platform: 'linux', procDir, findPrograms: async () => ({ kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }),
    findRune: async () => 'opencode-rune', spawn, exec: async () => { throw new Error('no kitty here'); }, runCommand: async (...args) => calls.push(args) };
  // b: with kitty and opencode on PATH, a row that does not run in a terminal now still opens in Rune.
  const built = (extra) => buildSwitchboardDashboard([openCodeThread('ses_open', { cwd: procDir, ...extra })], [], now, undefined, new Map(),
    null, { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }, 'opencode-rune').threads[0];
  const rune = await openSwitchboardThread(built({}), openOptions);
  assert.deepEqual([rune.method, calls.length, spawns.length], ['opencode-rune', 1, 0]);
  assert.equal((await openSwitchboardThread(built({}), { ...openOptions, via: 'cli' })).method, 'opencode-kitty');
  assert.equal(spawns.length, 1);
  spawns.length = 0;
  assert.equal((await openSwitchboardThread(built({}), { ...openOptions, via: 'rune' })).method, 'opencode-rune');
  await assert.rejects(openSwitchboardThread(built({ inRune: true }), { ...openOptions, via: 'cli' }), /cannot open/);
  await assert.rejects(openSwitchboardThread(built({ inTerminal: true }), { ...openOptions, via: 'rune' }), /cannot open/);
  // a: a row with a live terminal keeps today's kitty path, and takes no Rune link.
  calls.length = 0;
  const kitty = await openSwitchboardThread(built({ inTerminal: true }), openOptions);
  assert.deepEqual(kitty.method, 'opencode-kitty');
  assert.deepEqual(calls, []);
  assert.deepEqual(spawns, [['/usr/bin/kitty', ['--directory', procDir, '/usr/bin/opencode', '--session', 'ses_open'], { detached: true, stdio: 'ignore' }]]);
  // c: with no Rune handler, the row opens in a new kitty window.
  spawns.length = 0;
  const noHandlerRow = buildSwitchboardDashboard([openCodeThread('ses_open', { cwd: procDir })], [], now, undefined, new Map(), null,
    { kitty: '/usr/bin/kitty', opencode: '/usr/bin/opencode' }, null).threads[0];
  const noHandler = await openSwitchboardThread(noHandlerRow, { ...openOptions, findRune: async () => '' });
  assert.deepEqual([noHandler.method, spawns.length], ['opencode-kitty', 1]);
});


test('a member OpenCode row never gets canOpen or the Rune flag', () => {
  const local = buildSwitchboardDashboard([openCodeThread(), openCodeThread('ses_two', { inRune: true })], [], now,
    { machineId: 'a'.repeat(16), machineName: 'engine-a' }, new Map(), null, { kitty: '/fake/kitty', opencode: '/fake/opencode' }, 'opencode-rune');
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
  assert.ok(exported.rows.every((row) => !('inRune' in row) && !('openChoice' in row)));
});

test('a Codex row keeps its own opener with no Rune change', async () => {
  const calls = [];
  const thread = { id: 'x', provider: 'codex', appDeepLink: 'codex://threads/00000000-0000-4000-8000-000000000000' };
  await openThreadInCodex(thread, { platform: 'linux', runCommand: async (...args) => calls.push(args) });
  assert.deepEqual(calls, [['xdg-open', [thread.appDeepLink], { timeout: 5000 }]]);
});
