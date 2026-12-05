// Phone gateway tests with a real listener: the env of the gateway, and one machine certificate per test file.
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { after, before } from 'node:test';
import { createPhoneGateway } from '../src/phone-gateway.mjs';

// On Windows the gateway makes its certificate with Windows PowerShell 5.1 in this env. It gets the whole env, as from the engine:
// with a short temp env, one certificate took 18 to 30 s on the Windows CI (the step stops at 30 s). Under test/run.mjs this env is
// the run's temp profile (USERPROFILE, APPDATA, LOCALAPPDATA), one for all test files, so its caches are made once per run.
// The tests pass every ASB path explicitly (settings, message, voice, files, and TLS), so no ASB path comes from the env.
export const gatewayEnv = (env) => (process.platform === 'win32' ? { ...process.env, ...env } : env);

// A temp TLS folder for the test file: its certificate is made before the tests and the folder goes after them. The step's
// time on Windows, and its error on any platform, go to the test output, so a red CI run shows them.
export function fileTls(prefix) {
  const tls = { dir: '' };
  let home = '';
  before(async () => {
    home = await mkdtemp(path.join(os.tmpdir(), prefix));
    tls.dir = path.join(home, 'tls');
    const gateway = createPhoneGateway({ localPort: 4629, settingsPath: path.join(home, 'phone.json'), filesDir: path.join(home, 'phone-files'),
      tlsDir: tls.dir, env: gatewayEnv({ HOME: home }) });
    const started = Date.now();
    try {
      await gateway.credentials();
      if (process.platform === 'win32') console.log(`phone certificate made in ${Date.now() - started} ms`);
    } catch (error) {
      console.log(`phone certificate failed after ${Date.now() - started} ms: ${error.message}${error.stderr ? `\n${error.stderr}` : ''}`);
    }
  });
  after(() => home && rm(home, { recursive: true, force: true }));
  return tls;
}
