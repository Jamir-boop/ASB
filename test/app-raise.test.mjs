import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { execProgram, findDesktopAppId, invalidateDesktopApps } from '../src/app-raise.mjs';
import { kittyWindowTitle, readKittyWindowTitle } from '../src/kitty-window.mjs';
import { openSwitchboardThread } from '../src/switchboard.mjs';

// Made-up application folders only: a temp XDG_DATA_HOME and a temp XDG_DATA_DIRS, and no real folder or user data.
async function folder(t, name = 'asb-raise-') {
  const dir = await mkdtemp(path.join(os.tmpdir(), name));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}
const desktop = async (root, name, body) => {
  await mkdir(path.join(root, 'applications'), { recursive: true });
  await writeFile(path.join(root, 'applications', name), `[Desktop Entry]\nType=Application\n${body}\n`);
};
// Each check reads the folders again: a made-up file from the same second must show at once.
const findNow = async ({ XDG_DATA_HOME: dataHome, XDG_DATA_DIRS: dataDirs, ...spec }) => {
  invalidateDesktopApps();
  return findDesktopAppId(spec, { platform: 'linux', env: { XDG_DATA_HOME: dataHome, XDG_DATA_DIRS: dataDirs }, homeDir: '/made-up' });
};

test('the Exec first word follows the desktop entry spec quoting', () => {
  assert.equal(execProgram('/usr/bin/claude %u'), '/usr/bin/claude');
  assert.equal(execProgram('  /usr/bin/claude'), '/usr/bin/claude');
  assert.equal(execProgram('"/opt/My App/claude" %u'), '/opt/My App/claude');
  assert.equal(execProgram('"/opt/My App/claude"'), '/opt/My App/claude');
  assert.equal(execProgram('"a\\"b" %u'), 'a"b');
  assert.equal(execProgram('"a\\\\b" %u'), 'a\\b');
  for (const value of ['', ' ', undefined, null, '"unterminated', '   ']) assert.equal(execProgram(value), '');
});

test('a launcher source names the one desktop file with that Exec first word', async (t) => {
  const home = await folder(t), system = await folder(t);
  await desktop(home, 'org.anthropic.claude.desktop', 'Name=Claude\nExec=/usr/bin/claude %u\n');
  await desktop(home, 'org.openai.codex.desktop', 'Name=Codex\nExec="/usr/bin/codex" %u\n');
  await desktop(system, 'org.example.other.desktop', 'Name=Other\nExec=/usr/bin/other %U\n');
  const env = { XDG_DATA_HOME: home, XDG_DATA_DIRS: system };
  assert.equal(await findNow({ ...env, launcher: '/usr/bin/claude' }), 'org.anthropic.claude.desktop');
  assert.equal(await findNow({ ...env, launcher: '/usr/bin/codex' }), 'org.openai.codex.desktop');
  // No file with this first word: no event.
  assert.equal(await findNow({ ...env, launcher: '/usr/bin/no-such' }), null);
  // Two files with the same first word: no event (the wrong app is worse).
  await desktop(system, 'org.example.claude-too.desktop', 'Name=Claude too\nExec=/usr/bin/claude --flag %u\n');
  assert.equal(await findNow({ ...env, launcher: '/usr/bin/claude' }), null);
});

test('a builtin source names the one file that registers its link type', async (t) => {
  const home = await folder(t);
  await desktop(home, 'org.anthropic.claude.desktop', 'Name=Claude\nExec=/opt/claude %u\nMimeType=x-scheme-handler/claude;\n');
  await desktop(home, 'org.openai.codex.desktop', 'Name=Codex\nExec=/opt/codex %u\nMimeType=text/plain;x-scheme-handler/CODEX;\n');
  const env = { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/dirs' };
  assert.equal(await findNow({ ...env, provider: 'claude-desktop-code' }), 'org.anthropic.claude.desktop');
  // The MimeType value is matched in any case and on any list position.
  assert.equal(await findNow({ ...env, provider: 'codex' }), 'org.openai.codex.desktop');
  // The other provider's file is not a match.
  assert.equal(await findNow({ ...env, provider: 'other' }), null);
  // Two apps claim the link type and no default handler names one: no event.
  await desktop(home, 'org.example.second-claude.desktop', 'Name=Second\nExec=/opt/second %u\nMimeType=x-scheme-handler/claude;\n');
  assert.equal(await findNow({ ...env, provider: 'claude-desktop-code' }), null);
  // A Hidden file and a bad id give no event.
  await rm(path.join(home, 'applications', 'org.example.second-claude.desktop'));
  await desktop(home, 'hidden-claude.desktop', 'Hidden=true\nMimeType=x-scheme-handler/claude;\n');
  assert.equal(await findNow({ ...env, provider: 'claude-desktop-code' }), 'org.anthropic.claude.desktop');
  await rm(path.join(home, 'applications', 'org.anthropic.claude.desktop'));
  await desktop(home, 'bad name.desktop', 'MimeType=x-scheme-handler/claude;\n');
  assert.equal(await findNow({ ...env, provider: 'claude-desktop-code' }), null);
});

test('the desktop list has one folder rule with opencode-rune, and no platform other than Linux reads it', async (t) => {
  const home = await folder(t);
  await desktop(home, 'org.anthropic.claude.desktop', 'MimeType=x-scheme-handler/claude;\n');
  // A relative XDG_DATA_HOME is ignored, as the spec says.
  assert.equal(await findDesktopAppId({ provider: 'claude-desktop-code' }, { env: { XDG_DATA_HOME: 'relative', XDG_DATA_DIRS: '/made-up/dirs' },
    homeDir: '/made-up', platform: 'linux' }), null);
  // A relative XDG_DATA_DIRS is ignored at the spec level: the one 'relative' boot here is ignored, so no folder is read.
  for (const platform of ['darwin', 'win32']) {
    assert.equal(await findDesktopAppId({ provider: 'claude-desktop-code' }, { platform, env: { XDG_DATA_HOME: home } }), null);
    assert.equal(await findDesktopAppId({ launcher: '/usr/bin/claude' }, { platform, env: { XDG_DATA_HOME: home } }), null);
  }
});

test('the open of a launcher row and of a deep link carry the raise app id', async (t) => {
  const home = await folder(t);
  await desktop(home, 'org.anthropic.claude.desktop', 'MimeType=x-scheme-handler/claude;\nExec=/usr/bin/claude %u\n');
  await desktop(home, 'org.openai.codex.desktop', 'MimeType=x-scheme-handler/codex;\nExec=/usr/bin/codex %u\n');
  const env = { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/dirs' };
  const opener = { platform: 'linux', env, runCommand: async () => {} };
  const uuid = '01234567-89ab-cdef-0123-456789abcdef';
  const codex = { id: `codex:${uuid}`, externalId: uuid, provider: 'codex', canOpen: true, appDeepLink: `codex://threads/${uuid}` };
  const claude = { id: 'claude:local_x', externalId: `local_${uuid}`, provider: 'claude-desktop-code', canOpen: true,
    appDeepLink: `claude://code/continue?session=local_${uuid}` };
  assert.deepEqual((await openSwitchboardThread(codex, opener)).raise, { app: 'org.openai.codex.desktop' });
  assert.deepEqual((await openSwitchboardThread(claude, opener)).raise, { app: 'org.anthropic.claude.desktop' });
  // A source with a launcher: the file whose Exec first word is that launcher.
  const launch = await folder(t);
  const launcher = path.join(launch, 'claude');
  await writeFile(launcher, '', { mode: 0o755 });
  await desktop(home, 'org.anthropic.claude-personal.desktop', `MimeType=x-scheme-handler/claude;\nExec=${launcher} %u\n`);
  await rm(path.join(home, 'applications', 'org.anthropic.claude.desktop'));
  invalidateDesktopApps();
  assert.deepEqual((await openSwitchboardThread(claude, { ...opener, launcher })).raise, { app: 'org.anthropic.claude-personal.desktop' });
  // A failed open sends no raise (it throws before the result).
  await assert.rejects(openSwitchboardThread({ ...codex, canOpen: false }, opener));
});

test('the open of an OpenCode Rune row carries the raise id of the file that registers its scheme', async (t) => {
  const home = await folder(t);
  await desktop(home, 'opencode-rune.desktop', 'MimeType=x-scheme-handler/opencode-rune;\nExec=/made-up/opencode-rune %u\n');
  await desktop(home, 'org.example.rune-beta.desktop', 'MimeType=x-scheme-handler/opencode-rune-beta;\nExec=/made-up/beta %u\n');
  invalidateDesktopApps();
  const links = [];
  const opener = (scheme) => ({ platform: 'linux', env: { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/dirs' },
    findRune: async () => scheme, runCommand: async (_command, args) => { links.push(args.at(-1)); } });
  const rune = { id: 'opencode:ses_x', externalId: 'ses_x', provider: 'opencode', canOpen: true, opensInRune: true };
  assert.deepEqual(await openSwitchboardThread(rune, opener('opencode-rune')),
    { opened: true, method: 'opencode-rune', raise: { app: 'opencode-rune.desktop' } });
  assert.deepEqual((await openSwitchboardThread(rune, opener('opencode-rune-beta'))).raise, { app: 'org.example.rune-beta.desktop' });
  // No file registers the scheme: the open still works, with no raise.
  const plain = await openSwitchboardThread(rune, opener('opencode-rune-dev'));
  assert.deepEqual(plain, { opened: true, method: 'opencode-rune' });
  assert.deepEqual(links, ['opencode-rune://session?id=ses_x', 'opencode-rune-beta://session?id=ses_x', 'opencode-rune-dev://session?id=ses_x']);
});

test('the link type of the OpenCode app names the one file that registers it, and the open of its row carries that id', async (t) => {
  const home = await folder(t), config = await folder(t);
  await desktop(home, 'opencode-dev.desktop', 'Name=OpenCode Dev\nExec=/made-up/opencode-dev %u\nStartupWMClass=ai.opencode.desktop.dev\nMimeType=x-scheme-handler/opencode;\n');
  await desktop(home, 'opencode-rune.desktop', 'Name=Rune\nExec=/made-up/opencode-rune %u\nMimeType=x-scheme-handler/opencode-rune;\n');
  const env = { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/dirs' };
  assert.equal(await findNow({ ...env, linkType: 'x-scheme-handler/opencode' }), 'opencode-dev.desktop');
  // A Rune scheme is another link type: it names the Rune file, not the file of the app.
  assert.equal(await findNow({ ...env, linkType: 'x-scheme-handler/opencode-rune' }), 'opencode-rune.desktop');
  assert.equal(await findNow({ ...env, linkType: 'x-scheme-handler/opencode-rune-dev' }), null);
  const links = [];
  const row = { id: 'opencode:ses_x', externalId: 'ses_x', provider: 'opencode', canOpen: true, opensInRune: true };
  invalidateDesktopApps();
  assert.deepEqual(await openSwitchboardThread(row, { platform: 'linux', env, findRune: async () => 'opencode',
    runCommand: async (_command, args) => { links.push(args.at(-1)); } }),
  { opened: true, method: 'opencode-rune', raise: { app: 'opencode-dev.desktop' } });
  assert.deepEqual(links, ['opencode://session?id=ses_x']);
  // A second file that claims `opencode://` and no default handler in the config folders: no raise, as for any two-claim link type.
  await desktop(home, 'org.example.claims.desktop', 'Name=Claims\nExec=/made-up/claims %u\nMimeType=x-scheme-handler/opencode;\n');
  invalidateDesktopApps();
  assert.equal(await findDesktopAppId({ linkType: 'x-scheme-handler/opencode' }, { platform: 'linux', homeDir: '/made-up',
    env: { ...env, XDG_CONFIG_HOME: config, XDG_CONFIG_DIRS: config } }), null);
});

test('a two-claim link type takes the user default from the mimeapps.list files', async (t) => {
  const home = await folder(t), config = await folder(t), configDirs = await folder(t), system = await folder(t);
  await desktop(home, 'a.desktop', 'MimeType=x-scheme-handler/codex;\n');
  await desktop(home, 'b.desktop', 'MimeType=x-scheme-handler/codex;\n');
  await desktop(system, 'c.desktop', 'MimeType=x-scheme-handler/codex;\n');
  const read = async (extraEnv = {}) => {
    invalidateDesktopApps();
    return findDesktopAppId({ provider: 'codex' }, { platform: 'linux',
      env: { XDG_DATA_HOME: home, XDG_DATA_DIRS: system, XDG_CONFIG_HOME: config, XDG_CONFIG_DIRS: configDirs, ...extraEnv }, homeDir: '/made-up' });
  };
  const write = (root, name, value) => writeFile(path.join(root, name), `[Default Applications]\nx-scheme-handler/codex=${value}\n`);
  // A default in `~/.config/mimeapps.list` names one of the claims.
  await write(config, 'mimeapps.list', 'b.desktop;');
  assert.equal(await read(), 'b.desktop');
  // A `gnome-mimeapps.list` wins over `mimeapps.list` with XDG_CURRENT_DESKTOP=GNOME.
  await write(config, 'gnome-mimeapps.list', 'a.desktop;');
  assert.equal(await read({ XDG_CURRENT_DESKTOP: 'GNOME' }), 'a.desktop');
  assert.equal(await read({ XDG_CURRENT_DESKTOP: 'KDE:GNOME' }), 'a.desktop');
  assert.equal(await read({ XDG_CURRENT_DESKTOP: 'KDE' }), 'b.desktop');
  assert.equal(await read(), 'b.desktop');
  // A section key that is not `[Default Applications]` does not count, and the next config folder decides.
  await writeFile(path.join(config, 'mimeapps.list'), '[Added Associations]\nx-scheme-handler/codex=b.desktop;\n');
  await write(configDirs, 'mimeapps.list', 'a.desktop;');
  assert.equal(await read(), 'a.desktop');
  // A data application folder is read too, and the config folder wins over it.
  await write(path.join(home, 'applications'), 'mimeapps.list', 'a.desktop;');
  await write(config, 'mimeapps.list', 'b.desktop;');
  assert.equal(await read({ XDG_CONFIG_DIRS: '/made-up/none' }), 'b.desktop');
  await rm(path.join(config, 'mimeapps.list'));
  assert.equal(await read({ XDG_CONFIG_DIRS: '/made-up/none' }), 'a.desktop');
  // In a default list `gone.desktop;b.desktop;`, only the installed claim counts.
  await write(config, 'mimeapps.list', 'gone.desktop;b.desktop;');
  assert.equal(await read({ XDG_CONFIG_DIRS: '/made-up/none' }), 'b.desktop');
  // No default gives null, and so does a default that is not one of the claims.
  await rm(path.join(config, 'mimeapps.list'));
  await rm(path.join(home, 'applications', 'mimeapps.list'));
  assert.equal(await read({ XDG_CONFIG_DIRS: '/made-up/none' }), null);
  await write(config, 'mimeapps.list', 'other.desktop;');
  assert.equal(await read({ XDG_CONFIG_DIRS: '/made-up/none' }), null);
  // The launcher rows are unchanged: a default handler does not answer a two-launcher match.
  await desktop(home, 'l1.desktop', 'Exec=/usr/bin/tool %u\nMimeType=x-scheme-handler/codex;\n');
  await desktop(home, 'l2.desktop', 'Exec=/usr/bin/tool --flag\nMimeType=x-scheme-handler/codex;\n');
  await write(config, 'mimeapps.list', 'l1.desktop;');
  invalidateDesktopApps();
  assert.equal(await findDesktopAppId({ launcher: '/usr/bin/tool' }, { platform: 'linux', homeDir: '/made-up',
    env: { XDG_DATA_HOME: home, XDG_DATA_DIRS: system, XDG_CONFIG_HOME: config, XDG_CONFIG_DIRS: configDirs } }), null);
});

test('a two-claim link type and a missing desktop file carry no raise', async (t) => {
  const home = await folder(t);
  await desktop(home, 'a.desktop', 'MimeType=x-scheme-handler/codex;\n');
  await desktop(home, 'b.desktop', 'MimeType=x-scheme-handler/codex;\n');
  const env = { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/dirs' };
  const uuid = '01234567-89ab-cdef-0123-456789abcdef';
  const codex = { id: `codex:${uuid}`, externalId: uuid, provider: 'codex', canOpen: true, appDeepLink: `codex://threads/${uuid}` };
  const opened = await openSwitchboardThread(codex, { platform: 'linux', env, runCommand: async () => {} });
  assert.deepEqual([opened.opened, opened.method], [true, 'codex-deeplink']);
  assert.equal('raise' in opened, false);
  await rm(path.join(home, 'applications'), { recursive: true, force: true });
  invalidateDesktopApps();
  assert.equal('raise' in await openSwitchboardThread(codex, { platform: 'linux', env, runCommand: async () => {} }), false);
});

test('the kitty title read takes the OS window of the focused id, and falls back to the PID only', () => {
  const reply = [{ id: 1, wm_name: 'kitty', tabs: [{ is_active: true, title: 'tab', windows: [{ id: 7, is_active: true, title: 'OC | Session' }] }] },
    { id: 2, wm_name: 'other', tabs: [{ windows: [{ id: 8, title: 'OC | Other' }] }] }];
  // The active window title; a tab title when the window has none; wm_name last.
  assert.equal(kittyWindowTitle(reply, '7'), 'OC | Session');
  assert.equal(kittyWindowTitle(reply, 8), 'OC | Other');
  assert.equal(kittyWindowTitle([{ wm_name: 'wm name', tabs: [{ windows: [{ id: 9, title: '' }] }] }], '9'), 'wm name');
  // The focused id in no OS window: null.
  assert.equal(kittyWindowTitle(reply, '10'), null);
  // A too-long title is skipped for the next field, and no field gives null.
  assert.equal(kittyWindowTitle([{ wm_name: 'short', tabs: [{ windows: [{ id: 9, title: 'x'.repeat(513) }] }] }], '9'), 'short');
  assert.equal(kittyWindowTitle([{ tabs: [{ windows: [{ id: 9, title: 'x'.repeat(513) }] }] }], '9'), null);
  for (const value of [null, undefined, {}, [], 'x']) assert.equal(kittyWindowTitle(value, '9'), null);
});

test('a failed or bad kitty ls read gives no title', async () => {
  const exec = (text) => async () => text;
  assert.equal(await readKittyWindowTitle('unix:@kitty-1', '7', { exec: exec(JSON.stringify([{ tabs: [{ windows: [{ id: 7, title: 'T' }] }] }])) }), 'T');
  assert.equal(await readKittyWindowTitle('unix:@kitty-1', '7', { exec: exec('not json') }), null);
  assert.equal(await readKittyWindowTitle('unix:@kitty-1', '7', { exec: async () => { throw new Error('kitty refused'); } }), null);
  assert.equal(await readKittyWindowTitle('unix:@kitty-1', '7', { exec: exec('') }), null);
});

test('a default list with no installed claim falls through to the next mimeapps.list file', async (t) => {
  const home = await folder(t), config = await folder(t), configDirs = await folder(t);
  await desktop(home, 'a.desktop', 'MimeType=x-scheme-handler/codex;\n');
  await desktop(home, 'b.desktop', 'MimeType=x-scheme-handler/codex;\n');
  const write = (root, value) => writeFile(path.join(root, 'mimeapps.list'), `[Default Applications]\nx-scheme-handler/codex=${value}\n`);
  await write(config, 'gone.desktop;');
  await write(configDirs, 'b.desktop;');
  invalidateDesktopApps();
  assert.equal(await findDesktopAppId({ provider: 'codex' }, { platform: 'linux',
    env: { XDG_DATA_HOME: home, XDG_DATA_DIRS: '/made-up/none', XDG_CONFIG_HOME: config, XDG_CONFIG_DIRS: configDirs }, homeDir: '/made-up' }), 'b.desktop');
});
