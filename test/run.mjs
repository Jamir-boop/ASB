// Runs node --test with a temp home: HOME, XDG_*, CLAUDE_CONFIG_DIR (on Windows also USERPROFILE, APPDATA, LOCALAPPDATA) point into
// one temp folder for the whole run, so a test that forgets its own paths never reaches the real files. ASB_TEST_HOME names the
// folder (test/test-home.test.mjs checks it). Use: node test/run.mjs [node --test arguments and files]; no files = Node's default set.
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

// Node's default test patterns match test/**/*.mjs, so node --test also runs this file as a test file: then it does nothing.
if (!process.env.NODE_TEST_CONTEXT && !process.execArgv.includes('--test')) {
  const root = mkdtempSync(path.join(os.tmpdir(), 'asb-test-home-'));
  const folders = {
    CLAUDE_CONFIG_DIR: path.join(root, '.claude'),
    XDG_CONFIG_HOME: path.join(root, '.config'),
    XDG_STATE_HOME: path.join(root, '.local', 'state'),
    XDG_DATA_HOME: path.join(root, '.local', 'share'),
    XDG_CACHE_HOME: path.join(root, '.cache'),
    // One profile for the whole run, so a cache in it (the one of PowerShell) is made once per run, not per file.
    ...(process.platform === 'win32'
      ? { USERPROFILE: root, APPDATA: path.join(root, 'AppData', 'Roaming'), LOCALAPPDATA: path.join(root, 'AppData', 'Local') } : {}),
  };
  for (const folder of Object.values(folders)) mkdirSync(folder, { recursive: true });
  const env = { ...process.env, ...folders, HOME: root, XDG_RUNTIME_DIR: path.join(root, 'run'), ASB_TEST_HOME: root };
  mkdirSync(env.XDG_RUNTIME_DIR, { mode: 0o700 });

  const finish = (code) => {
    try {
      rmSync(root, { recursive: true, force: true, maxRetries: 5 });
    } catch (error) {
      console.error(`test/run.mjs: could not remove ${root}: ${error.message}`);
    }
    process.exit(code);
  };
  // Node.js 20 has no such option and ends at its name.
  const options = process.allowedNodeEnvironmentFlags.has('--experimental-strip-types') ? ['--no-experimental-strip-types'] : [];
  const child = spawn(process.execPath, ['--test', ...options, ...process.argv.slice(2)], { stdio: 'inherit', env });
  for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => child.kill(signal));
  child.on('error', (error) => {
    console.error(`test/run.mjs: ${error.message}`);
    finish(1);
  });
  child.on('exit', (code, signal) => finish(code ?? 128 + (os.constants.signals[signal] ?? 0)));
}
