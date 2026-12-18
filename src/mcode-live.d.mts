import type { AgyIdentity, AgyRecord } from './antigravity-data.mjs';
export function mcodeRecordsDir(env?: NodeJS.ProcessEnv, homeDir?: string, platform?: NodeJS.Platform): string;
export function mcodeProcess(parentPid?: number, read?: (pid: number, name: string) => Promise<string>): Promise<(AgyIdentity & Partial<AgyRecord>) | null>;
export function readMcodeRecords(dataDir: string, homeDir?: string): Promise<AgyRecord[]>;
export function mcodeWindowsProcess(pid: number, run?: unknown): Promise<AgyIdentity | null>;
export const MCODE_WT_WINDOW: RegExp;
export const MCODE_WT_SESSION: RegExp;
export function mcodeWtFile(dir: string, id: string): string;
export function readMcodeWt(dir: string, id: string, identity: AgyIdentity | null, platform?: NodeJS.Platform): Promise<{ wtWindow?: string; wtSession?: string } | null>;
