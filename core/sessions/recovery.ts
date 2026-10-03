import type { Message, ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
import type { Session } from './schema';

function interruptedResult(call: ToolCall): ToolResultMessage {
  return {
    role: 'toolResult',
    toolCallId: call.id,
    toolName: call.name,
    content: [
      {
        type: 'text',
        text: 'Execution interrupted. It may have had side effects; inspect the project before retrying.',
      },
    ],
    isError: true,
    timestamp: Date.now(),
  };
}

/** Results belong to the adjacent assistant occurrence, not a globally unique call ID. */
export function recoverInterruptedTools(messages: Message[]): number[] {
  const insertions: number[] = [];

  for (let index = 0; index < messages.length; index++) {
    const message = messages[index];
    if (message?.role !== 'assistant') continue;

    const calls = message.content.filter((part) => part.type === 'toolCall');
    let end = index + 1;
    const results = new Map<string, number>();
    while (messages[end]?.role === 'toolResult') {
      const result = messages[end];
      if (result?.role === 'toolResult') {
        results.set(result.toolCallId, (results.get(result.toolCallId) ?? 0) + 1);
      }
      end++;
    }

    const missing = calls.filter((call) => {
      const count = results.get(call.id) ?? 0;
      if (count === 0) return true;
      results.set(call.id, count - 1);
      return false;
    });

    if (missing.length > 0) {
      messages.splice(end, 0, ...missing.map(interruptedResult));
      for (let offset = 0; offset < missing.length; offset++) insertions.push(end + offset);
    }
    index = end + missing.length - 1;
  }

  return insertions;
}

/** Recovery inserts raw messages; keep every persisted projection index aligned. */
export function recoverSession(session: Session): void {
  for (const insertion of recoverInterruptedTools(session.messages)) {
    if (session.compaction && session.compaction.firstKeptIndex >= insertion) {
      session.compaction.firstKeptIndex++;
    }
    for (const notice of session.compactionNotices ?? []) {
      if (notice.messageIndex >= insertion) notice.messageIndex++;
    }
    if (session.omittedResponses !== undefined) {
      session.omittedResponses = session.omittedResponses.map((index) =>
        index >= insertion ? index + 1 : index,
      );
    }
  }
  for (const notice of session.compactionNotices ?? []) {
    if (notice.status === 'compacting') {
      notice.status = 'compactionError';
      notice.text = 'Context compaction interrupted';
      notice.finishedAt = Date.now();
    }
  }
}
