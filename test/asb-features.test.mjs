import assert from 'node:assert/strict';
import { access, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { Readable } from 'node:stream';
import { addDefaultFeatures, featureContext, main, runPostinstall } from '../scripts/asb-features.mjs';
import { PANEL_UUID } from '../scripts/asb-package.mjs';
import { groupPath } from '../src/machine-group.mjs';
import { main as setup } from '../scripts/asb-setup.mjs';

const ids = ['bridge', 'phone', 'phone-answers', 'agy-sessions', 'pi-sessions', 'panel', 'group', 'connector'];
const none = { codex: [], claude: { detected: false }, opencode: { detected: false } };
const installed = { agy: { registered: true }, pi: { detected: true, extension: 'current', directory: '/pi' }, codex: [{ home: '/fake', plugin: { installed: true } }], claude: { detected: true, home: '/claude', skill: 'modified' },
  opencode: { detected: true, config: '/open', plugin: 'ok' } };

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-features-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, USERPROFILE: home, XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_DATA_HOME: path.join(home, 'data'), XDG_RUNTIME_DIR: path.join(home, 'run'), CLAUDE_CONFIG_DIR: path.join(home, '.claude') };
  const config = path.join(env.XDG_CONFIG_HOME, 'asb');
  await mkdir(config, { recursive: true });
  const save = (name, value) => writeFile(path.join(config, `${name}.json`), JSON.stringify(value));
  const calls = [], out = [], err = [];
  const states = { claude: 'not found', codex: 'not found', agy: 'not installed' };
  const hook = (name) => async (args, { log }) => {
    calls.push([name, ...args]);
    if (args[0] === 'status') log(JSON.stringify({ targets: [{ kind: 'hooks', state: states[name] }] }));
    else log(`${name}: ${args[0] === 'install' ? 'installed' : 'removed'}`);
    return 0;
  };
  let extensions = "['other']";
  const options = { env, platform: 'linux', print: (line) => out.push(line), printError: (line) => err.push(line),
    doctor: async () => ({ system: { name: 'Test', family: 'test' }, checks: [], advice: [] }),
    installService: async (args) => { calls.push(['service', ...args]); return 0; }, find: async () => null,
    agyStatus: () => options.bridgeStatus().agy || { registered: false },
    bridgeStatus: () => none, bridgeInstall: (args) => { calls.push(['install', args]); return {}; },
    bridgeUninstall: (args) => { calls.push(['uninstall', args]); return { codex: [] }; },
    groupMain: (args) => { calls.push(args); return 0; }, claudeHook: hook('claude'), codexHook: hook('codex'), agyHookSetup: hook('agy'),
    execFile: async (file, args) => {
      calls.push([file, ...args]);
      if (file === 'gnome-shell') return { stdout: 'GNOME Shell 46.2' };
      if (args[0] === 'set') extensions = args.at(-1);
      return { stdout: extensions };
    } };
  const run = async (args, expected = 0) => {
    out.length = err.length = 0;
    assert.equal(await main([...args, '--json'], options), expected, out.join('\n'));
    assert.equal(out.length, 1);
    assert.deepEqual(err, []);
    return JSON.parse(out[0]);
  };
  const allOn = async () => {
    await mkdir(path.join(home, '.gemini'));
    states.claude = states.codex = states.agy = 'installed';
    options.bridgeStatus = () => installed;
    extensions = `['${PANEL_UUID}']`;
    await save('phone', { enabled: true, bindAddresses: ['192.168.1.1', '10.0.0.1'] });
    await save('connector', { schema: 2, publicUrl: 'https://private.invalid', connectors: { a: { token: 'private-token', secret: 'private-secret' }, b: {} } });
    const self = { machineId: 'a'.repeat(16), name: 'desk' };
    await save('group', { schema: 1, groupId: 'b'.repeat(16), self, phones: [], removed: [], removedPhones: [],
      members: [{ ...self, certFingerprint: 'a'.repeat(64), port: 4630, addresses: [{ kind: 'lan', address: '192.168.1.1' }], addedBy: self.machineId, addedAtMs: 1 }] });
  };
  return { options, save, states, calls, run, allOn, config, out, err,
    extension: path.join(env.XDG_DATA_HOME, 'gnome-shell/extensions', PANEL_UUID) };
}

test('list uses the existing stores and exposes only display fields', async (t) => {
  const { run, options, states, allOn, save, out } = await fixture(t);
  const empty = (await run([])).features;
  assert.deepEqual(empty.map((row) => row.id), ids);
  assert.deepEqual(empty.map((row) => row.switch), [false, false, true, true, true, true, false, false]);
  assert.deepEqual(empty.map((row) => row.page), ['profiles', 'phone', 'phone', null, null, null, 'machines', 'ai-accounts']);
  assert.equal(empty[4].name, 'Pi sessions');
  assert.equal(empty[7].name, 'AI accounts');
  assert.deepEqual(empty.map((row) => row.state), ['unavailable', 'off', 'unavailable', 'unavailable', 'unavailable', 'off', 'off', 'off']);
  assert.equal(empty[4].detail, 'Pi is not installed.');
  await allOn();
  const rows = (await run(['list'])).features;
  assert.ok(rows.every((row) => row.state === 'on'));
  assert.doesNotMatch(out[0], /private|token|secret|https|\/fake/);
  assert.equal(rows[1].detail, 'On for 192.168.1.1, 10.0.0.1.');
  assert.equal(rows[4].detail, 'The ASB Pi extension is installed.');
  assert.equal(rows[6].detail, '1 machine.');
  assert.equal(rows[7].detail, '2 accounts paired.');
  await save('connector', { schema: 1, deviceId: 'a', token: 'private' });
  options.bridgeStatus = () => ({ ...installed, codex: [...installed.codex, { plugin: { installed: false } }], agy: { detected: true } });
  states.claude = 'installed (questions only)';
  states.codex = 'not found';
  states.agy = 'changed';
  const partial = (await run([])).features;
  assert.deepEqual(partial.slice(0, 4).map((row) => row.state), ['partial', 'on', 'partial', 'partial']);
  assert.equal(partial[0].detail, 'Installed for Claude Code and OpenCode. Not installed for Codex.');
  assert.equal(partial[7].detail, '1 account paired.');
  options.bridgeStatus = () => ({ ...none, claude: { detected: true, skill: 'missing' } });
  states.agy = states.claude = 'not installed';
  out.length = 0;
  assert.equal(await main([], options), 0);
  assert.equal(out.length, 8);
  for (const i of [0, 2, 3]) assert.match(out[i], /: off\./);
  // A list changes nothing: an invalid group.json stays where it is.
  await save('group', { schema: 1 });
  const bytes = await readFile(groupPath(options.env));
  assert.equal((await run([])).features[6].detail, 'group.json is not valid.');
  assert.deepEqual(await readFile(groupPath(options.env)), bytes);
});

test('features validates all ids before changes and continues after a failure', async (t) => {
  const { run, options, calls, err } = await fixture(t);
  for (const args of [['add'], ['remove'], ['add', 'phone', 'bad'], ['list', 'phone'], ['--json', '--json'], ['bad']]) {
    assert.equal(await main(args, options), 2);
    assert.equal(err.at(-1), 'Usage: asb features [list] [--json] | add <id>... [--json] | remove <id>... [--json]');
  }
  assert.deepEqual(calls, []);
  const { results } = await run(['add', 'phone', 'bridge', 'group', 'connector'], 1);
  assert.deepEqual(results.map((row) => row.result), ['failed', 'unavailable', 'manual', 'manual']);
  assert.equal(results[0].detail, 'ASB is not running. Start it: asb engine start.');
  assert.equal(results[3].detail, 'Open Preferences > AI accounts, or run: asb connector pair --title <title>.');
});

test('setup never removes an existing feature and adds only the selected hooks', async (t) => {
  const { run, options, allOn, calls, out, states } = await fixture(t);
  await allOn();
  options.find = () => ({});
  for (const args of [['--yes'], ['--add', 'bridge']]) assert.equal(await setup(args, options), 0);
  assert.deepEqual(calls.filter(([, action]) => action !== 'status'), [['service', 'install'], ['service', 'install']]);
  assert.equal(await setup(['--add', 'phone-answers,agy-sessions,group,connector'], options), 0);
  assert.deepEqual(calls.filter(([, action]) => action === 'install').slice(3), [['claude', 'install'], ['codex', 'install'], ['agy', 'install']]);
  assert.match(out.join('\n'), /Machine group: On a machine/);
  assert.match(out.join('\n'), /AI accounts: Open Preferences > AI accounts, or run: asb connector pair --title <title>\./);
  states.codex = 'not found';
  calls.length = 0;
  const { results } = await run(['remove', 'phone-answers', 'agy-sessions', 'bridge', 'group', 'connector']);
  assert.deepEqual(results.map((row) => row.result), ['done', 'done', 'done', 'manual', 'manual']);
  assert.deepEqual(calls.filter(([, action]) => action !== 'status'), [['claude', 'remove'], ['agy', 'remove'], ['uninstall', { agy: true }],
    ['uninstall', { codexHomes: ['/fake'], claudeHome: '/claude', opencode: true, opencodeConfig: '/open' }]]);
});

test('phone removal keeps paired devices and uses network disable', async (t) => {
  const { run, config, calls } = await fixture(t);
  const file = path.join(config, 'phone-devices.json');
  await writeFile(file, '["paired"]\n');
  const { results } = await run(['remove', 'phone']);
  assert.deepEqual(calls, [['network', 'disable']]);
  assert.equal(results[0].detail, 'Phone access is off. Paired phones are kept.');
  assert.equal(await readFile(file, 'utf8'), '["paired"]\n');
});

test('panel preserves a user folder and other enabled extensions', async (t) => {
  const { run, extension, calls } = await fixture(t);
  await mkdir(extension, { recursive: true });
  const file = path.join(extension, 'mine');
  await writeFile(file, 'keep');
  for (const action of ['add', 'remove']) {
    assert.equal((await run([action, 'panel'])).results[0].result, 'done');
    assert.equal(await readFile(file, 'utf8'), 'keep');
  }
  assert.equal((await run(['remove', 'panel'])).results[0].result, 'unchanged');
  assert.deepEqual(calls.filter(([, action]) => action === 'set').map((call) => call.at(-1)), [`['other', '${PANEL_UUID}']`, "['other']"]);
});

test('panel on Windows is unavailable without running commands', async (t) => {
  const { options, run, calls } = await fixture(t);
  options.platform = 'win32';
  assert.deepEqual((await run(['add', 'panel'], 1)).results, [{ id: 'panel', result: 'unavailable', detail: 'Needs GNOME Shell 45 or later.' }]);
  assert.deepEqual(calls, []);
});

test('agy sessions count the hook and Linux Bridge separately', async (t) => {
  const { options, states, run, calls } = await fixture(t);
  await mkdir(path.join(options.env.HOME, '.gemini'));
  for (const registered of [false, true]) {
    options.bridgeStatus = () => ({ ...none, agy: { registered } });
    for (const hook of [false, true]) {
      states.agy = hook ? 'installed' : 'not installed';
      const rows = (await run([])).features;
      assert.equal(rows[3].state, hook !== registered ? 'partial' : hook ? 'on' : 'off');
      assert.doesNotMatch(rows[0].detail, /agy/);
    }
  }
  options.find = () => ({});
  states.agy = 'not installed';
  assert.equal(await setup(['--yes'], options), 0);
  assert.ok(calls.some(([id, action]) => id === 'agy' && action === 'install'));
  assert.ok(!calls.some(([action]) => action === 'install'));
});

for (const args of [[], ['--yes']]) test(`setup ${args[0] || 'interactive'} picks agy by default and respects remove and add`, async (t) => {
  const { options, calls, run, config, out } = await fixture(t);
  options.find = () => ({});
  const setupOnce = async () => {
    calls.length = out.length = 0;
    assert.equal(await setup(args, { ...options, input: Readable.from(['\n']), output: { write() {} } }), 0);
    return calls.filter(([id, action]) => id === 'install' || id === 'agy' && action === 'install');
  };
  assert.deepEqual(await setupOnce(), []);
  await mkdir(path.join(options.env.HOME, '.gemini'));
  assert.deepEqual(await setupOnce(), [['agy', 'install'], ['install', { agy: true }]]);
  if (!args.length) assert.ok(out.includes('  4. Antigravity CLI sessions (off, picked by default)'));
  assert.ok(out.includes('Turned on: Antigravity CLI sessions (agy found). To turn it off: asb features remove agy-sessions.'));
  await run(['remove', 'agy-sessions']);
  const file = path.join(config, 'features.json');
  assert.deepEqual(JSON.parse(await readFile(file)), { version: 1, off: ['agy-sessions'] });
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  assert.deepEqual(await setupOnce(), []);
  assert.ok(!out.some((line) => line.includes('picked by default')));
  await run(['add', 'agy-sessions']);
  assert.deepEqual(JSON.parse(await readFile(file)).off, []);
  for (const invalid of ['{', '{"version":1,"off":[true]}', '{"version":2,"off":[]}']) {
    await writeFile(file, invalid);
    assert.deepEqual(await setupOnce(), []);
    assert.equal(out.filter((line) => /^Warning: .*features.json/.test(line)).length, 1);
    assert.equal(await readFile(file, 'utf8'), invalid);
  }
});

test('a failed agy default warns without failing setup', async (t) => {
  const { options, out } = await fixture(t);
  options.find = () => ({});
  await mkdir(path.join(options.env.HOME, '.gemini'));
  options.bridgeInstall = () => { throw new Error('no bun'); };
  assert.equal(await setup(['--yes'], options), 0);
  assert.ok(out.includes('Warning: Antigravity CLI sessions: no bun'));
});

test('default features skip root before checking agy', async (t) => {
  const { options, calls, out } = await fixture(t);
  await mkdir(path.join(options.env.HOME, '.gemini'));
  const context = featureContext({ ...options, uid: 0 });
  await addDefaultFeatures(context);
  assert.deepEqual(calls, []);
  await assert.rejects(stat(context.featuresFile), { code: 'ENOENT' });
  assert.deepEqual(out, ['Skipped default features: running as root. Run asb setup --yes as your user to add them.']);
});

for (const [platform, uid] of [['linux', 1000], ['win32', undefined]]) {
  test(`default features add agy on ${platform} with uid ${uid}`, async (t) => {
    const { options, calls } = await fixture(t);
    await mkdir(path.join(options.env.HOME, '.gemini'));
    const context = featureContext({ ...options, platform, uid });
    assert.equal(context.uid, uid);
    await addDefaultFeatures(context);
    assert.ok(calls.some(([id, action]) => id === 'agy' && action === 'install'));
    assert.equal(calls.some(([id]) => id === 'install'), platform === 'linux');
  });
}

for (const step of ['makeContext', 'add']) {
  test(`global postinstall warns and exits 0 when ${step} fails`, async () => {
    const warnings = [];
    const code = await runPostinstall({ env: { npm_config_global: 'true' }, warn: (line) => warnings.push(line),
      makeContext: () => ({}), add: async () => { throw new Error('add failed'); },
      ...(step === 'makeContext' && { makeContext: () => { throw new Error('makeContext failed'); } }) });
    assert.equal(code, 0);
    assert.deepEqual(warnings, [`Warning: ASB default features: ${step} failed`]);
  });
}

test('pi sessions: not available without pi, on by default, an update names the folder once, and an explicit off stays', async (t) => {
  const { options, calls, run, config, out } = await fixture(t);
  options.find = () => ({});
  let pi = { detected: false, extension: 'missing', directory: '/home/test/.pi/agent/extensions/asb-bridge' };
  options.piStatus = async () => pi;
  options.bridgeStatus = () => ({ ...none, pi });
  options.bridgeInstall = (args) => {
    calls.push(['install', args]);
    const changed = pi.extension !== 'current';
    pi = { ...pi, extension: 'current' };
    return { pi: { directory: pi.directory, changed, version: '0.14.0' } };
  };
  options.bridgeUninstall = (args) => { calls.push(['uninstall', args]); pi = { ...pi, extension: 'missing' }; return { codex: [] }; };
  const installs = () => calls.filter(([action, args]) => ['install', 'uninstall'].includes(action) && args?.pi);
  // No pi on PATH: not available, and no default changes anything.
  assert.equal(await setup(['--yes'], options), 0);
  assert.deepEqual(installs(), []);
  assert.deepEqual((await run(['add', 'pi-sessions'], 1)).results, [{ id: 'pi-sessions', result: 'unavailable', detail: 'Pi is not installed.' }]);
  // pi found: setup adds it by default.
  pi = { ...pi, detected: true };
  out.length = 0;
  assert.equal(await setup(['--yes'], options), 0);
  assert.deepEqual(installs(), [['install', { pi: true }]]);
  assert.ok(out.includes('Turned on: Pi sessions (pi found). To turn it off: asb features remove pi-sessions.'));
  assert.equal((await run([])).features.find(({ id }) => id === 'pi-sessions').state, 'on');
  // An update adds a missing extension and names its folder once; a current one prints nothing.
  pi = { ...pi, extension: 'missing' };
  calls.length = out.length = 0;
  const update = featureContext({ ...options, uid: 1000 });
  for (let i = 0; i < 2; i++) await addDefaultFeatures(update, [], { update: true });
  assert.deepEqual(out, [`ASB added its Pi extension to ${pi.directory}. To turn it off: asb features remove pi-sessions`]);
  assert.deepEqual(installs(), [['install', { pi: true }]]);
  // remove is remembered: setup and updates do not add it again.
  calls.length = 0;
  const removed = (await run(['remove', 'pi-sessions'])).results[0];
  assert.deepEqual([removed.result, installs()], ['done', [['uninstall', { pi: true }]]]);
  assert.deepEqual(JSON.parse(await readFile(path.join(config, 'features.json'))), { version: 1, off: ['pi-sessions'] });
  calls.length = 0;
  assert.equal(await setup(['--yes'], options), 0);
  await addDefaultFeatures(update, [], { update: true });
  assert.deepEqual(installs(), []);
  // add clears the mark and installs; the next step is to start a new session.
  const added = (await run(['add', 'pi-sessions'])).results[0];
  assert.deepEqual([added.result, added.detail], ['done', 'Start new Pi sessions to use it.']);
  assert.deepEqual(JSON.parse(await readFile(path.join(config, 'features.json'))).off, []);
  assert.equal((await run(['add', 'pi-sessions'])).results[0].result, 'unchanged');
  // Root: no default at all.
  pi = { ...pi, extension: 'missing' };
  calls.length = 0;
  await addDefaultFeatures(featureContext({ ...options, uid: 0 }), [], { update: true });
  assert.deepEqual(installs(), []);
});

test('setup and updates install an ASB mcode hook again when it is not current, and leave other users alone', async (t) => {
  const { options, out } = await fixture(t);
  const { changeMcodeHook, mcodeHookStatus } = await import('../src/mcode-hook.mjs');
  const update = featureContext({ ...options, uid: 1000 });
  const file = path.join(options.env.HOME, '.minimax', 'hooks.json');
  // No ASB mcode hook: nothing is written.
  await addDefaultFeatures(update, [], { update: true });
  await assert.rejects(stat(path.dirname(file)), { code: 'ENOENT' });
  // An ASB hook from an older ASB: no top-level enabled, so mcode ran none of it.
  await mkdir(path.dirname(file));
  await writeFile(file, JSON.stringify({ description: 'made-up', hooks: { Stop: [{ matcher: '*', hooks: [{ type: 'command', command: 'made-up-notify' }] }] } }));
  assert.equal(await changeMcodeHook('install', file, { launcher: '/opt/made-up/bin/asb', platform: 'linux' }), 'installed');
  const old = JSON.parse(await readFile(file, 'utf8'));
  delete old.enabled;
  await writeFile(file, JSON.stringify(old));
  assert.equal(await mcodeHookStatus(file), 'changed');
  out.length = 0;
  for (let i = 0; i < 2; i++) await addDefaultFeatures(update, [], { update: true });
  assert.deepEqual(out, ['Updated the ASB mcode hook. Start new mcode sessions to use it.']);
  const current = JSON.parse(await readFile(file, 'utf8'));
  assert.deepEqual([current.description, current.enabled, current.hooks.Stop[0].hooks[0].command], ['made-up', true, 'made-up-notify']);
  assert.equal(await mcodeHookStatus(file), 'installed');
  await access(`${file}.asb-backup`);
  // An explicit enabled: false is the user's choice: an update leaves the file and says how to turn the hook on.
  const off = JSON.stringify({ ...current, enabled: false });
  await writeFile(file, off);
  out.length = 0;
  await addDefaultFeatures(update, [], { update: true });
  assert.deepEqual(out, ['The mcode hooks file has enabled: false, so mcode runs no ASB hook. Run: asb agent mcode-hook install']);
  assert.equal(await readFile(file, 'utf8'), off);
});
