import { test, expect } from 'bun:test';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { version } from '../src/version';

const dist = join(import.meta.dir, '..', 'dist');
const posix = test.skipIf(process.platform === 'win32');

test('the files of agy, mcode, and Pi have the version of the Bridge', () => {
  for (const name of ['agy', 'mcode', 'pi-host'])
    expect(readFileSync(join(dist, `${name}.js`), 'utf8').match(/\{name:"asb-bridge",version:"([0-9]+\.[0-9]+\.[0-9]+)"/)?.[1]).toBe(version);
  expect(readFileSync(join(dist, 'agy.js'), 'utf8')).toBe(readFileSync(join(dist, 'mcode.js'), 'utf8'));
});

posix('a session of ASB 1.x that starts the file with Bun gets the newest copy of the program', async () => {
  // The temporary folder of macOS is a link, and Bun gives the real path of the file.
  const data = realpathSync(mkdtempSync(join(tmpdir(), 'asb-bridge-start-')));
  const bundle = join(data, 'asb-bridge', 'mcode', 'mcode.js'), bin = join(data, 'asb-bridge', 'bin'), noExecve = join(data, 'no-execve.js');
  const run = async (options: string[], ...args: string[]) => {
    // The session has another data folder than the command that installed.
    const child = Bun.spawn([process.execPath, '--no-env-file', ...options, bundle, ...args],
      { env: { ...process.env, XDG_DATA_HOME: join(data, 'other') }, stdin: 'pipe', stdout: 'pipe', stderr: 'pipe' });
    child.stdin.write('hello\n');
    await child.stdin.end();
    const [output, error, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
    return { pid: child.pid, output, error, code };
  };
  try {
    mkdirSync(join(bundle, '..'), { recursive: true });
    copyFileSync(join(dist, 'mcode.js'), bundle);
    writeFileSync(noExecve, 'process.execve = undefined;');
    for (const [name, atS] of [[`${version}-aaaaaaaaaaaa`, 2000], [`${version}-bbbbbbbbbbbb`, 1000], ['0.15.9-cccccccccccc', 3000]] as const) {
      const program = join(bin, name, 'asb');
      mkdirSync(join(bin, name), { recursive: true });
      writeFileSync(program, `#!/bin/sh\nread -r line\necho "${name} $$ $line" "$@"\nexit 7\n`);
      chmodSync(program, 0o755);
      utimesSync(program, atS, atS);
    }
    const result = await run([], '--keep', '{"agyPid":5}');
    expect(result.output).toBe(`${version}-aaaaaaaaaaaa ${result.pid} hello ${bundle} --keep {"agyPid":5}\n`);
    expect(result.code).toBe(7);
    // As on Windows: the program is a child, and a keeper gets the process ID that the 1.x server writes down.
    for (const [args, more] of [[['--keep', '{"agyPid":5}'], true], [[], false]] as const) {
      const other = await run(['--preload', noExecve], ...args);
      const pid = Number(other.output.split(' ')[1]);
      expect(other.output).toBe(`${[`${version}-aaaaaaaaaaaa`, pid, 'hello', bundle, ...args, ...more ? [other.pid] : []].join(' ')}\n`);
      expect(pid).not.toBe(other.pid);
      expect(other.code).toBe(7);
    }
    rmSync(join(bin, `${version}-aaaaaaaaaaaa`), { recursive: true });
    rmSync(join(bin, `${version}-bbbbbbbbbbbb`), { recursive: true });
    const missing = await run([]);
    expect(missing.code).toBe(1);
    expect(missing.error).toContain('Run asb bridge install again.');
  } finally { rmSync(data, { recursive: true, force: true }); }
});
