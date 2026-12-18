import type { AgyRecord } from './antigravity-data.mjs';
export type McodeConsoleInput = { pid: number; startTicks: string; expect: unknown; keys: unknown[] };
export type McodeConsoleOutcome = { ok: boolean; reason: string; typed: boolean; complete: boolean; after: 'gone' | 'same' | 'changed' | null };
export const PROMPT_BORDER_ROW: string;
export const MCODE_KEY_PANEL_ROW: string;
export function mcodeConsoleText(text: string): string | null;
export function mcodeMessageInput(record: AgyRecord, text: string): McodeConsoleInput;
export function runConsoleHelper(input: McodeConsoleInput, options?: { helper?: string }): Promise<McodeConsoleOutcome>;
