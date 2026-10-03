import type { Model, ModelThinkingLevel, OpenAICompletionsCompat } from '@earendil-works/pi-ai';
import type { Config } from '../config/schema';
import { configuredModel } from './catalog';
import { resolveApiKey } from './credentials';
import type { ModelCompatibility, ModelsConfig } from './schema';
import { compatSchema } from './schema';
import {
  availableThinkingName,
  extendedThinkingCapabilities,
  validateThinkingLevel,
} from './thinking';

export interface ModelConnection {
  model: Model<'openai-completions'>;
  /** Undefined for a provider that needs no credential or whose credential is unavailable. */
  apiKey: string | undefined;
  /** Credential failure raised when a request is made, not when the connection is assembled. */
  apiKeyError: string | null;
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

/** A credential problem must not block resume or selection, only the request that needs it. */
function resolveCredential(reference: string | undefined): {
  apiKey: string | undefined;
  apiKeyError: string | null;
} {
  if (reference === undefined) return { apiKey: undefined, apiKeyError: null };
  try {
    return { apiKey: resolveApiKey(reference), apiKeyError: null };
  } catch (error) {
    return {
      apiKey: undefined,
      apiKeyError: error instanceof Error ? error.message : String(error),
    };
  }
}

/** Assemble the provider connection here; never expose it in RPC state or sessions. */
export function resolveModel(config: Config, models: ModelsConfig): ModelConnection {
  const { provider, model } = configuredModel(config, models);
  // The active name wins; the per-model default is applied when a selection is chosen.
  const thinkingLevel = validateThinkingLevel(
    availableThinkingName(config.defaultThinkingLevel, model) ?? config.defaultThinkingLevel,
    model,
  );
  const compat = mergeCompatibility(provider.compat, model.compat);
  const capabilities = extendedThinkingCapabilities(model.thinkingLevelMap);

  return {
    ...resolveCredential(provider.apiKey),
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
