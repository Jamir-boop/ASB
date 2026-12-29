// The inputs and texts of the ASB Bridge tools. This module imports only zod, so the Node build of the Pi extension can use it.
import { z } from 'zod';

// The longest frame line of the peer protocol (claude.ts), so also the longest message text.
export const maxLineLength = 1048576;

export const listSessionsInput = z.object({ nameContains: z.string().min(1).max(128).optional() });
export const sendMessageInput = z.object({ sessionId: z.string().optional(), reference: z.string().optional(),
  text: z.string().min(1).max(maxLineLength).optional(), notify_when_idle: z.boolean().default(false) });

// The tool texts of an app plugin (OpenCode, Pi); `app` names the app whose turn an answer enters.
export const pluginToolDescriptions = (app: string) => ({
  list_sessions: 'List agents here and on other machines of the group (remote: true). Send by reference if an entry has one, else by sessionId. Names, folders, and IDs can repeat: a sessionId goes to the local agent first. Status is idle or busy now only. agent is claude, codex, or opencode. nameContains: part of name.',
  send_message: `Send text to one agent. Its answer enters the current ${app} turn, or starts one if the session is idle. Batch what you say into one message: a rapid burst to one agent is refused. Give sessionId (UUID from list_sessions) or reference (asb:<m>/<h> or asb:1/... as given: exactly that session, on any machine of the group). notify_when_idle alone sends nothing and asks for one idle notice (only for a session on this machine).`,
  status: 'Show receiver and recent outcomes. It starts at the first turn; no tool restarts it. Check unknown outcomes before resending.',
});
