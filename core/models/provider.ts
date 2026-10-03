import type {
  AssistantMessageEventStream,
  Context,
  SimpleStreamOptions,
} from '@earendil-works/pi-ai';
import { normalizeContext } from '@earendil-works/pi-ai';
import { streamSimple } from '@earendil-works/pi-ai/api/openai-completions';
import type { ModelConnection } from './resolver';

export type ModelStream = (
  connection: ModelConnection,
  context: Context,
  options: SimpleStreamOptions,
) => AssistantMessageEventStream;

/** pi-ai refuses a falsy key unless headers own auth; keyless providers get its own placeholder. */
const KEYLESS_API_KEY = 'unused';

/** Credentials are checked at the request boundary, so a missing key never blocks the selection. */
export function requestApiKey(connection: ModelConnection): string {
  if (connection.apiKeyError !== null) throw new Error(connection.apiKeyError);
  return connection.apiKey ?? KEYLESS_API_KEY;
}

/** Keep provider-specific imports and dispatch out of the agent loop. */
export const streamModel: ModelStream = (connection, context, options) =>
  streamSimple(connection.model, normalizeContext(context), {
    ...options,
    apiKey: requestApiKey(connection),
  });
