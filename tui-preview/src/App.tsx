import { useEffect, useRef, useState } from 'react';
import { Icon } from './Icons';
import type { Channel, Draft, Recipe, RecipeData } from './model';
import {
  brightnessRecipe,
  exportData,
  loadDraft,
  model,
  percentLabel,
  storageKey,
  themeNames,
  updateRecipe,
} from './model';
import { RecipeDialog } from './RecipeDialog';
import { sceneGroups, scenes } from './scenes';
import { Terminal } from './Terminal';
import { useDemo } from './useDemo';

const groups = [
  {
    name: '消息',
    ids: [
      'surface',
      'user',
      'assistant',
      'thinking',
      'thinkingBorder',
      'compaction',
      'tool',
      'toolCommand',
      'toolName',
      'notice',
    ],
  },
  { name: '面板', ids: ['input', 'context', 'model', 'path'] },
  {
    name: 'Markdown',
    ids: model.definitions.filter(([id]) => id.startsWith('markdown')).map(([id]) => id),
  },
  { name: '代码', ids: ['code', 'keyword', 'function', 'string', 'number', 'type', 'comment'] },
];
const partNames = Object.fromEntries(
  model.definitions.map(([id, name]) => [
    id,
    name
      .replace(/^Markdown · |^代码 · /, '')
      .replace('上下文压缩 · 状态', '压缩状态')
      .replace('展开内容 · 左边框', '展开内容边框')
      .replace('输入面板', '输入 / 权限面板'),
  ]),
);
const durations = [1000, 12500, 59900, 60000, 120000, 3600000, 7200000];

function initialDraft(): Draft {
  try {
    return loadDraft(window.localStorage);
  } catch {
    return {
      data: exportData(model.defaults(), model.terminalTheme),
      legacy: null,
      error: '浏览器存储不可用，请导出配方备份。',
    };
  }
}

export function App() {
  const [draft] = useState(initialDraft);
  const [data, setData] = useState(draft.data);
  const [active, setActive] = useState<{ id: string; channel: Channel }>({
    id: 'input',
    channel: 'background',
  });
  const [group, setGroup] = useState(1);
  const [sceneId, setSceneId] = useState('overview');
  const conversation = useRef('overview');
  const [width, setWidth] = useState('full');
  const [rows, setRows] = useState(24);
  const [settings, setSettings] = useState(false);
  const [showRecipe, setShowRecipe] = useState(false);
  const [message, setMessage] = useState<string | null>(draft.error);
  const [thoughtDuration, setThoughtDuration] = useState(1000);
  const [compactDuration, setCompactDuration] = useState(12500);
  const thinking = useDemo(sceneId === 'overview');
  const compaction = useDemo(sceneId === 'compact');
  const scene = scenes.find((item) => item.id === sceneId) ?? scenes[0];
  const item = data.colors[active.id][active.channel];
  const hex = model.effectiveColor(
    active.id,
    active.channel,
    data.colors,
    data.terminalPreviewTheme,
  );
  const inherited = item.base === 'inherit';
  const percent = Number((item.lightness * 100).toFixed(4));

  useEffect(() => {
    try {
      localStorage.setItem(storageKey, JSON.stringify(data));
    } catch {
      setMessage('无法保存草稿，请导出配方备份。');
    }
  }, [data]);

  function selectScene(id: string) {
    setSceneId(id);
    const next = scenes.find((entry) => entry.id === id);
    if (next && !next.screen && !next.permission) conversation.current = id;
  }
  function update(next: Recipe) {
    setData((current) => ({
      ...current,
      colors: updateRecipe(current.colors, active.id, active.channel, next),
    }));
    setMessage(null);
  }
  function changeBrightness(value: number) {
    try {
      update(brightnessRecipe(item, value));
    } catch (reason) {
      setMessage(reason instanceof Error ? reason.message : String(reason));
    }
  }
  function shiftScene(offset: number) {
    const index = scenes.findIndex((entry) => entry.id === sceneId);
    selectScene(scenes[(index + offset + scenes.length) % scenes.length].id);
  }
  async function copy() {
    try {
      await navigator.clipboard.writeText(JSON.stringify(data, null, 2));
      setMessage('配方已复制');
    } catch {
      setShowRecipe(true);
      setMessage('剪贴板不可用，可手动复制配方。');
    }
  }

  return (
    <div className="mx-auto max-w-400 px-4 pb-6 sm:px-7">
      <header className="flex min-h-20 flex-wrap items-center justify-between gap-3 border-b border-white/8 py-4">
        <div className="flex items-center gap-3">
          <div className="flex size-9 items-center justify-center rounded-xl border border-emerald-300/15 bg-emerald-300/5 text-emerald-300">
            <Icon name="bird" className="size-6" />
          </div>
          <h1 className="flex items-baseline gap-3">
            <span className="text-base font-semibold tracking-tight">Sparrow</span>
            <span className="text-xs text-zinc-500">TUI 配色</span>
          </h1>
        </div>
        <div className="flex items-center gap-2">
          <button type="button" className="button" onClick={() => setShowRecipe(true)}>
            配方 JSON
          </button>
          <button type="button" className="button button-primary" onClick={copy}>
            <Icon name="copy" />
            复制配方
          </button>
        </div>
      </header>

      <main className="grid items-start gap-5 pt-6 lg:grid-cols-[220px_minmax(0,1fr)] xl:grid-cols-[220px_minmax(0,1fr)_260px]">
        <aside className="panel order-2 min-w-0 lg:order-1" aria-label="界面部分">
          <div className="flex items-center justify-between px-4 pb-3 pt-4">
            <h2 className="text-xs font-medium text-zinc-300">界面部分</h2>
            <span className="text-[10px] text-zinc-500">{model.definitions.length}</span>
          </div>
          <div className="mx-3 mb-4 grid grid-cols-[1fr_1fr_1.8fr_1fr] gap-0.5 rounded-lg bg-black/20 p-1">
            {groups.map((entry, index) => (
              <button
                type="button"
                key={entry.name}
                className={`rounded-md px-1 py-1.5 text-[10px] transition-colors ${group === index ? 'bg-zinc-700/60 text-zinc-100' : 'text-zinc-500 hover:text-zinc-300'}`}
                aria-pressed={group === index}
                onClick={() => setGroup(index)}
              >
                {entry.name}
              </button>
            ))}
          </div>
          <div className="mb-2 grid grid-cols-[1fr_28px_28px] gap-2 px-4 text-center text-[10px] text-zinc-500">
            <span />
            <span>前景</span>
            <span>背景</span>
          </div>
          <div className="max-h-135 overflow-auto px-2 pb-3">
            {groups[group].ids.map((id) => (
              <div
                key={id}
                className={`grid grid-cols-[1fr_28px_28px] items-center gap-2 rounded-lg px-2 py-2.5 ${active.id === id ? 'bg-white/5' : ''}`}
              >
                <span
                  className={`truncate text-xs ${active.id === id ? 'text-zinc-100' : 'text-zinc-400'}`}
                >
                  {partNames[id]}
                </span>
                {(['foreground', 'background'] as const).map((channel) => {
                  const color = model.effectiveColor(
                    id,
                    channel,
                    data.colors,
                    data.terminalPreviewTheme,
                  );
                  const selected = active.id === id && active.channel === channel;
                  return (
                    <button
                      key={channel}
                      type="button"
                      className={`swatch size-6 rounded-md border ${selected ? 'ring-2 ring-emerald-300 ring-offset-2 ring-offset-[#1a1b1e]' : 'hover:ring-1 hover:ring-zinc-400'}`}
                      style={{ backgroundColor: color }}
                      aria-pressed={selected}
                      aria-label={`${partNames[id]} · ${channel === 'foreground' ? '前景' : '背景'}`}
                      title={`${model.baseNames[data.colors[id][channel].base]} ${percentLabel(data.colors[id][channel].lightness)} → ${color}`}
                      onClick={() => setActive({ id, channel })}
                    />
                  );
                })}
              </div>
            ))}
          </div>
        </aside>

        <section className="order-1 min-w-0 lg:order-2" aria-label="预览">
          <div className="mb-4 flex flex-wrap items-center gap-2">
            <div className="flex min-w-0 items-center gap-1">
              <button
                type="button"
                className="icon-button"
                aria-label="上一个场景"
                onClick={() => shiftScene(-1)}
              >
                <Icon name="chevronLeft" />
              </button>
              <select
                className="select max-w-38"
                aria-label="预览场景"
                value={sceneId}
                onChange={(event) => selectScene(event.target.value)}
              >
                {sceneGroups.map((group) => (
                  <optgroup key={group.name} label={group.name}>
                    {group.scenes.map((entry) => (
                      <option key={entry.id} value={entry.id}>
                        {entry.name}
                      </option>
                    ))}
                  </optgroup>
                ))}
              </select>
              <button
                type="button"
                className="icon-button"
                aria-label="下一个场景"
                onClick={() => shiftScene(1)}
              >
                <Icon name="chevronRight" />
              </button>
            </div>
            <div className="ml-auto flex min-w-0 items-center gap-2">
              <select
                className="select max-w-44"
                aria-label="终端主题"
                value={data.terminalPreviewTheme}
                onChange={(event) =>
                  setData((current) => ({ ...current, terminalPreviewTheme: event.target.value }))
                }
              >
                {Object.entries(themeNames).map(([id, name]) => (
                  <option key={id} value={id}>
                    {name}
                  </option>
                ))}
              </select>
              <button
                type="button"
                className={`icon-button ${settings ? 'text-emerald-300' : ''}`}
                aria-label="预览设置"
                aria-expanded={settings}
                onClick={() => setSettings(!settings)}
              >
                <Icon name="settings" />
              </button>
            </div>
          </div>
          {settings && (
            <div className="panel mb-3 flex flex-wrap items-center gap-4 px-4 py-3 text-xs text-zinc-400">
              <label className="flex items-center gap-2">
                宽度
                <select
                  className="select"
                  aria-label="预览宽度"
                  value={width}
                  onChange={(event) => setWidth(event.target.value)}
                >
                  <option value="full">自适应</option>
                  <option value="80">80 列</option>
                  <option value="48">48 列</option>
                </select>
              </label>
              <label className="flex items-center gap-2">
                高度
                <select
                  className="select"
                  aria-label="预览高度"
                  value={rows}
                  onChange={(event) => setRows(Number(event.target.value))}
                >
                  {[24, 36, 48].map((value) => (
                    <option key={value} value={value}>
                      {value} 行
                    </option>
                  ))}
                </select>
              </label>
              <button
                type="button"
                className="ml-auto text-zinc-400 hover:text-zinc-200"
                onClick={() =>
                  setData((current) => ({ ...current, terminalPreviewTheme: model.terminalTheme }))
                }
              >
                使用终端快照
              </button>
            </div>
          )}
          <div className="overflow-hidden rounded-xl border border-white/10 bg-[#0c0d0e] p-1 shadow-2xl shadow-black/20 sm:p-2">
            <div className="flex h-8 items-center gap-1.5 px-2" aria-hidden="true">
              <span className="size-1.5 rounded-full bg-zinc-700" />
              <span className="size-1.5 rounded-full bg-zinc-700" />
              <span className="size-1.5 rounded-full bg-zinc-700" />
              <span className="ml-auto font-mono text-[10px] text-zinc-600">sparrow</span>
            </div>
            <Terminal
              key={scene.id}
              colors={data.colors}
              theme={data.terminalPreviewTheme}
              scene={scene}
              width={width}
              rows={rows}
              onReturn={() => selectScene(conversation.current)}
              thinking={thinking}
              compaction={compaction}
              thoughtDuration={thoughtDuration}
              compactDuration={compactDuration}
            />
          </div>
          {(sceneId === 'overview' || sceneId === 'compact' || sceneId === 'compact-done') && (
            <div className="mt-3 flex flex-wrap items-center gap-2 text-xs">
              <span className="mr-1 text-zinc-500">
                {sceneId === 'overview' ? '思考' : '压缩'}演示
              </span>
              <button
                type="button"
                className="icon-button"
                aria-label={sceneId === 'overview' ? '重新演示思考' : '重新演示压缩'}
                onClick={() => {
                  if (sceneId === 'overview') thinking.restart();
                  else {
                    compaction.restart();
                    selectScene('compact');
                  }
                }}
              >
                <Icon name="reset" />
              </button>
              <button
                type="button"
                className="button py-1"
                disabled={
                  sceneId === 'overview'
                    ? thinking.finished !== null
                    : sceneId !== 'compact' || compaction.finished !== null
                }
                onClick={sceneId === 'overview' ? thinking.finish : compaction.finish}
              >
                结束
              </button>
              <label className="ml-auto flex items-center gap-2 text-zinc-500">
                完成时长
                <select
                  className="select py-1"
                  aria-label="已完成示例时长"
                  value={sceneId === 'overview' ? thoughtDuration : compactDuration}
                  onChange={(event) =>
                    (sceneId === 'overview' ? setThoughtDuration : setCompactDuration)(
                      Number(event.target.value),
                    )
                  }
                >
                  {durations.map((value) => (
                    <option key={value} value={value}>
                      {model.compactedLabel(value).replace('Compacted · ', '')}
                    </option>
                  ))}
                </select>
              </label>
            </div>
          )}
        </section>

        <aside
          className="panel order-3 min-w-0 lg:col-start-1 xl:col-start-auto"
          aria-label="颜色编辑"
        >
          <div className="border-b border-white/8 px-4 py-4">
            <h2 className="text-sm font-medium">{partNames[active.id]}</h2>
            <div className="mt-3 grid grid-cols-2 gap-1 rounded-lg bg-black/20 p-1">
              {(['foreground', 'background'] as const).map((channel) => (
                <button
                  type="button"
                  key={channel}
                  className={`rounded-md py-1.5 text-xs ${active.channel === channel ? 'bg-zinc-700/60 text-zinc-100' : 'text-zinc-500'}`}
                  aria-pressed={active.channel === channel}
                  onClick={() => setActive({ ...active, channel })}
                >
                  {channel === 'foreground' ? '前景' : '背景'}
                </button>
              ))}
            </div>
          </div>
          <div className="space-y-5 p-4">
            <div>
              <div className="mb-3 flex items-center justify-between">
                <h3 className="text-xs text-zinc-400">基础色</h3>
                <span className="text-[10px] text-zinc-500">{model.baseNames[item.base]}</span>
              </div>
              <div className="mb-3 grid grid-cols-2 gap-2">
                {model.bases.slice(0, 2).map(([base, name]) => (
                  <button
                    type="button"
                    key={base}
                    className={`flex items-center gap-2 rounded-lg border px-2 py-2 text-[11px] ${item.base === base ? 'border-emerald-300/50 bg-emerald-300/5 text-emerald-200' : 'border-white/10 text-zinc-400'}`}
                    aria-pressed={item.base === base}
                    onClick={() => update(model.recipe(base, item.lightness))}
                  >
                    <span
                      className="swatch size-4 rounded"
                      style={{ backgroundColor: model.baseColor(base, data.terminalPreviewTheme) }}
                    />
                    {name}
                  </button>
                ))}
              </div>
              <div className="grid grid-cols-8 gap-2">
                {model.bases.slice(2).map(([base, name]) => (
                  <button
                    type="button"
                    key={base}
                    className={`swatch aspect-square w-full rounded-md ${item.base === base ? 'ring-2 ring-emerald-300 ring-offset-2 ring-offset-[#1a1b1e]' : 'hover:ring-1 hover:ring-zinc-300'}`}
                    style={{ backgroundColor: model.baseColor(base, data.terminalPreviewTheme) }}
                    aria-label={name}
                    title={`${name} · ${model.baseColor(base, data.terminalPreviewTheme)}`}
                    aria-pressed={item.base === base}
                    onClick={() => update(model.recipe(base, item.lightness))}
                  />
                ))}
              </div>
              <button
                type="button"
                className={`mt-3 w-full rounded-lg border py-2 text-xs ${inherited ? 'border-emerald-300/40 bg-emerald-300/5 text-emerald-200' : 'border-white/10 text-zinc-400 hover:text-zinc-200'}`}
                aria-pressed={inherited}
                onClick={() => update(model.recipe('inherit'))}
              >
                继承所在区域
              </button>
            </div>
            <div>
              <div className="mb-3 flex items-center justify-between">
                <h3 className="text-xs text-zinc-400">亮度</h3>
                <button
                  type="button"
                  className="text-[10px] text-zinc-500 hover:text-zinc-200 disabled:opacity-40"
                  disabled={inherited}
                  onClick={() => changeBrightness(0)}
                >
                  重置
                </button>
              </div>
              <div className="flex items-center gap-3">
                <input
                  className="min-w-0 flex-1 accent-emerald-300 disabled:opacity-30"
                  type="range"
                  min="-100"
                  max="100"
                  step="0.1"
                  aria-label="亮度滑块"
                  value={percent}
                  disabled={inherited}
                  onChange={(event) => changeBrightness(Number(event.target.value))}
                />
                <div className="flex items-center rounded-md border border-white/10 bg-black/20 pr-2 text-xs text-zinc-400">
                  <input
                    className="w-15 bg-transparent px-2 py-1.5 text-right font-mono text-zinc-200 disabled:opacity-40"
                    type="number"
                    min="-100"
                    max="100"
                    step="any"
                    aria-label="亮度百分比"
                    value={percent}
                    disabled={inherited}
                    onChange={(event) =>
                      changeBrightness(
                        event.target.value.trim() === '' ? Number.NaN : Number(event.target.value),
                      )
                    }
                  />
                  <span>%</span>
                </div>
              </div>
              <div className="mt-3 grid grid-cols-5 gap-1">
                {[-20, -10, 0, 10, 20].map((value) => (
                  <button
                    type="button"
                    key={value}
                    className={`rounded-md border py-1.5 font-mono text-[10px] disabled:opacity-30 ${percent === value && !inherited ? 'border-emerald-300/30 text-emerald-200' : 'border-white/8 text-zinc-500 hover:text-zinc-300'}`}
                    disabled={inherited}
                    aria-pressed={percent === value && !inherited}
                    onClick={() => changeBrightness(value)}
                  >
                    {value > 0 ? '+' : ''}
                    {value}
                  </button>
                ))}
              </div>
            </div>
            <div
              className="rounded-lg border border-white/10 p-3"
              style={{
                backgroundColor: model.effectiveColor(
                  active.id,
                  'background',
                  data.colors,
                  data.terminalPreviewTheme,
                ),
                color: model.effectiveColor(
                  active.id,
                  'foreground',
                  data.colors,
                  data.terminalPreviewTheme,
                ),
              }}
            >
              <div className="font-mono text-lg">Aa 中文 123</div>
              <div className="mt-2 flex items-center justify-between text-[11px]">
                <span className="opacity-60">生成色</span>
                <span className="font-mono">{hex}</span>
              </div>
            </div>
          </div>
          <div className="border-t border-white/8 px-4 py-3">
            <button
              type="button"
              className="flex items-center gap-2 text-xs text-zinc-500 hover:text-zinc-200"
              onClick={() => {
                if (window.confirm('恢复已确认配方？当前草稿将被替换。')) {
                  setData((current) => ({ ...current, colors: model.defaults() }));
                  setMessage('已恢复已确认配方');
                }
              }}
            >
              <Icon name="reset" />
              恢复已确认配方
            </button>
          </div>
        </aside>
      </main>

      <footer className="mt-6 flex flex-wrap items-center justify-between gap-3 border-t border-white/8 pt-4 text-[11px] text-zinc-500">
        <div
          role="status"
          aria-live="polite"
          className={message !== null ? 'text-emerald-200' : ''}
        >
          {message ?? '配方自动保存在此浏览器'}
        </div>
        <details className="relative">
          <summary className="flex cursor-pointer list-none items-center gap-1.5 hover:text-zinc-300">
            <Icon name="info" className="size-3.5" />
            关于预览
          </summary>
          <div className="absolute right-0 bottom-7 z-10 w-70 rounded-xl border border-white/10 bg-[#202125] p-4 leading-relaxed shadow-xl">
            终端颜色使用快照，并非实时查询。场景不发送请求，也不修改
            TUI。亮度正数调亮、负数调暗；浅色主题不会自动翻转。行列尺寸为网页近似值。
          </div>
        </details>
      </footer>
      {showRecipe && (
        <RecipeDialog
          data={data}
          legacy={draft.legacy}
          onClose={() => setShowRecipe(false)}
          notify={setMessage}
          onImport={(next: RecipeData) => {
            setData(next);
            setMessage('配方已导入');
          }}
        />
      )}
    </div>
  );
}
