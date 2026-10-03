import type { ModelsConfig } from './schema';

/** Template written when `models.json` is missing; keep in sync with docs/models.example.json. */
export const defaultModels: ModelsConfig = {
  version: 1,
  providers: {
    deepseek: {
      api: 'openai-completions',
      baseUrl: 'http://localhost:33000/v1',
      apiKey: '$SPARROW_API_KEY',
      models: [
        {
          id: 'deepseek-flash',
          name: 'deepseek-flash',
          reasoning: true,
          input: ['text', 'image'],
          contextWindow: 384_000,
          maxTokens: 384_000,
          compat: {
            supportsStore: false,
            supportsDeveloperRole: false,
            maxTokensField: 'max_tokens',
            requiresReasoningContentOnAssistantMessages: true,
            thinkingFormat: 'deepseek',
          },
        },
      ],
    },
    xiaomi: {
      api: 'openai-completions',
      baseUrl: 'http://localhost:33000/v1',
      apiKey: '$SPARROW_API_KEY',
      models: [
        {
          id: 'mimo-v2.6-pro',
          name: 'mimo-v2.6-pro',
          reasoning: true,
          input: ['text', 'image'],
          contextWindow: 272_000,
          maxTokens: 128_000,
          compat: {
            supportsStore: false,
            supportsDeveloperRole: false,
            maxTokensField: 'max_tokens',
            requiresReasoningContentOnAssistantMessages: true,
          },
        },
      ],
    },
  },
};
