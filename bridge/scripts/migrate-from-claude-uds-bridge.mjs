import { spawn } from 'node:child_process';
import { once } from 'node:events';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

// A start through a link does nothing, as in 1.x.
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const executable = process.platform === 'win32' ? 'asb.exe' : 'asb';
  const program = fileURLToPath(new URL(`../../bin/${executable}`, import.meta.url));
  let child;
  // A signal for this script alone goes to the program. Ctrl+C is there already, and a second signal does no harm: the program has no work at its end.
  const pass = (signal) => child?.kill(signal);
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP'];
  // Before the program starts: a signal that ends only this script would leave the program alone.
  for (const signal of signals) process.on(signal, pass);
  try {
    child = spawn(program, ['migrate-from-claude-uds-bridge', ...process.argv.slice(2)], {
      stdio: 'inherit', env: { ...process.env, ASB_NODE: process.env.ASB_NODE || process.execPath },
    });
    const [code, end] = await once(child, 'exit');
    for (const signal of signals) process.off(signal, pass);
    if (end) process.kill(process.pid, end);
    process.exitCode = code ?? 1;
  } catch (error) {
    // The second text is the one of `spawnSync`.
    const command = ['asb migrate-from-claude-uds-bridge', ...process.argv.slice(2)].join(' ');
    console.error(`ASB Bridge migration failed: ${error.code === 'ENOENT' ? `This folder has no ASB program. Use an installed ASB: ${command}` : `spawnSync ${program} ${error.code}`}`);
    process.exitCode = 1;
  }
}
