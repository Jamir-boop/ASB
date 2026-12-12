import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';
import { createOpenLimit, liveSessionProcess, resumeSession } from '../src/session-resume.mjs';

const row = { provider: 'codex', cwd: '/some folder', externalId: '01234567-89ab-cdef-0123-456789abcdef' };
const io = { procDir: os.homedir(), platform: 'linux', stat: async () => ({ isDirectory: () => true }), findExecutable: (name) => `/bin/${name}` };
for (const [provider, name, action, extra] of [
  ['claude-desktop-code', 'claude', '--resume', { CLAUDE_CONFIG_DIR: '/profile' }],
  ['codex', 'codex', 'resume', { CODEX_HOME: '/profile' }], ['antigravity', 'agy', '--conversation', {}],
]) test(`${name}: fixed argv, no permission flags, and source environment`, async () => {
  let unref = false;
  const spawn = (...args) => {
    assert.deepEqual(args, ['/bin/kitty', ['--directory', row.cwd, `/bin/${name}`, action, row.externalId],
      { env: { ...process.env, ...extra }, detached: true, stdio: 'ignore' }]);
    const child = new EventEmitter();
    child.unref = () => { unref = true; };
    queueMicrotask(() => child.emit('spawn'));
    return child;
  };
  assert.equal((await resumeSession({ ...row, provider }, '/profile', { ...io, spawn })).result, 'opened');
  assert.ok(unref);
});

test('resume refuses invalid IDs, folders, platforms, and missing programs', async () => {
  for (const [patch, options, message] of [
    [{ externalId: '--yolo' }, {}, 'ASB cannot open this session.'],
    [{ cwd: 'relative' }, {}, 'The session folder is gone.'],
    [{}, { stat: async () => { throw new Error(); } }, 'The session folder is gone.'],
    [{}, { stat: () => ({ isDirectory: () => false }) }, 'The session folder is gone.'],
    [{}, { platform: 'win32' }, 'CLI resume needs kitty on Linux.'],
    [{}, { findExecutable: () => '' }, 'kitty is not installed.'],
    [{}, { findExecutable: (name) => name === 'kitty' ? '/kitty' : '' }, 'codex is not installed.'],
  ]) assert.deepEqual(await resumeSession({ ...row, ...patch }, '/profile', { ...io, ...options, spawn: assert.fail }), { result: 'refused', message });
});

test('one pending per reference and three successful opens per rolling minute', async () => {
  let now = 0;
  const limit = createOpenLimit(() => now);
  const opened = () => ({ result: 'opened' });
  const pending = limit('a', opened);
  assert.equal((await limit('a', assert.fail)).code, 'busy');
  await pending;
  assert.equal((await limit('a', () => { throw Error('/secret'); })).result, 'refused');
  for (const ref of ['b', 'c']) assert.deepEqual(await limit(ref, opened), opened());
  now = 59_999;
  assert.deepEqual(await limit('d', assert.fail), { result: 'refused', code: 'busy', message: 'busy' });
  now++;
  assert.deepEqual(await limit('d', opened), opened());
});

test('only a process of this user with the exact binary and ID prevents a second writer', async (t) => {
  const procDir = await mkdtemp(path.join(os.tmpdir(), 'fake-proc-'));
  t.after(() => rm(procDir, { force: true, recursive: true }));
  await mkdir(path.join(procDir, '100'));
  await mkdir(path.join(procDir, '101'));
  const cmdline = path.join(procDir, '101', 'cmdline');
  const options = { procDir, uid: process.getuid() };
  for (const args of [['/bin/claude-extra', row.externalId], ['claude', `prefix${row.externalId}`], ['codex', row.externalId]]) {
    await writeFile(cmdline, args.join('\0'));
    assert.equal(await liveSessionProcess('claude', row.externalId, options), false);
  }
  await writeFile(cmdline, ['node', '/bin/claude', '--resume', row.externalId.toUpperCase()].join('\0'));
  assert.equal(await liveSessionProcess('claude', row.externalId, { ...options, uid: options.uid + 1 }), false);
  assert.equal(await liveSessionProcess('claude', row.externalId, options), true);
});
