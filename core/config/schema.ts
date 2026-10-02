import { z } from 'zod';

const positiveInteger = z.int().positive();

/** Core-owned application settings. Missing fields use the version-1 defaults. */
export const configSchema = z.object({
  version: z.literal(1).default(1),
  defaultProvider: z.string().min(1).default('openai'),
  defaultModel: z.string().min(1).default('gpt-4.1'),
  thinkingLevel: z.string().min(1).default('off'),
  agent: z
    .object({
      requestTimeoutMs: positiveInteger.max(600_000).default(120_000),
    })
    .prefault({}),
  compaction: z
    .object({
      enabled: z.boolean().default(true),
      reserveTokens: z.int().nonnegative().default(16384),
      keepRecentTokens: z.int().nonnegative().default(20000),
    })
    .prefault({}),
  bash: z
    .object({
      timeoutMs: positiveInteger.max(600_000).default(60_000),
      maxOutputBytes: positiveInteger.max(1_048_576).default(32_768),
    })
    .prefault({}),
  ui: z
    .object({
      thinkingMaxLines: positiveInteger.max(100).default(6),
      toolMaxLines: positiveInteger.max(100).default(8),
    })
    .prefault({}),
});

export type Config = z.infer<typeof configSchema>;
