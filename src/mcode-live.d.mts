import type { AgyIdentity, AgyRecord } from './antigravity-data.mjs';
export function mcodeRecordsDir(env?: NodeJS.ProcessEnv, homeDir?: string, platform?: NodeJS.Platform): string;
export function mcodeProcess(parentPid?: number, read?: (pid: number, name: string) => Promise<string>): Promise<(AgyIdentity & Partial<AgyRecord>) | null>;
export function readMcodeRecords(dataDir: string, homeDir?: string): Promise<AgyRecord[]>;
export function mcodeWindowsProcess(pid: number, run?: unknown): Promise<AgyIdentity | null>;
