import type { Config } from '../config/schema';
import { configuredModel, findConfiguredModel } from './catalog';
import type { ModelDefinition, ModelsConfig } from './schema';
import { thinkingLevelSchema } from './schema';
import { resolveThinkingLevel } from './thinking';

/** Names a model currently accepts, in configuration order. */
export function availableThinkingNames(entry: ModelDefinition): string[] {
  const names =
    entry.thinkingLevelMap === undefined
      ? [...thinkingLevelSchema.options]
      : Object.keys(entry.thinkingLevelMap);
  return entry.reasoning
    ? names
    : names.filter((name) => resolveThinkingLevel(name, entry.thinkingLevelMap) === 'off');
}

/** Selection policy belongs to core; clients only request the next option. */
export function thinkingNames(config: Config, models: ModelsConfig): string[] {
  return availableThinkingNames(configuredModel(config, models).model);
}

export interface ResumedSelection {
  provider: string;
  model: string;
  thinkingLevel: string;
}

/**
 * Resume never blocks on a selection that configuration no longer offers. A removed provider or
 * model falls back to the current configuration; a removed thinking name falls back to the first
 * level the resumed model still accepts.
 */
export function resumedConfig(
  resumed: ResumedSelection,
  current: Config,
  models: ModelsConfig,
): Config {
  const candidate = {
    ...current,
    defaultProvider: resumed.provider,
    defaultModel: resumed.model,
  };
  const found = findConfiguredModel(candidate, models);
  // A gone provider or model makes the whole resumed selection stale, thinking included.
  if (found === null) return current;

  const names = availableThinkingNames(found.model);
  const thinkingLevel = names.includes(resumed.thinkingLevel) ? resumed.thinkingLevel : names[0];
  // A model exposing no thinking name cannot accept any level we could send.
  if (thinkingLevel === undefined) return current;

  return { ...candidate, thinkingLevel };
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
