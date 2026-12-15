import { readlinkSync } from 'node:fs';
import { until } from './until';

// Bun's stdin: 'pipe' can be a socket pair. A real pipe needs no ptrace permission between siblings.
export async function streamJsonChild() {
  const script = [
    'import os, sys',
    'reader, writer = os.pipe()',
    'os.dup2(reader, 0)',
    'sys.stdout.buffer.write(sys.stdin.buffer.readline())',
  ].join('\n');
  const child = Bun.spawn(['python3', '-c', script, '--input-format', 'stream-json'], { stdin: 'ignore', stdout: 'pipe' });
  try {
    await until(() => readlinkSync(`/proc/${child.pid}/fd/0`).startsWith('pipe:['), 'stream-json pipe');
    return child;
  } catch (error) {
    child.kill();
    throw error;
  }
}
