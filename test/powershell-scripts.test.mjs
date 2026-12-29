// The texts of the PowerShell scripts of the package.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

test('the shipped helper compiles only its fixed C# text, downloads nothing, and is ASCII for Windows PowerShell 5.1 (advisor W4)', async () => {
  const text = await readFile(new URL('../scripts/asb-console-input.ps1', import.meta.url), 'utf8');
  assert.equal(text.match(/Add-Type/g).length, 1);
  assert.match(text, /Add-Type -TypeDefinition @'\r?\n/, 'a single-quoted here-string: no run-time text in the C# source');
  assert.doesNotMatch(text, /Invoke-Expression|\biex\b|Invoke-WebRequest|Invoke-RestMethod|DownloadString|Net\.WebClient|Start-BitsTransfer|-EncodedCommand/i);
  assert.match(text, /OpenStandardInput\(\)/, 'the request comes on stdin');
  assert.doesNotMatch(text, /\$args|param\(/i, 'no request in argv');
  assert.ok(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(text), 'ASCII only');
});

// PowerShell names ignore case, and a parameter keeps its type: `$open = <menu item>` wrote to [switch]$Open, so the tray stopped before it started the engine.
test('the tray script assigns no value to its switch parameter', async () => {
  const script = (await readFile(new URL('../scripts/asb-tray.ps1', import.meta.url), 'utf8')).replace(/\r\n/g, '\n');
  const switches = [...script.match(/^param\((.*)\)$/m)[1].matchAll(/\[switch\]\$(\w+)/gi)].map(([, name]) => name);
  assert.deepEqual(switches, ['Open']);
  for (const name of switches) assert.doesNotMatch(script, new RegExp(`\\$${name}\\s*=`, 'i'), name);
});
