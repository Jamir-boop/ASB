import { spawn } from 'node:child_process';
import { isOpenCodeRuneLink, openCodeRuneLink } from './opencode-rune.mjs';

// cmd parses & | ^ % < > and quotes in its command line, so a Windows link may use only plain URL characters.
const WINDOWS_SAFE_URL = /^[A-Za-z][A-Za-z0-9+.-]*:[A-Za-z0-9/?=._:~-]*$/;

export function openCommandForUrl(url, platform = process.platform) {
  if (platform === 'darwin') return { command: 'open', args: [url] };
  if (platform === 'win32') {
    if (!WINDOWS_SAFE_URL.test(url)) throw new Error('This session link cannot open on Windows.');
    return { command: 'cmd', args: ['/c', 'start', '', url] };
  }
  return { command: 'xdg-open', args: [url] };
}

export function scopedCommand(command, args, { env = process.env, platform = process.platform } = {}) {
  if (platform !== 'linux' || !env.INVOCATION_ID) return { command, args };
  return { command: 'systemd-run', args: ['--user', '--scope', '--collect', '--quiet', '--', command, ...args] };
}

// The Linux opener environment of one open: today's `process.env` without a token, or a copy of it plus the xdg-activation
// token in both variables. The app switches its window with this token; `process.env` is never changed.
export function openerEnv(activationToken, env = process.env, platform = process.platform) {
  if (platform !== 'linux' || !activationToken) return env;
  return { ...env, XDG_ACTIVATION_TOKEN: activationToken, DESKTOP_STARTUP_ID: activationToken };
}

// An opener can start a long-running app that inherits its stdio: ignored output has no pipe to keep the open waiting.
// Under systemd, the app gets its own scope, so it does not keep asb.service running. The scope keeps the caller's environment.
export function runOpener(command, args, { timeout, activationToken } = {}) {
  const env = openerEnv(activationToken);
  const scoped = scopedCommand(command, args, { env });
  return new Promise((resolve, reject) => {
    const child = spawn(scoped.command, scoped.args, { stdio: 'ignore', timeout, windowsHide: true, env });
    child.once('error', reject);
    child.once('exit', (code, signal) => (code === 0 ? resolve() : reject(new Error(`${command} failed (${signal || `exit code ${code}`}).`))));
  });
}

// The token goes to the one opener call (Linux only; other platforms keep today's options). An injected runCommand sees it.
const openOptions = (activationToken, platform) => ({ timeout: 5000,
  ...(platform === 'linux' && activationToken ? { activationToken } : {}) });

// The only link that a system opener gets from an OpenCode row: the session link of the ID on the found Rune channel scheme.
export async function openThreadInRune(thread, {
  scheme,
  platform = process.platform,
  runCommand = runOpener,
  activationToken,
} = {}) {
  const id = String(thread.externalId || '');
  const link = openCodeRuneLink(scheme, id);
  if (!isOpenCodeRuneLink(link, id)) throw new Error('OpenCode cannot open one session from a link.');
  const { command, args } = openCommandForUrl(link, platform);
  await runCommand(command, args, openOptions(activationToken, platform));
  return { opened: true, method: 'opencode-rune' };
}

export async function openThreadInCodex(thread, {
  platform = process.platform,
  runCommand = runOpener,
  activationToken,
} = {}) {
  if (!thread.appDeepLink) {
    throw new Error('Thread is missing a Codex deep link');
  }

  const { command, args } = openCommandForUrl(thread.appDeepLink, platform);
  await runCommand(command, args, openOptions(activationToken, platform));
  return { opened: true, method: 'codex-deeplink' };
}
