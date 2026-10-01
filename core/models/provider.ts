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

/** Keep provider-specific imports and dispatch out of the agent loop. */
export const streamModel: ModelStream = (connection, context, options) =>
  streamSimple(connection.model, normalizeContext(context), {
    ...options,
    apiKey: connection.apiKey,
  });
