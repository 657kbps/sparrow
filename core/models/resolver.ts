import type { Model, ModelThinkingLevel, OpenAICompletionsCompat } from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import { configuredModel } from './catalog';
import { resolveApiKey } from './credentials';
import type { ModelCompatibility, ModelsConfig } from './schema';
import { compatSchema } from './schema';
import { extendedThinkingCapabilities, validateThinkingLevel } from './thinking';

export interface ModelConnection {
  model: Model<'openai-completions'>;
  apiKey: string;
  thinkingLevel: ModelThinkingLevel;
}

function mergeCompatibility(
  provider: ModelCompatibility | undefined,
  model: ModelCompatibility | undefined,
): OpenAICompletionsCompat | null {
  if (provider === undefined && model === undefined) return null;

  // Omitted fields must not overwrite provider defaults, including in-process callers.
  const entries = [...Object.entries(provider ?? {}), ...Object.entries(model ?? {})];
  return compatSchema.parse(
    Object.fromEntries(entries.filter(([, value]) => value !== undefined)),
  ) as OpenAICompletionsCompat;
}

/** Assemble the provider connection here; never expose it in RPC state or sessions. */
export function resolveModel(config: Config, models: ModelsConfig): ModelConnection {
  const { provider, model } = configuredModel(config, models);
  const thinkingLevel = validateThinkingLevel(config.thinkingLevel, model);
  const compat = mergeCompatibility(provider.compat, model.compat);
  const capabilities = extendedThinkingCapabilities(model.thinkingLevelMap);

  return {
    apiKey: resolveApiKey(provider.apiKey),
    thinkingLevel,
    model: {
      id: model.id,
      name: model.name,
      reasoning: model.reasoning,
      contextWindow: model.contextWindow,
      maxTokens: model.maxTokens,
      api: provider.api,
      provider: config.defaultProvider,
      baseUrl: provider.baseUrl,
      input: model.input ?? ['text'],
      ...(Object.keys(capabilities).length === 0 ? {} : { thinkingLevelMap: capabilities }),
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      ...(compat === null ? {} : { compat }),
    },
  };
}
