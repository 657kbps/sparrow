import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

type Recipe = { base: string; lightness: number };
type Colors = Record<string, { foreground: Recipe; background: Recipe }>;
type Document = {
  version: number;
  algorithm: string;
  terminalPreviewTheme: string;
  colors: Colors;
};

const html = readFileSync(new URL('./tui-colors.preview.html', import.meta.url), 'utf8');
const scripts = ['tui-colors.themes.js', 'tui-colors.model.js'];
const source = scripts
  .map((file) => readFileSync(new URL(file, import.meta.url), 'utf8'))
  .join('\n');
// Pure calculation runs without document, localStorage or a browser runtime.
const api = runInNewContext(`${source}\nglobalThis.SparrowColorRecipes;`) as {
  adjustLightness(hex: string, amount: number): string;
  formatThinkingDuration(elapsedMs: number): string;
  thoughtLabel(expanded: boolean, elapsedMs: number): string;
  compactedLabel(elapsedMs: number): string;
  spinnerFrame(elapsedMs: number): string;
  effectiveColor(
    id: string,
    channel: 'foreground' | 'background',
    colors: Colors,
    theme: string,
  ): string;
  validate(data: unknown): Colors;
  defaults(): Colors;
  baseColor(base: string, theme: string): string;
  themes: Record<string, [string, string, string[]]>;
  terminalTheme: string;
  algorithm: string;
  bases: [string, string][];
};

function document(): Document {
  return {
    version: 2,
    algorithm: api.algorithm,
    terminalPreviewTheme: api.terminalTheme,
    colors: api.defaults(),
  };
}

function channel(colors: Colors, id: string) {
  const entry = colors[id];
  assert.ok(entry);
  return entry;
}

test('loads local assets in dependency order without requiring a server or module loader', () => {
  const references = [...html.matchAll(/<script src="([^"]+)"><\/script>/g)].map(
    (match) => match[1],
  );
  assert.deepEqual(references, [
    ...scripts,
    'tui-colors.preview.js',
    'tui-colors.scenes.js',
    'tui-colors.thinking.js',
    'tui-colors.compaction.js',
  ]);
  for (const file of references) {
    assert.ok(file);
    assert.doesNotThrow(() => readFileSync(new URL(file, import.meta.url), 'utf8'));
  }
  assert.match(html, /href="tui-colors.preview.css"/);
});

test('keeps all 18 basic colors unchanged at zero adjustment', () => {
  assert.equal(api.bases.length, 18);
  for (const theme of Object.keys(api.themes)) {
    for (const [base] of api.bases) {
      const hex = api.baseColor(base, theme);
      assert.equal(api.adjustLightness(hex, 0), hex);
    }
  }
  assert.equal(api.baseColor('terminal.background', api.terminalTheme), '#1d1d20');
  assert.equal(api.baseColor('terminal.foreground', api.terminalTheme), '#ffffff');
  assert.equal(api.baseColor('ansi.0', api.terminalTheme), '#241f31');
});

test('scales light and dark background layers deterministically', () => {
  assert.equal(api.adjustLightness('#1d1d20', 0.1), '#333338');
  assert.equal(api.adjustLightness('#1d1d20', 0.066667), '#2b2b30');
  assert.equal(api.adjustLightness('#1d1d20', -0.1), '#1a1a1c');
  assert.equal(api.adjustLightness('#FFFFFF', 0), '#ffffff');
  assert.equal(api.adjustLightness('#ffffff', -0.1), '#e5e5e5');
});

test('handles black, near-black, clipping and boundary adjustments', () => {
  assert.equal(api.adjustLightness('#000000', 0.1), '#191919');
  assert.equal(api.adjustLightness('#090909', 0.1), '#191919');
  assert.equal(api.adjustLightness('#000000', -0.1), '#000000');
  assert.equal(api.adjustLightness('#000000', 1), '#ffffff');
  assert.equal(api.adjustLightness('#123456', -1), '#000000');
  assert.equal(api.adjustLightness('#ff0000', 1), '#ff0000');
  assert.equal(api.adjustLightness('#ffffff', 0.4), '#ffffff');
});

test('rejects invalid source colors and adjustment numbers', () => {
  for (const amount of [Number.NaN, Number.POSITIVE_INFINITY, -1.01, 1.01]) {
    assert.throws(() => api.adjustLightness('#123456', amount));
  }
  for (const hex of ['#123', '#12345g', 'rgb(1,2,3)']) {
    assert.throws(() => api.adjustLightness(hex, 0.1));
  }
});

test('inheritance resolves through the actual parent region', () => {
  const colors = api.defaults();
  assert.equal(api.effectiveColor('context', 'background', colors, api.terminalTheme), '#333338');
  assert.equal(api.effectiveColor('code', 'background', colors, api.terminalTheme), '#1d1d20');
  assert.equal(api.effectiveColor('keyword', 'background', colors, api.terminalTheme), '#1d1d20');
  assert.equal(api.effectiveColor('toolName', 'background', colors, api.terminalTheme), '#0d3a25');
  channel(colors, 'input').background = { base: 'ansi.4', lightness: 0 };
  assert.equal(api.effectiveColor('model', 'background', colors, api.terminalTheme), '#1e78e4');
  channel(colors, 'surface').background = { base: 'inherit', lightness: 0 };
  assert.equal(api.effectiveColor('surface', 'background', colors, api.terminalTheme), '#1d1d20');
});

test('theme switching recalculates without rewriting recipe values', () => {
  const colors = api.defaults();
  const before = JSON.stringify(colors);
  const original = api.effectiveColor('input', 'background', colors, api.terminalTheme);
  assert.notEqual(api.effectiveColor('input', 'background', colors, 'light'), original);
  assert.equal(JSON.stringify(colors), before);
});

test('validates a complete recipe and returns independent normalized objects', () => {
  const source = document();
  const validated = api.validate(source);
  assert.equal(Object.keys(validated).length, 34);
  assert.equal(JSON.stringify(validated), JSON.stringify(source.colors));
  assert.notEqual(validated, source.colors);
  assert.notEqual(validated.input, source.colors.input);
  channel(validated, 'input').background.lightness = 0.2;
  assert.equal(channel(source.colors, 'input').background.lightness, 0.1);
});

test('rejects wrong versions, algorithms, themes and incomplete recipes', () => {
  for (const value of [
    null,
    {},
    { ...document(), version: 1 },
    { ...document(), algorithm: 'unknown' },
    { ...document(), terminalPreviewTheme: '__proto__' },
  ]) {
    assert.throws(() => api.validate(value));
  }
  const incomplete = document();
  delete incomplete.colors.input;
  assert.throws(() => api.validate(incomplete));
});

test('adds new preview fields to older recipes without changing existing choices', () => {
  const source = document();
  const addedIds = [
    'toolSuccess',
    'toolFailure',
    'thinkingBorder',
    'compaction',
    ...Object.keys(source.colors).filter((id) => id.startsWith('markdown')),
  ];
  for (const id of addedIds) delete source.colors[id];
  channel(source.colors, 'tool').background = { base: 'ansi.8', lightness: -0.2 };
  const before = JSON.stringify(source);
  const normalized = api.validate(source);
  for (const [id, value] of Object.entries(source.colors)) {
    assert.equal(JSON.stringify(normalized[id]), JSON.stringify(value));
  }
  assert.equal(Object.keys(normalized).length, 34);
  assert.equal(JSON.stringify(source), before);
  for (const id of addedIds) {
    assert.deepEqual(normalized[id], api.defaults()[id]);
    assert.throws(() => api.validate({ ...source, colors: { ...source.colors, [id]: null } }));
  }
});

test('success and failure tool content have independent backgrounds and title inheritance', () => {
  const colors = api.defaults();
  const success = api.effectiveColor('toolSuccess', 'background', colors, api.terminalTheme);
  const failure = api.effectiveColor('toolFailure', 'background', colors, api.terminalTheme);
  assert.notEqual(success, failure);
  assert.equal(api.effectiveColor('toolName', 'background', colors, api.terminalTheme), success);
  assert.equal(api.effectiveColor('toolError', 'background', colors, api.terminalTheme), failure);
  channel(colors, 'toolSuccess').background = { base: 'ansi.2', lightness: -0.5 };
  assert.equal(api.effectiveColor('toolFailure', 'background', colors, api.terminalTheme), failure);
  channel(colors, 'thinking').foreground = { base: 'ansi.4', lightness: 0 };
  assert.equal(
    api.effectiveColor('thinkingBorder', 'foreground', colors, api.terminalTheme),
    '#1e78e4',
  );
});

test('formats thinking time at second, minute and hour boundaries', () => {
  for (const [elapsed, expected] of [
    [-1, '0.0s'],
    [0, '0.0s'],
    [1000, '1.0s'],
    [1250, '1.3s'],
    [59900, '59.9s'],
    [60000, '1m'],
    [119999, '1m'],
    [120000, '2m'],
    [3599999, '59m'],
    [3600000, '1h'],
    [7200000, '2h'],
  ] as const)
    assert.equal(api.formatThinkingDuration(elapsed), expected);
  assert.throws(() => api.formatThinkingDuration(Number.NaN));
  assert.throws(() => api.formatThinkingDuration(Number.POSITIVE_INFINITY));
  assert.equal(api.thoughtLabel(false, 1000), '+ Thought · 1.0s');
  assert.equal(api.thoughtLabel(true, 120000), '- Thought · 2m');
});

test('Markdown and compaction recipes inherit their own regions and remain independent', () => {
  const colors = api.defaults();
  channel(colors, 'assistant').background = { base: 'ansi.0', lightness: 0 };
  for (const id of Object.keys(colors).filter((id) => id.startsWith('markdown'))) {
    assert.equal(
      api.effectiveColor(id, 'background', colors, api.terminalTheme),
      api.baseColor('ansi.0', api.terminalTheme),
    );
  }
  for (const [id, base] of [
    ['markdownHeading', 'ansi.12'],
    ['markdownListMarker', 'ansi.5'],
    ['markdownInlineCode', 'ansi.2'],
    ['markdownLink', 'ansi.6'],
    ['markdownQuote', 'ansi.7'],
    ['markdownTableHeader', 'ansi.3'],
    ['markdownCodeFence', 'ansi.8'],
  ] as const) {
    assert.equal(
      api.effectiveColor(id, 'foreground', colors, api.terminalTheme),
      api.baseColor(base, api.terminalTheme),
    );
  }
  channel(colors, 'markdownHeading').foreground = { base: 'ansi.3', lightness: 0 };
  channel(colors, 'markdownHeading').background = { base: 'ansi.2', lightness: 0 };
  assert.notEqual(
    api.effectiveColor('markdownHeading', 'foreground', colors, api.terminalTheme),
    api.effectiveColor('markdownLink', 'foreground', colors, api.terminalTheme),
  );
  const notice = api.effectiveColor('notice', 'foreground', colors, api.terminalTheme);
  assert.equal(
    api.effectiveColor('compaction', 'foreground', colors, api.terminalTheme),
    api.effectiveColor('thinking', 'foreground', colors, api.terminalTheme),
  );
  channel(colors, 'compaction').foreground = { base: 'ansi.6', lightness: 0 };
  assert.equal(api.effectiveColor('notice', 'foreground', colors, api.terminalTheme), notice);
  assert.notEqual(
    api.effectiveColor('compaction', 'foreground', colors, api.terminalTheme),
    api.effectiveColor('thinking', 'foreground', colors, api.terminalTheme),
  );
  const approved = JSON.parse(
    readFileSync(new URL('./tui-colors.approved.json', import.meta.url), 'utf8'),
  ) as Document;
  const normalized = api.validate(approved);
  for (const [id, value] of Object.entries(approved.colors)) {
    assert.equal(JSON.stringify(normalized[id]), JSON.stringify(value));
  }
});

test('preview defaults match every channel of the approved recipe', () => {
  const approved = JSON.parse(
    readFileSync(new URL('./tui-colors.approved.json', import.meta.url), 'utf8'),
  ) as Document;
  assert.equal(JSON.stringify(api.defaults()), JSON.stringify(approved.colors));
});

test('compacted labels share thinking duration formatting without expand markers', () => {
  for (const elapsed of [0, 1000, 12500, 59900, 60000, 3600000]) {
    assert.equal(api.compactedLabel(elapsed), `Compacted · ${api.formatThinkingDuration(elapsed)}`);
  }
  assert.throws(() => api.compactedLabel(Number.NaN));
});

test('cycles through the exact requested thinking spinner frames', () => {
  const frames = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
  for (const [index, frame] of frames.entries()) assert.equal(api.spinnerFrame(index * 80), frame);
  assert.equal(api.spinnerFrame(800), '⠋');
});

test('rejects non-basic colors, ambiguous recipes and adjusted inheritance', () => {
  for (const item of [
    { base: 'ansi.16', lightness: 0 },
    { base: '#333338', lightness: 0 },
    { base: ['ansi.0'], lightness: 0 },
    { base: '__proto__', lightness: 0 },
    { base: 'terminal.background', lightness: '0.1' },
    { base: 'terminal.background', lightness: 1.01 },
    { base: 'terminal.background', lightness: Number.NaN },
    { base: 'terminal.background', lightness: 0.1, mix: 'ansi.4' },
    { base: 'inherit', lightness: 0.1 },
  ]) {
    const source = document();
    const colors = { ...source.colors, input: { foreground: item, background: item } };
    assert.throws(() => api.validate({ ...source, colors }));
  }
});
