import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { FAMILIES, installCommand } from '../src/linux-distros.mjs';

// A Windows checkout has CRLF line ends.
const text = async (path) => (await readFile(new URL(path, import.meta.url), 'utf8')).replace(/\r\n/g, '\n');

// The keys that asb doctor lists as required and as optional on a system with nothing installed.
const REQUIRED = ['node', 'sqlite', 'openssl', 'xdg', 'gi', 'gtk', 'adw'];
const OPTIONAL = ['gicairo', 'qrcode', 'sound'];
const FLAKE = 'nix profile install github:Jamir-boop/ASB';

// The install guide blocks: the code block after a line that ends with (family `name`), as [name, lines].
const familyBlocks = (markdown) => [...markdown.matchAll(/\(family `([a-z]+)`\)\n\n```bash\n([^`]*)```/g)]
  .map(([, name, body]) => [name, body.trimEnd().split('\n')]);

test('documents privacy limits', async () => {
  const privacy = await text('../docs/PRIVACY.md');
  assert.match(privacy, /banner and Remotion demo use synthetic chats and folders/);
  assert.match(privacy, /not a capture of local conversations/);
  assert.match(privacy, /^\| `~\/\.cache\/asb\/readers\/positions\.json` \| Engine reader positions\. For each Codex session log and each Claude transcript larger than 8 MiB:.*No message text, question text, prompt, tool text, or path\. Mode `0600` in a `0700` folder\./m);
  assert.match(privacy, /^\| `~\/\.local\/state\/asb\/last-list\.json` \| .*No message text, question text, or rows of other machines\. .*Mode `0600` in a `0700` folder\./m);
  assert.match(privacy, /The file has at most 5000 Codex records, 5000 Claude records, and 8 MiB\./);
  assert.match(privacy, /`%LOCALAPPDATA%\\asb\\cache` holds the reader positions file\. ASB limits these four folders/);
  assert.doesNotMatch(privacy, /transcript checkpoint/);
});

test('keeps the upstream credit and the loopback-only address', async () => {
  const readme = await text('../README.md');
  const guide = await text('../ASB.md');
  assert.match(readme, /Agent Mission Control 0\.6\.0\]\(https:\/\/github\.com\/forxidian\/agent-mission-control\/releases\/tag\/v0\.6\.0\) by \*\*forxidian\*\*/);
  assert.match(readme, /\[MIT license\]\(LICENSE\)/);
  assert.match(guide, /binds only to `127\.0\.0\.1` \(default port `4629`\)/);
});

test('the install guide links the current release notes', async () => {
  const install = await text('../docs/INSTALL.md');
  const download = install.match(/\[Download v(\d+\.\d+\.\d+)\]/);
  assert.ok(download, 'the install guide should name the published download version');
  const version = download[1];
  assert.ok(install.includes(`[Release notes](../docs/releases/v${version}.md)`));
  const releaseNotes = await text(`../docs/releases/v${version}.md`);
  assert.ok(releaseNotes.startsWith(`# ASB ${version}\n`));
});

test('the install guide has one install block for each Linux family, equal to installCommand', async () => {
  const blocks = familyBlocks(await text('../docs/INSTALL.md'));
  assert.deepEqual(blocks.map(([name]) => name), Object.keys(FAMILIES));
  for (const [name, lines] of blocks) {
    if (FAMILIES[name].packages === null) {
      // A family without packages gets the flake line.
      assert.equal(installCommand(name, REQUIRED), null, name);
      assert.deepEqual(lines, [FLAKE], name);
    } else {
      assert.deepEqual(lines, ['# Required', installCommand(name, REQUIRED).join(' '), '# Optional', installCommand(name, OPTIONAL).join(' ')], name);
    }
  }
});

test('the install guide blocks are the commands that asb doctor prints on a system with nothing installed', { skip: process.platform === 'win32' }, async () => {
  const [{ collect }, install] = await Promise.all([import('../scripts/asb-doctor.mjs'), text('../docs/INSTALL.md')]);
  const blocks = new Map(familyBlocks(install));
  assert.equal(blocks.size, Object.keys(FAMILIES).length);
  for (const [name, family] of Object.entries(FAMILIES)) {
    const data = await collect({
      env: { PATH: '/nonexistent', ASB_PYTHON: '/nonexistent/python3' },
      node: null,
      read: async (file) => (file === '/etc/os-release' ? `ID=${family.ids[0]}\n` : ''),
      exists: async () => false,
      execFile: async () => { throw new Error('not found'); },
      find: async () => null,
      claudeHook: async () => [],
      codexHook: async () => [],
    });
    const lines = blocks.get(name);
    if (family.packages === null) {
      assert.equal(data.commands.required, null, name);
      assert.deepEqual(lines, [FLAKE], name);
    } else {
      assert.deepEqual([lines[1], lines[3]], [data.commands.required.join(' '), data.commands.optional.join(' ')], name);
    }
  }
});

test('documents the optional Codex hook, trust, and the phone-first limits', async () => {
  const doc = await text('../docs/PRIVACY.md');
  for (const fact of ['asb agent codex-hook install', 'asb agent codex-hook remove', 'Hooks need review', 'Review hooks',
    'Trust all and continue', 'Continue without trusting', '`PermissionRequest`', '`^Bash$`',
    'If you allow the command on the phone, Codex skips the reviewer.', 'Running hook', 'The time with the screen off is not proven.',
    'A command over 4,000 characters gets no card.', '(`0.171.0-alpha.13`) with a loopback model fixture.',
    'The live app UI was not tested.', 'alerts again for a new request',
    'up to 30 s late, or not at all']) assert.ok(doc.includes(fact), fact);
});
