// Makes machine-group.json: the rules of `group.json`, the join links, and the machine names of the baseline for fixed and random input (always the same).
// Use: node make-machine-group.mjs <baseline folder> [<cases for each function>] > machine-group.json
// A larger count or another SEED gives a longer check: `ASB_MACHINE_GROUP=<file> cargo test -p asb-core --test baseline machine_group`.
// Each input and result is the JSON text of the value, so half an emoji and the order of the keys stay.
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [baseline, count = '250'] = process.argv.slice(2);
const { activeMembers, activePhones, buildJoinLink, createMachineGroup, loadGroup, loadGroupSettings, mergeGroup, parseJoinLink, saveGroup, suggestName, validateGroup } =
  await import(pathToFileURL(path.resolve(baseline, 'src', 'machine-group.mjs')));

// A small fixed random source (mulberry32).
let seed = Number(process.env.SEED ?? 20261224);
const random = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
};
const int = (max) => Math.floor(random() * max);
const pick = (list) => list[int(list.length)];
const some = (chance) => random() < chance;
const many = (make, total = Number(count)) => Array.from({ length: total }, (_, index) => make(index));
const list = (max, make) => Array.from({ length: int(max + 1) }, make);
const json = JSON.stringify;

const letters = ['a', 'b', 'c', 'd', 'e', 'f', '1', '0'];
const names = ['debian', 'homeLP', 'workLP', 'Debian', 'a.b_c-d', 'x'.repeat(32), 'PC-2', 'pc-2', '7', 'tower'];
const times = [0, 1, 10, 10, 20, 30, 1e21 / 1e21, 2 ** 53 - 1, 1766400000123];
const id = (letter = pick(letters)) => letter.repeat(16);
const address = () => pick([
  () => ({ kind: 'lan', address: `192.168.1.${int(5)}` }), () => ({ kind: 'zerotier', address: `10.147.17.${int(5)}` }),
  () => ({ kind: 'tailscale', address: `100.${pick([64, 100, 127])}.0.${int(5)}` }), () => ({ address: `172.${pick([16, 31])}.0.${int(5)}`, kind: 'lan' })])();
const addresses = () => {
  const items = Array.from({ length: 1 + int(3) }, address);
  return items.filter((item, index) => items.findIndex((other) => other.address === item.address) === index);
};
// A regular expression takes a list with one good text, and digits as a number.
const loose = (value) => some(0.04) ? [value] : value;
const member = (letter, name = pick(names)) => ({ machineId: id(letter), name, certFingerprint: letter.repeat(64), addresses: addresses(),
  port: pick([1024, 4630, 65535]), addedBy: loose(id()), addedAtMs: pick(times) });
const phone = (deviceId) => ({ deviceId, name: pick(['Phone', 'Redmi 😀', 'half \ud83d', 'x'.repeat(64), ' ']), tokenHash: loose(pick(letters).repeat(64)), addedBy: loose(id()), addedAtMs: pick(times) });
const phoneIds = ['0123456789ab', 'ba9876543210', 'aaaaaaaaaaaa', '000000000001', '123456789012', 123456789012, 'ffffffffffff'];
const tombstone = (letter) => ({ machineId: loose(id(letter)), certFingerprint: loose((some(0.9) ? letter : pick(letters)).repeat(64)), removedBy: loose(id()), removedAtMs: pick(times) });
const removedPhone = (deviceId) => ({ deviceId: loose(deviceId), removedBy: loose(id()), removedAtMs: pick(times) });
const subset = (items, chance) => items.filter(() => some(chance));
const shuffled = (value) => some(0.1) ? Object.fromEntries(Object.entries(value).sort(() => random() - 0.5)) : value;
const group = (withSelf = true) => {
  const taken = new Set();
  const members = subset(letters, 0.35).map((letter) => member(letter)).filter(({ name }) => !taken.has(name.toLowerCase()) && taken.add(name.toLowerCase()));
  const self = members.length ? { self: { machineId: members[0].machineId, name: pick(names) } } : {};
  return shuffled({ schema: 1, groupId: '0123456789abcdef', ...(withSelf ? self : {}), members: members.map(shuffled), removed: subset(letters, 0.15).map(tombstone),
    phones: subset(phoneIds, 0.25).map(phone).map(shuffled), removedPhones: subset(phoneIds, 0.15).map(removedPhone) });
};

const odd = () => pick([null, true, false, 0, 1, -1, 1.5, 2 ** 53, -0, 80, 1023, 65536, 70000, '', ' ', 'a', 'A'.repeat(16), `${id('a')}\n`, 'g'.repeat(16), id('a').slice(1), `${id('a')}a`, id('a'), 'a'.repeat(64),
  '4630', '0123456789ab', 123456789012, '\ud83d', '😀', 'x'.repeat(33), 'x'.repeat(65), '😀'.repeat(64), '😀'.repeat(65), 'bad\u0007', '\u0085', [], {}, [id('a')], [['a'.repeat(64)]], [null], [1, 2], { a: 1 }, { toString: 1 },
  [{}], [{ kind: 'lan', address: '8.8.8.8' }], [{ kind: 'lan', address: '100.64.0.1' }], [{ kind: 'tailscale', address: '10.0.0.1' }], [{ kind: 'wifi', address: '10.0.0.1' }], [{ kind: 'lan', address: '010.0.0.1' }],
  [{ kind: 'lan', address: '10.0.0.1' }, { kind: 'zerotier', address: '10.0.0.1' }], [{ kind: ['lan'], address: '10.0.0.1' }],
  Array.from({ length: 8 }, (_, index) => ({ kind: 'lan', address: `10.0.0.${index}` })), Array.from({ length: 9 }, (_, index) => ({ kind: 'lan', address: `10.0.0.${index}` }))]);
// Changes one value somewhere in the group, or takes away, adds, or doubles a key or an entry.
const damaged = (value) => {
  const copy = structuredClone(value);
  let place = copy;
  while (some(0.75)) {
    const inner = Object.values(place).filter((item) => item !== null && typeof item === 'object' && Object.keys(item).length);
    if (!inner.length) break;
    place = pick(inner);
  }
  const keys = Object.keys(place);
  const key = keys.length ? pick(keys) : 'x';
  if (Array.isArray(place)) pick([() => place.push(structuredClone(place[key] ?? null)), () => place.splice(Number(key) || 0, 1), () => { place[key] = odd(); }])();
  else pick([() => { place[key] = odd(); }, () => { place[key] = odd(); }, () => { delete place[key]; }, () => { place[pick(['extra', '', '0', 'self', 'a,b'])] = odd(); }])();
  return copy;
};
const hex = (number, size) => number.toString(16).padStart(size, '0');
const longList = (field, length, make) => ({ ...group(), [field]: Array.from({ length }, (_, index) => make(index)) });
const manyMembers = (length) => {
  const members = Array.from({ length }, (_, index) => ({ ...member('a', `m${index}`), machineId: hex(index, 16), certFingerprint: hex(index, 16) + 'e'.repeat(48) }));
  return { ...group(), self: { machineId: hex(0, 16), name: 'm0' }, members, removed: [] };
};
const limits = [31, 32, 33].map(manyMembers).concat([63, 64, 65].map((length) => longList('phones', length, (index) => phone(hex(index, 12)))),
  [255, 256, 257].map((length) => longList('removed', length, (index) => ({ ...tombstone('a'), machineId: hex(index, 16) }))),
  [255, 256, 257].map((length) => longList('removedPhones', length, (index) => removedPhone(hex(index, 12)))));
const tried = (action) => { try { return action(); } catch (error) { return `error: ${error.message}`; } };

const checked = [...many(() => some(0.3) ? group() : damaged(group())), ...limits, null, 1, 'x', [], {}, [group()]];
const validate = checked.flatMap((value) => [[true, false], [false, false], [true, true]].map(([withSelf, anyAddress]) => ({ value, withSelf, anyAddress })))
  .filter((_, index) => index % 3 === 0 || some(0.3))
  .map(({ value, withSelf, anyAddress }) => {
    const input = !withSelf && value?.self && some(0.8) ? (({ self: _, ...rest }) => rest)(value) : value;
    return [json(input), withSelf, anyAddress, tried(() => validateGroup(input, { withSelf, ...(anyAddress ? { addressOk: () => true } : {}) }))];
  });

const good = (withSelf) => { for (;;) { const value = group(withSelf); if (validateGroup(value, { withSelf })) return value; } };
const view = (value) => [json(activeMembers(value).map((item) => item.machineId)), json(activePhones(value).map((item) => item.deviceId))];
const orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
// The own machine of the first group stays, so the other orders run without it. Their results stand here only when they are not the one of the first order.
const withoutOwn = ({ self: _, ...rest }) => rest;
const allOrders = (three) => { const [first, ...rest] = orders.map((order) => json(order.map((index) => withoutOwn(three[index])).reduce(mergeGroup))); return [json(three.reduce(mergeGroup)), ...rest.map((text) => text === first ? null : text)]; };
const merge = [...many(() => [good(true), good(false), good(false)]), [good(true), { ...good(false), groupId: 'f'.repeat(16) }, good(false)],
  ...[manyMembers(20), limits[4], limits[7], limits[10]].map((value) => [good(true), withoutOwn(value), good(false)])]
  .map((three) => [three.map((value) => json(value)), allOrders(three), view(mergeGroup(three[0], three[1]))]);

const code = 'AbCdEfGhIjKlMnOpQrStUvWxYz_'.slice(0, 27);
const linkValues = () => ({ groupId: id(), addresses: addresses(), port: pick([1024, 4630, 65535]), fingerprint: pick(letters).repeat(64), code: some(0.8) ? code : pick(['-'.repeat(27), code.slice(1), 'a b+&=']), name: pick([...names, '-bad', 'ü']) });
const build = many(() => { const values = linkValues(); return [json(values), buildJoinLink(values)]; });
const linkChange = (link) => some(0.25) ? link.replaceAll('%2C', pick([',', '%2c'])).replaceAll('%3A', pick([':', '%3a', '%3A'])) : pick([
  () => link, () => link.replace('asb://join', pick(['asb://pair', 'ASB://join', 'asb://join/'])), () => `${link}&x=1`, () => `${link}&`, () => `${link}&n=again`, () => `${link}&toString=1`, () => `${link}&__proto__=1`,
  () => link.replace('?', '?__proto__=1&').replace('v=1&', ''), () => link.replace(/&n=[^&]*/, ''), () => link.replace('v=1', pick(['v=2', 'v=01', 'v=', 'v', 'v=1=1', '%76=1'])),
  () => link.replace(/p=[^&]*/, `p=${pick(['80', '1023', '1024', '04630', '65535', '65536', '99999', '4630 ', '+4630', '4e3', '٤٦٣٠', ''])}`), () => link.replace(/f=[^&]*/, `f=${pick(['A'.repeat(64), 'a'.repeat(63), `${'a'.repeat(64)}%0A`, ''])}`),
  () => link.replace(/g=[^&]*/, `g=${pick(['xyz', 'ABCDEF0123456789', ''])}`), () => link.replace(/c=[^&]*/, `c=${pick(['short', `${code}x`, `${code}%0A`, code.replace('A', '+')])}`), () => link.replace(/n=[^&]*/, `n=${pick(['-bad', '%E0%A4%A', '%F0%9F%98%80', '%', '%7', 'x'.repeat(33), 'a%2eb', 'a+b', '%ED%A0%BD'])}`),
  () => link.replace(/a=[^&]*/, `a=${pick(['lan%3A8.8.8.8', 'wifi%3A10.0.0.1', 'lan:10.0.0.1', 'lan%3A10.0.0.1,lan%3A10.0.0.1', 'lan%3A10.0.0.1%2C', '', '10.0.0.1', '%3A10.0.0.1', 'lan%3A127.0.0.2', 'lan%3A10.0.0.1%3A80', 'tailscale%3A100.64.0.1%2Clan%3A10.0.0.1'])}`),
  () => link.replace('v=1', `v=1${'%31'.repeat(some(0.8) ? 0 : 1365)}`), () => link.replace(/&n=[^&]*/, `&n=${encodeURIComponent('😀')}`), () => link.slice(0, int(link.length)),
  () => link.split('&').reverse().join('&'), () => `${link}\ud83d`])();
const linkOf = () => buildJoinLink({ ...linkValues(), code, name: pick(names) });
// A link of at most 4096 units: the letters of a name can all be codes, and the rest is one more key.
const longLink = (length) => { const link = linkOf(); return `${link}&y=${'x'.repeat(length - link.length - 3)}`; };
const parse = [4095, 4096, 4097].map(longLink).concat(many(() => linkChange(linkOf()))).map((link) => { const anyAddress = some(0.2); return [json(link), anyAddress, json(parseJoinLink(link, anyAddress ? { addressOk: () => true } : {}))]; });

const words = ['a', 'Z', '7', '.', '-', '_', ' ', 'ü', '😀', 'host', 'x'.repeat(15), '\n', '/', 'İ', 'K'];
const suggest = many(() => { const host = list(6, () => pick(words)).join(''); const base = suggestName(host, []);
  const taken = [...subset([base, base.toUpperCase(), base.toLowerCase(), 'machine', 'İ', 'K'], 0.5), ...Array.from({ length: int(12) }, (_, index) => suggestName(host, [base, ...Array.from({ length: index }, (_, step) => `${base.slice(0, 32 - `-${step + 2}`.length)}-${step + 2}`)]))];
  return [host, taken, suggestName(host, taken)]; });

// The files: what the load gives, the names in the folder after it, and the text after a save.
const folder = await mkdtemp(path.join(os.tmpdir(), 'asb-make-machine-group-'));
const file = path.join(folder, 'group.json');
const fileText = () => { const text = json(some(0.5) ? group() : damaged(group()), null, pick([0, 2])); return pick([() => text, () => text, () => text, () => text.slice(0, int(text.length)), () => `\ufeff${text}`, () => `${text}\n\n`, () => text.replace('"schema":1', '"schema":1.0'), () => text.replaceAll('"addedAtMs":10', '"addedAtMs":1e1'), () => ''])(); };
const files = [];
for (const text of many(fileText, Math.ceil(Number(count) / 2))) {
  await writeFile(file, text);
  const loaded = await loadGroup(file).catch((error) => ({ error: error.message }));
  const found = (await readdir(folder)).join(' ');
  if (loaded.group) await saveGroup(file, loaded.group);
  files.push([text, loaded.error ?? loaded.warning, found, loaded.group ? await readFile(file, 'utf8') : '']);
  for (const name of await readdir(folder)) await rm(path.join(folder, name));
}
const settingsText = () => pick([() => json({ schema: 1, boardSync: pick([true, false, 0, 'false', null]), autoUpdate: pick([true, false, 1, 'true', null]) }), () => json(pick([null, 1, [], {}, 'x'])), () => '{', () => json({ boardSync: false }), () => json({ autoUpdate: true })])();
const settings = [];
for (const text of many(settingsText, 60)) {
  await writeFile(path.join(folder, 'group-settings.json'), text);
  settings.push([text, json(await loadGroupSettings(file))]);
}
// The saved versions show in the status of a member that never answered.
const version = () => ({ asbVersion: pick(['1.26.0', '2.0.0-rc.1', '1.2', '1.26.0+x', 1, null, '1.26.0\n', `1.2.3-${'a'.repeat(33)}`, `1.2.3-${'a'.repeat(34)}`, '01.2.3', '1.2.3-é']), ...subset(['asbBuild', 'asbBuildAtMs'], 0.8).reduce((all, key) => ({ ...all,
  [key]: key === 'asbBuild' ? pick(['a'.repeat(40), 'A'.repeat(40), 'a'.repeat(39), 'a'.repeat(41), `${'a'.repeat(40)}\n`, 1, null]) : pick([0, -1, 1.5, 1766400000123, 2 ** 53 - 1, 2 ** 53, '1', null]) }), {}) });
const versions = [];
for (const text of many(() => pick([() => json({ schema: 1, members: { [id('b')]: version() } }), () => json({ schema: 1, members: { [id('b')]: version() } }), () => json({ members: { [id('b')]: version(), [id('B').toUpperCase()]: version(), 1: version() } }),
  () => json({ members: { [id('b')]: pick([null, 1, 'x', [], {}]) } }), () => json({ members: pick([null, 1, 'text', [], [1]]) }), () => json(pick([null, 1, []])), () => '{'])(), 200)) {
  await writeFile(file, json({ schema: 1, groupId: id('0'), self: { machineId: id('a'), name: 'a' }, members: [member('a', 'a'), member('b', 'b')], removed: [], phones: [], removedPhones: [] }));
  await writeFile(path.join(folder, 'member-versions.json'), text);
  const machine = createMachineGroup({ file, log: () => {}, request: async () => { throw new Error('down'); }, timers: { setTimeout: () => ({ unref() {} }), clearTimeout() {} },
    gateway: () => ({ credentials: async () => ({ fingerprint: 'a'.repeat(64) }), status: async () => ({ running: true, listening: [], port: 4630 }) }) });
  await machine.start();
  const { asbVersion, asbBuild, asbBuildAtMs } = machine.peerStates()[0].member;
  await machine.stop();
  versions.push([text, json({ asbVersion, asbBuild, asbBuildAtMs })]);
}
await rm(folder, { recursive: true, force: true });

const table = (rows) => `[\n${rows.map((row) => json(row)).join(',\n')}\n]`;
process.stdout.write(`{${Object.entries({ validate, merge, build, parse, suggest, files, settings, versions }).map(([name, rows]) => `"${name}":${table(rows)}`).join(',\n')}}\n`);
