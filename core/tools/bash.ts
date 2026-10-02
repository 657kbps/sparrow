import type { JsonValue, Tool, ToolCall, ToolResultMessage } from '@earendil-works/pi-ai';
import { validateToolArguments } from '@earendil-works/pi-ai';
import { createBashTool } from './bash/tool';
import type { ToolContext } from './registry';
import { errorText, toolResult } from './result';

const piBash = createBashTool(process.cwd());

/** Reuse pi's declaration, including its schema and constrained-sampling preference. */
export const bashDeclaration = {
  name: piBash.name,
  description: piBash.description,
  parameters: piBash.parameters,
  ...(piBash.constrainedSampling === undefined
    ? {}
    : { constrainedSampling: piBash.constrainedSampling }),
} satisfies Tool;

export type BashResult = ToolResultMessage & { structuredContent?: JsonValue };

/** Adapt the call/result boundary; the local pi source port owns execution and output handling. */
export async function executeBash(
  id: string,
  args: unknown,
  { cwd, signal }: ToolContext,
): Promise<BashResult> {
  try {
    const parameters = validateToolArguments(bashDeclaration, {
      type: 'toolCall',
      id,
      name: 'bash',
      arguments: args as ToolCall['arguments'],
    });
    const tool = createBashTool(cwd);
    const result = await tool.execute(id, parameters, signal);
    return {
      role: 'toolResult',
      toolCallId: id,
      toolName: 'bash',
      content: result.content,
      isError: result.isError ?? false,
      timestamp: Date.now(),
      ...(result.details === undefined ? {} : { details: result.details }),
      ...(result.structuredContent === undefined
        ? {}
        : { structuredContent: result.structuredContent }),
    };
  } catch (error) {
    return toolResult('bash', id, errorText(error), true);
  }
}
