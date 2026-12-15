import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

// distros.yml is read as text, because ASB has no YAML library. A Windows checkout has CRLF line ends.
const workflow = (await readFile(new URL('../.github/workflows/distros.yml', import.meta.url), 'utf8')).replace(/\r\n/g, '\n');
const script = fileURLToPath(new URL('./distro-check.sh', import.meta.url));

// The lines of each job, by its name (a key with two spaces of indent under jobs).
const jobs = {};
let current = null;
for (const line of workflow.slice(workflow.indexOf('\njobs:\n')).split('\n')) {
  const match = /^ {2}([a-z][a-z0-9-]*):$/.exec(line);
  if (match) current = jobs[match[1]] = [];
  else if (current) current.push(line);
}

const PACKAGES = { debian: 'deb', fedora: 'rpm', opensuse: 'rpm', arch: 'pkgbuild', alpine: 'none', void: 'none' };

test('probe and check share the same distributions and only full runs add the extra rows and widgets', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'asb-matrix-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const output = join(dir, 'output');
  assert.match(workflow, /push:\n    tags: \['v\*'\]/);
  assert.match(workflow, /workflow_dispatch:\n    inputs:\n      full:\n[^\n]*\n        type: boolean\n        default: false/);
  assert.ok(jobs.probe.includes('    needs: distros'));
  for (const job of [jobs.probe, jobs.check]) assert.ok(job.includes('      matrix: ${{ fromJSON(needs.distros.outputs.matrix) }}'));
  assert.ok(jobs.distros.some(line => line.includes("FULL: ${{ github.event_name == 'push' || inputs.full }}")));
  const input = jobs.distros.slice(jobs.distros.indexOf('        run: |') + 1).filter(line => line.startsWith('          ')).join('\n');
  const select = (full) => {
    const result = spawnSync(process.execPath, ['-'], { input, encoding: 'utf8', env: { ...process.env, FULL: String(full), GITHUB_OUTPUT: output } });
    assert.equal(result.status, 0, result.stderr);
    const line = readFileSync(output, 'utf8').trim().split('\n').at(-1);
    assert.ok(line.startsWith('matrix='));
    return JSON.parse(line.slice('matrix='.length)).include;
  };
  const regular = select(false);
  const check = select(true);
  const names = rows => rows.map(row => row.job).sort();
  assert.deepEqual(names(regular),
    ['alma-10', 'alpine-3.24', 'arch', 'debian-12', 'debian-13', 'fedora-44', 'leap-16', 'tumbleweed', 'ubuntu-24.04', 'void']);
  assert.deepEqual(names(check), [...names(regular), 'debian-13-arm', 'fedora-43', 'fedora-44-arm', 'ubuntu-22.04', 'ubuntu-26.04'].sort());
  assert.ok(regular.every(row => !row.widgets));
  for (const row of check) assert.equal(row.package, PACKAGES[row.family], row.job);
  assert.equal(regular.find(row => row.job === 'debian-13').tier, 'board');
  for (const job of [jobs.probe, jobs.check]) assert.ok(job.includes('    timeout-minutes: 15'));
  // Only the x86_64 debian-13 row runs the board widget tests.
  assert.deepEqual(check.filter((row) => row.widgets).map((row) => [row.job, row.widgets]), [['debian-13', 'run']]);
  assert.ok(jobs.check.some((line) => line.includes('WIDGETS: ${{ matrix.widgets }}')));
  assert.ok(jobs.check.some((line) => line.includes('-e ASB_CHECK_WIDGETS="$WIDGETS"')));
});

test('the check job needs the build job, and the nix job exists', () => {
  assert.ok(jobs.build, 'The build job is missing.');
  assert.ok(jobs.nix, 'The nix job is missing.');
  assert.ok(jobs.check?.includes('    needs: [build, distros]'));
  assert.ok(jobs.check.some((line) => line.includes('sh -eu /asb/test/distro-check.sh "$FAMILY" "$TIER" "$PACKAGE"')));
  assert.ok(jobs.check.some((line) => line.includes('-e ASB_DISTRO_CHECK=1')));
});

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

test('the Preferences step checks the installed board only when enabled, after the release package install', async () => {
  const source = await readFile(script, 'utf8');
  assert.match(source, /check_preferences\(\) \{\n  \[ "\$\{ASB_CHECK_PREFERENCES:-\}" = check \] \|\| return 0\n  step 11/);
  assert.match(source, /native=\/usr\/lib\/asb\/scripts\/asb-native\.py/);
  assert.match(source, /as_user "ASB_TRAY=0 PYTHONDONTWRITEBYTECODE=1 timeout 120 dbus-run-session -- xvfb-run -a -e \/tmp\/asb-preferences-xvfb\.log -s '-screen 0 1280x1024x24 -noreset' python3 -I \/asb\/test\/preferences-check\.py --board \$native"/);
  assert.match(source, /\ninstall_package\ncheck_preferences\ncheck_widgets\necho "==> all steps passed"/);
});

test('the widget step runs the board widget tests only when enabled, with the debian fonts, icons, and xdotool, on a composited display', async () => {
  const source = await readFile(script, 'utf8');
  assert.match(source, /check_widgets\(\) \{\n  \[ "\$\{ASB_CHECK_WIDGETS:-\}" = run \] \|\| return 0\n  step 12/);
  assert.match(source, /debian\) DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends fonts-cantarell adwaita-icon-theme xdotool ;;/);
  assert.match(source, /\*\) fail "No widget test packages for the \$family family\." ;;/);
  assert.match(source, /as_user "ASB_TRAY=0 ASB_TEST_DISPOSABLE_DISPLAY=1 PYTHONDONTWRITEBYTECODE=1 timeout 2400 dbus-run-session -- xvfb-run -a -e \/tmp\/asb-widgets-xvfb\.log -s '-screen 0 1600x1000x24 -noreset' python3 -I \/asb\/test\/compositor-stub\.py python3 -m unittest discover -s \/asb\/test -p asb_native_test\.py"/);
  assert.match(source, /fail "The board widget tests failed\."/);
});
