import type { Message } from '@earendil-works/pi-ai';

/** Interrupted tool calls must never be replayed automatically on resume. */
export function recoverInterruptedTools(messages: Message[]): void {
  const results = new Set(
    messages
      .filter((message) => message.role === 'toolResult')
      .map((message) => message.toolCallId),
  );
  for (let index = 0; index < messages.length; index++) {
    const message = messages[index];
    if (message?.role !== 'assistant') continue;
    const missing = message.content.filter(
      (part) => part.type === 'toolCall' && !results.has(part.id),
    );
    const recovered: Message[] = missing.map((part) => {
      if (part.type !== 'toolCall') throw new Error('Expected tool call');
      results.add(part.id);
      return {
        role: 'toolResult',
        toolCallId: part.id,
        toolName: part.name,
        content: [
          {
            type: 'text',
            text: 'Execution interrupted. It may have had side effects; inspect the project before retrying.',
          },
        ],
        isError: true,
        timestamp: Date.now(),
      };
    });
    if (recovered.length > 0) {
      // Place recovered results after already-recorded results for the same response.
      let insertion = index + 1;
      while (messages[insertion]?.role === 'toolResult') insertion++;
      messages.splice(insertion, 0, ...recovered);
    }
  }
}
