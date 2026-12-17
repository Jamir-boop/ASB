import path from 'node:path';
import { takeMailbox } from './agy-mailbox.mjs';
import { MCODE_SESSION_ID } from './mcode-data.mjs';

// mcode strips XDG variables from hook environments, so Linux falls back to the standard runtime folder.
export const mcodeMailboxDir = (env = process.env) => path.isAbsolute(env.XDG_RUNTIME_DIR || '')
  ? path.join(env.XDG_RUNTIME_DIR, 'asb-mcode-mailbox')
  : process.platform === 'win32' ? null : path.join('/run/user', String(process.getuid()), 'asb-mcode-mailbox');

// The mcode hook names its session `session_id`; the shared mailbox reads `conversationId`.
export const takeMcodeMailbox = (hook, env = process.env) =>
  takeMailbox({ ...hook, conversationId: hook.session_id }, { dir: mcodeMailboxDir(env), idPattern: MCODE_SESSION_ID });
