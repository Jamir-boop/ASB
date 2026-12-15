import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { main, connectorPath, funnelCommand } from '../scripts/asb-connector.mjs';

const version = ['tailscale', 'version'];
const state = ['tailscale', 'status', '--json'];
const mappings = ['tailscale', 'funnel', 'status', '--json'];
const probes = [version, state, mappings];
const apt = ['apt-cache', 'policy', 'tailscale'];
const dnf = ['dnf', 'info', 'tailscale'];
const pacman = ['pacman', '-Si', 'tailscale'];
const missing = Object.assign(new Error('not found'), { code: 'ENOENT' });
const needsLogin = JSON.stringify({ BackendState: 'NeedsLogin' });
const running = JSON.stringify({ BackendState: 'Running' });
const permission = new Error('Access denied: use sudo');
const site = (port) => ({ Handlers: { '/': { Proxy: `http://127.0.0.1:${port}` } } });
const busy = { 'pc.test:443': site(3000) };
const web = (Web) => JSON.stringify({ Web });
const start = ['pkexec', 'systemctl', 'enable', '--now', 'tailscaled'];
const signIn = ['pkexec', 'tailscale', 'up', '--operator=owner', '--accept-dns=false', '--accept-routes=false'];
const operator = ['pkexec', 'tailscale', 'set', '--operator=owner'];
const publish = ['tailscale', 'funnel', '--bg', '--https=8443', '--yes', 'http://127.0.0.1:4631'];
const install = ['pkexec', 'apt-get', 'install', '-y', 'tailscale'];
const candidate = '  Candidate: 1.106.5';
const debian = 'ID=debian\nVERSION_CODENAME="trixie"';

async function fixture(t) {
  const home = await mkdtemp(path.join(os.tmpdir(), 'asb-tunnel-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const env = { HOME: home, XDG_CONFIG_HOME: home, PATH: home };
  async function run(action, expected, responses, options = {}) {
    const calls = [], out = [], err = [];
    const exec = async (file, args, { timeoutMs }) => {
      calls.push([file, ...args]);
      assert.ok(timeoutMs > 0);
      const response = responses[calls.length - 1];
      if (response instanceof Error) throw response;
      return typeof response === 'string' ? { stdout: response } : response;
    };
    const args = action === 'public-url' ? [action] : ['tunnel', action];
    if (!options.text) args.push('--json');
    const code = await main(args, { env, platform: 'linux', user: 'owner', osRelease: debian, ...options, exec,
      print: (line) => out.push(line), printError: (line) => err.push(line) });
    assert.deepEqual(calls, expected, `${action}: ${err}`);
    if (options.error) {
      assert.notEqual(code, 0);
      assert.deepEqual(out, []);
      assert.equal(err.length, 1);
      assert.match(err[0], /^asb connector: [^\n]+$/);
      assert.doesNotMatch(err[0], /SECRET/);
      return err[0];
    }
    assert.equal(code, 0, err.join(' '));
    assert.deepEqual(err, []);
    if (options.text) return out;
    assert.equal(out.length, 1);
    assert.ok(!out[0].includes('\n'));
    return JSON.parse(out[0]);
  }
  return { run, env };
}

test('status and plan follow the first incomplete step, without changes', async (t) => {
  const { run } = await fixture(t);
  const empty = { platform: 'unsupported', installed: false, version: null, running: false, signedIn: false, operator: false,
    funnel: 'off', httpsPort: null, publicUrl: null, taken: [], next: 'unsupported' };
  for (const platform of ['win32', 'darwin']) {
    assert.deepEqual(await run('status', [], [], { platform }), empty);
    assert.deepEqual((await run('plan', [], [], { platform })).commands, []);
    await run('setup', [], [], { platform, error: true });
  }
  const linux = { ...empty, platform: 'linux', next: 'install' };
  assert.deepEqual(await run('status', [version], [missing]), linux);
  const installed = { ...linux, installed: true, version: '1.106.5', next: 'start' };
  const active = { ...installed, running: true, next: 'sign-in' };
  const signed = { ...active, signedIn: true, next: 'operator' };
  const ready = { ...signed, operator: true, next: 'funnel' };
  for (const [answers, status, commands] of [
    [[new Error('not running')], installed, [start]], [[needsLogin], active, [signIn]], [[running, permission], signed, [operator]],
    [[running, '{}'], ready, [funnelCommand({ port: 4631 }, 4631, 443)]],
    [[running, web(busy)], { ...ready, taken: [443] }, [publish]],
    [[running, web({ 'pc.test:443': site(4631) })], { ...ready, next: 'done', publicUrl: 'https://pc.test', httpsPort: 443, funnel: 'on' }, []],
  ]) {
    const calls = probes.slice(0, answers.length + 1);
    const replies = ['1.106.5\n  build', ...answers];
    assert.deepEqual(await run('status', calls, replies), status);
    const plan = await run('plan', calls, replies);
    assert.equal(plan.next, status.next);
    assert.deepEqual(plan.commands, commands);
    if (status.next === 'sign-in') assert.match(plan.text, /joins your Tailscale network/);
  }
});

test('Debian setup asks for curl before it adds the Tailscale repository', async (t) => {
  const { run } = await fixture(t);
  const error = await run('setup', [version, apt, dnf, pacman, ['curl', '--version']],
    [missing, missing, missing, missing, missing], { error: true });
  assert.equal(error, 'asb connector: Install curl first, then run asb connector tunnel setup again.');
});

test('install plan prefers system packages and uses only the official repository as a fallback', async (t) => {
  const { run } = await fixture(t);
  const plan = async (osRelease, ...answers) => (await run('plan', [version, apt, dnf, pacman, ['curl', '--version']].slice(0, answers.length + 1),
    [missing, ...answers], { osRelease })).commands;
  assert.deepEqual(await plan(debian, candidate), [install]);
  assert.deepEqual(await plan(debian, 'Candidate: (none)', missing, missing, 'curl'), [['pkexec', 'sh', '-c', `set -e
curl -fsS https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg -o /usr/share/keyrings/tailscale-archive-keyring.gpg
curl -fsS https://pkgs.tailscale.com/stable/debian/trixie.tailscale-keyring.list -o /etc/apt/sources.list.d/tailscale.list
chmod 644 /usr/share/keyrings/tailscale-archive-keyring.gpg /etc/apt/sources.list.d/tailscale.list
apt-get update
apt-get install -y tailscale`]]);
  const fedora = ['pkexec', 'dnf', 'install', '-y', 'tailscale'];
  assert.deepEqual(await plan('ID=fedora', missing, 'tailscale'), [fedora]);
  assert.deepEqual(await plan('ID=fedora', missing, missing, missing), [['pkexec', 'dnf', 'config-manager', 'addrepo',
    '--from-repofile=https://pkgs.tailscale.com/stable/fedora/tailscale.repo'], fedora]);
  assert.deepEqual(await plan('ID=arch', missing, missing, 'tailscale'), [['pkexec', 'pacman', '-S', '--noconfirm', 'tailscale']]);
  assert.deepEqual(await plan('ID=other', missing, missing, missing), []);
  await run('setup', [version, apt, dnf, pacman], Array(4).fill(missing), { osRelease: 'ID=other', error: true });
});

test('setup runs only the planned step and returns browser links without printing command errors', async (t) => {
  const { run } = await fixture(t);
  const v = '1.106.5';
  const stopped = new Error('daemon stopped');
  const url = 'https://login.tailscale.com/a/SECRET';
  assert.deepEqual(await run('setup', [version, apt, install, version, state], [missing, candidate, '', v, stopped]),
    { done: 'install', next: 'start', url: null, publicUrl: null });
  assert.deepEqual(await run('setup', [version, state, start, version, state], [v, stopped, '', v, needsLogin]),
    { done: 'start', next: 'sign-in', url: null, publicUrl: null });
  assert.deepEqual(await run('setup', [version, state, signIn], [v, needsLogin, { stderr: `Open ${url}\n` }]),
    { done: 'sign-in', next: 'sign-in', url, publicUrl: null });
  assert.deepEqual(await run('setup', [...probes, operator, ...probes], [v, running, permission, '', v, running, '{}']),
    { done: 'operator', next: 'funnel', url: null, publicUrl: null });
  assert.deepEqual(await run('setup', [...probes, publish], [v, running, web(busy), `Allow ${url}\n`]),
    { done: 'funnel', next: 'funnel', url, publicUrl: null });
  const on = web({ ...busy, 'pc.test:8443': site(4631) });
  assert.deepEqual(await run('setup', [...probes, publish, ...probes], [v, running, web(busy), '', v, running, on]),
    { done: 'funnel', next: 'done', url: null, publicUrl: 'https://pc.test:8443' });
  await run('setup', [...probes, publish], [v, running, web(busy), new Error('SECRET')], { error: true });
  const text = await run('setup', [version, state, signIn], [v, needsLogin, url], { text: true });
  assert.equal(text[1], JSON.stringify(signIn));
});

test('Funnel flags match the Tailscale 1.106.5 help and only the configured connector port can be published', async (t) => {
  const help = `  --bg, --bg=false
  --https value
  --yes, --yes=false`;
  assert.deepEqual(funnelCommand({ port: 4631 }, 4631, 8443), publish);
  for (const flag of publish.slice(2, -1)) assert.ok(help.includes(`  ${flag.split('=')[0]}`));
  for (const port of [4629, 4630, 4700]) assert.throws(() => funnelCommand({ port: 4631 }, port, 443));
  const { run, env } = await fixture(t);
  const file = connectorPath(env, 'linux');
  await mkdir(path.dirname(file), { recursive: true });
  for (const port of [4629, 4630, 4700]) {
    await writeFile(file, JSON.stringify({ schema: 2, port, connectors: {} }));
    if (port !== 4700) assert.throws(() => funnelCommand({ port }, port, 443));
    const result = await run('plan', port === 4700 ? probes : [], ['1.106.5', running, '{"TCP":{"443":{},"8443":{}}}'], { error: port !== 4700 });
    if (port === 4700) assert.deepEqual(result.commands, [['tailscale', 'funnel', '--bg', '--https=10000', '--yes', 'http://127.0.0.1:4700']]);
  }
});

test('stop and automatic address detection select only the connector mapping', async (t) => {
  const { run } = await fixture(t);
  for (const port of [8443, 10000]) {
    const data = web({ ...busy, [`pc.test:${port}`]: site(4631) });
    assert.deepEqual(await run('public-url', [mappings], [data]), { publicUrl: `https://pc.test:${port}`, source: 'detected' });
    assert.deepEqual(await run('stop', [...probes, ['tailscale', 'funnel', `--https=${port}`, 'off']], ['1.106.5', running, data, '']),
      { stopped: true, httpsPort: port });
  }
  assert.deepEqual(await run('stop', probes, ['1.106.5', running, web(busy)]), { stopped: false, httpsPort: null });
  const shared = site(4631);
  shared.Handlers['/other'] = { Text: 'keep' };
  await run('stop', probes, ['1.106.5', running, web({ 'pc.test:443': shared })], { error: true });
});

test('invalid system values fail before any command', async (t) => {
  const { run } = await fixture(t);
  for (const options of [{ user: 'a;id' }, { user: '-root' }, { osRelease: 'ID=a/b' }, { osRelease: 'ID=ubuntu\nVERSION_CODENAME=$(id)' }]) {
    await run('setup', [], [], { ...options, error: true });
  }
});

test('setup refuses ambiguous status or occupied ports and does nothing for an existing mapping', async (t) => {
  const { run } = await fixture(t);
  const v = '1.106.5';
  await run('setup', [version, state], [v, '{"BackendState":"Starting"}'], { error: true });
  for (const data of ['null', 'not JSON', '{"Web":[]}', new Error('SECRET'),
    JSON.stringify({ Web: busy, TCP: { 8443: { TCPForward: 'localhost:3000' } }, Foreground: { session: { TCP: { 10000: {} } } } })]) {
    await run('setup', probes, [v, running, data], { error: true });
  }
  assert.deepEqual(await run('setup', probes, [v, running, web({ 'pc.test:443': site(4631) })]),
    { done: 'done', next: 'done', url: null, publicUrl: 'https://pc.test' });
});
