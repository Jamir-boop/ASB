// Opens the board, or runs the follow mode (`--follow`) for an open board of ASB 1.x. The desktop entry of an npm install of 1.x starts this file, so it gets
// the programs as `asb` does.
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { main } from './asb.mjs';

// A start through a link does nothing, as in 1.x.
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv[2] === '--follow' ? ['--follow'] : []);
}
