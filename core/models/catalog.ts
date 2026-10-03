import type { Config } from '../config/schema';
import type { ModelsConfig } from './schema';

/** Model lookup is configuration policy; it must not resolve or register credentials. */
export function findConfiguredModel(config: Config, models: ModelsConfig) {
  const provider = Object.hasOwn(models.providers, config.defaultProvider)
    ? models.providers[config.defaultProvider]
    : undefined;
  const model = provider?.models.find((entry) => entry.id === config.defaultModel);

  return provider && model ? { provider, model } : null;
}

export function configuredModel(config: Config, models: ModelsConfig) {
  const found = findConfiguredModel(config, models);
  if (found === null) {
    throw new Error('Configured provider/model was not found in models.json');
  }

  return found;
}
