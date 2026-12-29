import { test, expect } from 'bun:test';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { z } from 'zod';

const plugin = join(import.meta.dir, '..');
const read = (path: string) => JSON.parse(readFileSync(path, 'utf8'));

test('package.json, the plugin manifest, and the marketplace agree on name and version', () => {
  const pkg = z.object({ name: z.string(), version: z.string() }).parse(read(join(plugin, 'package.json')));
  const manifest = z.object({ name: z.string(), version: z.string(), mcpServers: z.string() }).parse(read(join(plugin, '.codex-plugin/plugin.json')));
  const marketplace = z.object({ plugins: z.array(z.object({ name: z.string(), source: z.object({ path: z.string() }) })) })
    .parse(read(join(plugin, '../.agents/plugins/marketplace.json')));
  expect(manifest.version).toBe(pkg.version);
  expect(manifest.name).toBe(pkg.name);
  expect(marketplace.plugins.map(entry => entry.name)).toContain(manifest.name);
  expect(existsSync(join(plugin, '..', marketplace.plugins[0]!.source.path, '.codex-plugin/plugin.json'))).toBe(true);
});

// `bin/asb` is the program of ASB. The package step puts it there, so a checkout does not have it.
test('the hooks run servers and bundles that exist', () => {
  const mcp = z.object({ mcpServers: z.record(z.string(), z.object({ command: z.string(), args: z.array(z.string()) })) }).parse(read(join(plugin, '.mcp.json')));
  const hooks = JSON.stringify(read(join(plugin, 'hooks/hooks.json')));
  for (const [name, server] of Object.entries(mcp.mcpServers)) {
    expect([server.command, ...server.args]).toEqual(['./bin/asb', 'codex-mcp']);
    if (hooks.includes('"type":"mcp_tool"')) expect(hooks).toContain(`"server":"${name}"`);
  }
  const [end] = read(join(plugin, 'hooks/hooks.json')).hooks.SessionEnd[0].hooks;
  expect(end.command).toBe('"${PLUGIN_ROOT}/bin/asb" codex-hook');
  expect(end.commandWindows).toBe('cmd.exe /d /c call "${PLUGIN_ROOT}\\bin\\asb.exe" codex-hook');
  expect(hooks).not.toMatch(/\bbun\b|dist\//);
});

test('the MCP server gets XDG_RUNTIME_DIR and LOCALAPPDATA, so it finds the ASB engine on Linux and Windows', () => {
  const mcp = z.object({ mcpServers: z.record(z.string(), z.object({ env_vars: z.array(z.string()) })) }).parse(read(join(plugin, '.mcp.json')));
  for (const server of Object.values(mcp.mcpServers)) expect(server.env_vars).toEqual(expect.arrayContaining(['XDG_RUNTIME_DIR', 'LOCALAPPDATA']));
});
