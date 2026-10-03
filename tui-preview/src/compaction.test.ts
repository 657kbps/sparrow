import assert from 'node:assert/strict';
import { it } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { Compaction } from './Messages';
import { model } from './model';

it('cycles the same ten spinner frames as the TUI every 80ms', () => {
  const frames = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
  for (let tick = 0; tick < 20; tick++) {
    for (const offset of [0, 79]) {
      assert.equal(
        model.compactionLabel(false, tick * 80 + offset),
        `${frames[tick % frames.length]} Compacting context`,
      );
    }
  }
});

it('keeps the completed label unchanged without duration or spinner', () => {
  for (const elapsed of [0, 1000, 12500, 60000, 3600000]) {
    assert.equal(model.compactionLabel(true, elapsed), '⌘ Context compacted');
  }
});

it('uses the ordinary message wrapper and a single-line divider in both states', () => {
  for (const finished of [false, true]) {
    const markup = renderToStaticMarkup(createElement(Compaction, { finished, elapsed: 160 }));
    assert.equal(
      markup,
      `<div class="message compaction"><div class="compaction-divider"><span class="compaction-label">${model.compactionLabel(finished, 160)}</span></div></div>`,
    );
  }
});

it('uses an independent compaction recipe with the same default ANSI 7 foreground', () => {
  const colors = model.defaults();
  assert.deepEqual(colors.compaction.foreground, { base: 'ansi.7', lightness: 0 });
  assert.deepEqual(colors.compaction.foreground, colors.toolName.foreground);
  colors.compaction.foreground = model.recipe('ansi.2');
  const compaction = model.effectiveColor('compaction', 'foreground', colors, model.terminalTheme);
  const tool = model.effectiveColor('toolName', 'foreground', colors, model.terminalTheme);
  assert.notEqual(compaction, tool);
  assert.equal(compaction, model.baseColor('ansi.2', model.terminalTheme));
});
