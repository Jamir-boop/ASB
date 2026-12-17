import { lstat } from 'node:fs/promises';
import path from 'node:path';
import { cutText } from './activity-messages.mjs';
import { chatBefore, chatFileEnd, chatFileIdentity, chatPage, CHAT_POSITION, filePosition,
  fitChatTurns, fitClaudeTools, readChatTail, recordAtMs } from './claude-chat.mjs';

const piMessage = (entry) => entry?.type === 'message' ? entry.message : null;

export function parsePiChat(text, { tools = false, offset = 0, messageFrom = piMessage } = {}) {
  const items = [];
  for (const line of text.split('\n')) {
    const start = offset;
    offset += Buffer.byteLength(line) + 1;
    let entry;
    try { entry = JSON.parse(line); } catch { continue; }
    const message = messageFrom(entry);
    if (!message) continue;
    const { role, content, isError, toolName } = message;
    const atMs = recordAtMs(entry) || recordAtMs(message);
    const tool = (value, state) => {
      if (typeof value !== 'string') return;
      const name = [...value.split('\n')[0].replace(/[\x00-\x1f\x7f-\x9f]/g, '').trim()].slice(0, 64).join('');
      if (name) items.push({ role: 'tool', name, label: name, state, atMs });
    };
    if (tools && role === 'toolResult' && isError === true) tool(toolName, 'failed');
    if (role !== 'user' && role !== 'assistant') continue;
    const blocks = Array.isArray(content) ? content : [];
    const body = (typeof content === 'string' ? content : blocks.filter((block) => block?.type === 'text'
      && typeof block.text === 'string').map((block) => block.text).join('\n')).trim();
    if (body) {
      const text = cutText(body);
      items.push(Object.defineProperty({ role, text, cut: text !== body, atMs }, CHAT_POSITION, { value: start }));
    }
    if (tools && role === 'assistant') for (const block of blocks) if (block?.type === 'toolCall') tool(block.name, 'done');
  }
  return items;
}

export async function readPiChat(file, { limit, tools = false, before } = {}) {
  if (!path.isAbsolute(file) || !file.endsWith('.jsonl')) throw new Error('No chat for this session.');
  const stat = await lstat(file);
  if (!stat.isFile() || (process.platform !== 'win32' && stat.uid !== process.getuid())) throw new Error('No chat for this session.');
  const count = Number.isInteger(limit) && limit >= 1 && limit <= 30 ? limit : 30;
  const scope = chatFileIdentity(file, stat);
  const position = chatBefore(before, scope);
  const end = chatFileEnd(position, stat);
  return readChatTail(file, stat, 8 * 1024 * 1024, (text, offset, truncated, final) =>
    chatPage(parsePiChat(text, { tools, offset }), count, position, scope, {
      truncated, final, keyOf: filePosition, through: String(end), fit: tools ? fitClaudeTools : fitChatTurns,
    }), position !== null, end);
}
