import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const script = fileURLToPath(new URL('./distro-check.sh', import.meta.url));

// The script installs packages, so these runs must stop at its guard and change nothing.
const run = (env) => spawnSync('sh', [script, 'debian', 'board', 'none'], { encoding: 'utf8', env: { PATH: process.env.PATH, ...env } });

test('distro-check.sh is valid POSIX sh', { skip: process.platform === 'win32' }, () => {
  assert.equal(spawnSync('sh', ['-n', script], { encoding: 'utf8' }).status, 0);
});

test('distro-check.sh stops with code 2 without ASB_DISTRO_CHECK=1', { skip: process.platform === 'win32' }, () => {
  const result = run({});
  assert.equal(result.status, 2);
  assert.match(result.stderr, /ASB_DISTRO_CHECK=1/);
  assert.equal(result.stdout, '');
});

// As root with ASB_DISTRO_CHECK=1, the script would run. Never do that on a real PC.
test('distro-check.sh stops with code 2 for a user other than root', { skip: process.platform === 'win32' || process.getuid() === 0 }, () => {
  const result = run({ ASB_DISTRO_CHECK: '1' });
  assert.equal(result.status, 2);
  assert.match(result.stderr, /root/);
  assert.equal(result.stdout, '');
});

// The function alone, with a made-up reply of `asb doctor --json`.
test('distro-check.sh refuses a reply of asb doctor that is cut or has another state', { skip: process.platform === 'win32' }, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'asb-doctor-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const [, body] = /^(check_doctor\(\) \{\n.*?^\}\n)/ms.exec(readFileSync(script, 'utf8').replace(/\r\n/g, '\n'));
  const code = `set -eu\nstep() { :; }\nfail() { echo "$*" >&2; exit 1; }\nas_user() { cat reply; }\n${body.replaceAll('/tmp/asb-doctor.json', 'saved')}check_doctor asb\n`;
  const check = (tier, reply) => {
    writeFileSync(join(dir, 'reply'), reply);
    return spawnSync('sh', ['-c', code], { cwd: dir, encoding: 'utf8', env: { PATH: process.env.PATH, tier } }).status;
  };
  const reply = (ok, required) => `${JSON.stringify({ board: { ok, reason: '' }, commands: { required, board: ['a'] } }, null, 2)}\n`;
  const good = reply(true, null);
  assert.deepEqual([check('board', good), check('board', reply(true, [])), check('engine', reply(false, null))], [0, 0, 0]);
  assert.deepEqual([check('engine', good), check('board', reply(false, null)), check('board', reply(true, ['a']))], [1, 1, 1]);
  // Each cut after the two values that the check reads. Without only its last line end the JSON is complete.
  for (let end = good.indexOf('null') + 4; end < good.length - 1; end += 1) assert.equal(check('board', good.slice(0, end)), 1, `${end}`);
});

// The probe with made-up tools: `programs` has the answers of asb and asb-tray.
const probe = (t, tier, { gtk, adw, tools = ['openssl', 'xdg-open', 'Xvfb', 'dbus-run-session'], detect = 'debian normal', window }) => {
  const dir = mkdtempSync(join(tmpdir(), 'asb-probe-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const tool = (name, text) => { writeFileSync(join(dir, name), `#!/bin/sh\necho '${text}'\n`); chmodSync(join(dir, name), 0o755); };
  for (const name of tools) tool(name, `${name} 1.0 "quoted"`);
  tool('asb', detect);
  tool('asb-tray', `{"gtk": ${gtk}, "adw": ${adw}, "glib": [2, 80, 0], "trayHost": false}`);
  for (const name of ['sed', 'tr', 'head']) cpSync(spawnSync('sh', ['-c', `command -v ${name}`], { encoding: 'utf8' }).stdout.trim(), join(dir, name), { dereference: true });
  const result = spawnSync('/bin/sh', [fileURLToPath(new URL('./distro-probe.sh', import.meta.url)), tier, 'debian'],
    { encoding: 'utf8', env: { PATH: dir, ASB_PROBE_PROGRAMS: dir, ASB_PROBE_OUT: join(dir, 'probe.json'), ...(window ? { ASB_PROBE_WINDOW: window } : {}) } });
  assert.equal(result.stderr, '');
  assert.equal(readFileSync(join(dir, 'probe.json'), 'utf8'), result.stdout);
  return { code: result.status, ...JSON.parse(result.stdout) };
};

test('distro-probe.sh reports the versions of the libraries and each check that fails', { skip: process.platform !== 'linux' }, (t) => {
  const good = probe(t, 'board', { gtk: '[4, 14, 5]', adw: '[1, 5, 0]' });
  assert.deepEqual([good.code, good.ok, good.errors, good.gtk, good.adw, good.glib], [0, true, [], [4, 14, 5], [1, 5, 0], [2, 80, 0]]);
  assert.deepEqual([good.detect, good.openssl], ['debian normal', 'openssl 1.0 "quoted"']);
  assert.deepEqual([good.board_error, good.pw_play, good.id === undefined], [null, null, false]);
  assert.equal(probe(t, 'board', { gtk: '[5, 0, 0]', adw: '[2, 0, 0]' }).code, 0);
  assert.equal(probe(t, 'board', { gtk: '[4, 14, 0]', adw: '[1, 4, 9]' }).board_error, 'Libadwaita is missing or older than 1.5.');
  const old = { gtk: '[4, 13, 9]', adw: 'null' };
  assert.deepEqual(probe(t, 'board', old).errors, ['GTK is missing or older than 4.14.', 'Libadwaita is missing or older than 1.5.']);
  const engine = probe(t, 'engine', old);
  assert.deepEqual([engine.code, engine.adw, engine.board_error], [0, null, 'GTK is missing or older than 4.14.']);
  const noWindow = (window) => probe(t, 'board', { gtk: '[4, 14, 0]', adw: '[1, 5, 0]', tools: ['openssl', 'xdg-open'], window }).errors;
  assert.deepEqual(noWindow('skip'), ['dbus-run-session is missing.']);
  assert.deepEqual(noWindow('Skip'), ['Xvfb is missing.', 'dbus-run-session is missing.']);
  const bare = probe(t, 'engine', { ...old, tools: [], detect: 'none normal' });
  assert.deepEqual([bare.code, bare.errors], [1, ['openssl does not run.', 'xdg-open does not run.', 'The detected family is not debian.']]);
});

test('get-programs.sh takes the newest run, and in a release commit only the run with the hashes of its list', { skip: process.platform !== 'linux' }, (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'asb-programs-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  for (const folder of ['rust/release', 'programs', 'bin']) mkdirSync(join(dir, folder), { recursive: true });
  const programs = join(dir, 'rust/release/get-programs.sh');
  cpSync(fileURLToPath(new URL('../rust/release/get-programs.sh', import.meta.url)), programs);
  // The runs 12 and 11 have files, and the ones of 13 are gone.
  writeFileSync(join(dir, 'bin/gh'), `#!/bin/sh
if [ "$2" = list ]; then printf '13\\n12\\n11\\n'; exit 0; fi
[ "$3" != 13 ] || exit 1
mkdir -p "$7"; echo "archive of $3" > "$7/linux-x64.tar.gz"; printf '{\\n  "linux-x64": "%s"\\n}\\n' "$3" > "$7/sha256.json"
`);
  chmodSync(join(dir, 'bin/gh'), 0o755);
  const get = (list) => {
    writeFileSync(join(dir, 'programs/sha256.json'), list);
    const result = spawnSync('sh', [programs], { encoding: 'utf8', env: { ...process.env, PATH: `${join(dir, 'bin')}:${process.env.PATH}` } });
    return [result.status, JSON.parse(readFileSync(join(dir, 'programs/sha256.json'), 'utf8'))['linux-x64']];
  };
  assert.deepEqual(get('{}\n'), [0, '12']);
  assert.deepEqual(get('{\r\n  "linux-x64": "11"\r\n}\r\n'), [0, '11']);
  assert.equal(readFileSync(join(dir, 'programs/linux-x64.tar.gz'), 'utf8'), 'archive of 11\n');
  assert.deepEqual(get('{"linux-x64": "10"}'), [1, '10']);
});
