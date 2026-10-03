import type { AssistantMessage, Message, ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
import type { ConversationItem } from '../protocol/state';
import type { CompactionNotice } from '../sessions/schema';
import type { TimedAssistant } from './generation';
import { toolCommand } from './tool-command';

type PendingCalls = Map<string, ConversationItem[]>;

/** Cheap identity guard: prefix entries are reused until the transcript really changes. */
interface MessageFingerprint {
  role: Message['role'];
  timestamp: number;
  contentLength: number;
  tailLength: number;
}

function fingerprint(message: Message): MessageFingerprint {
  const content = message.content;
  let tailLength = 0;
  if (typeof content !== 'string' && content.length > 0) {
    const part = content[content.length - 1];
    if (part?.type === 'text') tailLength = part.text.length;
    else if (part?.type === 'thinking') tailLength = part.thinking.length;
  }
  return {
    role: message.role,
    timestamp: message.timestamp,
    contentLength: content.length,
    tailLength,
  };
}

function sameFingerprint(left: MessageFingerprint, right: MessageFingerprint): boolean {
  return (
    left.role === right.role &&
    left.timestamp === right.timestamp &&
    left.contentLength === right.contentLength &&
    left.tailLength === right.tailLength
  );
}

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
  const command = toolCommand(call.name, call.arguments);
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
    delete item.startedAt;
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

/** Shallow copy; projected item objects stay shared with the cached prefix. */
function clonePending(pending: PendingCalls): PendingCalls {
  return new Map([...pending].map(([id, queue]) => [id, queue.slice()]));
}

function applyRunning(pending: PendingCalls, runningTools: ReadonlyMap<string, number>): void {
  for (const [id, queue] of pending) {
    const startedAt = runningTools.get(id);
    for (const item of queue) {
      if (startedAt === undefined) {
        // A finished or failed run without a recorded result falls back to pending.
        if (item.status === 'running') {
          item.status = 'pending';
          delete item.startedAt;
        }
      } else {
        item.status = 'running';
        item.startedAt = startedAt;
      }
    }
  }
}

/**
 * Reusable conversation projection. Completed messages are projected once and
 * cached; streaming updates only rebuild the partial message, so the periodic
 * `agent.state` polls stop re-joining the entire transcript every 120 ms.
 */
export class ConversationProjection {
  private messages: Message[] = [];
  private fingerprints: MessageFingerprint[] = [];
  private items: ConversationItem[] = [];
  private offsets: number[] = [];
  private pending: PendingCalls = new Map();

  project(
    messages: Message[],
    runningTools: ReadonlyMap<string, number> = new Map(),
    partial: AssistantMessage | null = null,
    notices: readonly CompactionNotice[] = [],
  ): ConversationItem[] {
    this.sync(messages);
    const items: ConversationItem[] = [];
    let start = 0;
    for (const notice of notices) {
      const end = this.offsets[notice.messageIndex] ?? this.items.length;
      for (let index = start; index < end; index++) {
        items.push(this.items[index] as ConversationItem);
      }
      items.push({
        kind: 'notice',
        text: notice.text,
        status: notice.status,
        startedAt: notice.startedAt,
        ...(notice.finishedAt === undefined ? {} : { finishedAt: notice.finishedAt }),
      });
      start = end;
    }
    for (let index = start; index < this.items.length; index++) {
      items.push(this.items[index] as ConversationItem);
    }
    const pending = clonePending(this.pending);
    if (partial !== null) items.push(...assistantItems(partial, pending, partial));
    applyRunning(pending, runningTools);
    return items;
  }

  private sync(messages: Message[]): void {
    let common = 0;
    const shared = Math.min(messages.length, this.messages.length);
    while (
      common < shared &&
      messages[common] === this.messages[common] &&
      sameFingerprint(
        fingerprint(messages[common] as Message),
        this.fingerprints[common] as MessageFingerprint,
      )
    ) {
      common++;
    }
    if (common < this.messages.length) {
      this.messages = [];
      this.fingerprints = [];
      this.items = [];
      this.offsets = [];
      this.pending = new Map();
      common = 0;
    }
    for (let index = common; index < messages.length; index++) {
      this.append(messages[index] as Message);
    }
  }

  private append(message: Message): void {
    this.offsets.push(this.items.length);
    switch (message.role) {
      case 'system':
        break;
      case 'user':
        this.items.push({ kind: 'user', text: textContent(message.content) });
        break;
      case 'assistant':
        this.items.push(...assistantItems(message, this.pending, null));
        break;
      case 'toolResult': {
        const orphan = applyToolResult(message, this.pending);
        if (orphan) this.items.push(orphan);
        break;
      }
      default:
        throw new Error('Unsupported message role');
    }
    this.messages.push(message);
    this.fingerprints.push(fingerprint(message));
  }
}

/** Project provider messages into a credential-free, transport-neutral conversation. */
export function conversationItems(
  messages: Message[],
  runningTools: ReadonlyMap<string, number> = new Map(),
  partial: AssistantMessage | null = null,
): ConversationItem[] {
  return new ConversationProjection().project(messages, runningTools, partial);
}
