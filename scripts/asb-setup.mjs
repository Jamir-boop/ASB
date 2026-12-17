import path from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { collect, engineReady, format } from './asb-doctor.mjs';
import { main as engineMain } from './asb-engine.mjs';
import { addDefaultFeatures, changeFeatures, defaultFeatures, enablePhone, featureContext, features, groupHint, listFeatures, setupBridge, stateWords } from './asb-features.mjs';
import { main as serviceMain } from './asb-service.mjs';

export { firewallCommand } from './asb-features.mjs';
const usage = 'Usage: asb setup [--yes] [--add <id>[,<id>...]]... [--address <address>]... | --only board|bridge [--yes] [--address <address>]... (--address adds phone)';
const failure = (message) => Object.assign(new Error(message), { exitCode: 1 });

function parseArgs(args) {
  const parsed = { yes: false, only: null, addresses: [], add: [] };
  for (let index = 0; index < args.length; index += 1) {
    if (args[index] === '--yes' && !parsed.yes) parsed.yes = true;
    else if (args[index] === '--only' && !parsed.only && ['board', 'bridge'].includes(args[index + 1])) parsed.only = args[++index];
    else if (args[index] === '--address' && args[index + 1] && !args[index + 1].startsWith('--')) parsed.addresses.push(args[++index]);
    else if (args[index] === '--add' && args[index + 1]) {
      const ids = args[++index].split(',');
      if (ids.some((id) => !features.some((item) => item.id === id))) return null;
      parsed.add.push(...ids);
    } else return null;
  }
  if (parsed.only && parsed.add.length || parsed.only === 'bridge' && parsed.addresses.length) return null;
  if (parsed.addresses.length) parsed.add.push('phone');
  parsed.add = [...new Set(parsed.add)];
  return parsed;
}

async function run(parsed, context) {
  const { env, platform, print, installService, installEngine, find, waitMs, doctor, ask } = context;
  if (parsed.only === 'bridge') {
    const failed = await setupBridge(context);
    print('The board is not set up. To add it, run: asb setup --only board');
    if (failed) throw failure('ASB Bridge is not installed for every app. Fix the warnings above, then run asb setup --only bridge.');
    return;
  }
  // 0. Check the system, as asb doctor does.
  if (platform === 'linux' || platform === 'win32') {
    const data = await doctor();
    for (const line of format(data)) print(line);
    if (!engineReady(data)) throw failure('The ASB engine cannot run on this system. Install the missing packages, then run asb setup again.');
  }
  // 1. Autostart, then wait for the engine.
  const code = platform === 'win32' ? await installEngine(['install']) : await installService(['install']);
  if (code) throw failure('ASB cannot install its autostart.');
  let runtime = null;
  for (const deadline = Date.now() + waitMs; !(runtime = await find(env, platform)) && Date.now() < deadline;) await delay(200);
  if (!runtime) throw failure('The ASB engine does not answer. Check asb engine status.');
  if (parsed.only === 'board') {
    await enablePhone(parsed, { ...context, runtime });
    print('To add ASB Bridge later, run: asb setup --only bridge');
    print(groupHint(platform));
    return;
  }
  let ids = parsed.add;
  if (!parsed.yes && !ids.length) {
    print('ASB is set up: the board lists and opens your sessions.');
    print('Some features are on by default. Add other features?');
    const defaults = await defaultFeatures({ ...context, print: () => {} });
    const rows = await listFeatures(context);
    rows.forEach((row, index) => {
      const picked = row.state !== 'unavailable' && defaults.some(({ id }) => id === row.id);
      print(`  ${index + 1}. ${row.name} (${stateWords[row.state]}${picked ? ', picked by default' : ''})`);
    });
    const answer = await ask('Enter numbers, or press Enter for no other features: ');
    if (answer) {
      const numbers = answer.split(/[\s,]+/);
      if (numbers.some((number) => !/^[1-9][0-9]*$/.test(number) || Number(number) > rows.length) || new Set(numbers).size !== numbers.length) {
        throw failure(`Enter numbers from 1 to ${rows.length}.`);
      }
      ids = numbers.map((number) => rows[number - 1].id);
    }
  }
  const results = await changeFeatures(ids, 'add', { ...context, runtime, parsed });
  await addDefaultFeatures(context, ids);
  print('To add features later, run asb features add <id>, or open Preferences > Features.');
  const failed = results.filter(({ result }) => result === 'failed' || result === 'unavailable').map(({ id }) => id);
  if (failed.length) throw failure(`Some features are not set up: ${failed.join(', ')}. Fix the warnings above, then run asb features add ${failed.join(' ')}.`);
}

export async function main(args = process.argv.slice(2), { env = process.env, platform = process.platform, input = process.stdin,
  output = process.stdout, print = (line) => output.write(`${line}\n`), printError = (line) => process.stderr.write(`${line}\n`),
  installService = (argv) => serviceMain(argv, { env, platform }), installEngine = (argv) => engineMain(argv, { platform, env }), waitMs = 20_000,
  doctor = () => collect({ env, platform, firewall: false }), ...options } = {}) {
  const parsed = parseArgs(args);
  if (!parsed) { printError(usage); return 2; }
  let prompt;
  let answers;
  const ask = async (question) => {
    if (!prompt) {
      prompt = createInterface({ input, terminal: false });
      answers = prompt[Symbol.asyncIterator]();
    }
    output.write(question);
    try { return String((await answers.next()).value ?? '').trim(); }
    catch { return ''; }
  };
  try {
    await run(parsed, featureContext({ ...options, env, platform, ask, print, installService, installEngine, waitMs, doctor }));
    return 0;
  } catch (error) { printError(`asb setup: ${error.message}`); return error.exitCode || 1; }
  finally { prompt?.close(); }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) process.exitCode = await main();
