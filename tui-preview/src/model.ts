import { colorModel } from './color-model.js';

export type Channel = 'foreground' | 'background';
export interface Recipe {
  base: string;
  lightness: number;
}
export type Colors = Record<string, Record<Channel, Recipe>>;
export interface RecipeData {
  version: 2;
  algorithm: string;
  terminalPreviewTheme: string;
  colors: Colors;
}
interface ColorModel {
  definitions: [string, string][];
  bases: [string, string][];
  baseNames: Record<string, string>;
  themes: Record<string, [string, string, string[]]>;
  terminalTheme: string;
  algorithm: string;
  recipe(base: string, lightness?: number): Recipe;
  defaults(): Colors;
  baseColor(base: string, theme: string): string;
  effectiveColor(id: string, channel: Channel, colors: Colors, theme: string): string;
  validate(data: unknown): Colors;
  spinnerFrame(elapsed: number): string;
  thoughtLabel(expanded: boolean, elapsed: number): string;
  formatThinkingDuration(elapsed: number): string;
  compactionLabel(finished: boolean, elapsed: number): string;
}
export const model = colorModel as unknown as ColorModel;
export const storageKey = 'sparrow-tui-color-recipes-v2';
export const legacyStorageKey = 'sparrow-tui-custom-colors-v1';
export const themeNames: Record<string, string> = {
  'ghostty-adwaita-dark': 'Ghostty · Adwaita Dark',
  night: '冷色深色',
  dark: '中性深色',
  warm: '暖色深色',
  day: '冷色浅色',
  light: '中性浅色',
  paper: '暖色浅色',
};

export function exportData(colors: Colors, theme: string): RecipeData {
  return { version: 2, algorithm: model.algorithm, terminalPreviewTheme: theme, colors };
}

export function parseRecipe(text: string): RecipeData {
  const data = JSON.parse(text) as RecipeData;
  return exportData(model.validate(data), data.terminalPreviewTheme);
}

export function updateRecipe(colors: Colors, id: string, channel: Channel, item: Recipe): Colors {
  return { ...colors, [id]: { ...colors[id], [channel]: item } };
}

export function brightnessRecipe(item: Recipe, percent: number): Recipe {
  if (!Number.isFinite(percent) || percent < -100 || percent > 100) {
    throw new Error('亮度范围为 −100% 到 +100%');
  }
  return item.base === 'inherit'
    ? item
    : model.recipe(item.base, Math.round(percent * 10000) / 1000000);
}

export function percentLabel(amount: number): string {
  return `${amount > 0 ? '+' : ''}${Number((amount * 100).toFixed(4))}%`;
}

export interface Draft {
  data: RecipeData;
  legacy: string | null;
  error: string | null;
}
export function loadDraft(storage: Pick<Storage, 'getItem'>): Draft {
  const draft: Draft = {
    data: exportData(model.defaults(), model.terminalTheme),
    legacy: null,
    error: null,
  };
  try {
    draft.legacy = storage.getItem(legacyStorageKey);
    const saved = storage.getItem(storageKey);
    if (saved !== null) draft.data = parseRecipe(saved);
  } catch {
    draft.error = '草稿不可用，已载入默认配方；可手动导入或导出。';
  }
  return draft;
}
