import type { Config } from '../config/schema';
import { configuredModel, findConfiguredModel } from './catalog';
import type { ModelsConfig } from './schema';
import { availableThinkingNames } from './thinking';

// Kept importable from here for callers that only need model thinking capability queries.
export { availableThinkingNames };

/** Per-model defaults are keyed by "provider/model". */
export function configuredModelThinking(
  config: Config,
  provider: string,
  model: string,
): string | undefined {
  return config.modelThinkingLevels[`${provider}/${model}`];
}

/**
 * A model's starting name: the first choice when it exposes it, then the name currently in use,
 * then the first name the model exposes. Unavailable names are skipped silently.
 */
function preferredThinkingName(
  first: string | undefined,
  current: string,
  names: string[],
  preferOff = false,
): string | undefined {
  if (first !== undefined && names.includes(first)) return first;
  if (names.includes(current)) return current;
  if (preferOff) return names.find((name) => name === 'off') ?? names[0];
  return names[0];
}

/**
 * Settings normalization: applies the default model's configured thinking level and silently
 * replaces unavailable names. A missing default model is left for the caller to reject; the file
 * is never rewritten here.
 */
export function resolvedThinking(config: Config, models: ModelsConfig): Config {
  const found = findConfiguredModel(config, models);
  if (found === null) return config;

  const name = preferredThinkingName(
    configuredModelThinking(config, config.defaultProvider, config.defaultModel),
    config.defaultThinkingLevel,
    availableThinkingNames(found.model),
  );
  return name === undefined || name === config.defaultThinkingLevel
    ? config
    : { ...config, defaultThinkingLevel: name };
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
 * model falls back to the current configuration; a removed thinking name falls back to the
 * model's configured default and then to the first level the resumed model still accepts.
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
  const configured = configuredModelThinking(candidate, resumed.provider, resumed.model);
  const thinkingLevel = names.includes(resumed.thinkingLevel)
    ? resumed.thinkingLevel
    : configured !== undefined && names.includes(configured)
      ? configured
      : names[0];
  // A model exposing no thinking name cannot accept any level we could send.
  if (thinkingLevel === undefined) return current;

  return { ...candidate, defaultThinkingLevel: thinkingLevel };
}

export function nextThinking(config: Config, models: ModelsConfig): Config {
  const names = thinkingNames(config, models);
  if (names.length === 0) throw new Error('Model has no selectable thinking level');
  return {
    ...config,
    defaultThinkingLevel:
      names[(names.indexOf(config.defaultThinkingLevel) + 1) % names.length] ??
      config.defaultThinkingLevel,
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
    const thinkingLevel = preferredThinkingName(
      configuredModelThinking(config, entry.provider, entry.model),
      config.defaultThinkingLevel,
      names,
      true,
    );
    if (thinkingLevel === undefined) continue;
    return { ...candidate, defaultThinkingLevel: thinkingLevel };
  }
  throw new Error('No selectable models');
}
