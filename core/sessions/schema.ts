import type { Message } from '@earendil-works/pi-ai';
import { z } from 'zod';
import type { SessionSummary } from '../protocol/state';

// Preserve provider metadata (including reasoning signatures) in persisted messages.
const text = z.looseObject({ type: z.literal('text'), text: z.string() });
const image = z.looseObject({
  type: z.literal('image'),
  data: z.string().min(1),
  mimeType: z.enum(['image/png', 'image/jpeg', 'image/gif', 'image/webp']),
});
const toolCall = z.looseObject({
  type: z.literal('toolCall'),
  id: z.string(),
  name: z.string(),
  arguments: z.record(z.string(), z.json()),
});
const thinking = z.looseObject({ type: z.literal('thinking'), thinking: z.string() });
const nonnegative = z.number().nonnegative();
const messageShape = z.discriminatedUnion('role', [
  z.looseObject({
    role: z.literal('user'),
    content: z.union([z.string(), z.array(text)]),
    timestamp: z.number(),
  }),
  z.looseObject({
    role: z.literal('assistant'),
    content: z.array(z.union([text, thinking, toolCall])),
    timestamp: z.number(),
    api: z.string(),
    provider: z.string(),
    model: z.string(),
    stopReason: z.enum(['stop', 'length', 'toolUse', 'error', 'aborted']),
    usage: z.looseObject({
      input: nonnegative,
      output: nonnegative,
      cacheRead: nonnegative,
      cacheWrite: nonnegative,
      totalTokens: nonnegative,
      cost: z.object({
        input: nonnegative,
        output: nonnegative,
        cacheRead: nonnegative,
        cacheWrite: nonnegative,
        total: nonnegative,
      }),
    }),
  }),
  z.looseObject({
    role: z.literal('toolResult'),
    toolCallId: z.string(),
    toolName: z.string(),
    content: z.array(z.union([text, image])),
    isError: z.boolean(),
    timestamp: z.number(),
  }),
]);

const compactionNoticeSchema = z.object({
  messageIndex: z.int().nonnegative(),
  status: z.enum(['compacting', 'compacted', 'compactionError']),
  text: z.string(),
  startedAt: z.number(),
  finishedAt: z.number().optional(),
});

export type CompactionNotice = z.infer<typeof compactionNoticeSchema>;

export const sessionSchema = z.object({
  version: z.literal(1),
  id: z.uuid(),
  cwd: z.string(),
  provider: z.string(),
  model: z.string(),
  thinkingLevel: z.string().min(1),
  messages: z.array(z.custom<Message>((value) => messageShape.safeParse(value).success)),
  instructions: z.string().optional(),
  instructionsSent: z.boolean().optional(),
  omittedResponses: z.array(z.int().nonnegative()).optional(),
  compactionNotices: z.array(compactionNoticeSchema).optional(),
  compaction: z
    .object({
      summary: z.string().min(1),
      firstKeptIndex: z.int().nonnegative(),
      timestamp: z.number(),
      tokensBefore: nonnegative,
      usage: z.unknown().optional(),
    })
    .optional(),
});

export type Session = z.infer<typeof sessionSchema>;

export function validateProjection(session: Session): void {
  if (
    session.compactionNotices?.some(
      (notice, index, notices) =>
        notice.messageIndex > session.messages.length ||
        notice.messageIndex < (notices[index - 1]?.messageIndex ?? 0),
    )
  )
    throw new Error('Invalid compaction notice index');
  const cut = session.compaction?.firstKeptIndex;
  if (
    cut !== undefined &&
    (cut >= session.messages.length || session.messages[cut]?.role === 'toolResult')
  )
    throw new Error('Invalid compaction boundary');
  if (
    session.omittedResponses?.some(
      (index) => index >= session.messages.length || session.messages[index]?.role !== 'assistant',
    )
  )
    throw new Error('Invalid omitted response index');
}

export interface SessionRepository {
  load(id?: string): Promise<Session | null>;
  list(): Promise<SessionSummary[]>;
  save(session: Session): Promise<void>;
}
