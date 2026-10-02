// Adapted from pi-coding-agent; see PI-LICENSE.
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname } from 'node:path';
import type { Tool } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { z } from 'zod';
import { throwIfAborted, withFileMutationQueue } from './file-mutation-queue';
import { resolveToCwd } from './path-utils';
import type { AgentTool } from './registry';
import { errorText, toolResult } from './result';

export const writeDeclaration: Tool = {
  name: 'write',
  description:
    "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
  parameters: Type.Object({
    path: Type.String({
      minLength: 1,
      description: 'Path to the file to write (relative or absolute)',
    }),
    content: Type.String({ description: 'Content to write to the file' }),
  }),
};
const argumentsSchema = z.strictObject({ path: z.string().min(1), content: z.string() });

export const executeWrite: AgentTool['execute'] = async (id, args, { cwd, signal }) => {
  try {
    const parsed = argumentsSchema.safeParse(args);
    if (!parsed.success) throw new Error(`Invalid write arguments: ${parsed.error.message}`);
    const { path, content } = parsed.data;
    const absolutePath = resolveToCwd(path, cwd);
    return await withFileMutationQueue(absolutePath, async () => {
      throwIfAborted(signal);
      await mkdir(dirname(absolutePath), { recursive: true });
      throwIfAborted(signal);
      await writeFile(absolutePath, content, 'utf8');
      throwIfAborted(signal);
      return toolResult('write', id, `Successfully wrote to ${path}`);
    });
  } catch (error) {
    return toolResult('write', id, errorText(error), true);
  }
};
