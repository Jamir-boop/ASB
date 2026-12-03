// The title of one kitty OS window, for the `asb-raise` event (brief OR item 1b). kitty 0.41 `ls` gives each OS window its `wm_name`
// and an active tab whose active window has the title that Mutter shows (window title changes call `sync_os_window_title`).
// On 0.41 `wm_name` is only the startup name (`--name` or the class, "kitty"), so the active window title comes first.
import { execFile } from 'node:child_process';

export const MAX_TITLE = 512;

// The parsed `kitty @ ls` reply and the window id that got the focus: the one OS window that holds it gives its title, else null.
// The title is the active window's; the active tab title and the OS `wm_name` are the fallbacks (0.41 `wm_name` is the startup name).
export function kittyWindowTitle(osWindows, windowId) {
  for (const osWindow of Array.isArray(osWindows) ? osWindows : []) {
    const tabs = Array.isArray(osWindow?.tabs) ? osWindow.tabs : [];
    if (!tabs.some((tab) => (tab.windows || []).some((window) => String(window.id) === String(windowId)))) continue;
    const tab = tabs.find((item) => item.is_active === true) || tabs[0];
    const active = (tab.windows || []).find((window) => window.is_active === true) || tab.windows?.[0];
    const title = [active?.title, tab.title, osWindow.wm_name].find((value) =>
      typeof value === 'string' && value.length > 0 && value.length <= MAX_TITLE);
    return title ?? null;
  }
  return null;
}

export const defaultKitty = (args, maxBuffer = 1024 * 1024) => new Promise((resolve, reject) =>
  execFile('kitty', args, { timeout: 3000, maxBuffer }, (error, stdout) => (error ? reject(error) : resolve(stdout))));

// The title of the OS window that holds the focused window id; null on any error, so the event carries the PID only.
// `exec(args)` gives the reply stdout, as a string or bytes.
export async function readKittyWindowTitle(listenOn, windowId, { exec = (args) => defaultKitty(args) } = {}) {
  try {
    const text = String(await exec(['@', '--to', listenOn, 'ls']));
    return kittyWindowTitle(JSON.parse(text), windowId);
  } catch {
    return null;
  }
}
