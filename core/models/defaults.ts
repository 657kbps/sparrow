import type { ModelsConfig } from './schema';

export const defaultModels: ModelsConfig = {
  version: 1,
  providers: {
    openai: {
      api: 'openai-completions',
      baseUrl: 'https://api.openai.com/v1',
      apiKey: '$OPENAI_API_KEY',
      models: [
        {
          id: 'gpt-4.1',
          name: 'GPT-4.1',
          reasoning: false,
          input: ['text', 'image'],
          contextWindow: 1_047_576,
          maxTokens: 8192,
        },
      ],
    },
  },
};
