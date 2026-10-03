import { z } from 'zod';

const positiveInteger = z.int().positive();

export const thinkingLevelSchema = z.enum([
  'off',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
]);

export const compatSchema = z.strictObject({
  supportsStore: z.boolean().optional(),
  supportsDeveloperRole: z.boolean().optional(),
  supportsReasoningEffort: z.boolean().optional(),
  supportsUsageInStreaming: z.boolean().optional(),
  requiresReasoningContentOnAssistantMessages: z.boolean().optional(),
  maxTokensField: z.enum(['max_tokens', 'max_completion_tokens']).optional(),
  thinkingFormat: z.enum(['openai', 'deepseek', 'qwen', 'qwen-chat-template']).optional(),
});

const modelSchema = z
  .object({
    id: z.string().min(1),
    name: z.string().min(1),
    reasoning: z.boolean(),
    contextWindow: positiveInteger,
    maxTokens: positiveInteger,
    input: z
      .array(z.enum(['text', 'image']))
      .min(1)
      .refine((input) => input.includes('text'), 'Model must accept text input')
      .optional(),
    thinkingLevelMap: z.record(z.string().min(1), thinkingLevelSchema).optional(),
    compat: compatSchema.optional(),
  })
  .refine((model) => model.maxTokens <= model.contextWindow, 'maxTokens exceeds contextWindow');

export const modelsSchema = z.object({
  version: z.literal(1),
  providers: z.record(
    z.string().min(1),
    z.object({
      api: z.literal('openai-completions'),
      baseUrl: z.url().refine((value) => ['http:', 'https:'].includes(new URL(value).protocol)),
      apiKey: z.string().optional(),
      // Only verified compatibility differences should be specified here.
      compat: compatSchema.optional(),
      models: z
        .array(modelSchema)
        .min(1)
        .refine(
          (models) => new Set(models.map((model) => model.id)).size === models.length,
          'Model IDs must be unique within a provider',
        ),
    }),
  ),
});

export type ModelsConfig = z.infer<typeof modelsSchema>;
export type ModelDefinition = z.infer<typeof modelSchema>;
export type ModelCompatibility = z.infer<typeof compatSchema>;
