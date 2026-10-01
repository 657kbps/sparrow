import type { Config } from '../config/schema';
import { resolveThinkingLevel } from './resolver';
import type { ModelsConfig } from './schema';
import { thinkingLevelSchema } from './schema';

/** Selection policy belongs to core; clients only request the next option. */
export function thinkingNames(config: Config, models: ModelsConfig): string[] {
  const entry = models.providers[config.defaultProvider]?.models.find(
    (model) => model.id === config.defaultModel,
  );
  if (!entry) throw new Error('Configured model was not found');
  const names =
    entry.thinkingLevelMap === undefined
      ? [...thinkingLevelSchema.options]
      : Object.keys(entry.thinkingLevelMap);
  return entry.reasoning
    ? names
    : names.filter((name) => resolveThinkingLevel(name, entry.thinkingLevelMap) === 'off');
}
export function nextThinking(config: Config, models: ModelsConfig): Config {
  const names = thinkingNames(config, models);
  if (names.length === 0) throw new Error('Model has no selectable thinking level');
  return {
    ...config,
    thinkingLevel:
      names[(names.indexOf(config.thinkingLevel) + 1) % names.length] ?? config.thinkingLevel,
  };
}
export function nextModel(config: Config, models: ModelsConfig): Config {
  const entries = Object.entries(models.providers).flatMap(([provider, value]) =>
    value.models.map((model) => ({ provider, model: model.id })),
  );
  const index = entries.findIndex(
    (entry) => entry.provider === config.defaultProvider && entry.model === config.defaultModel,
  );
  for (let offset = 1; offset <= entries.length; offset++) {
    const entry = entries[(index + offset) % entries.length];
    if (!entry) continue;
    const candidate = { ...config, defaultProvider: entry.provider, defaultModel: entry.model };
    const names = thinkingNames(candidate, models);
    if (names.length === 0) continue;
    const thinkingLevel = names.includes(config.thinkingLevel)
      ? config.thinkingLevel
      : (names.find((name) => name === 'off') ?? names[0]);
    if (thinkingLevel === undefined) continue;
    return { ...candidate, thinkingLevel };
  }
  throw new Error('No selectable models');
}
