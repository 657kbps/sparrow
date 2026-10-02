import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { runInNewContext } from 'node:vm';

type Scene = {
  id: string;
  name: string;
  note: string;
  screen?: 'help' | 'sessions';
  draft?: string;
  context?: string;
};
const source = readFileSync(new URL('./tui-colors.scenes.js', import.meta.url), 'utf8');
const html = readFileSync(new URL('./tui-colors.preview.html', import.meta.url), 'utf8');
const scenes = runInNewContext(`${source}\nglobalThis.SparrowPreviewScenes;`) as Scene[];

test('every scene has exactly one static section and valid conversation or overlay state', () => {
  const sectionIds = [...html.matchAll(/<section[^>]*data-scene="([^"]+)"/g)].map(
    (match) => match[1],
  );
  assert.equal(new Set(scenes.map((scene) => scene.id)).size, scenes.length);
  assert.deepEqual(sectionIds.sort(), Array.from(scenes, (scene) => scene.id).sort());
  for (const scene of scenes) {
    assert.ok(scene.name);
    assert.ok(scene.note);
    if (scene.screen) {
      assert.ok(['help', 'sessions'].includes(scene.screen));
      assert.equal(scene.draft, undefined);
    } else {
      assert.equal(typeof scene.draft, 'string');
      assert.match(scene.context ?? '', /^\d+\.\d%\/272K$/);
    }
  }
  assert.equal(scenes.find((scene) => scene.id === 'empty')?.context, '0.0%/272K');
  assert.match(html, /id="compaction-live-label">⠋ Compacting</);
  assert.match(html, /id="compaction-completed-label">Compacted · 12\.5s</);
  assert.doesNotMatch(html, /Compacting context\.\.\./);
  assert.doesNotMatch(source, /localStorage|fetch\(/);
});

// Minimal DOM stand-in exercises browser state without installing a DOM dependency.
type InputEvent = { target: Element; key: string | undefined; preventDefault(): void };
class Element {
  hidden = false;
  open = false;
  value = '';
  textContent = '';
  scrollTop = 0;
  focused = false;
  scrolled = false;
  dataset: Record<string, string> = {};
  attributes: Record<string, string> = {};
  children: Element[] = [];
  listeners = new Map<string, (event: InputEvent) => void>();
  properties: Record<string, string> = {};
  style = {
    width: '',
    setProperty: (name: string, value: string) => {
      this.properties[name] = value;
    },
  };
  append(element: Element) {
    this.children.push(element);
  }
  addEventListener(name: string, callback: (event: InputEvent) => void) {
    this.listeners.set(name, callback);
  }
  setAttribute(name: string, value: string) {
    this.attributes[name] = value;
  }
  scrollIntoView() {
    this.scrolled = true;
  }
  focus() {
    this.focused = true;
  }
  closest() {
    return this;
  }
  querySelectorAll(_selector: string): Element[] {
    return this.children;
  }
  querySelector(_selector: string): Element | null {
    return null;
  }
  fire(name: string, key?: string) {
    let prevented = false;
    this.listeners.get(name)?.({
      target: this,
      key,
      preventDefault() {
        prevented = true;
      },
    });
    return prevented;
  }
}

function browser() {
  const elements = new Map<string, Element>();
  function get(id: string) {
    let element = elements.get(id);
    if (!element) {
      element = new Element();
      elements.set(id, element);
    }
    return element;
  }
  get('terminal').children = scenes.map((scene) => {
    const element = new Element();
    element.dataset.scene = scene.id;
    return element;
  });
  get('terminal').querySelector = () => get('overlay-content');
  get('session-list').children = Array.from({ length: 5 }, () => new Element());
  const events: string[] = [];
  runInNewContext(source, {
    document: {
      getElementById: get,
      createElement: () => new Element(),
      dispatchEvent: (event: Event) => events.push(event.type),
    },
    Event,
    SparrowColorRecipes: {
      thoughtLabel: (open: boolean) => `${open ? '-' : '+'} Thought · 2m`,
    },
  });
  function show(id: string) {
    get('scene').value = id;
    get('scene').fire('change');
  }
  return { get, show, events };
}

test('scene switching replaces the full screen, restores conversation and never saves recipes', () => {
  const { get, show, events } = browser();
  assert.equal(get('scene').children.length, scenes.length);
  assert.equal(get('terminal').dataset.scene, 'overview');
  assert.equal(get('thinking-controls').hidden, false);
  show('compact');
  assert.equal(get('preview-context').textContent, '94.2%/272K');
  assert.equal(get('thinking-controls').hidden, true);
  assert.equal(get('compaction-controls').hidden, false);
  show('help');
  assert.equal(get('compaction-controls').hidden, true);
  for (const id of ['conversation', 'input-panel', 'input-edge', 'preview-path']) {
    assert.equal(get(id).hidden, true);
  }
  assert.equal(get('overlay').hidden, false);
  assert.equal(get('overlay-footer').textContent, 'Esc / Ctrl+H: return');
  assert.equal(get('terminal').children.filter((element) => !element.hidden).length, 1);
  assert.equal(get('terminal').fire('keydown', 'Escape'), true);
  assert.equal(get('terminal').dataset.scene, 'compact');
  assert.equal(get('overlay').hidden, true);
  assert.equal(get('preview-context').textContent, '94.2%/272K');
  show('not-a-scene');
  assert.equal(get('terminal').dataset.scene, 'compact');
  assert.equal(events.length, 4);
});

test('navigation wraps, session selection is bounded and Enter returns to conversation', () => {
  const { get, show } = browser();
  get('previous-scene').fire('click');
  assert.equal(get('terminal').dataset.scene, 'help');
  get('next-scene').fire('click');
  assert.equal(get('terminal').dataset.scene, 'overview');
  show('sessions');
  const rows = get('session-list').children;
  assert.equal(get('terminal').fire('keydown', 'ArrowUp'), true);
  assert.equal(rows[0]?.attributes['aria-selected'], 'true');
  get('terminal').fire('keydown', 'End');
  get('terminal').fire('keydown', 'ArrowDown');
  assert.equal(rows[4]?.attributes['aria-selected'], 'true');
  rows[2]?.fire('click');
  assert.equal(rows[2]?.attributes['aria-selected'], 'true');
  assert.equal(rows.filter((row) => row.attributes['aria-selected'] === 'true').length, 1);
  assert.equal(get('terminal').fire('keydown', 'Enter'), true);
  assert.equal(get('terminal').dataset.scene, 'overview');
  assert.equal(get('terminal').focused, true);
  show('sessions-empty');
  assert.equal(get('terminal').fire('keydown', 'Enter'), false);
});

test('viewport controls only adjust dimensions and completed thought labels follow expansion', () => {
  const { get } = browser();
  get('preview-width').value = '48';
  get('preview-width').fire('change');
  assert.equal(get('terminal').style.width, '48ch');
  get('preview-width').value = 'full';
  get('preview-width').fire('change');
  assert.equal(get('terminal').style.width, '100%');
  get('preview-rows').value = '24';
  get('preview-rows').fire('change');
  assert.equal(get('terminal').properties['--preview-rows'], '24');
  get('cancelled-thought-label').open = true;
  get('cancelled-thought-label').fire('toggle');
  assert.equal(get('cancelled-thought-label').textContent, '- Thought · 2m');
});
