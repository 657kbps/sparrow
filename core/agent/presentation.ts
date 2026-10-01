import type { AssistantMessage, Message } from '@earendil-works/pi-ai';
import type { ConversationItem } from '../protocol/state';
import type { TimedAssistant } from './generation';

export function conversationItems(
  messages: Message[],
  runningTools: ReadonlyMap<string, number> = new Map(),
  partial: AssistantMessage | null = null,
): ConversationItem[] {
  const items: ConversationItem[] = [];
  const pending = new Map<string, ConversationItem[]>();
  for (const message of messages) {
    switch (message.role) {
      case 'system':
        break;
      case 'user':
        items.push({
          kind: 'user',
          text:
            typeof message.content === 'string'
              ? message.content
              : message.content
                  .filter((part) => part.type === 'text')
                  .map((part) => part.text)
                  .join('\n'),
        });
        break;
      case 'assistant':
        for (const [index, part] of message.content.entries()) {
          switch (part.type) {
            case 'text':
              items.push({ kind: 'assistant', text: part.text });
              break;
            case 'thinking':
              {
                const time = (message as TimedAssistant).sparrowThinking?.[index];
                const finished =
                  time?.finishedAt ?? (message === partial ? undefined : message.timestamp);
                items.push({
                  kind: 'thinking',
                  text: part.redacted ? '[redacted]' : part.thinking,
                  status: finished === undefined ? 'running' : 'success',
                  startedAt: time?.startedAt ?? message.timestamp,
                  ...(finished === undefined ? {} : { finishedAt: finished }),
                });
              }
              break;
            case 'toolCall': {
              const command =
                typeof part.arguments.command === 'string'
                  ? part.arguments.command
                  : JSON.stringify(part.arguments, null, 2);
              const item: ConversationItem = {
                kind: 'toolCall',
                toolName: part.name,
                command,
                text: `${part.name}\n${command}`,
                status: 'pending',
              };
              const queue = pending.get(part.id) ?? [];
              queue.push(item);
              pending.set(part.id, queue);
              items.push(item);
              break;
            }
            default:
              throw new Error('Unsupported assistant content type');
          }
        }
        break;
      case 'toolResult': {
        const output = message.content
          .filter((part) => part.type === 'text')
          .map((part) => part.text)
          .join('\n');
        const item = pending.get(message.toolCallId)?.shift();
        if (item) {
          item.output = output;
          item.text += `\n${output}`;
          item.status = message.isError ? 'error' : 'success';
          item.finishedAt = message.timestamp;
        } else {
          items.push({
            kind: 'toolResult',
            text: output,
            toolName: message.toolName,
            output,
            status: message.isError ? 'error' : 'success',
            finishedAt: message.timestamp,
          });
        }
        break;
      }
      default:
        throw new Error('Unsupported message role');
    }
  }
  for (const [id, queue] of pending) {
    const startedAt = runningTools.get(id);
    if (startedAt !== undefined)
      for (const item of queue) {
        item.status = 'running';
        item.startedAt = startedAt;
      }
  }
  return items;
}
