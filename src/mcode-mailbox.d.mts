export function mcodeMailboxDir(env?: NodeJS.ProcessEnv): string | null;
export function takeMcodeMailbox(hook: { session_id: string; continuationActive?: boolean }, env?: NodeJS.ProcessEnv): Promise<string | null>;
