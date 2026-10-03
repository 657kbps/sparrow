import type { ModelThinkingLevel, ThinkingLevelMap } from '@earendil-works/pi-ai';
import type { ModelDefinition } from './schema';
import { thinkingLevelSchema } from './schema';

/** Display aliases belong to Sparrow; only standard levels reach the provider. */
export function resolveThinkingLevel(
  name: string,
  mapping: Record<string, ModelThinkingLevel> | undefined,
): ModelThinkingLevel {
  if (mapping !== undefined && !Object.hasOwn(mapping, name)) {
    throw new Error(`Unknown thinking level "${name}"; choose a name from thinkingLevelMap`);
  }

  const parsed = thinkingLevelSchema.safeParse(mapping === undefined ? name : mapping[name]);
  if (!parsed.success) {
    throw new Error(
      `Unknown thinking level "${name}"; use a standard level when no map is configured`,
    );
  }

  return parsed.data;
}

/** Names a model currently accepts, in configuration order. */
export function availableThinkingNames(
  entry: Pick<ModelDefinition, 'reasoning' | 'thinkingLevelMap'>,
): string[] {
  const names =
    entry.thinkingLevelMap === undefined
      ? [...thinkingLevelSchema.options]
      : Object.keys(entry.thinkingLevelMap);
  return entry.reasoning
    ? names
    : names.filter((name) => resolveThinkingLevel(name, entry.thinkingLevelMap) === 'off');
}

/**
 * Keep a configured display name when the model accepts it; otherwise take the first name it
 * exposes. `undefined` means the model exposes no name at all.
 */
export function availableThinkingName(
  name: string,
  entry: Pick<ModelDefinition, 'reasoning' | 'thinkingLevelMap'>,
): string | undefined {
  const names = availableThinkingNames(entry);
  return names.includes(name) ? name : names[0];
}

export function validateThinkingLevel(
  name: string,
  model: Pick<ModelDefinition, 'reasoning' | 'thinkingLevelMap'>,
): ModelThinkingLevel {
  const level = resolveThinkingLevel(name, model.thinkingLevelMap);
  if (!model.reasoning && level !== 'off') {
    throw new Error('thinkingLevel must resolve to off for a model without reasoning support');
  }

  return level;
}

/** pi-ai needs explicit extended capabilities, not Sparrow's alias → level map. */
export function extendedThinkingCapabilities(
  mapping: Record<string, ModelThinkingLevel> | undefined,
): ThinkingLevelMap {
  const levels = mapping === undefined ? thinkingLevelSchema.options : Object.values(mapping);
  const capabilities: ThinkingLevelMap = {};

  for (const level of levels) {
    if (level === 'xhigh' || level === 'max') capabilities[level] = level;
  }

  return capabilities;
}
