import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { z } from 'zod';

// The `asb-bridge.json` that `asb bridge install` writes next to a plugin bundle (OpenCode, Pi), else the default homes.
export function readPluginConfig(folder: string, fallbackStateDir: string): { claudeConfigDir: string; stateDir: string } {
  const path = join(folder, 'asb-bridge.json');
  if (existsSync(path)) {
    try {
      return z.object({ claudeConfigDir: z.string(), stateDir: z.string() }).parse(JSON.parse(readFileSync(path, 'utf8')));
    } catch { /* Fall through. */ }
  }
  return { claudeConfigDir: process.env.CLAUDE_CONFIG_DIR ?? join(process.env.HOME ?? '', '.claude'), stateDir: fallbackStateDir };
}
