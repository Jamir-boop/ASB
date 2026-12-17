import { lstat } from 'node:fs/promises';
import path from 'node:path';
import { parsePiChat } from './pi-chat.mjs';
import { chatBefore, chatFileEnd, chatFileIdentity, chatPage, filePosition,
  fitChatTurns, fitClaudeTools, readChatTail } from './claude-chat.mjs';

const mcodeMessage = (entry) => entry?.message;

export function parseMcodeChat(text, options = {}) {
  return parsePiChat(text, { ...options, messageFrom: mcodeMessage });
}

export async function readMcodeChat(file, { limit, tools = false, before } = {}) {
  if (!path.isAbsolute(file) || !file.endsWith('.jsonl')) throw new Error('No chat for this session.');
  const stat = await lstat(file);
  if (!stat.isFile() || (process.platform !== 'win32' && stat.uid !== process.getuid())) throw new Error('No chat for this session.');
  const count = Number.isInteger(limit) && limit >= 1 && limit <= 30 ? limit : 30;
  const scope = chatFileIdentity(file, stat);
  const position = chatBefore(before, scope);
  const end = chatFileEnd(position, stat);
  return readChatTail(file, stat, 8 * 1024 * 1024, (text, offset, truncated, final) =>
    chatPage(parseMcodeChat(text, { tools, offset }), count, position, scope, {
      truncated, final, keyOf: filePosition, through: String(end), fit: tools ? fitClaudeTools : fitChatTurns,
    }), position !== null, end);
}
