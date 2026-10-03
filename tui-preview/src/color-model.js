import colorRecipes from '../../tui/ui/theme/colors.json' with { type: 'json' };
import { themes } from './themes.js';

const terminalTheme = colorRecipes.terminalPreviewTheme;
const algorithm = 'weighted-rgb-lightness-v1';
const definitions = [
  ['surface', '全局默认'],
  ['user', '用户消息'],
  ['assistant', 'LLM 正文'],
  ['thinking', '思考'],
  ['thinkingBorder', '展开内容 · 左边框'],
  ['compaction', '上下文压缩 · 状态'],
  ['tool', '工具 · 结果'],
  ['toolCommand', '工具 · 命令'],
  ['toolName', '工具 · 名称 / 符号'],
  ['input', '输入面板'],
  ['context', '上下文状态'],
  ['model', '模型状态'],
  ['path', '目录'],
  ['notice', '错误提示'],
  ['markdownHeading', 'Markdown · 标题'],
  ['markdownStrong', 'Markdown · 粗体'],
  ['markdownEmphasis', 'Markdown · 斜体'],
  ['markdownListMarker', 'Markdown · 列表标记'],
  ['markdownInlineCode', 'Markdown · 行内代码'],
  ['markdownLink', 'Markdown · 链接'],
  ['markdownQuote', 'Markdown · 引用'],
  ['markdownTableHeader', 'Markdown · 表头'],
  ['markdownTableBorder', 'Markdown · 表格边线'],
  ['markdownRule', 'Markdown · 分隔线'],
  ['markdownCodeFence', 'Markdown · 代码围栏'],
  ['code', '代码默认'],
  ['keyword', '代码 · 关键字'],
  ['function', '代码 · 函数'],
  ['string', '代码 · 字符串'],
  ['number', '代码 · 数值 / 常量'],
  ['type', '代码 · 类型'],
  ['comment', '代码 · 注释'],
];
const parents = {
  thinkingBorder: 'thinking',
  compaction: 'thinking',
  markdownHeading: 'assistant',
  markdownStrong: 'assistant',
  markdownEmphasis: 'assistant',
  markdownListMarker: 'assistant',
  markdownInlineCode: 'assistant',
  markdownLink: 'assistant',
  markdownQuote: 'assistant',
  markdownTableHeader: 'assistant',
  markdownTableBorder: 'assistant',
  markdownRule: 'assistant',
  markdownCodeFence: 'assistant',
  toolName: 'tool',
  toolCommand: 'tool',
  context: 'input',
  model: 'input',
  code: 'assistant',
  keyword: 'code',
  function: 'code',
  string: 'code',
  number: 'code',
  type: 'code',
  comment: 'code',
};
const addedParts = new Set([
  'thinkingBorder',
  'compaction',
  'markdownHeading',
  'markdownStrong',
  'markdownEmphasis',
  'markdownListMarker',
  'markdownInlineCode',
  'markdownLink',
  'markdownQuote',
  'markdownTableHeader',
  'markdownTableBorder',
  'markdownRule',
  'markdownCodeFence',
  'toolCommand',
]);
const ansiNames = [
  '黑',
  '红',
  '绿',
  '黄',
  '蓝',
  '品红',
  '青',
  '白',
  '亮黑',
  '亮红',
  '亮绿',
  '亮黄',
  '亮蓝',
  '亮品红',
  '亮青',
  '亮白',
];
const bases = [
  ['terminal.foreground', '默认前景'],
  ['terminal.background', '默认背景'],
  ...ansiNames.map((name, index) => [`ansi.${index}`, `${index} · ${name}`]),
];
const baseNames = Object.fromEntries([...bases, ['inherit', '继承所在区域']]);

function recipe(base, lightness = 0) {
  return { base, lightness };
}

function defaults() {
  return structuredClone(colorRecipes.colors);
}

function baseColor(base, theme) {
  const palette = themes[theme];
  if (base === 'terminal.foreground') return palette[1];
  if (base === 'terminal.background') return palette[0];
  return palette[2][Number(base.slice(5))];
}

function adjustLightness(hex, amount) {
  if (!/^#[0-9a-f]{6}$/i.test(hex) || !Number.isFinite(amount) || amount < -1 || amount > 1) {
    throw new Error('无效颜色或亮度');
  }
  if (amount === 0) return hex.toLowerCase();

  const channels = [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
  const luminance = channels[0] * 0.299 + channels[1] * 0.587 + channels[2] * 0.114;
  const adjusted =
    amount < 0
      ? channels.map((value) => value * (1 + amount))
      : luminance < 10
        ? channels.map(() => 255 * amount)
        : channels.map((value) => (value * (luminance + (255 - luminance) * amount)) / luminance);
  const hexChannels = adjusted.map((value) =>
    Math.floor(Math.min(255, Math.max(0, value)))
      .toString(16)
      .padStart(2, '0'),
  );
  return `#${hexChannels.join('')}`;
}

function effectiveColor(id, channel, colors, theme) {
  const item = colors[id][channel];
  if (item.base !== 'inherit') return adjustLightness(baseColor(item.base, theme), item.lightness);
  if (id === 'surface') return baseColor(`terminal.${channel}`, theme);
  return effectiveColor(parents[id] ?? 'surface', channel, colors, theme);
}

function validateRecipe(item, id, channel) {
  if (
    !item ||
    typeof item.base !== 'string' ||
    Object.keys(item).length !== 2 ||
    !Object.hasOwn(baseNames, item.base) ||
    !Number.isFinite(item.lightness) ||
    item.lightness < -1 ||
    item.lightness > 1 ||
    (item.base === 'inherit' && item.lightness !== 0)
  ) {
    throw new Error(`无效配方：${id}.${channel}`);
  }
  return recipe(item.base, item.lightness);
}

function validate(data) {
  if (
    data?.version !== 2 ||
    data.algorithm !== algorithm ||
    typeof data.terminalPreviewTheme !== 'string' ||
    !Object.hasOwn(themes, data.terminalPreviewTheme)
  ) {
    throw new Error('需要版本 2 的基础色微调配方，且计算方式及预览主题必须有效');
  }
  const result = {};
  const fallback = defaults();
  for (const [id] of definitions) {
    const existing = data.colors?.[id];
    const entry = existing === undefined && addedParts.has(id) ? fallback[id] : existing;
    result[id] = {};
    for (const channel of ['foreground', 'background']) {
      result[id][channel] = validateRecipe(entry?.[channel], id, channel);
    }
  }
  return result;
}

const spinnerFrames = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

function spinnerFrame(elapsedMs) {
  return spinnerFrames[Math.floor(Math.max(0, elapsedMs) / 80) % spinnerFrames.length];
}

function formatThinkingDuration(elapsedMs) {
  if (!Number.isFinite(elapsedMs)) throw new Error('无效思考时长');
  const elapsed = Math.max(0, elapsedMs);
  if (elapsed >= 3600000) return `${Math.floor(elapsed / 3600000)}h`;
  if (elapsed >= 60000) return `${Math.floor(elapsed / 60000)}m`;
  return `${(elapsed / 1000).toFixed(1)}s`;
}

function thoughtLabel(expanded, elapsedMs) {
  return `${expanded ? '-' : '+'} Thought · ${formatThinkingDuration(elapsedMs)}`;
}

function compactionLabel(finished, elapsedMs) {
  return finished ? '⌘ Context compacted' : `${spinnerFrame(elapsedMs)} Compacting context`;
}

export const colorModel = {
  definitions,
  bases,
  baseNames,
  themes,
  terminalTheme,
  algorithm,
  recipe,
  defaults,
  baseColor,
  adjustLightness,
  effectiveColor,
  validate,
  spinnerFrame,
  formatThinkingDuration,
  thoughtLabel,
  compactionLabel,
};
