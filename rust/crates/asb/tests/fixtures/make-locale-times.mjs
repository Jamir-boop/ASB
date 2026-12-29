// The forms of `toLocaleString()`, `toLocaleDateString()`, and `toLocaleTimeString()` of Node.js 24 for each locale, for `src/group/locale_time.rs`.
//
//   node make-locale-times.mjs > ../../src/group/locale-times.txt          the table (about 30,000 starts of Node.js)
//   [SEED=n] [COUNT=n] node make-locale-times.mjs check > locale-times.json   the texts of the locales of this PC and of random names
//
// The locale of a process is fixed at its start, and an explicit locale loses a region that ICU has no data for. So each locale needs its own process.
import { execFile, execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const DATE = { year: 'numeric', month: 'numeric', day: 'numeric' };
const TIME = { hour: 'numeric', minute: 'numeric', second: 'numeric' };
const [mode, ...words] = process.argv.slice(2);
const isDigit = (char) => /\p{Nd}/u.test(char);
const zeroOf = (char) => { let zero = char.codePointAt(0); while (char.codePointAt(0) - zero < 9 && isDigit(String.fromCodePoint(zero - 1))) zero -= 1; return zero; };

// One line of the table for the locale of this process, and its kind: the hour form and the calendar.
function form() {
  const { hourCycle, calendar } = new Intl.DateTimeFormat(undefined, { ...DATE, ...TIME }).resolvedOptions();
  const year = { gregory: 2021, buddhist: 2564, persian: 1400 }[calendar];
  // The fourth day of the third month in each calendar.
  const date = new Date(calendar === 'persian' ? Date.UTC(2021, 4, 25, 5, 6, 7) : Date.UTC(2021, 2, 4, 5, 6, 7));
  const period = (hour) => (new Intl.DateTimeFormat(undefined, TIME).formatToParts(Date.UTC(2021, 2, 4, hour, 6, 7))
    .find(({ type }) => type === 'dayPeriod')?.value ?? '').replaceAll('\u202f', ' ');
  const [am, pm] = [period(5), period(17)];
  for (let hour = 0; hour < 24; hour += 1) if (period(hour) !== (hour < 12 ? am : pm)) throw new Error('more than two day periods');
  const pattern = (text, hasTime) => {
    if (hasTime && !text.includes(am)) throw new Error(text);
    return (hasTime && am ? text.replace(am, '%a') : text).replace(/%a|\p{Nd}+/gu, (digits) => {
      if (digits === '%a') return digits;
      const value = Number([...digits].map((digit) => digit.codePointAt(0) - zeroOf(digit)).join(''));
      if (value === year) return '%y';
      const name = { 3: 'm', 4: 'd', 5: 'h', 6: 'n', 7: 's' }[value];
      if (!name || [...digits].length > 2) throw new Error(text);
      return `%${[...digits].length === 1 ? '' : '0'}${name}`;
    });
  };
  const zero = String.fromCodePoint(zeroOf([...date.toLocaleTimeString()].find(isDigit)));
  const kind = `${hourCycle} ${calendar}`;
  const parts = [kind, zero, am, pm, pattern(date.toLocaleDateString()), pattern(date.toLocaleTimeString(), true), pattern(date.toLocaleString(), true)];
  if (parts.some((part) => /[|\n]/.test(part))) throw new Error('a separator in a text');
  return { kind, line: parts.join('|') };
}

const start = (env, args) => new Promise((resolve, reject) => {
  // ICU never ends for some names, for example `i_default_US`.
  execFile(process.execPath, [fileURLToPath(import.meta.url), ...args], { env: { TZ: 'UTC', ...env }, timeout: 20_000, killSignal: 'SIGKILL' }, (error, stdout) => error ? reject(error) : resolve(JSON.parse(stdout)));
});
async function each(items, run) {
  const results = [];
  let next = 0;
  await Promise.all(Array.from({ length: 6 }, async () => { while (next < items.length) { const index = next++; results[index] = await run(items[index]); } }));
  return results;
}

// The processes for one locale do not need the lists.
const isParent = !['form', 'locale', 'texts'].includes(mode);
const LETTERS = 'abcdefghijklmnopqrstuvwxyz';
const SCRIPTS = ['Latn', 'Cyrl', 'Arab', 'Hans', 'Hant', 'Deva', 'Guru', 'Tfng', 'Beng', 'Adlm', 'Vaii', 'Mtei', 'Telu', 'Hebr', 'Olck', 'Rohg', 'Mong', 'Nkoo'];
const regionNames = new Intl.DisplayNames('en', { type: 'region', fallback: 'none' });
const isOldRegion = (name) => Intl.getCanonicalLocales(`und-${name}`)[0] !== `und-${name}`;
// Also the old names and the numbers of a country (`484`), which have the hours of the country, but not its data.
const REGIONS = !isParent ? [] : [...[...LETTERS].flatMap((a) => [...LETTERS].map((b) => (a + b).toUpperCase())),
  ...Array.from({ length: 1000 }, (_, number) => String(number).padStart(3, '0'))].filter((name) => regionNames.of(name) || isOldRegion(name));
const INSTALLED = isParent ? [...new Set(execFileSync('locale', ['-a'], { encoding: 'utf8' }).trim().split('\n'))] : [];
const installedLanguages = new Set(INSTALLED.map((locale) => locale.split(/[_.@]/)[0]));
const languageNames = new Intl.DisplayNames('en', { type: 'language', fallback: 'none' });
// The languages of `i_ami` and the like. ICU knows only their region.
const UNNAMED = ['ami', 'bnn', 'pwn', 'tao', 'tay', 'tsu'];
// The languages that ICU has data for or knows by name, and the ones of this PC. One with no data can still have the form of a parent or of its region.
const LANGUAGES = !isParent ? [] : [...LETTERS].flatMap((a) => [...LETTERS].flatMap((b) => ['', ...LETTERS].map((c) => a + b + c)))
  .filter((name) => languageNames.of(name) || installedLanguages.has(name) || UNNAMED.includes(name)
    || Intl.NumberFormat.supportedLocalesOf([name], { localeMatcher: 'lookup' }).length);
const scriptOf = (tag) => new Intl.Locale(tag).maximize().script;
const regionOf = (tag) => new Intl.Locale(tag).maximize().region;
const scriptNames = new Intl.DisplayNames('en', { type: 'script', fallback: 'none' });
const allScripts = () => [...LETTERS].flatMap((a) => [...LETTERS].flatMap((b) => [...LETTERS].flatMap((c) => [...LETTERS].map((d) => a.toUpperCase() + b + c + d))))
  .filter((name) => scriptNames.of(name));

// The languages with their scripts, each with the regions that ICU has data for. A locale with no language takes the one of its region (`und_001`).
function localesOfIcu() {
  const resolved = (tag) => new Intl.NumberFormat(tag, { localeMatcher: 'lookup' }).resolvedOptions().locale;
  const canonical = (tag) => Intl.getCanonicalLocales(tag)[0];
  const locales = new Map([['und', REGIONS], ['xx', []]]);
  for (const language of LANGUAGES) {
    for (const base of [language, ...SCRIPTS.map((script) => `${language}-${script}`)]) {
      const [, script] = base.split('-');
      if (script && !(resolved(base) === canonical(base) && canonical(base).includes(script))) continue;
      locales.set(base, REGIONS.filter((region) => {
        const tag = canonical(`${base}-${region}`);
        // A region where the language usually has another script loses the data of the language.
        return resolved(tag) === tag || (!script && scriptOf(tag) !== scriptOf(base));
      }));
    }
  }
  // A script with no data has the root form with the hours and the calendar of its usual region, which can be another one than for the language (`ku_Arab`).
  const scripts = allScripts();
  for (const language of ['und', ...LANGUAGES]) {
    for (const base of scripts.map((script) => `${language}-${script}`)) {
      if (!locales.has(base) && regionOf(base) !== regionOf(language)) locales.set(base, []);
    }
  }
  return locales;
}

// The names that a language had before it got its code.
const OLD_NAMES = ['art_lojban', 'cel_gaulish', 'en_GB_oed', 'hy_arevmda', 'i_ami', 'i_bnn', 'i_default', 'i_enochian', 'i_hak', 'i_klingon', 'i_lux', 'i_mingo', 'i_navajo', 'i_pwn', 'i_tao', 'i_tay', 'i_tsu',
  'no_bok', 'no_nyn', 'sgn_BE_FR', 'sgn_BE_NL', 'sgn_CH_DE', 'zh_cmn', 'zh_gan', 'zh_guoyu', 'zh_hakka', 'zh_min', 'zh_min_nan', 'zh_wuu', 'zh_xiang', 'zh_yue'];

// The regions with three letters (`GBR`) and the old names, each with the name that ICU uses.
async function aliases() {
  const threeLetters = [...LETTERS.toUpperCase()].flatMap((a) => [...LETTERS.toUpperCase()].flatMap((b) => [...LETTERS.toUpperCase()].map((c) => a + b + c)));
  const resolved = (name) => start({ LC_ALL: name }, ['locale']);
  const regions = (await each(threeLetters, (name) => resolved(`xx_${name}`))).map((locale, index) => [threeLetters[index], locale.split('-')[1]]);
  const languages = (await each(OLD_NAMES, resolved)).map((locale, index) => [OLD_NAMES[index].toLowerCase().replaceAll('_', '-'), locale.split('-')[0]]);
  const line = (pairs) => pairs.map((pair) => pair.join(':')).join(',');
  return [line(regions.filter(([, region]) => region)), line(languages.filter(([name, language]) => language !== 'und' && language !== name.split('-')[0]))];
}

const ask = (locale) => start({ LC_ALL: locale.replaceAll('-', '_') }, ['form']);

async function table() {
  // The kind of each region. A language with no data has only the kinds.
  const kinds = new Map();
  for (const [index, { kind }] of (await each(REGIONS, (region) => ask(`xx-${region}`))).entries()) kinds.set(kind, [...kinds.get(kind) ?? [], REGIONS[index]]);
  const usual = 'h23 gregory';
  const names = [usual, ...[...kinds.keys()].filter((kind) => kind !== usual)];
  const kindOf = new Map(names.flatMap((kind) => kinds.get(kind).map((region) => [region, kind])));
  const locales = localesOfIcu();
  const bases = [...locales.keys()];
  const forms = [];
  const number = (line) => { if (!forms.includes(line)) forms.push(line); return forms.indexOf(line); };
  // First the form with no region, then one for each kind, taken from a region that the language has no data for.
  const wanted = bases.flatMap((base) => {
    const own = locales.get(base) ?? [];
    return [['', base], ...names.map((kind) => [kind, `${base}-${kinds.get(kind).find((region) => !own.includes(region)) ?? kinds.get(kind)[0]}`]),
      ...own.map((region) => [region, `${base}-${region}`])].map(([name, tag]) => ({ base, name, tag }));
  });
  const lines = await each(wanted, async ({ tag }) => (await ask(tag)).line);
  const rows = new Map(bases.map((base) => [base, { usual: [], regions: new Map() }]));
  for (const [index, { base, name }] of wanted.entries()) {
    const row = rows.get(base);
    const form = number(lines[index]);
    if (name === '' || names.includes(name)) { row.usual.push(form); continue; }
    if (form === row.usual[1 + names.indexOf(kindOf.get(name))]) continue;
    row.regions.set(form, [...row.regions.get(form) ?? [], name]);
  }
  const same = new Map();
  for (const [base, { usual: list, regions }] of rows) {
    const text = [list.join(','), ...[...regions].map(([form, own]) => `${form}:${own.join(',')}`)].join(' ');
    // A language with its usual script is the language. With a script that has no row, ICU has only the root form.
    const script = !base.includes('-') && scriptOf(base);
    same.set(text, [...same.get(text) ?? [], base, ...script && !rows.has(`${base}-${script}`) ? [`${base}-${script}`] : []]);
  }
  const out = ['# Made by tests/fixtures/make-locale-times.mjs. Do not edit.',
    '# The regions of each kind after the first one.', ...names.slice(1).map((kind) => kinds.get(kind).join(',')), '',
    '# hours calendar|zero digit|am|pm|date|time|date and time', ...forms, '',
    '# languages, then the form with no region and the one of each kind of region, then the regions with another form', ...[...same].map(([text, list]) => `${list.join(',')} ${text}`), '',
    '# the regions with three letters, then the old names of languages', ...await aliases()];
  console.log(out.join('\n'));
}

function texts([times]) {
  return JSON.parse(times).map((time) => { const date = new Date(time); return [date.toLocaleString(), date.toLocaleDateString(), date.toLocaleTimeString()]; });
}

async function check() {
  let state = Number(process.env.SEED || 1) >>> 0;
  const random = () => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return state / 4294967296; };
  const pick = (list) => list[Math.floor(random() * list.length)];
  const odd = [{}, { LANG: 'C.UTF-8' }, { LANG: 'es_PE.UTF-8' }, { LC_MESSAGES: 'sv_SE', LANG: 'en_US' }, { LC_TIME: 'de_DE.UTF-8', LANG: 'es_MX.UTF-8' }, { LC_ALL: '', LANG: 'sv_SE' },
    ...['C', 'POSIX', 'POSIX.UTF-8', 'c.utf8', 'es_mx', 'ES_MX.UTF-8', 'es-MX', 'hello world', 'español', 'spanish', '_US', 'en_', 'en__US', 'zh_Hans_CN', 'zh_hant_TW', 'sr_Latn_RS', 'x', '1234', 'en_ZZ',
      'de@euro', '@euro', '.UTF-8', 'no_NO@nynorsk', 'en_US,de', '/usr/x', 'es_419', 'en_001', 'und_US', 'root', 'ca_ES.UTF-8@valencia', 'uz_Cyrl', 'english_US', 'C_US', 'POSIX_US', 'de_DE_PREEURO',
      'ms_Arab', 'und_Arab', 'und_Cyrl', 'ku_Arab', 'en_Shaw', 'sw_Arab', 'zh_Bopo', 'az_Arab', '_001', 'und_ZZ', 'und_419', 'xx_001',
      'en_GBR', 'en_gbr.UTF-8', 'en_Latn_GBR', 'es_MEX', 'spa_MEX', 'fr_CAN', 'ar_EGY', 'zh_TWN', 'en_THA', 'en_IRN', 'en_BUR', 'en_ANT', 'en_QMM', 'xx_USA', '_GBR', '_840', 'C_USA', 'POSIX_GBR',
      'es_484', 'zh_158', 'zh_Hans_158', 'en_840', 'fr_124', 'th_764', 'fa_364', 'en_999', 'en_YD', 'en_CT', ...OLD_NAMES, 'ZH-YUE', 'zh_min_nan.UTF-8', 'zh_min_nan_TW',
      'zh_nan', 'i_foo', 'ar_arz', 'é_FR', 'é_MEX', 'é', 'a_FR', '1234_FR', 'hello world_FR', 'root_FR', 'root_US'].map((LC_ALL) => ({ LC_ALL }))];
  const made = Array.from({ length: Number(process.env.COUNT || 400) }, () => ({ LC_ALL: `${pick([...LANGUAGES, 'xx', 'tlh'])}${pick(['', '', '', `_${pick(SCRIPTS)}`])}_${pick(REGIONS)}${pick(['', '.UTF-8', '@x'])}` }));
  // Random times, the changes of a year, and the first and the last days of the Persian year.
  const day = 86_400_000;
  const times = () => [Math.floor(random() * 4_102_444_800_000), pick([0, -1, 1, Date.UTC(2026, 11, 31, 0, 5, 9), Date.UTC(2026, 0, 1, 12), Date.UTC(1999, 11, 31, 23, 59, 59),
    Date.UTC(1900 + Math.floor(random() * 220), 2, 19 + Math.floor(random() * 4)) + Math.floor(random() * day)])];
  const cases = [...odd, ...INSTALLED.map((LC_ALL) => ({ LC_ALL })), ...made].map((env) => ({ env, times: times() }));
  // The years that ICU corrects are from 2124 to 3609.
  cases.push({ env: { LC_ALL: 'fa_IR' }, times: Array.from({ length: 300 }, () => Date.UTC(2100 + Math.floor(random() * 1600), 2, 19 + Math.floor(random() * 4))) });
  const rows = await each(cases, async ({ env, times: list }) => ({ env, times: list, texts: await start(env, ['texts', JSON.stringify(list)]) }));
  console.log(`[\n${rows.map((row) => JSON.stringify(row)).join(',\n')}\n]`);
}

if (mode === 'form') console.log(JSON.stringify(form()));
else if (mode === 'locale') console.log(JSON.stringify(Intl.DateTimeFormat().resolvedOptions().locale));
else if (mode === 'texts') console.log(JSON.stringify(texts(words)));
else await (mode === 'check' ? check : table)();
