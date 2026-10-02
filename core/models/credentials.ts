import { registerSecret } from '../logging/logger';

/** Only core's connection assembly resolves credentials; catalog/selection remain pure. */
export function resolveApiKey(
  reference: string,
  environment: NodeJS.ProcessEnv = process.env,
): string {
  const match = /^\$(?:\{([A-Za-z_][A-Za-z0-9_]*)\}|([A-Za-z_][A-Za-z0-9_]*))$/.exec(reference);
  if (reference.startsWith('!')) throw new Error('API key commands are not supported');
  if (reference.startsWith('$') && match === null) {
    throw new Error('Invalid API key environment reference; see models.json documentation');
  }

  const name = match?.[1] ?? match?.[2];
  const key = name === undefined ? reference : environment[name];
  if (!key) {
    throw new Error(
      name === undefined
        ? 'API key cannot be empty'
        : `Missing API key environment variable: ${name}`,
    );
  }

  registerSecret(key);
  return key;
}
