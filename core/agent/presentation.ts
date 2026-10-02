import type { AssistantMessage, Message, ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
import type { ConversationItem } from '../protocol/state';
import type { TimedAssistant } from './generation';

type PendingCalls = Map<string, ConversationItem[]>;

function textContent(content: Message['content']): string {
  return typeof content === 'string'
    ? content
    : content
        .filter((part) => part.type === 'text')
        .map((part) => part.text)
        .join('\n');
}

function thinkingItem(
  message: TimedAssistant,
  index: number,
  text: string,
  partial: AssistantMessage | null,
): ConversationItem {
  const time = message.sparrowThinking?.[index];
  const finished = time?.finishedAt ?? (message === partial ? undefined : message.timestamp);
  return {
    kind: 'thinking',
    text,
    status: finished === undefined ? 'running' : 'success',
    startedAt: time?.startedAt ?? message.timestamp,
    ...(finished === undefined ? {} : { finishedAt: finished }),
  };
}

function toolCallItem(call: ToolCall): ConversationItem {
  const command =
    typeof call.arguments.command === 'string'
      ? call.arguments.command
      : JSON.stringify(call.arguments, null, 2);
  return {
    kind: 'toolCall',
    toolName: call.name,
    command,
    text: `${call.name}\n${command}`,
    status: 'pending',
  };
}

function assistantItems(
  message: AssistantMessage,
  pending: PendingCalls,
  partial: AssistantMessage | null,
): ConversationItem[] {
  return message.content.map((part, index) => {
    switch (part.type) {
      case 'text':
        return { kind: 'assistant', text: part.text };
      case 'thinking':
        return thinkingItem(message, index, part.redacted ? '[redacted]' : part.thinking, partial);
      case 'toolCall': {
        const item = toolCallItem(part);
        const queue = pending.get(part.id) ?? [];
        queue.push(item);
        pending.set(part.id, queue);
        return item;
      }
      default:
        throw new Error('Unsupported assistant content type');
    }
  });
}

function applyToolResult(
  message: ToolResultMessage,
  pending: PendingCalls,
): ConversationItem | null {
  const output = textContent(message.content);
  const item = pending.get(message.toolCallId)?.shift();
  const status = message.isError ? 'error' : 'success';
  if (item) {
    item.output = output;
    item.text += `\n${output}`;
    item.status = status;
    item.finishedAt = message.timestamp;
    return null;
  }

  return {
    kind: 'toolResult',
    text: output,
    toolName: message.toolName,
    output,
    status,
    finishedAt: message.timestamp,
  };
}

/** Project provider messages into a credential-free, transport-neutral conversation. */
export function conversationItems(
  messages: Message[],
  runningTools: ReadonlyMap<string, number> = new Map(),
  partial: AssistantMessage | null = null,
): ConversationItem[] {
  const items: ConversationItem[] = [];
  const pending: PendingCalls = new Map();

  for (const message of messages) {
    switch (message.role) {
      case 'system':
        break;
      case 'user':
        items.push({ kind: 'user', text: textContent(message.content) });
        break;
      case 'assistant':
        items.push(...assistantItems(message, pending, partial));
        break;
      case 'toolResult': {
        const orphan = applyToolResult(message, pending);
        if (orphan) items.push(orphan);
        break;
      }
      default:
        throw new Error('Unsupported message role');
    }
  }

  for (const [id, queue] of pending) {
    const startedAt = runningTools.get(id);
    if (startedAt === undefined) continue;
    for (const item of queue) {
      item.status = 'running';
      item.startedAt = startedAt;
    }
  }
  return items;
}
