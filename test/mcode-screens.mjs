// Made-up mcode 0.8.9 screens (launcher `Ge`, `$n`, `Ee`, `renderSingleOptions`) for the kitty and the Windows console tests.
export const W = 72;
export const row = (text) => `   │ ${text.padEnd(W - 4)} │`;
export const frame = (title, meta, body, footer) => [`   ╭─ ${title} ${'─'.repeat(W - title.length - meta.length - 10)} ${meta} ─╮`, ...body.map(row),
  `   ├${'─'.repeat(W - 2)}┤`, row(footer), `   ╰${'─'.repeat(W - 2)}╯`].join('\n');
export const PROMPT = ['   ───────────────────────────────────────────────', ' ›  Ask Mcode to do anything', '   ───────────────────────────────────────────────'].join('\n');
export const screenOf = (panel) => ['case output', ...(panel ? [panel] : []), PROMPT].join('\n');

export const fruit = { question: 'Synthetic: which fruit?', header: 'Fruit', options: [{ label: 'Kiwi', description: 'Green' }, { label: 'Plum' }], multiSelect: false };
export const size = { question: 'Synthetic: which size?', options: [{ label: 'Small' }, { label: 'Large' }, { label: 'Huge' }], multiSelect: false };
export const toppings = { question: 'Synthetic: which toppings?', options: [{ label: 'Salt' }, { label: 'Pepper' }, { label: 'Lime' }], multiSelect: true };

// The Ask panel of step `index` (a single or multiple choice list, or the text field of Other).
export function askPanel(questions, index, { answered = index, marks = new Set(), text = null, countdown = false, focus = 0 } = {}) {
  const question = questions[index];
  const meta = questions.length === 1 ? '1 of 1' : `${answered}/${questions.length} answered`;
  const intro = [...(questions.length > 1 ? [questions.map((item, at) => ` ${at === index ? '●' : '○'} ${item.header || `Question ${at + 1}`}`).join('')] : [])
    , ...(questions.length === 1 && question.header ? [question.header] : []), question.question,
    ...(countdown ? ['◷ Auto-continue in 0:42 with the recommended option'] : []), ''];
  const enter = questions.slice(index + 1).length ? 'next' : 'send';
  if (text !== null) return frame('Ask', meta, [...intro, `› ${text}`], `Type your answer · Enter ${enter} · Esc back`);
  const n = question.options.length;
  if (question.multiSelect) {
    return frame('Ask', meta, [...intro, ...question.options.map((option, at) => `${at === focus ? '→' : ' '} ${marks.has(at + 1) ? '●' : '○'} ${at + 1}  ${option.label}`),
      '    o  Other…'], `↑↓ move · Space toggle · Enter ${enter} · Esc cancel`);
  }
  return frame('Ask', meta, [...intro, ...question.options.map((option, at) => `${at === focus ? '›' : ' '} ${at + 1}  ${option.label}${option.description ? `      ${option.description}` : ''}`),
    `  ${n + 1}  Other…      Type another answer`], `↑↓ move · 1-${n + 1} select · Enter ${enter} · Esc cancel`);
}

// The approval dialog (launcher `Lu`, `Xk`, `XK`): the command rows (`$` first, then the wrapped rest), the rows after them (the
// description, `  <text>`, and the `Zk` status line), then the decision rows.
export const approvalPanel = (tool = 'Bash', rows = ['› 1 Allow for this conversation      Ask again in a new conversation',
  '  2 Always allow matching actions     Stop asking for the scope below', '  3 Deny and guide MCode             Add guidance for MCode'],
{ command = ['$ ls -la'], after = [], scope = [] } = {}) =>
  frame('◆ Approval required', tool, ['Run this command?', '', ...command.map((line, at) => `  ${at ? '  ' : ''}${line}`), ...after, '', ...rows, ...scope],
    '↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop');
// The rows after a command that `Xk` cut to 6 rows: a description row and the `Zk` status line.
export const CUT_AFTER = ['  Builds the synthetic package.', 'Details 6 of 9 lines · Ctrl+E review all'];
// The write dialog of a file (launcher `wD`): the `┌ <path> · <lines> · Proposed` header, or a header that `tu` cut with `…`.
export const filePanel = (header) => frame('◆ Approval required', 'Write file', ['Write this file?', '', `  ┌ ${header}`, '  │ 1 synthetic', '',
  '› 1 Allow for this conversation', '  2 Always allow matching actions', '  3 Deny and guide MCode'], '↑/↓ choose · Enter confirm · Esc deny · Ctrl+C stop');
// The two-row list of a request with allowAlwaysSupported false: `2` is Deny there.
export const NO_ALWAYS_ROWS = ['› 1 Allow for this conversation', '  2 Deny and guide MCode'];
// The confirm step of `2 Always allow` (launcher `choose`, `confirmAlways`, `JK`, `zK`).
export const saveRulePanel = (tool = 'Bash') => frame('◆ Save permission rule', tool, ['Always allow matching actions?', '', '  Scope        - ls:*', '',
  'Future matching actions will continue without asking.'], 'Enter save and allow · Esc go back · Ctrl+C stop');

// A command card and its dialogs (launcher `XK`, `Xk`, `Zk`): the command must be the whole text block, whitespace aside.
export const LONG_COMMAND = 'npm run build -- --filter @synthetic/package-with-a-long-name --verbose';
export const approvalCard = (label, text, tool = 'bash') => ({ kind: 'tool', title: `Allow ${tool}?`, display: [{ label: 'Tool', text: tool, mono: true }, { label, text, mono: true }], note: false });
export const WHOLE_CASES = [
  // [name, card, dialog, keyed]
  ['a command with more after it', approvalCard('Command', 'ls -la'), approvalPanel('Bash', undefined, { command: ['$ ls -la; rm x'] }), false],
  ['more on a wrapped row', approvalCard('Command', 'ls -la'), approvalPanel('Bash', undefined, { command: ['$ ls -la;', 'rm x'] }), false],
  ['the card text only in the description', approvalCard('Command', 'ls -la'), approvalPanel('Bash', undefined, { command: ['$ ls -la; rm x'], after: ['  $ ls -la'] }), false],
  ['the same command', approvalCard('Command', 'ls -la'), approvalPanel(), true],
  ['the same command wrapped over 2 rows', approvalCard('Command', LONG_COMMAND),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/package-with-a-', 'long-name --verbose'] }), true],
  ['a cut command that starts the card', approvalCard('Command', LONG_COMMAND),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/'], after: CUT_AFTER }), true],
  ['a cut command that is not the start of the card', approvalCard('Command', LONG_COMMAND),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @another/pkg'], after: CUT_AFTER }), false],
  ['a cut command shorter than 24 characters', approvalCard('Command', LONG_COMMAND),
    approvalPanel('Bash', undefined, { command: ['$ npm run build -- --fil'], after: CUT_AFTER }), false],
  ['a part of the card with no cut mark', approvalCard('Command', LONG_COMMAND), approvalPanel('Bash', undefined, { command: ['$ npm run build -- --filter @synthetic/'] }), false],
  ['the same file', approvalCard('File', '/work/demo/a.txt', 'write_file'), filePanel('/work/demo/a.txt · 1 line · Proposed'), true],
  ['a longer file name', approvalCard('File', '/work/demo/a.txt', 'write_file'), filePanel('/work/demo/a.txt.bak · 1 line · Proposed'), false],
  ['a cut file path that starts the card', approvalCard('File', '/work/demo/some/long/folder/name/a-very-long-file-name.txt', 'write_file'),
    filePanel('/work/demo/some/long/folder/name/a-ve…'), true],
  ['a cut file path that is not the start of the card', approvalCard('File', '/work/demo/some/long/folder/name/a-very-long-file-name.txt', 'write_file'),
    filePanel('/work/demo/some/long/folder/other/a-ve…'), false],
];
