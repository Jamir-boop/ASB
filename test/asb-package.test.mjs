import test from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFile, lstat, mkdir, mkdtemp, readFile, readdir, rm, symlink, writeFile } from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { ASB_APP_ID } from '../scripts/asb-icon.mjs';
import { build, checkRuntime, contents, disablePanel, enablePanel, formatStringList, gnomeShellMajor, install, PANEL_UUID, parseStringList, replace, RUNTIME_FILES,
  safeParents, stage, uninstall } from '../scripts/asb-package.mjs';
// The install adds default features for programs on PATH (agy, pi): these installs must not find the real ones.
const NO_AGENT_ENV = { ...process.env, PATH: '/nonexistent' };

test('release runtime includes every ASB symbolic icon that the native board loads', async () => {
  const board = await readFile(new URL('../scripts/asb-native.py', import.meta.url), 'utf8');
  const icons = (await readdir(new URL('../assets/icons/', import.meta.url)))
    .filter((name) => name.endsWith('-symbolic.svg') && board.includes(name.slice(0, -'.svg'.length)));
  assert.ok(icons.includes('asb-discard-symbolic.svg'));
  assert.deepEqual(icons.filter((name) => !RUNTIME_FILES.includes(`assets/icons/${name}`)), []);
});

test('release runtime includes the confirmed filled background glyphs with matching Android cut-outs', async () => {
  const expected = {
    command: '88a37fdf3abefe034bc30c0831acaca4f1022a1b7e42adc496ceab91ad4798e4',
    agent: '8bf79f4821db73627666b3de954d76358cb59ddc401e1b398aadbd4ce2119472',
  };
  for (const [kind, digest] of Object.entries(expected)) {
    const filename = `assets/icons/asb-${kind}-symbolic.svg`;
    assert.ok(RUNTIME_FILES.includes(filename));
    const svg = (await readFile(new URL(`../${filename}`, import.meta.url), 'utf8')).replaceAll('\r\n', '\n');
    assert.equal(createHash('sha256').update(svg).digest('hex'), digest);
    const android = await readFile(new URL(`../android/app/src/main/res/drawable/ic_bg_${kind}.xml`, import.meta.url), 'utf8');
    assert.equal(android.match(/android:pathData="([^"]+)"/)[1], svg.match(/ d="([^"]+)"/)[1]);
    assert.match(svg, /fill-rule="evenodd"/);
    assert.match(android, /android:fillType="evenOdd"/);
    assert.match(android, /android:viewportWidth="12"/);
    assert.match(android, /android:viewportHeight="12"/);
  }
});

test('release runtime includes the board pets byte for byte as shipped on Android', async () => {
  assert.ok(RUNTIME_FILES.includes('assets/pets/pets.json'));
  assert.ok(RUNTIME_FILES.includes('assets/pets/README.md'));
  const root = new URL('../', import.meta.url);
  assert.deepEqual(
    await readFile(new URL('android/app/src/main/assets/pets/pets.json', root)),
    await readFile(new URL('assets/pets/pets.json', root)),
  );
});

test('release runtime includes all four sound files', () => {
  for (const name of ['opencode_staplebops_01.wav', 'opencode_staplebops_02.wav', 'opencode_nope_03.wav', 'opencode_staplebops_04.wav']) {
    assert.ok(RUNTIME_FILES.includes(`assets/sounds/${name}`), name);
  }
});

const sourceRoot = fileURLToPath(new URL('..', import.meta.url));

// The launcher starts a detached engine; it gets a private runtime folder and a fake systemctl, and the test stops it.
async function isolatedEngine(t, directory) {
  const runtimeDir = path.join(directory, 'runtime');
  const fakeBin = path.join(directory, 'fake-bin');
  await mkdir(runtimeDir, { mode: 0o700 });
  await mkdir(fakeBin);
  await writeFile(path.join(fakeBin, 'systemctl'), '#!/bin/sh\necho disabled\nexit 1\n', { mode: 0o755 });
  const engines = [];
  const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
  const stop = async () => {
    const runtime = JSON.parse(await readFile(path.join(runtimeDir, 'asb/service.json'), 'utf8'));
    engines.push(runtime.pid);
    process.kill(runtime.pid, 'SIGTERM');
    for (let tries = 0; tries < 100 && alive(runtime.pid); tries += 1) await new Promise((resolve) => setTimeout(resolve, 50));
    assert.equal(alive(runtime.pid), false);
  };
  t.after(() => { for (const pid of engines) if (alive(pid)) process.kill(pid, 'SIGKILL'); });
  return { fakeBin, stop, env: { XDG_RUNTIME_DIR: runtimeDir, ASB_TRAY: '0' } };
}
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const bridgeRuntimeFiles = [
  '.agents/plugins/marketplace.json', 'bridge/.codex-plugin/plugin.json', 'bridge/.mcp.json', 'bridge/package.json', 'bridge/README.md',
  'bridge/hooks/hooks.json', 'bridge/dist/server.js', 'bridge/dist/hook.js', 'bridge/dist/relay.js',
  'bridge/dist/opencode.js', 'bridge/dist/agy.js', 'bridge/dist/mcode.js', 'bridge/dist/pi.js', 'bridge/dist/pi-host.js', 'bridge/LICENSE',
  'bridge/agent-skills/claude/bridge/SKILL.md', 'bridge/agent-skills/codex/bridge/SKILL.md',
  'bridge/agent-skills/opencode/bridge/SKILL.md',
  'bridge/agent-skills/codex/bridge/agents/openai.yaml', 'scripts/asb-bridge.mjs',
].sort();

test('the shared file helpers give the same neutral messages to the install, the user service, and ASB Bridge', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-file-helpers-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const file = path.join(temporary, 'file');
  assert.equal(await contents(file), null);
  await assert.rejects(contents(temporary), { message: `ASB will not use a linked or non-file path: ${temporary}` });
  await writeFile(file, 'old');
  await assert.rejects(safeParents(path.join(file, 'inner')), { message: `ASB will not write through a linked or non-directory path: ${file}` });
  await assert.rejects(replace(file, Buffer.from('new'), Buffer.from('other')), { message: `ASB did not change a file that changed during this command: ${file}` });
  await replace(file, Buffer.from('new'), Buffer.from('old'));
  assert.equal(await readFile(file, 'utf8'), 'new');
});

test('the bridge runtime whitelist has exactly the required files', () => {
  assert.deepEqual(RUNTIME_FILES.filter((file) => file.startsWith('bridge/')
    || file === '.agents/plugins/marketplace.json' || file === 'scripts/asb-bridge.mjs'), bridgeRuntimeFiles);
});

test('ASB payload imports are complete', async () => {
  for (const file of RUNTIME_FILES.filter((name) => name.endsWith('.mjs'))) {
    const source = await readFile(path.join(sourceRoot, file), 'utf8');
    for (const match of source.matchAll(/\bfrom\s+['"]([^'"]+)['"]|\bimport\s*\(\s*['"]([^'"]+)['"]|\bimport\s+['"]([^'"]+)['"]/g)) {
      const specifier = match[1] || match[2] || match[3];
      if (specifier.startsWith('node:')) continue;
      assert.ok(specifier.startsWith('.'), `${file}: ${specifier}`);
      const dependency = path.posix.normalize(path.posix.join(path.posix.dirname(file), specifier));
      assert.ok(RUNTIME_FILES.includes(dependency), `${file}: missing ${dependency}`);
    }
  }
});

test('release payloads are reproducible and the user installer preserves other files and ASB state', async (t) => {
  if (process.platform !== 'linux') return t.skip('Linux packaging check.');
  try { execFileSync('dpkg-deb', ['--version'], { stdio: 'ignore' }); }
  catch { return t.skip('dpkg-deb is not installed.'); }
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-package-test-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const version = JSON.parse(await readFile(path.join(sourceRoot, 'package.json'))).version;
  assert.match(version, /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/);
  const previousMask = process.umask(0o022);
  let artifacts, second;
  try {
    // The warning about a missing rpmbuild has its own test (asb-package-formats.test.mjs).
    artifacts = await build({ sourceRoot, outputDir: path.join(temporary, 'first'), warn: () => {} });
    process.umask(0o077);
    second = await build({ sourceRoot, outputDir: path.join(temporary, 'second'), warn: () => {} });
  } finally { process.umask(previousMask); }
  // The RPM is built only when rpmbuild exists. The PKGBUILD always follows. The loop below then compares the RPM bytes of the two builds too.
  let rpmbuild = true;
  try { execFileSync('rpmbuild', ['--version'], { stdio: 'ignore' }); } catch { rpmbuild = false; }
  const names = [`asb_${version}_all.deb`, `asb-${version}-linux.tar.gz`, ...rpmbuild ? [`asb-${version}-1.noarch.rpm`] : [], 'PKGBUILD'];
  for (const built of [artifacts, second]) assert.deepEqual(built.map((file) => path.basename(file)), names);
  for (let i = 0; i < artifacts.length; i++) assert.equal(sha256(await readFile(artifacts[i])), sha256(await readFile(second[i])));
  const sums = await readFile(path.join(temporary, 'first', 'SHA256SUMS'), 'utf8');
  assert.deepEqual(sums.trim().split('\n').map((line) => line.slice(66)), names);
  for (const file of artifacts) assert.ok(sums.includes(`${sha256(await readFile(file))}  ${path.basename(file)}\n`));
  const archiveFiles = execFileSync('tar', ['-tzf', artifacts[1]], { encoding: 'utf8' }).trim().split('\n').filter((name) => !name.endsWith('/'));
  assert.deepEqual(archiveFiles.sort(), RUNTIME_FILES.map((file) => `asb-${version}/${file}`).sort());
  const [debVersion, architecture, depends, recommends] = execFileSync('dpkg-deb', ['-f', artifacts[0], 'Version', 'Architecture', 'Depends', 'Recommends'], { encoding: 'utf8' }).trim().split('\n');
  assert.equal(debVersion, `Version: ${version}`);
  assert.equal(architecture, 'Architecture: all');
  assert.equal(depends, 'Depends: nodejs (>= 20), sqlite3, xdg-utils, openssl');
  // The board libraries are weak dependencies: a release with an old GTK still installs the engine.
  assert.equal(recommends, 'Recommends: python3-gi, python3-gi-cairo, gir1.2-gtk-4.0 (>= 4.12), gir1.2-adw-1 (>= 1.4), python3-qrcode, pipewire-bin | pulseaudio-utils | alsa-utils');
  const extracted = path.join(temporary, 'deb');
  execFileSync('dpkg-deb', ['-x', artifacts[0], extracted]);
  const control = path.join(temporary, 'control');
  execFileSync('dpkg-deb', ['-e', artifacts[0], control]);
  assert.deepEqual(await readdir(control), ['control']);
  const portable = path.join(temporary, 'portable');
  await mkdir(portable);
  execFileSync('tar', ['-xzf', artifacts[1], '-C', portable]);
  for (const payload of [path.join(extracted, 'usr/lib/asb'), path.join(portable, `asb-${version}`)]) {
    const files = await Promise.all((await readdir(payload, { recursive: true })).map(async (file) =>
      (await lstat(path.join(payload, file))).isFile() ? file : null));
    assert.deepEqual(files.filter(Boolean).sort(), RUNTIME_FILES);
    for (const file of bridgeRuntimeFiles) {
      assert.deepEqual(await readFile(path.join(payload, file)), await readFile(path.join(sourceRoot, file)));
    }
    for (const file of ['src', 'test', 'node_modules', 'scripts', 'bun.lock', 'STARTUP.md', 'PROTOCOL-COVERAGE.md', 'COMPARISON.md']) {
      await assert.rejects(lstat(path.join(payload, 'bridge', file)), { code: 'ENOENT' });
    }
    execFileSync(process.execPath, ['--input-type=module', '-e', 'await import("./src/switchboard.mjs"); await import("./scripts/asb-package.mjs");'], { cwd: payload, stdio: 'pipe' });
    assert.equal((await lstat(path.join(payload, 'scripts/asb'))).mode & 0o777, 0o755);
  }
  // The Debian chain: desktop entry, /usr/bin/asb, /usr/lib/asb/scripts/asb, asb-desktop.mjs.
  const wrapper = await readFile(path.join(extracted, 'usr/bin/asb'), 'utf8');
  assert.equal(wrapper, '#!/bin/sh\nexport ASB_SYSTEM_INSTALL=1\nexport ASB_INSTALLED_LAUNCHER=/usr/bin/asb\nexec /usr/lib/asb/scripts/asb "$@"\n');
  // Both values reach the program that the wrapper runs, so the tray, the service, and the autostart entry use /usr/bin/asb
  // and write no per-user app entry. The test runs env in place of /usr/lib/asb/scripts/asb.
  const exported = execFileSync('/bin/sh', ['-c', wrapper.replace('/usr/lib/asb/scripts/asb', '/usr/bin/env')], { env: {}, encoding: 'utf8' }).split('\n');
  assert.ok(exported.includes('ASB_SYSTEM_INSTALL=1'), exported.join('\n'));
  assert.ok(exported.includes('ASB_INSTALLED_LAUNCHER=/usr/bin/asb'), exported.join('\n'));
  const exec = (await readFile(path.join(extracted, 'usr/share/applications', `${ASB_APP_ID}.desktop`), 'utf8')).split('\n').find((line) => line.startsWith('Exec=')).slice(5);
  assert.equal(exec, '/usr/bin/asb');
  assert.ok((await lstat(path.join(extracted, exec))).isFile());
  const holder = net.createServer();
  await new Promise((resolve) => holder.listen(0, '127.0.0.1', resolve));
  const { port } = holder.address();
  await new Promise((resolve) => holder.close(resolve));
  const launchHome = path.join(temporary, 'launch-home');
  const engine = await isolatedEngine(t, temporary);
  // A fake Python with a full board answers the probe, so the chain opens the (fake) window.
  const fakePython = path.join(temporary, 'fake-python');
  await writeFile(fakePython, `#!/bin/sh\nif [ "\${1:-}" = -c ]; then printf '%s\\n' '${JSON.stringify({ python: '3.13.5', gi: '3.50.0', gtk: [4, 18, 6],
    adw: [1, 7, 6], glib: [2, 84, 4], cairo: true, qrcode: true, trayHost: null })}'; fi\n`, { mode: 0o755 });
  const launched = execFileSync(path.join(extracted, 'usr/lib/asb/scripts/asb'), [], { cwd: temporary, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], env: { ...engine.env,
    ASB_SYSTEM_INSTALL: '1', ASB_NODE: process.execPath, ASB_PYTHON: fakePython, PATH: `${engine.fakeBin}:/usr/bin:/bin`, PORT: String(port), HOME: launchHome,
    XDG_DATA_HOME: path.join(launchHome, 'data'), XDG_CONFIG_HOME: path.join(launchHome, 'config'), XDG_STATE_HOME: path.join(launchHome, 'state'),
    XDG_CACHE_HOME: path.join(launchHome, 'cache'), CODEX_HOME: path.join(launchHome, 'codex'), CLAUDE_APP_DIR: path.join(launchHome, 'claude'),
    CLAUDE_CODE_CONFIG_DIR: path.join(launchHome, 'claude-code'),
  } });
  await engine.stop();
  assert.ok(launched.includes(`ASB: http://127.0.0.1:${port}\n`), launched);
  await assert.rejects(lstat(path.join(launchHome, 'data/applications')), { code: 'ENOENT' });
  assert.equal((await lstat(path.join(extracted, 'usr/bin/asb'))).mode & 0o777, 0o755);
  assert.equal(sha256(await readFile(path.join(extracted, 'usr/share/icons/hicolor/scalable/apps', `${ASB_APP_ID}.svg`))), 'c5c9c4472ef283ef8c3eaa1ff3f4758f5e52bb642ed91a3997b36f0a27bf41a0');

  const home = path.join(temporary, 'home');
  const dataDir = path.join(home, '.local/share');
  const binDir = path.join(home, '.local/bin');
  const runtime = { nodeExecutable: process.execPath, pythonExecutable: '/usr/bin/python3' };
  const options = { sourceRoot, dataDir, binDir, env: NO_AGENT_ENV, check: async () => runtime };
  await assert.rejects(install({ ...options, check: async () => { throw new Error('Missing GTK.'); } }), /Missing GTK/);
  await assert.rejects(lstat(home), { code: 'ENOENT' });
  await mkdir(binDir, { recursive: true });
  const unrelated = path.join(temporary, 'unrelated');
  await writeFile(unrelated, 'User file\n');
  await symlink(unrelated, path.join(binDir, 'asb'));
  await assert.rejects(install(options), /linked or non-file/);
  assert.equal(await readFile(unrelated, 'utf8'), 'User file\n');
  await assert.rejects(lstat(dataDir), { code: 'ENOENT' });
  await rm(path.join(binDir, 'asb'));
  await writeFile(path.join(binDir, 'asb'), '#!/bin/sh\n# User launcher\n');
  await assert.rejects(install(options), /will not replace this launcher/);
  await rm(path.join(binDir, 'asb'));
  await mkdir(path.join(dataDir, 'applications'), { recursive: true });
  await writeFile(path.join(dataDir, 'applications', 'other.desktop'), 'User launcher\n');
  await mkdir(path.join(dataDir, 'icons'), { recursive: true });
  await symlink(temporary, path.join(dataDir, 'icons', 'hicolor'));
  await assert.rejects(install(options), /linked or non-directory/);
  await rm(path.join(dataDir, 'icons', 'hicolor'));
  const configDir = path.join(home, '.config');
  const stateDir = path.join(home, '.local/state');
  await mkdir(path.join(configDir, 'asb'), { recursive: true });
  await mkdir(path.join(stateDir, 'asb'), { recursive: true });
  await writeFile(path.join(configDir, 'asb', 'layout.json'), '{"view":"comfortable","columnWidth":240}\n');
  await writeFile(path.join(stateDir, 'asb', 'pending.json'), '{"pins":["saved"],"unread":["saved"]}\n');
  const result = await install(options);
  assert.equal(result.directory, path.join(dataDir, 'asb', 'releases', version));
  assert.equal(result.launcher, path.join(binDir, 'asb'));
  assert.equal((await lstat(result.launcher)).mode & 0o777, 0o755);
  assert.ok((await readFile(path.join(dataDir, 'applications', `${ASB_APP_ID}.desktop`), 'utf8')).includes(`Exec="${result.launcher}"\n`));
  await install(options);
  assert.deepEqual(await readdir(path.join(dataDir, 'asb', 'releases')), [version]);
  // A launcher must work from GNOME's short PATH and an unrelated directory.
  const removed = JSON.parse(execFileSync(result.launcher, ['--package', 'uninstall'], {
    cwd: temporary, encoding: 'utf8', env: { ...process.env, HOME: home, XDG_DATA_HOME: dataDir, XDG_CONFIG_HOME: configDir, XDG_STATE_HOME: stateDir, PATH: '/nonexistent' },
  }));
  assert.deepEqual(removed.kept, []);
  assert.equal(removed.message, 'ASB settings, pins, and unread state were kept. Running ASB processes were not stopped. To remove the start at login, run '
    + './scripts/asb service uninstall in this folder. To remove ASB Bridge from Codex, Claude Code, and OpenCode, run ./scripts/asb bridge uninstall --all.');
  assert.equal(await readFile(path.join(stateDir, 'asb', 'pending.json'), 'utf8'), '{"pins":["saved"],"unread":["saved"]}\n');
  assert.equal(await readFile(path.join(configDir, 'asb', 'layout.json'), 'utf8'), '{"view":"comfortable","columnWidth":240}\n');
  assert.equal(await readFile(path.join(dataDir, 'applications', 'other.desktop'), 'utf8'), 'User launcher\n');
  await assert.rejects(lstat(result.launcher), { code: 'ENOENT' });
  await install(options);
  const desktop = path.join(dataDir, 'applications', `${ASB_APP_ID}.desktop`);
  await writeFile(desktop, 'User replacement\n');
  assert.ok((await uninstall(options)).kept.includes(desktop));
  assert.equal(await readFile(desktop, 'utf8'), 'User replacement\n');
});

test('package commands reject extra arguments before checks or writes and install skips unavailable defaults', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-package-bridge-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const source = path.join(temporary, 'source');
  for (const file of RUNTIME_FILES) {
    await mkdir(path.dirname(path.join(source, file)), { recursive: true });
    await copyFile(path.join(sourceRoot, file), path.join(source, file));
  }
  // Exercise the real argument parser with a display-free runtime check.
  const packageScript = path.join(source, 'scripts/asb-package.mjs');
  const code = await readFile(packageScript, 'utf8');
  const start = code.indexOf('export async function checkRuntime(');
  const end = code.indexOf('\nfunction locations(', start);
  assert.ok(start >= 0 && end > start);
  await writeFile(packageScript, code.slice(0, start)
    + 'export async function checkRuntime() { await writeFile(process.env.ASB_PACKAGE_TEST_LOG, "runtime\\n", { flag: "a" }); return { nodeExecutable: process.execPath, pythonExecutable: "/usr/bin/python3" }; }\n'
    + code.slice(end));
  const home = path.join(temporary, 'home');
  const log = path.join(temporary, 'actions.log');
  const staged = path.join(temporary, 'staged');
  const codexHome = path.join(home, ".codex home's $(not-a-command)");
  const claudeHome = path.join(home, '.claude');
  const env = { ...process.env, ASB_NODE: process.execPath, HOME: home, PATH: '/usr/bin:/bin',
    XDG_DATA_HOME: path.join(home, 'data'), XDG_CONFIG_HOME: path.join(home, 'config'), XDG_STATE_HOME: path.join(home, 'state'),
    XDG_CACHE_HOME: path.join(home, 'cache'), CODEX_HOME: codexHome, CLAUDE_CONFIG_DIR: claudeHome,
    ASB_PACKAGE_TEST_LOG: log };
  // As scripts/asb.mjs does: Node.js 22 prints the SQLite ExperimentalWarning on stderr.
  const run = (args) => execFileSync(process.execPath, ['--disable-warning=ExperimentalWarning', packageScript, ...args], { env, encoding: 'utf8', stdio: 'pipe' });
  for (const args of [[], ['unknown'], ['constructor'], ['install', '--bridge-codex-home'],
    ['install', '--bridge-codex-home', codexHome], ['install', '--bridge-codex-home', '--bridge-claude'],
    ['install', '--bridge-codex-home', ''], ['install', '--bridge-claude'],
    ['install', '--bridge-codex-home', codexHome, '--bridge-claude'], ['install', '--all'],
    ['build', '--bridge-claude'], ['uninstall', '--bridge-claude'], ['check', '--bridge-claude'],
    ['stage'], ['stage', ''], ['stage', staged, 'extra'], ['stage', staged, ''], ['build', staged], ['check', staged]]) {
    assert.throws(() => run(args), (error) => error.status === 1 && /Use: asb-package\.mjs build\|install\|uninstall\|check\|stage <folder>/.test(String(error.stderr)));
    await assert.rejects(lstat(log), { code: 'ENOENT' });
    await assert.rejects(lstat(home), { code: 'ENOENT' });
    await assert.rejects(lstat(staged), { code: 'ENOENT' });
    await assert.rejects(lstat(path.join(source, 'dist')), { code: 'ENOENT' });
  }
  const optional = 'Optional features (ASB Bridge, phone access, the top bar, and more): run asb features list.';
  assert.equal(run(['install']).split('\n').filter((line) => line === optional).length, 1);
  assert.equal(await readFile(log, 'utf8'), 'runtime\n');
  for (const directory of [codexHome, claudeHome]) await assert.rejects(lstat(directory), { code: 'ENOENT' });
  const version = JSON.parse(await readFile(path.join(source, 'package.json'))).version;
  const installedRoot = path.join(env.XDG_DATA_HOME, 'asb/releases', version);
  assert.ok((await lstat(path.join(home, '.local/bin/asb'))).isFile());
  await assert.rejects(lstat(path.join(env.XDG_DATA_HOME, 'asb/.install-lock')), { code: 'ENOENT' });
  assert.deepEqual(await readdir(path.dirname(installedRoot)), [version]);
});

test('package install and updates add the agy hook and Bridge, honor off and warn on failure', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-package-agy-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const binDir = path.join(home, 'bin');
  const env = { HOME: home, PATH: binDir, XDG_CONFIG_HOME: path.join(home, 'config') };
  const lines = [];
  const options = { sourceRoot, dataDir: path.join(home, 'data'), binDir, env, check: async () => ({ boardOk: false }),
    print: (line) => lines.push(line) };
  await mkdir(binDir);
  await mkdir(path.join(home, '.gemini'));
  await writeFile(path.join(binDir, 'bun'), '#!/bin/sh\nexit 1\n', { mode: 0o755 });
  const agy = path.join(binDir, 'agy');
  await writeFile(agy, `#!/bin/sh
if [ "$2" = add ]; then echo "$@" >> "$HOME/calls"; fi
`, { mode: 0o755 });
  const { launcher } = await install(options);
  assert.ok((await readFile(path.join(home, '.gemini/config/hooks.json'), 'utf8')).includes(launcher));
  assert.ok((await readFile(path.join(home, 'calls'), 'utf8')).startsWith('mcp add asb-bridge '));
  assert.deepEqual(lines, ['Turned on: Antigravity CLI sessions (agy found). To turn it off: asb features remove agy-sessions.']);
  const file = path.join(env.XDG_CONFIG_HOME, 'asb/features.json');
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, '{"version":1,"off":["agy-sessions"]}');
  await writeFile(agy, '#!/bin/sh\nexit 1\n');
  await install(options);
  assert.equal(lines.length, 1);
  await rm(file);
  await install(options);
  assert.match(lines.at(-1), /^Warning: Antigravity CLI sessions: agy mcp add failed/);
});

test('npm postinstall applies defaults only to a global install with its own launcher', async (t) => {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-npm-agy-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  await mkdir(path.join(home, '.gemini'));
  const hooks = path.join(home, '.gemini/config/hooks.json');
  const run = (global) => execFileSync(process.execPath, [path.join(sourceRoot, 'scripts/asb-features.mjs')], { encoding: 'utf8',
    env: { HOME: home, PATH: home, ASB_INSTALLED_LAUNCHER: '/other/asb', npm_lifecycle_event: 'postinstall', npm_config_global: global } });
  assert.equal(run('false'), '');
  await assert.rejects(lstat(hooks), { code: 'ENOENT' });
  assert.match(run('true'), /Warning: Antigravity CLI sessions: ASB Bridge needs agy on PATH/);
  assert.ok((await readFile(hooks, 'utf8')).includes(path.join(sourceRoot, 'scripts/asb.mjs')));
});

test('the install check refuses without the engine tier and continues without the window', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-package-check-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const bin = path.join(temporary, 'bin');
  await mkdir(bin);
  for (const name of ['sqlite3', 'openssl', 'xdg-open']) await writeFile(path.join(bin, name), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  const env = { PATH: bin, ASB_PYTHON: '/opt/python3' };
  const node = { path: '/usr/bin/node', version: '20.19.2', sqlite: false };
  const probe = (values) => async (file, args) => {
    if (file === 'gnome-shell') { assert.deepEqual(args, ['--version']); return { stdout: 'GNOME Shell 48.7\n' }; }
    assert.deepEqual([file, args[0]], ['/opt/python3', '-c']);
    return { stdout: JSON.stringify({ python: '3.11.2', gi: null, gtk: null, adw: null, glib: null, cairo: false, qrcode: false, trayHost: null, ...values }) };
  };
  const check = async (values) => {
    const warnings = [];
    const result = await checkRuntime({ env, platform: 'linux', node, execFile: probe(values), warn: (line) => warnings.push(line) });
    return { result, warnings };
  };
  const board = await check({ gi: '3.42.2', gtk: [4, 18, 0], adw: [1, 7, 0] });
  assert.deepEqual([board.result.pythonExecutable, board.result.sqliteDirectory, board.result.boardOk, board.warnings], ['/opt/python3', bin, true, []]);
  assert.equal(board.result.gnomeShell, 48);
  const old = await check({ gi: '3.42.2', gtk: [4, 8, 3], adw: [1, 2, 2] });
  // Old GTK with PyGObject keeps the Python for the tray.
  assert.deepEqual([old.result.pythonExecutable, old.result.boardOk], ['/opt/python3', false]);
  assert.deepEqual(old.warnings, ['ASB will run without its window: GTK 4.8 is older than 4.12. Libadwaita 1.2 is older than 1.4. Run asb doctor for details.']);
  const noGi = await check({});
  assert.deepEqual([noGi.result.pythonExecutable, noGi.result.boardOk], [null, false]);
  assert.deepEqual(noGi.warnings, ['ASB will run without its window: PyGObject is not installed. Run asb doctor for details.']);
  await rm(path.join(bin, 'openssl'));
  await assert.rejects(checkRuntime({ env, platform: 'linux', node, execFile: probe({}), warn: () => {} }), /^Error: openssl is not installed\.$/);
  await assert.rejects(checkRuntime({ env, platform: 'linux', node: { ...node, version: '18.19.0' }, execFile: probe({}) }), /Node\.js 18\.19\.0 is older than 20\./);

  // The launcher sets ASB_PYTHON only for a Python with PyGObject.
  for (const pythonExecutable of [null, '/opt/python3']) {
    const dataDir = path.join(temporary, `data-${Boolean(pythonExecutable)}`);
    const result = await install({ sourceRoot, dataDir, binDir: path.join(dataDir, 'bin'),
      check: async () => ({ nodeExecutable: process.execPath, pythonExecutable }) });
    const wrapper = await readFile(result.launcher, 'utf8');
    assert.equal(wrapper.includes('ASB_PYTHON'), Boolean(pythonExecutable), wrapper);
    if (pythonExecutable) assert.ok(wrapper.includes("export ASB_PYTHON='/opt/python3'\n"));
  }
});

test('an install without the board writes no icon or desktop entry, and uninstall removes the rest', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-package-engine-only-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const dataDir = path.join(temporary, 'data');
  const options = { sourceRoot, dataDir, binDir: path.join(temporary, 'bin'), env: NO_AGENT_ENV,
    check: async () => ({ nodeExecutable: process.execPath, pythonExecutable: '/opt/python3', boardOk: false }) };
  const result = await install(options);
  const icon = path.join(dataDir, 'icons/hicolor/scalable/apps', `${ASB_APP_ID}.svg`);
  const desktop = path.join(dataDir, 'applications', `${ASB_APP_ID}.desktop`);
  for (const file of [icon, desktop]) await assert.rejects(lstat(file), { code: 'ENOENT' });
  const record = JSON.parse(await readFile(path.join(dataDir, 'asb/install.json'), 'utf8'));
  assert.deepEqual(Object.keys(record.files), ['launcher']);
  const removed = await uninstall(options);
  assert.deepEqual(removed.kept, []);
  assert.deepEqual(removed.removed, [result.directory, result.launcher]);
  await assert.rejects(lstat(path.join(dataDir, 'asb')), { code: 'ENOENT' });
  await assert.rejects(lstat(result.launcher), { code: 'ENOENT' });
});

test('an install without the board removes the icon and desktop entry of a board install, but keeps an edited entry', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-package-board-to-engine-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  for (const edited of [false, true]) {
    const dataDir = path.join(temporary, `data-${edited}`);
    const options = { sourceRoot, dataDir, binDir: path.join(temporary, `bin-${edited}`), env: NO_AGENT_ENV };
    const runtime = { nodeExecutable: process.execPath, pythonExecutable: '/opt/python3' };
    const icon = path.join(dataDir, 'icons/hicolor/scalable/apps', `${ASB_APP_ID}.svg`);
    const desktop = path.join(dataDir, 'applications', `${ASB_APP_ID}.desktop`);
    await install({ ...options, check: async () => ({ ...runtime, boardOk: true }) });
    for (const file of [icon, desktop]) assert.ok((await lstat(file)).isFile());
    if (edited) await writeFile(desktop, 'User edit.\n');
    const result = await install({ ...options, check: async () => ({ ...runtime, boardOk: false }) });
    await assert.rejects(lstat(icon), { code: 'ENOENT' });
    if (edited) assert.equal(await readFile(desktop, 'utf8'), 'User edit.\n');
    else await assert.rejects(lstat(desktop), { code: 'ENOENT' });
    const record = JSON.parse(await readFile(path.join(dataDir, 'asb/install.json'), 'utf8'));
    assert.deepEqual(Object.keys(record.files), ['launcher']);
    const removed = await uninstall(options);
    // An edited entry is not ASB's own: uninstall keeps it and the install record.
    assert.deepEqual(removed.kept, edited ? [desktop] : []);
    assert.deepEqual(removed.removed, [result.directory, result.launcher]);
    if (edited) assert.equal(await readFile(desktop, 'utf8'), 'User edit.\n');
    else await assert.rejects(lstat(path.join(dataDir, 'asb')), { code: 'ENOENT' });
  }
});

test('safe unknown install-record files stay managed and edited, linked, or unlisted files stay protected', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-managed-package-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const options = { sourceRoot, dataDir: path.join(temporary, 'data'), binDir: path.join(temporary, 'bin'), env: NO_AGENT_ENV,
    check: async () => ({ nodeExecutable: process.execPath, pythonExecutable: '/usr/bin/python3' }) };
  const current = await install(options);
  const manifestPath = path.join(options.dataDir, 'asb/install.json');
  const name = 'extras/.synthetic-managed.txt';
  const managedPath = path.join(current.directory, name);
  const bytes = Buffer.from('Synthetic managed file.\n');
  const seedManaged = async () => {
    const manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
    await mkdir(path.dirname(managedPath), { recursive: true });
    await writeFile(managedPath, bytes);
    manifest.releases[current.version][name] = sha256(bytes);
    await writeFile(manifestPath, `${JSON.stringify(manifest)}\n`);
  };
  await seedManaged();
  await install(options);
  await assert.rejects(lstat(managedPath), { code: 'ENOENT' });
  await seedManaged();
  await writeFile(managedPath, 'User edit.\n');
  await assert.rejects(install(options), /edited release file/);
  assert.ok((await uninstall(options)).kept.includes(current.directory));
  assert.equal(await readFile(managedPath, 'utf8'), 'User edit.\n');
  await writeFile(managedPath, bytes);
  const unlisted = path.join(current.directory, 'user-file.txt');
  await writeFile(unlisted, 'User file.\n');
  await assert.rejects(install(options), /contains other files/);
  assert.ok((await uninstall(options)).kept.includes(current.directory));
  await rm(unlisted);
  const outside = path.join(temporary, 'outside.txt');
  await writeFile(outside, 'Outside file.\n');
  await rm(managedPath);
  await symlink(outside, managedPath);
  await assert.rejects(install(options), /linked or non-file/);
  assert.ok((await uninstall(options)).kept.includes(current.directory));
  assert.equal(await readFile(outside, 'utf8'), 'Outside file.\n');
  await rm(managedPath);
  await writeFile(managedPath, bytes);
  assert.deepEqual((await uninstall(options)).kept, []);
  await assert.rejects(lstat(current.directory), { code: 'ENOENT' });
  await assert.rejects(lstat(path.join(options.dataDir, 'asb')), { code: 'ENOENT' });
  assert.equal(await readFile(outside, 'utf8'), 'Outside file.\n');
});

test('install records reject traversal, ambiguous separators, controls, versions, and malformed hashes before removal', async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-record-shape-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  const dataDir = path.join(temporary, 'data');
  const manifestPath = path.join(dataDir, 'asb/install.json');
  await mkdir(path.dirname(manifestPath), { recursive: true });
  const outside = path.join(temporary, 'outside.txt');
  await writeFile(outside, 'Outside file.\n');
  const record = (name, hash = 'a'.repeat(64), release = '1.3.0') => ({
    appId: ASB_APP_ID, schema: 1, version: '1.3.0', releases: { [release]: { [name]: hash } }, files: {},
  });
  const invalid = ['', '.', '..', '../outside.txt', 'src/../outside.txt', '/outside.txt', './file', 'src/./file',
    'src//file', 'src/', 'src\\file', 'C:/file', 'C:file', 'src/\u0000file', 'src/\nfile', 'src/%2e%2e/file']
    .map((name) => record(name));
  invalid.push(record('file', 'invalid'), record('file', 'A'.repeat(64)), record('file', ['a'.repeat(64)]),
    record('file', 'a'.repeat(64), '../outside'), { ...record('file'), version: '../outside' });
  for (const value of invalid) {
    const bytes = `${JSON.stringify(value)}\n`;
    await writeFile(manifestPath, bytes);
    await assert.rejects(uninstall({ dataDir, binDir: path.join(temporary, 'bin') }), /install record/);
    assert.equal(await readFile(manifestPath, 'utf8'), bytes);
    assert.equal(await readFile(outside, 'utf8'), 'Outside file.\n');
  }
});

test('the Windows CI list names existing test files once, and the workflow runs that list', async () => {
  const list = JSON.parse(await readFile(new URL('./windows-tests.json', import.meta.url), 'utf8'));
  assert.ok(list.length > 0 && new Set(list).size === list.length);
  for (const file of list) {
    assert.match(file, /^test\/[a-z0-9-]+\.test\.mjs$/);
    assert.ok((await lstat(new URL(`../${file}`, import.meta.url))).isFile(), file);
  }
  for (const file of ['test/machine-group.test.mjs', 'test/machine-peers.test.mjs', 'test/platform-paths.test.mjs']) assert.ok(list.includes(file), file);
  const workflow = await readFile(new URL('../.github/workflows/test.yml', import.meta.url), 'utf8');
  assert.ok(workflow.includes("require('./test/windows-tests.json')"));
  assert.match(workflow, /runs-on: windows-latest/);
});

test('the npm package has the runtime files, the asb command, and no tests, documents, Android, or demo files', () => {
  const pkg = JSON.parse(execFileSync('npm', ['pack', '--dry-run', '--json', '--ignore-scripts'], { cwd: fileURLToPath(new URL('..', import.meta.url)),
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }))[0];
  const files = pkg.files.map((item) => item.path);
  for (const file of RUNTIME_FILES) assert.ok(files.includes(file), file);
  // A machine of a group sends RUNTIME_FILES to a machine with the other system, so the list has all files of the npm package.
  assert.deepEqual(files.filter((file) => !RUNTIME_FILES.includes(file) && !/^src\/[^/]+\.d\.mts$/.test(file)), []);
  assert.deepEqual(files.filter((file) => /^(android|demo|docs|test|nix|dist|\.impeccable|bridge\/src|bridge\/test)\/|^flake\./.test(file)), []);
  // npm links bin files; the POSIX launcher needs the execute bit too.
  assert.ok(pkg.files.find((item) => item.path === 'scripts/asb.mjs').mode & 0o111);
});


const panelNames = ['metadata.json', 'extension.js', 'model.js', 'stylesheet.css', 'icons/asb-chat-symbolic.svg',
  'icons/asb-claude-symbolic.svg', 'icons/asb-openai-symbolic.svg', 'icons/asb-opencode-symbolic.svg', 'icons/asb-antigravity-symbolic.svg',
  'icons/asb-pi-symbolic.svg', 'icons/asb-mcode-symbolic.svg'].sort();
const panelFolder = (options) => path.join(options.dataDir, 'gnome-shell/extensions', PANEL_UUID);
const panelOptions = async (t) => {
  const temporary = await mkdtemp(path.join(os.tmpdir(), 'asb-panel-package-'));
  t.after(() => rm(temporary, { recursive: true, force: true }));
  return { sourceRoot, dataDir: path.join(temporary, 'data'), binDir: path.join(temporary, 'bin'), env: NO_AGENT_ENV,
    check: async () => ({ boardOk: false, gnomeShell: 48 }) };
};
const copySource = async (folder) => {
  for (const file of RUNTIME_FILES) {
    await mkdir(path.dirname(path.join(folder, file)), { recursive: true });
    await copyFile(path.join(sourceRoot, file), path.join(folder, file));
  }
  return folder;
};
const panelRecord = async (options) => JSON.parse(await readFile(path.join(options.dataDir, 'asb/install.json'), 'utf8'));

test('the panel runtime has exactly the eight contract files and npm ships its folder', async () => {
  assert.equal(PANEL_UUID, 'asb@jamir-boop.github.io');
  assert.deepEqual(RUNTIME_FILES.filter((file) => file.startsWith('gnome-shell/')), panelNames.map((name) => `gnome-shell/${name}`));
  const pkg = JSON.parse(await readFile(path.join(sourceRoot, 'package.json'), 'utf8'));
  assert.equal(pkg.files[pkg.files.indexOf('assets/') + 1], 'gnome-shell/');
});

test('panel installs add, keep identical bytes, and update changed source bytes with owned digests and modes', async (t) => {
  const options = await panelOptions(t);
  assert.equal((await install(options)).panel, 'added');
  const record = await panelRecord(options);
  assert.deepEqual(Object.keys(record.files).filter((key) => key.startsWith('panel/')), panelNames.map((name) => `panel/${name}`));
  for (const name of panelNames) {
    const file = path.join(panelFolder(options), name);
    const bytes = await readFile(path.join(sourceRoot, 'gnome-shell', name));
    assert.deepEqual(await readFile(file), bytes);
    assert.equal((await lstat(file)).mode & 0o777, 0o644);
    assert.equal(record.files[`panel/${name}`], sha256(bytes));
  }
  assert.equal((await install(options)).panel, 'same');
  const source = await copySource(path.join(path.dirname(options.dataDir), 'source'));
  await writeFile(path.join(source, 'gnome-shell/model.js'), 'Changed source.\n');
  assert.equal((await install({ ...options, sourceRoot: source })).panel, 'updated');
  assert.equal(await readFile(path.join(panelFolder(options), 'model.js'), 'utf8'), 'Changed source.\n');
  assert.equal((await panelRecord(options)).files['panel/model.js'], sha256('Changed source.\n'));
});

test('old or absent GNOME Shell does not install the panel and removes only owned previous files', async (t) => {
  for (const runtime of [{ gnomeShell: 44 }, {}]) {
    const options = await panelOptions(t);
    const check = async () => ({ boardOk: false, ...runtime });
    assert.equal((await install({ ...options, check })).panel, 'none');
    await assert.rejects(lstat(panelFolder(options)), { code: 'ENOENT' });
    assert.equal((await install(options)).panel, 'added');
    assert.equal((await install({ ...options, check })).panel, 'none');
    await assert.rejects(lstat(panelFolder(options)), { code: 'ENOENT' });
    assert.equal((await install(options)).panel, 'added');
    const foreign = path.join(panelFolder(options), 'foreign.txt');
    await writeFile(foreign, 'Foreign.\n');
    await install({ ...options, check });
    assert.deepEqual(await readdir(panelFolder(options)), ['foreign.txt']);
    assert.equal(await readFile(foreign, 'utf8'), 'Foreign.\n');
    assert.ok(!Object.keys((await panelRecord(options)).files).some((key) => key.startsWith('panel/')));
  }
});

test('an unowned panel file prevents all panel writes and prints one warning', async (t) => {
  for (const edited of [false, true]) {
    const options = await panelOptions(t);
    if (edited) await install(options);
    await mkdir(panelFolder(options), { recursive: true });
    const file = path.join(panelFolder(options), 'metadata.json');
    await writeFile(file, 'Foreign metadata.\n');
    const before = await Promise.all(panelNames.map(async (name) => readFile(path.join(panelFolder(options), name)).catch(() => null)));
    const warnings = [], warn = console.warn;
    let result;
    try { console.warn = (line) => warnings.push(line); result = await install(options); }
    finally { console.warn = warn; }
    assert.equal(result.panel, 'kept');
    assert.deepEqual(warnings, [`ASB kept a GNOME Shell extension that it does not own: ${panelFolder(options)}`]);
    for (const [i, name] of panelNames.entries()) assert.deepEqual(await readFile(path.join(panelFolder(options), name)).catch(() => null), before[i]);
    assert.ok(!Object.keys((await panelRecord(options)).files).some((key) => key.startsWith('panel/')));
  }
});

test('panel uninstall removes owned files and empty folders but keeps an edited file and manifest', async (t) => {
  for (const edited of [false, true]) {
    const options = await panelOptions(t);
    await install(options);
    const file = path.join(panelFolder(options), 'model.js');
    if (edited) await writeFile(file, 'User edit.\n');
    const result = await uninstall(options);
    assert.deepEqual(result.kept, edited ? [file] : []);
    for (const name of panelNames) {
      const target = path.join(panelFolder(options), name);
      if (edited && target === file) { assert.equal(await readFile(file, 'utf8'), 'User edit.\n'); continue; }
      assert.ok(result.removed.includes(target));
      await assert.rejects(lstat(target), { code: 'ENOENT' });
    }
    await assert.rejects(lstat(path.join(panelFolder(options), 'icons')), { code: 'ENOENT' });
    if (edited) assert.ok(await panelRecord(options));
    else {
      await assert.rejects(lstat(panelFolder(options)), { code: 'ENOENT' });
      await assert.rejects(lstat(path.join(options.dataDir, 'asb/install.json')), { code: 'ENOENT' });
    }
  }
});

test('a failure after panel writes removes new files or restores every previous byte', async (t) => {
  for (const existing of [false, true]) {
    const options = await panelOptions(t);
    if (existing) await install(options);
    const before = existing ? await Promise.all(panelNames.map((name) => readFile(path.join(panelFolder(options), name)))) : [];
    const source = await copySource(path.join(path.dirname(options.dataDir), 'source'));
    await writeFile(path.join(source, 'gnome-shell/model.js'), 'Update to roll back.\n');
    const script = path.join(source, 'scripts/asb-package.mjs');
    let code = await readFile(script, 'utf8');
    code = code.replace('ASB_APP_ID, registerAppIcon }', 'ASB_APP_ID, registerAppIcon as realRegisterAppIcon }');
    code += '\nconst registerAppIcon = (options) => { if (options.checkOnly) return realRegisterAppIcon(options); throw new Error("Failure after panel write."); };\n';
    await writeFile(script, code);
    const failing = await import(pathToFileURL(script).href);
    await assert.rejects(failing.install({ ...options, sourceRoot: source, check: async () => ({ gnomeShell: 48 }) }), /Failure after panel write/);
    for (const [i, name] of panelNames.entries()) {
      const target = path.join(panelFolder(options), name);
      if (existing) assert.deepEqual(await readFile(target), before[i]);
      else await assert.rejects(lstat(target), { code: 'ENOENT' });
    }
    if (existing) assert.equal((await install(options)).panel, 'same');
    else await assert.rejects(lstat(path.join(options.dataDir, 'asb/install.json')), { code: 'ENOENT' });
  }
});

test('panel manifest paths and hashes reject traversal before removal', async (t) => {
  const options = await panelOptions(t);
  await install(options);
  const record = await panelRecord(options);
  for (const [key, hash] of [['panel/../outside', 'a'.repeat(64)], ['panel//outside', 'a'.repeat(64)], ['panel/model.js', 'invalid']]) {
    await writeFile(path.join(options.dataDir, 'asb/install.json'), JSON.stringify({ ...record, files: { ...record.files, [key]: hash } }));
    await assert.rejects(uninstall(options), /Invalid ASB install record/);
    assert.deepEqual(await readFile(path.join(panelFolder(options), 'model.js')), await readFile(path.join(sourceRoot, 'gnome-shell/model.js')));
  }
});

test('GNOME Shell major detection uses only its injected runner with a five-second timeout', async () => {
  for (const [stdout, expected] of [['GNOME Shell 48.7\n', 48], ['GNOME Shell 45.0', 45], ['GNOME Shell 3.38.6', 3], ['nothing', 0]]) {
    assert.equal(await gnomeShellMajor({ execFile: async (file, args, options) => {
      assert.equal(file, 'gnome-shell');
      assert.deepEqual(args, ['--version']);
      assert.deepEqual(options, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], timeout: 5000 });
      return { stdout };
    } }), expected);
  }
  for (const error of [new Error('Unavailable.'), Object.assign(new Error('Timeout.'), { code: 'ETIMEDOUT' })]) {
    assert.equal(await gnomeShellMajor({ execFile: async () => { throw error; } }), 0);
  }
});

test('GVariant string arrays parse quotes and escapes and reject malformed text', () => {
  for (const text of ['@as []', '[]']) assert.deepEqual(parseStringList(text), []);
  assert.deepEqual(parseStringList("['a@b', 'c@d']"), ['a@b', 'c@d']);
  assert.deepEqual(parseStringList('["a@b"]'), ['a@b']);
  assert.deepEqual(parseStringList(String.raw`['it\'s']`), ["it's"]);
  assert.deepEqual(parseStringList(String.raw`['a\\b']`), ['a\\b']);
  assert.deepEqual(parseStringList(String.raw`["a\"b"]`), ['a"b']);
  for (const text of ['a', "['a'", "['a' 'b']", '', "['a',]", '[] trailing', String.raw`['a\q']`]) assert.equal(parseStringList(text), null, text);
  assert.equal(formatStringList(['a', 'b']), "['a', 'b']");
  assert.equal(formatStringList([]), '[]');
  for (const list of [[], ['a', 'b'], ["it's", 'a"b', 'a\\b', "\\'"]]) assert.deepEqual(parseStringList(formatStringList(list)), list);
});

test('enablePanel appends exactly one enabled UUID and never changes disabled extensions', async () => {
  const base = ['org.gnome.shell', 'enabled-extensions'];
  for (const [stdout, expected] of [["['other@extension']", [['get', ...base], ['set', ...base, `['other@extension', '${PANEL_UUID}']`]]],
    [`['${PANEL_UUID}']`, [['get', ...base]]], ['invalid', [['get', ...base]]]]) {
    const calls = [];
    assert.equal(await enablePanel({ execFile: async (file, args, options) => {
      assert.equal(file, 'gsettings');
      assert.equal(options.timeout, 5000);
      calls.push(args);
      return { stdout };
    } }), stdout !== 'invalid');
    assert.deepEqual(calls, expected);
    assert.ok(!JSON.stringify(calls).includes('disabled-extensions'));
  }
  for (const failure of ['get', 'set']) {
    assert.equal(await enablePanel({ execFile: async (file, args) => {
      if (args[0] === failure) throw new Error('Failed.');
      return { stdout: '[]' };
    } }), false);
  }
});


test('disablePanel preserves other extensions and refuses malformed lists and failed writes', async () => {
  const calls = [];
  const execFile = async (file, args) => { calls.push([file, ...args]); return { stdout: `['one', '${PANEL_UUID}', 'two']` }; };
  assert.equal(await disablePanel({ execFile }), true);
  assert.deepEqual(calls[1], ['gsettings', 'set', 'org.gnome.shell', 'enabled-extensions', "['one', 'two']"]);
  assert.equal(await disablePanel({ execFile: async () => ({ stdout: 'invalid' }) }), false);
  assert.equal(await disablePanel({ execFile: async (file, args) => {
    if (args[0] === 'set') throw new Error('Failed.');
    return { stdout: `['${PANEL_UUID}']` };
  } }), false);
});

test('main leaves the panel setting alone on first install and upgrade on GNOME 46', async (t) => {
  const options = await panelOptions(t);
  const home = path.dirname(options.dataDir);
  const source = await copySource(path.join(home, 'source'));
  const script = path.join(source, 'scripts/asb-package.mjs');
  const code = await readFile(script, 'utf8');
  await writeFile(script, code.replace('const runtime = await (options.check || checkRuntime)();',
    'const runtime = { boardOk: false, gnomeShell: 46 };'));
  const log = path.join(home, 'calls');
  await writeFile(path.join(home, 'gsettings'), '#!/bin/sh\necho "$@" >> "$HOME/calls"\necho "[]"\n', { mode: 0o755 });
  const env = { HOME: home, PATH: home, XDG_DATA_HOME: options.dataDir, XDG_CONFIG_HOME: path.join(home, 'config'),
    XDG_RUNTIME_DIR: path.join(home, 'run'), XDG_STATE_HOME: path.join(home, 'state'), CLAUDE_CONFIG_DIR: path.join(home, '.claude') };
  const run = () => execFileSync(process.execPath, [script, 'install'], { env, encoding: 'utf8' }).trim().split('\n').at(-1);
  assert.equal(run(), 'ASB added its top-bar extension. It is off. To turn it on, run: asb features add panel');
  await writeFile(path.join(source, 'gnome-shell/model.js'), 'Updated.');
  assert.equal(run(), 'The ASB top-bar extension changed. GNOME Shell loads the new version when it starts again.');
  assert.equal(run(), '}');
  await assert.rejects(lstat(log), { code: 'ENOENT' });
});

for (const kind of ['extension', 'parent', 'file', 'old-shell']) {
  test(`install keeps a linked panel ${kind} path and continues without panel ownership`, async (t) => {
    const options = await panelOptions(t);
    if (kind === 'old-shell') options.check = async () => ({ boardOk: false, gnomeShell: 44 });
    const outside = path.join(path.dirname(options.dataDir), 'outside');
    let linked;
    if (kind === 'file') {
      await writeFile(outside, 'Outside file.\n');
      await mkdir(panelFolder(options), { recursive: true });
      linked = path.join(panelFolder(options), 'metadata.json');
    } else if (kind === 'parent') {
      await mkdir(outside);
      linked = path.dirname(panelFolder(options));
      await mkdir(path.dirname(linked), { recursive: true });
    } else {
      await mkdir(path.join(outside, 'icons'), { recursive: true });
      linked = panelFolder(options);
      await mkdir(path.dirname(linked), { recursive: true });
    }
    await symlink(outside, linked);
    const warnings = [], warn = console.warn;
    let result;
    try { console.warn = (line) => warnings.push(line); result = await install(options); }
    finally { console.warn = warn; }
    assert.equal(result.panel, kind === 'old-shell' ? 'none' : 'kept');
    assert.deepEqual(warnings, [`ASB kept a GNOME Shell extension that it does not own: ${panelFolder(options)}`]);
    assert.ok((await lstat(linked)).isSymbolicLink());
    assert.ok(!Object.keys((await panelRecord(options)).files).some((key) => key.startsWith('panel/')));
    if (kind === 'file') {
      assert.equal(await readFile(outside, 'utf8'), 'Outside file.\n');
      assert.deepEqual(await readdir(panelFolder(options)), ['metadata.json']);
    } else {
      assert.deepEqual(await readdir(outside), kind === 'parent' ? [] : ['icons']);
      if (kind !== 'parent') assert.deepEqual(await readdir(path.join(outside, 'icons')), []);
    }
  });
}

test('panel uninstall keeps linked folders and their outside empty icons folder', async (t) => {
  const options = await panelOptions(t);
  const outside = path.join(path.dirname(options.dataDir), 'outside');
  await mkdir(path.join(outside, 'icons'), { recursive: true });
  await install(options);
  await rm(panelFolder(options), { recursive: true });
  await symlink(outside, panelFolder(options));
  const result = await uninstall(options);
  assert.deepEqual(result.kept, panelNames.map((name) => path.join(panelFolder(options), name)));
  assert.ok((await lstat(path.join(outside, 'icons'))).isDirectory());
  assert.ok((await lstat(panelFolder(options))).isSymbolicLink());
  assert.ok(await panelRecord(options));
});

test('build metadata is shipped and git archives substitute its commit and time', async (t) => {
  assert.ok(RUNTIME_FILES.includes('src/build.txt'));
  const source = await readFile(new URL('../src/build.txt', import.meta.url), 'utf8');
  assert.ok((await readFile(new URL('../.gitattributes', import.meta.url), 'utf8')).split('\n').includes('src/build.txt export-subst'));
  const cwd = fileURLToPath(new URL('..', import.meta.url));
  try { execFileSync('git', ['rev-parse', '--git-dir'], { cwd, stdio: 'pipe' }); }
  catch {
    // A git archive export (such as a source download from GitHub) already has the commit and time.
    assert.match(source, /^(\$Format:%H %ct\$|[0-9a-f]{40} [0-9]{1,12})\n$/);
    t.skip('Git archive check skipped outside a git checkout.');
    return;
  }
  assert.equal(source, '$Format:%H %ct$\n');
  const archive = execFileSync('git', ['archive', 'HEAD', 'src/build.txt'], { cwd });
  const text = execFileSync('tar', ['-xOf', '-', 'src/build.txt'], { input: archive, encoding: 'utf8' });
  assert.match(text, /^[0-9a-f]{40} [0-9]{1,12}\n$/);
  assert.equal(text.trim(), execFileSync('git', ['log', '-1', '--format=%H %ct'], { cwd, encoding: 'utf8' }).trim());
  // A build from the checkout itself (CI, a clone) fills the build file from git too.
  const staged = await mkdtemp(path.join(os.tmpdir(), 'asb-stage-'));
  t.after(() => rm(staged, { recursive: true, force: true }));
  await stage(staged);
  assert.equal(await readFile(path.join(staged, 'src/build.txt'), 'utf8'), text);
});
