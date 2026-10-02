import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

const modelSource = ['tui-colors.themes.js', 'tui-colors.model.js']
  .map((file) => readFileSync(new URL(file, import.meta.url), 'utf8'))
  .join('\n');
const source = readFileSync(new URL('./tui-colors.compaction.js', import.meta.url), 'utf8');

class PreviewElement extends EventTarget {
  value = '';
  textContent = '';
  disabled = false;
  dataset: Record<string, string> = {};
}

function preview() {
  const elements = new Map<string, PreviewElement>();
  function get(id: string) {
    let element = elements.get(id);
    if (!element) {
      element = new PreviewElement();
      elements.set(id, element);
    }
    return element;
  }
  let now = 0;
  let timerId = 0;
  const timers = new Map<number, () => void>();
  const document = Object.assign(new EventTarget(), { hidden: false, getElementById: get });
  const window = new EventTarget();
  get('terminal').dataset.scene = 'overview';
  get('compacted-duration').value = '12500';
  function show(id: string) {
    get('terminal').dataset.scene = id;
    document.dispatchEvent(new Event('sparrow:scenechange'));
  }
  get('scene').addEventListener('change', () => show(get('scene').value));
  runInNewContext(`${modelSource}\n${source}`, {
    document,
    window,
    Event,
    performance: { now: () => now },
    setInterval: (callback: () => void, delay: number) => {
      assert.equal(delay, 80);
      timers.set(++timerId, callback);
      return timerId;
    },
    clearInterval: (id: number) => timers.delete(id),
  });
  function tick(milliseconds: number) {
    now += milliseconds;
    for (const callback of timers.values()) callback();
  }
  function click(id: string) {
    get(id).dispatchEvent(new Event('click'));
  }
  return { get, document, window, timers, show, tick, click };
}

test('compaction uses Thinking spinner frames and measures time from first activation', () => {
  const { get, show, tick, timers, click } = preview();
  assert.equal(timers.size, 0);
  tick(10000);
  show('compact');
  assert.equal(timers.size, 1);
  assert.equal(get('compaction-live-label').textContent, '⠋ Compacting');
  assert.equal(get('preview-context').textContent, '94.2%/272K');
  tick(80);
  assert.equal(get('compaction-live-label').textContent, '⠙ Compacting');
  tick(720);
  assert.equal(get('compaction-live-label').textContent, '⠋ Compacting');
  tick(200);
  click('finish-compaction');
  assert.equal(get('compaction-live-label').textContent, 'Compacted · 1.0s');
  assert.equal(get('preview-context').textContent, '21.3%/272K');
  assert.equal(get('finish-compaction').disabled, true);
  assert.equal(timers.size, 0);
  tick(9000);
  show('markdown');
  show('compact');
  assert.equal(get('compaction-live-label').textContent, 'Compacted · 1.0s');
  assert.equal(timers.size, 0);
  click('restart-compaction');
  assert.equal(get('compaction-live-label').textContent, '⠋ Compacting');
  assert.equal(get('finish-compaction').disabled, false);
  assert.equal(timers.size, 1);
});

test('compaction timers stop off-scene, on hidden pages and at pagehide without duplicates', () => {
  const { document, window, show, timers } = preview();
  show('compact');
  show('compact');
  assert.equal(timers.size, 1);
  show('help');
  assert.equal(timers.size, 0);
  show('compact');
  document.hidden = true;
  document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(timers.size, 0);
  show('compact');
  assert.equal(timers.size, 0);
  document.hidden = false;
  document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(timers.size, 1);
  window.dispatchEvent(new Event('pagehide'));
  assert.equal(timers.size, 0);
  window.dispatchEvent(new Event('pageshow'));
  assert.equal(timers.size, 1);
  show('compact-done');
  assert.equal(timers.size, 0);
});

test('completed duration controls and restart from completed scene do not alter each other', () => {
  const { get, show, click, tick } = preview();
  show('compact-done');
  assert.equal(get('compaction-completed-label').textContent, 'Compacted · 12.5s');
  get('compacted-duration').value = '60000';
  get('compacted-duration').dispatchEvent(new Event('change'));
  assert.equal(get('compaction-completed-label').textContent, 'Compacted · 1m');
  assert.equal(get('finish-compaction').disabled, true);
  click('restart-compaction');
  assert.equal(get('terminal').dataset.scene, 'compact');
  tick(2500);
  click('finish-compaction');
  assert.equal(get('compaction-live-label').textContent, 'Compacted · 2.5s');
  assert.equal(get('compaction-completed-label').textContent, 'Compacted · 1m');
});
