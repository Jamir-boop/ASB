// The entry of agy or mcode starts the private copy of the ASB program with the path of this file, and `asb bridge status` reads the version here.
// A session that was open during the update from ASB 1.x still starts this file with Bun. Then it becomes that program, with the same process ID.
import { spawn } from 'node:child_process';
import { readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';

const bridge = {name:"asb-bridge",version:"0.16.0"};
const windows = process.platform === 'win32';
// Next to the folder of this file, so that the environment of the session does not matter.
const copies = join(import.meta.dirname, '..', 'bin');
const madeAtMs = (file) => statSync(file, { throwIfNoEntry: false })?.mtimeMs ?? 0;
const programs = readdirSync(copies).filter((name) => name.startsWith(`${bridge.version}-`))
  .map((name) => join(copies, name, windows ? 'asb.exe' : 'asb')).filter(madeAtMs);
const program = programs.sort((a, b) => madeAtMs(b) - madeAtMs(a))[0];
if (!program) throw new Error(`ASB Bridge has no program in ${copies}. Run asb bridge install again.`);
const args = process.argv.slice(1);
if (!windows) process.execve?.(program, [program, ...args], process.env);
// Windows, and a Bun without execve. The 1.x server that starts a keeper writes down the process ID of this Bun, so the keeper gets it.
if (args[1] === '--keep') args.push(String(process.pid));
const child = spawn(program, args, { stdio: 'inherit', windowsHide: true });
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => child.kill(signal));
child.on('error', (error) => { console.error(error.message); process.exit(1); });
child.on('exit', (code) => process.exit(code ?? 1));
