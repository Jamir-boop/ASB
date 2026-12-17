// The ASB Pi extension on the Node side: `asb bridge install --pi` and `uninstall --pi` in a temp home, its status, the doctor line,
// and a Node import of the built extension with a stand-in Pi API. The real pi binary never runs: a stand-in file on PATH only.
import test from 'node:test';
import assert from 'node:assert/strict';
import { chmod, mkdir, mkdtemp, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { main, piDoctor, ROOT, statusPi } from '../scripts/asb-bridge.mjs';

const linux = { skip: process.platform !== 'linux' };

async function home(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'asb-pi-extension-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const bin = path.join(dir, 'bin');
  await mkdir(bin);
  const env = { HOME: dir, PATH: bin, CLAUDE_CONFIG_DIR: path.join(dir, 'claude') };
  return { dir, bin, env, agent: path.join(dir, '.pi', 'agent'), folder: path.join(dir, '.pi', 'agent', 'extensions', 'asb-bridge') };
}

async function tree(root) {
  const files = new Map();
  const walk = async (folder) => {
    for (const entry of await readdir(folder, { withFileTypes: true }).catch(() => [])) {
      const file = path.join(folder, entry.name);
      if (entry.isDirectory()) await walk(file);
      else files.set(path.relative(root, file), await readFile(file));
    }
  };
  await walk(root);
  return files;
}

async function quiet(run) {
  const log = console.log;
  console.log = () => {};
  try { return await run(); } finally { console.log = log; }
}

test('install --pi writes only extensions/asb-bridge, refuses a changed folder, and uninstall removes only that folder', linux, async (t) => {
  const f = await home(t);
  // The owner's own extension and settings in the same agent folder must not change.
  await mkdir(path.join(f.agent, 'extensions'), { recursive: true });
  await writeFile(path.join(f.agent, 'extensions', 'rtk.ts'), 'export default function () {}\n');
  await writeFile(path.join(f.agent, 'settings.json'), '{"theme":"dark"}\n');
  const before = await tree(f.dir);
  const context = { env: f.env, home: f.dir, platform: 'linux' };
  assert.equal(await quiet(() => main(['install', '--pi'], context)), 0);
  const after = await tree(f.dir);
  const added = [...after.keys()].filter((file) => !before.has(file)).sort();
  assert.deepEqual(added, ['index.js', 'host.js', 'package.json', 'asb-bridge.json', '.asb-bridge.json']
    .map((name) => path.join('.pi', 'agent', 'extensions', 'asb-bridge', name)).sort());
  for (const [file, bytes] of before) assert.deepEqual(after.get(file), bytes, file);
  assert.equal((await stat(f.folder)).mode & 0o777, 0o700);
  for (const name of ['index.js', 'host.js', 'package.json', 'asb-bridge.json', '.asb-bridge.json']) {
    assert.equal((await stat(path.join(f.folder, name))).mode & 0o777, 0o600, name);
  }
  assert.deepEqual(await readFile(path.join(f.folder, 'index.js')), await readFile(path.join(ROOT, 'bridge/dist/pi.js')));
  assert.deepEqual(await readFile(path.join(f.folder, 'host.js')), await readFile(path.join(ROOT, 'bridge/dist/pi-host.js')));
  const version = JSON.parse(await readFile(path.join(ROOT, 'bridge/package.json'), 'utf8')).version;
  assert.deepEqual(JSON.parse(await readFile(path.join(f.folder, 'package.json'), 'utf8')), { name: 'asb-bridge', version, type: 'module' });
  assert.deepEqual(JSON.parse(await readFile(path.join(f.folder, 'asb-bridge.json'), 'utf8')), { schema: 1, claudeConfigDir: f.env.CLAUDE_CONFIG_DIR,
    stateDir: path.join(f.dir, '.local', 'state', 'asb-bridge', 'pi') });
  // Status: no pi on PATH here, the extension is current. A second install changes nothing.
  assert.deepEqual(await statusPi(context), { detected: false, bun: false, directory: f.folder, extension: 'current', version,
    liveReceivers: 0, liveReceiverSessions: [] });
  const installed = await tree(f.dir);
  assert.equal(await quiet(() => main(['install', '--pi'], context)), 0);
  assert.deepEqual(await tree(f.dir), installed);
  // A changed folder: modified, and no change without --force.
  await writeFile(path.join(f.folder, 'host.js'), 'changed');
  assert.equal((await statusPi(context)).extension, 'modified');
  await assert.rejects(quiet(() => main(['install', '--pi'], context)), /will not change a modified bridge skill/);
  await assert.rejects(quiet(() => main(['uninstall', '--pi'], context)), /will not change a modified bridge skill/);
  assert.equal(await quiet(() => main(['install', '--pi', '--force'], context)), 0);
  assert.equal((await statusPi(context)).extension, 'current');
  // Another ASB Bridge build: old.
  await writeFile(path.join(f.folder, '.asb-bridge.json'), JSON.stringify({ owner: 'asb-bridge', files: Object.fromEntries(await Promise.all(
    ['index.js', 'host.js', 'package.json', 'asb-bridge.json'].map(async (name) => [name, (await import('node:crypto')).createHash('sha256')
      .update(name === 'host.js' ? Buffer.from('older build') : await readFile(path.join(f.folder, name))).digest('hex')]))) }));
  await writeFile(path.join(f.folder, 'host.js'), 'older build');
  assert.equal((await statusPi(context)).extension, 'old');
  assert.equal(await quiet(() => main(['uninstall', '--pi'], context)), 0);
  assert.deepEqual(await tree(f.dir), before);
  assert.deepEqual(await readdir(path.join(f.agent, 'extensions')), ['rtk.ts']);
});

test('the doctor line names the extension state and Bun, and is absent without pi and the extension', linux, async (t) => {
  const f = await home(t);
  const lines = async () => {
    const checks = [];
    await piDoctor((id, group, status, detail) => checks.push([id, group, status, detail]), { env: f.env, home: f.dir, platform: 'linux' });
    return checks;
  };
  assert.deepEqual(await lines(), []);
  // A stand-in pi and bun on PATH (never run): found.
  for (const name of ['pi', 'bun']) {
    await writeFile(path.join(f.bin, name), '#!/bin/sh\nexit 1\n');
    await chmod(path.join(f.bin, name), 0o755);
  }
  assert.deepEqual(await lines(), [['pi', 'Options', 'info', 'Pi extension: missing; Bun: found']]);
  await quiet(() => main(['install', '--pi'], { env: f.env, home: f.dir, platform: 'linux' }));
  // The install keeps the Bun that it found for a Pi started without it on PATH.
  assert.equal(JSON.parse(await readFile(path.join(f.folder, 'asb-bridge.json'), 'utf8')).bun, path.join(f.bin, 'bun'));
  assert.deepEqual(await lines(), [['pi', 'Options', 'ok', 'Pi extension: current; Bun: found']]);
  // The saved Bun counts when PATH has no Bun, as the extension starts it.
  const noPath = [];
  await piDoctor((...check) => noPath.push(check), { env: { ...f.env, PATH: '/nonexistent' }, home: f.dir, platform: 'linux' });
  assert.deepEqual(noPath, [['pi', 'Options', 'ok', 'Pi extension: current; Bun: found']]);
  await writeFile(path.join(f.folder, 'index.js'), 'changed');
  assert.deepEqual(await lines(), [['pi', 'Options', 'warn', 'Pi extension: modified; Bun: found']]);
  // No Bun: no receiver, so a current extension warns too.
  await quiet(() => main(['install', '--pi', '--force'], { env: f.env, home: f.dir, platform: 'linux' }));
  await rm(path.join(f.bin, 'bun'));
  assert.deepEqual(await lines(), [['pi', 'Options', 'warn', 'Pi extension: current; Bun: not found']]);
});

test('the built extension loads in Node, registers the three Bridge tools, and starts nothing without a session', async () => {
  const { default: extension } = await import('../bridge/dist/pi.js');
  assert.equal(typeof extension, 'function');
  const tools = [];
  const events = [];
  extension({ on: (name) => events.push(name), registerTool: (tool) => tools.push(tool), sendUserMessage: () => assert.fail('no delivery') });
  assert.deepEqual(tools.map((tool) => tool.name), ['list_sessions', 'send_message', 'status']);
  assert.deepEqual(events, ['session_start', 'agent_start', 'agent_settled', 'session_shutdown']);
  const send = tools[1];
  assert.deepEqual(send.parameters.properties.notify_when_idle, { default: false, type: 'boolean' });
  assert.equal(send.parameters.required, undefined);
  assert.match(send.description, /enters the current Pi turn/);
  // No session: the tool answers with the reason and never throws into Pi.
  const result = await tools[2].execute('call-1', {});
  assert.deepEqual(result, { content: [{ type: 'text', text: 'ASB Bridge is not available: The Pi session has not started.' }], details: {}, isError: true });
  // A Pi API that throws at load never reaches Pi.
  assert.doesNotThrow(() => extension({ on() { throw new Error('boom'); }, registerTool() {}, sendUserMessage() {} }));
});
