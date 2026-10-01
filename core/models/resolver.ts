import type {
  Model,
  ModelThinkingLevel,
  OpenAICompletionsCompat,
  ThinkingLevelMap,
} from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import { registerSecret } from '../logging/logger';
import type { ModelsConfig } from './schema';
import { compatSchema, thinkingLevelSchema } from './schema';

export interface ModelConnection {
  model: Model<'openai-completions'>;
  apiKey: string;
  thinkingLevel: ModelThinkingLevel;
}

/** Display names belong to Sparrow configuration; only standard levels reach pi-ai. */
export function resolveThinkingLevel(
  name: string,
  mapping: Record<string, ModelThinkingLevel> | undefined,
): ModelThinkingLevel {
  if (mapping !== undefined && !Object.hasOwn(mapping, name)) {
    throw new Error(`Unknown thinking level "${name}"; choose a name from thinkingLevelMap`);
  }
  const parsed = thinkingLevelSchema.safeParse(mapping === undefined ? name : mapping[name]);
  if (!parsed.success)
    throw new Error(
      `Unknown thinking level "${name}"; use a standard level when no map is configured`,
    );
  return parsed.data;
}

/** Resolve secrets only in core. Never include this connection in RPC state or sessions. */
export function resolveModel(config: Config, models: ModelsConfig): ModelConnection {
  const provider = Object.hasOwn(models.providers, config.defaultProvider)
    ? models.providers[config.defaultProvider]
    : undefined;
  const entry = provider?.models.find((model) => model.id === config.defaultModel);
  if (!provider || !entry)
    throw new Error('Configured provider/model was not found in models.json');
  const thinkingLevel = resolveThinkingLevel(config.thinkingLevel, entry.thinkingLevelMap);
  if (!entry.reasoning && thinkingLevel !== 'off') {
    throw new Error('thinkingLevel must resolve to off for a model without reasoning support');
  }
  const envMatch = /^\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))$/.exec(
    provider.apiKey,
  );
  if (provider.apiKey.startsWith('!')) throw new Error('API key commands are not supported');
  if (provider.apiKey.startsWith('$') && envMatch === null) {
    throw new Error('Invalid API key environment reference; see models.json documentation');
  }
  const envName = envMatch?.[1] ?? envMatch?.[2];
  const apiKey = envName === undefined ? provider.apiKey : process.env[envName];
  if (!apiKey) throw new Error(`Missing API key environment variable: ${envName}`);
  registerSecret(apiKey);
  const modelCompat = entry.compat;
  // Model-specific differences override provider defaults. Omit undefined properties
  // for exactOptionalPropertyTypes and in-process callers.
  const compat =
    provider.compat === undefined && modelCompat === undefined
      ? null
      : (compatSchema.parse(
          Object.fromEntries(
            [...Object.entries(provider.compat ?? {}), ...Object.entries(modelCompat ?? {})].filter(
              ([, value]) => value !== undefined,
            ),
          ),
        ) as OpenAICompletionsCompat);
  // Do not forward name → level aliases as pi-ai's level → native effort map.
  // pi-ai requires explicit xhigh/max capabilities; declare identities for those
  // configured values so streamSimple does not silently downgrade them to high.
  const extendedThinking: ThinkingLevelMap = {};
  const declaredLevels =
    entry.thinkingLevelMap === undefined
      ? thinkingLevelSchema.options
      : Object.values(entry.thinkingLevelMap);
  for (const level of declaredLevels) {
    if (level === 'xhigh' || level === 'max') extendedThinking[level] = level;
  }
  return {
    apiKey,
    thinkingLevel,
    model: {
      id: entry.id,
      name: entry.name,
      reasoning: entry.reasoning,
      contextWindow: entry.contextWindow,
      maxTokens: entry.maxTokens,
      api: provider.api,
      provider: config.defaultProvider,
      baseUrl: provider.baseUrl,
      input: entry.input ?? ['text'],
      ...(Object.keys(extendedThinking).length === 0 ? {} : { thinkingLevelMap: extendedThinking }),
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      ...(compat === null ? {} : { compat }),
    },
  };
}
