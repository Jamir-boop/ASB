// The events of `fs.watch` of Node.js for one script of file actions, for tests/baseline/part_snapshot/live_watch.rs. It needs Linux.
// Use: node make-board-snapshot-watch.mjs > board-snapshot-watch.json
// Each step of the result: [its actions, the events that they gave as "<watch> <kind> <name>"].
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'asb-watch-events-'));
const at = (name) => path.join(root, name);
const watches = new Map();
let events = [];
const actions = {
  watch: (label, name) => watches.set(label, fs.watch(at(name), { recursive: false }, (kind, file) => events.push(`${label} ${kind} ${file}`))),
  close: (label) => watches.get(label).close(),
  mkdir: (name) => fs.mkdirSync(at(name)),
  link: (target, name) => fs.symlinkSync(at(target), at(name)),
  write: (name, text) => fs.writeFileSync(at(name), text),
  writeBytes: (name, bytes) => fs.writeFileSync(Buffer.concat([Buffer.from(at(name)), Buffer.from(bytes)]), ''),
  append: (name, text) => fs.appendFileSync(at(name), text),
  truncate: (name) => fs.truncateSync(at(name), 0),
  chmod: (name, mode) => fs.chmodSync(at(name), mode),
  touch: (name) => fs.utimesSync(at(name), 1, 1),
  read: (name) => fs.readFileSync(at(name)),
  list: (name) => fs.readdirSync(at(name)),
  rename: (from, to) => fs.renameSync(at(from), at(to)),
  unlink: (name) => fs.unlinkSync(at(name)),
  rmdir: (name) => fs.rmdirSync(at(name)),
};
const steps = [
  [['mkdir', 'folder'], ['mkdir', 'folder/sub'], ['mkdir', 'other'], ['link', 'folder', 'link'], ['write', 'file', ''],
    ['watch', 'root', 'folder'], ['watch', 'link', 'link'], ['watch', 'sub', 'folder/sub'], ['watch', 'file', 'file']],
  [['write', 'folder/a', 'x']],
  [['write', 'folder/empty', '']],
  [['append', 'folder/a', 'x']],
  [['append', 'folder/a', 'x'], ['append', 'folder/a', 'y'], ['append', 'folder/empty', 'x'], ['append', 'folder/a', 'x']],
  [['truncate', 'folder/a']],
  [['write', 'folder/a', 'new']],
  [['chmod', 'folder/a', 0o600]],
  [['chmod', 'folder/sub', 0o700]],
  [['chmod', 'folder', 0o700]],
  [['touch', 'folder/a']],
  [['read', 'folder/a'], ['list', 'folder']],
  [['write', 'folder/sub/deep', 'x']],
  [['append', 'file', 'x']],
  [['writeBytes', 'folder/a', [0xe2, 0x82, 0xff, 0xf0, 0x9f]]],
  [['write', 'folder/é 🙂.jsonl', '']],
  // In, inside, and out, and a file that takes the place of another one.
  [['write', 'other/in', 'x'], ['rename', 'other/in', 'folder/in']],
  [['rename', 'folder/in', 'folder/inside']],
  [['rename', 'folder/inside', 'folder/sub/inside']],
  [['rename', 'folder/sub/inside', 'other/out']],
  [['write', 'folder/a.tmp', 'x'], ['rename', 'folder/a.tmp', 'folder/a']],
  [['unlink', 'folder/a']],
  [['mkdir', 'folder/new'], ['rmdir', 'folder/new']],
  // The end of one of two watches of a folder.
  [['close', 'link'], ['write', 'folder/b', '']],
  [['watch', 'link', 'link'], ['write', 'folder/c', '']],
  [['close', 'root'], ['write', 'folder/d', '']],
  [['watch', 'root', 'folder'], ['write', 'folder/e', '']],
  // The folder goes away and comes back.
  [['rename', 'folder', 'away']],
  [['write', 'away/f', '']],
  [['rename', 'away', 'folder'], ['write', 'folder/g', '']],
  // The end of a folder and of a file, and new ones with the same name.
  [['unlink', 'folder/sub/deep'], ['rmdir', 'folder/sub']],
  [['mkdir', 'folder/sub'], ['write', 'folder/sub/deep', '']],
  [['unlink', 'file']],
  [['write', 'file', 'x']],
  [['close', 'sub'], ['watch', 'sub', 'folder/sub'], ['append', 'folder/sub/deep', 'x']],
];

let marked = null;
fs.mkdirSync(at('marks'));
const marks = fs.watch(at('marks'), (kind, name) => marked?.(name));
const result = [];
for (const [index, step] of steps.entries()) {
  for (const [name, ...values] of step) actions[name](...values);
  // The events have the order of the actions, so the one of the mark is the last.
  const mark = new Promise((resolve) => { marked = (name) => { if (name === String(index)) resolve(); }; });
  fs.mkdirSync(at(`marks/${index}`));
  await mark;
  result.push([step, events]);
  events = [];
}
marks.close();
for (const watch of watches.values()) watch.close();
fs.rmSync(root, { recursive: true });
process.stdout.write(`[\n${result.map((step) => JSON.stringify(step)).join(',\n')}\n]\n`);
