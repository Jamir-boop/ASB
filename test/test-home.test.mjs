import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, realpath, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { cacheDir, configDir, runtimeDir, stateDir } from '../src/platform-paths.mjs';
import { phoneSettingsPath, phoneTlsDir } from '../src/phone-gateway.mjs';

// npm test runs the tests through test/run.mjs, with a temp home in ASB_TEST_HOME: then the default paths never reach the real
// files. Platform-neutral (test/windows-tests.json). Without ASB_TEST_HOME this test fails before it writes anything: a skip
// would leave the run green while every other test ran with the real home.
test('npm test runs with a temp home, and the default ASB paths and a default write stay inside it', async () => {
  const root = process.env.ASB_TEST_HOME;
  if (!root) assert.fail('Run the tests with npm test (test/run.mjs), not node --test directly.');
  const within = (base, file) => {
    const relative = path.relative(base, file);
    return !relative.startsWith('..') && !path.isAbsolute(relative);
  };
  for (const [name, file] of Object.entries({ homedir: os.homedir(), phoneSettingsPath: phoneSettingsPath(), phoneTlsDir: phoneTlsDir(),
    configDir: configDir(), stateDir: stateDir(), runtimeDir: runtimeDir(), cacheDir: cacheDir() })) {
    assert.ok(within(root, file), `${name}: ${file} is not inside ${root}`);
  }

  const file = phoneSettingsPath();
  await mkdir(path.dirname(file), { recursive: true });
  // wx: never replace (or then delete) a file that this test did not write.
  await writeFile(file, '{}\n', { flag: 'wx' });
  try {
    assert.ok(within(await realpath(root), await realpath(file)), `${file} was written outside ${root}`);
  } finally {
    await rm(file, { force: true });
  }
});
