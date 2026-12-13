import assert from 'node:assert/strict';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { main } from '../scripts/asb-features.mjs';
import { PANEL_UUID } from '../scripts/asb-package.mjs';
import { groupPath } from '../src/machine-group.mjs';
import { main as setup } from '../scripts/asb-setup.mjs';

const ids = ['bridge', 'phone', 'phone-answers', 'agy-sessions', 'panel', 'group', 'connector'];
const none = { codex: [], claude: { detected: false }, opencode: { detected: false } };
const installed = { codex: [{ home: '/fake', plugin: { installed: true } }], claude: { detected: true, home: '/claude', skill: 'modified' },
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
  assert.deepEqual(empty.map((row) => row.switch), [false, false, true, true, true, false, false]);
  assert.deepEqual(empty.map((row) => row.page), ['profiles', 'phone', 'phone', null, null, 'machines', 'ai-accounts']);
  assert.equal(empty[6].name, 'AI accounts');
  assert.deepEqual(empty.map((row) => row.state), ['unavailable', 'off', 'unavailable', 'unavailable', 'off', 'off', 'off']);
  await allOn();
  const rows = (await run(['list'])).features;
  assert.ok(rows.every((row) => row.state === 'on'));
  assert.doesNotMatch(out[0], /private|token|secret|https|\/fake/);
  assert.equal(rows[1].detail, 'On for 192.168.1.1, 10.0.0.1.');
  assert.equal(rows[5].detail, '1 machine.');
  assert.equal(rows[6].detail, '2 accounts paired.');
  await save('connector', { schema: 1, deviceId: 'a', token: 'private' });
  options.bridgeStatus = () => ({ ...installed, codex: [...installed.codex, { plugin: { installed: false } }], agy: { detected: true } });
  states.claude = 'installed (questions only)';
  states.codex = 'not found';
  states.agy = 'changed';
  const partial = (await run([])).features;
  assert.deepEqual(partial.slice(0, 4).map((row) => row.state), ['partial', 'on', 'partial', 'partial']);
  assert.equal(partial[0].detail, 'Installed for Claude Code and OpenCode. Not installed for Codex. For agy, run asb bridge install --agy.');
  assert.equal(partial[6].detail, '1 account paired.');
  options.bridgeStatus = () => ({ ...none, claude: { detected: true, skill: 'missing' } });
  states.agy = states.claude = 'not installed';
  out.length = 0;
  assert.equal(await main([], options), 0);
  assert.equal(out.length, 7);
  for (const i of [0, 2, 3]) assert.match(out[i], /: off\./);
  // A list changes nothing: an invalid group.json stays where it is.
  await save('group', { schema: 1 });
  const bytes = await readFile(groupPath(options.env));
  assert.equal((await run([])).features[5].detail, 'group.json is not valid.');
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
  assert.deepEqual(calls, [['service', 'install'], ['service', 'install']]);
  assert.equal(await setup(['--add', 'phone-answers,agy-sessions,group,connector'], options), 0);
  assert.deepEqual(calls.filter(([, action]) => action === 'install').slice(3), [['claude', 'install'], ['codex', 'install'], ['agy', 'install']]);
  assert.match(out.join('\n'), /Machine group: On a machine/);
  assert.match(out.join('\n'), /AI accounts: Open Preferences > AI accounts, or run: asb connector pair --title <title>\./);
  states.codex = 'not found';
  calls.length = 0;
  const { results } = await run(['remove', 'phone-answers', 'agy-sessions', 'bridge', 'group', 'connector']);
  assert.deepEqual(results.map((row) => row.result), ['done', 'done', 'done', 'manual', 'manual']);
  assert.deepEqual(calls.filter(([, action]) => action !== 'status'), [['claude', 'remove'], ['agy', 'remove'],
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
