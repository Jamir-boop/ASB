import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';
import { FAMILIES, installCommand, nodeRoute } from '../src/linux-distros.mjs';

// A Windows checkout has CRLF line ends.
const text = async (path) => (await readFile(new URL(path, import.meta.url), 'utf8')).replace(/\r\n/g, '\n');

// The keys that asb doctor lists as required and as optional on a system with nothing installed.
const REQUIRED = ['node', 'sqlite', 'openssl', 'xdg', 'gi', 'gtk', 'adw'];
const OPTIONAL = ['gicairo', 'qrcode', 'sound'];
const FLAKE = 'nix profile install github:Jamir-boop/ASB';

// The install guide blocks: the code block after a line that ends with (family `name`), as [name, lines].
const familyBlocks = (markdown) => [...markdown.matchAll(/\(family `([a-z]+)`\)\n\n```bash\n([^`]*)```/g)]
  .map(([, name, body]) => [name, body.trimEnd().split('\n')]);

test('documents ASB installation, the hero animation, privacy limits, and upstream credit', async () => {
  const [readme, install, guide, privacy, changelog] = await Promise.all([
    text('../README.md'),
    text('../docs/INSTALL.md'),
    text('../ASB.md'),
    text('../docs/PRIVACY.md'),
    text('../CHANGELOG.md'),
  ]);
  const download = install.match(/\[Download v(\d+\.\d+\.\d+)\]/);
  assert.ok(download, 'the install guide should name the published download version');
  const version = download[1];

  assert.match(readme, /!\[[^\]]*\]\(docs\/media\/asb-banner\.png\)/);
  assert.match(readme, /native switch board with GTK 4 and Libadwaita/);
  assert.match(readme, /opens a chat in its own app/);
  assert.match(readme, /makes no model calls/);
  assert.match(readme, /!\[[^\]]*\]\(docs\/media\/asb-hero\.svg\)/);
  assert.match(privacy, /banner and Remotion demo use synthetic chats and folders/);
  assert.match(privacy, /not a capture of local conversations/);
  assert.match(privacy, /^\| `~\/\.cache\/asb\/readers\/positions\.json` \| Engine reader positions\. For each Codex session log and each Claude transcript larger than 8 MiB:.*No message text, question text, prompt, tool text, or path\. Mode `0600` in a `0700` folder\./m);
  assert.match(privacy, /^\| `~\/\.local\/state\/asb\/last-list\.json` \| .*No message text, question text, or rows of other machines\. .*Mode `0600` in a `0700` folder\./m);
  assert.match(privacy, /The file has at most 5000 Codex records, 5000 Claude records, and 8 MiB\./);
  assert.match(privacy, /`%LOCALAPPDATA%\\asb\\cache` holds the reader positions file\. ASB limits these four folders/);
  assert.doesNotMatch(privacy, /transcript checkpoint/);
  assert.ok(install.includes(`[Download v${version}](https://github.com/Jamir-boop/ASB/releases/tag/v${version})`));
  assert.ok(install.includes(`[Release notes](../docs/releases/v${version}.md)`));
  const releaseNotes = await text(`../docs/releases/v${version}.md`);
  assert.ok(releaseNotes.startsWith(`# ASB ${version}\n`));
  assert.ok(install.includes(`https://github.com/Jamir-boop/ASB/releases/download/v${version}/SHA256SUMS`));
  assert.ok(install.includes(`https://github.com/Jamir-boop/ASB/releases/download/v${version}/asb_${version}_all.deb`));
  assert.ok(install.includes(`https://github.com/Jamir-boop/ASB/releases/download/v${version}/asb-${version}-linux.tar.gz`));
  assert.ok(install.includes(`sudo apt install ./asb_${version}_all.deb`));
  assert.ok(install.includes(`tar -xzf asb-${version}-linux.tar.gz`));
  assert.ok(install.includes(`cd asb-${version}\n`));
  assert.ok(guide.includes(`for v${version} packages`));
  assert.match(readme, /Node\.js `>=20` \(`sqlite3` below `22\.13`\)/);
  assert.match(install, /Python 3 with PyGObject, GTK `>=4\.12`, Libadwaita `>=1\.4`, and `xdg-utils`/);
  assert.match(readme, /working `codex:` and `claude:` URL handlers/);
  assert.match(readme, /## Install on Linux/);
  // The short README keeps the npm route and links to the install guide.
  for (const item of ['### Install with npm', 'npm install -g --install-links github:Jamir-boop/ASB', 'Keep `--install-links`',
    '(docs/INSTALL.md)', '(docs/INSTALL.md#install-on-windows)', '(docs/INSTALL.md#asb-bridge-optional)']) assert.ok(readme.includes(item), item);
  assert.match(readme, /\[User guide\]\(ASB\.md\).*\[Privacy\]\(docs\/PRIVACY\.md\).*\[Source setup\]\(ASB\.md#start-and-stop\).*\[Contributing\]\(CONTRIBUTING\.md\)/);
  assert.match(readme, /\[MIT license\]\(LICENSE\)/);
  assert.match(guide, /binds only to `127\.0\.0\.1` \(default port `4629`\)/);
  assert.match(guide, /`HOST` does not change the address/);
  assert.match(readme, /Agent Mission Control 0\.6\.0\]\(https:\/\/github\.com\/forxidian\/agent-mission-control\/releases\/tag\/v0\.6\.0\) by \*\*forxidian\*\*/);
  assert.match(changelog, /## Upstream history/);
});

test('the README support table equals the support table of the status mapping page', async () => {
  const [readme, page] = await Promise.all([text('../README.md'), text('../docs/status-mapping.html')]);
  // The page keeps its lists as array literals; runInThisContext makes arrays of this realm, so deepEqual compares them.
  const list = (name) => vm.runInThisContext(page.match(new RegExp(`const ${name} = (\\[[\\s\\S]*?\\]);\\n`))[1]);
  const table = readme.slice(readme.indexOf('## Support by app'), readme.indexOf('## Install on Linux')).split('\n')
    .filter((line) => line.startsWith('| ') && !line.startsWith('| ---')).map((line) => line.slice(2, -2).split(' | '));
  assert.deepEqual(table, [['App', ...list('FEATURES')], ...list('SUPPORT')]);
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

test('the install guide names the release packages and links only the files that the release has', async () => {
  const install = await text('../docs/INSTALL.md');
  const version = install.match(/\[Download v(\d+\.\d+\.\d+)\]/)[1];
  // The release has five files: the .deb, the RPM, the archive, the PKGBUILD, and SHA256SUMS.
  const published = [`asb_${version}_all.deb`, `asb-${version}-1.noarch.rpm`, `asb-${version}-linux.tar.gz`, 'PKGBUILD', 'SHA256SUMS'];
  const files = [...install.matchAll(new RegExp(`releases/download/v${version}/([^)\\s]+)`, 'g'))].map(([, file]) => file);
  for (const file of published) assert.ok(files.includes(file), file);
  for (const file of files) assert.ok(published.includes(file), file);
  for (const command of ['npm run build', 'rpmbuild', `sudo dnf install ./asb-${version}-1.noarch.rpm`, `sudo zypper install --allow-unsigned-rpm ./asb-${version}-1.noarch.rpm`,
    'makepkg -si', FLAKE]) assert.ok(install.includes(command), command);
});

test('Install on Linux has the npm route, asb doctor, the family blocks, the release packages, engine only, autostart without systemd, and the firewall in this order', async () => {
  const install = await text('../docs/INSTALL.md');
  const section = install.slice(install.indexOf('## Install on Linux'), install.indexOf('## Install on Windows'));
  let last = -1;
  for (const item of ['### Install with npm', 'npm install -g --install-links github:Jamir-boop/ASB', 'Keep `--install-links`', '### Check the system', '`asb doctor`',
    '### Packages for each distribution', '(family `debian`)', '### Release packages', '### Engine only', '### Start at login without systemd', '### Firewall']) {
    const index = section.indexOf(item, last + 1);
    assert.ok(index > last, `${item} is missing or out of order`);
    last = index;
  }
});

test('the Node.js section has the routes of nodeRoute, the search order of the launcher, and a link to the package blocks', async () => {
  const [install, launcher] = await Promise.all([text('../docs/INSTALL.md'), text('../scripts/asb')]);
  const section = install.slice(install.indexOf('\n## Node.js\n'), install.indexOf('\n## Android companion'));
  const rhel = nodeRoute({ ID: 'almalinux', ID_LIKE: ['rhel', 'centos', 'fedora'], VERSION_ID: '9.8' }, 'fedora');
  assert.ok(section.includes(`\`sudo ${rhel.command.join(' ')}\``));
  for (const route of [nodeRoute({ ID: 'debian', VERSION_ID: '12' }, 'debian'), nodeRoute({ ID: 'steamos' }, null, { mode: 'readonly' })]) {
    for (const url of route.text.match(/https:\/\/[^\s,)]+/g)) assert.ok(section.includes(url), url);
  }
  // The four fixed paths come in the same order as in the candidate list of scripts/asb.
  const paths = ['~/.local/bin/node', '/home/linuxbrew/.linuxbrew/bin/node', '/usr/local/bin/node', '/usr/bin/node'];
  const inOrder = (source, names) => names.map((name) => source.indexOf(name)).every((index, i, all) => index >= 0 && (i === 0 || index > all[i - 1]));
  assert.ok(inOrder(section, paths));
  assert.ok(inOrder(launcher, paths.map((name) => name.replace('~', '$HOME'))));
  assert.ok(section.includes('(#packages-for-each-distribution)'));
});

test('documents the optional Codex hook, trust, and the phone-first limits', async () => {
  for (const file of ['../README.md', '../SYSTEM_OVERVIEW.md', '../docs/PRIVACY.md', '../CHANGELOG.md']) {
    const doc = await text(file);
    for (const fact of ['asb agent codex-hook install', 'asb agent codex-hook remove', 'Hooks need review', 'Review hooks',
      'Trust all and continue', 'Continue without trusting', '`PermissionRequest`', '`^Bash$`',
      'If you allow the command on the phone, Codex skips the reviewer.', 'Running hook', 'The time with the screen off is not proven.',
      'A command over 4,000 characters gets no card.', '(`0.171.0-alpha.13`) with a loopback model fixture.',
      'The live app UI was not tested.', 'alerts again for a new request',
      'up to 30 s late, or not at all']) assert.ok(doc.includes(fact), `${file}: ${fact}`);
  }
});
