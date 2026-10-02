// Adapted from pi-coding-agent; see PI-LICENSE.
import { constants } from 'node:fs';
import { access, readFile, writeFile } from 'node:fs/promises';
import type { Tool } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { createTwoFilesPatch, FILE_HEADERS_ONLY } from 'diff';
import { z } from 'zod';
import {
  applyEditsToNormalizedContent,
  detectLineEnding,
  generateDiffString,
  normalizeToLF,
} from './edit-diff';
import { throwIfAborted, withFileMutationQueue } from './file-mutation-queue';
import { resolveToCwd } from './path-utils';
import type { AgentTool } from './registry';
import { errorText, toolResult } from './result';

export const editDeclaration: Tool = {
  name: 'edit',
  description:
    'Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead. Do not include large unchanged regions just to connect distant changes.',
  parameters: Type.Object({
    path: Type.String({
      minLength: 1,
      description: 'Path to the file to edit (relative or absolute)',
    }),
    edits: Type.Array(
      Type.Object({
        oldText: Type.String({
          minLength: 1,
          description: 'Exact text to replace, unique in the original file',
        }),
        newText: Type.String({ description: 'Replacement text' }),
      }),
      {
        minItems: 1,
        description:
          'One or more disjoint replacements, all matched against the original file, not incrementally',
      },
    ),
  }),
};
const replacementSchema = z.strictObject({ oldText: z.string().min(1), newText: z.string() });
const argumentsSchema = z.strictObject({
  path: z.string().min(1),
  edits: z.array(replacementSchema).min(1),
});

/** Accept pi's legacy single replacement and common model-generated edits encodings. */
export function prepareEditArguments(input: unknown): unknown {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) return input;
  const args = { ...input } as Record<string, unknown>;
  if (typeof args.edits === 'string') {
    try {
      args.edits = JSON.parse(args.edits);
    } catch {
      /* Validation reports malformed JSON. */
    }
  }
  if (replacementSchema.safeParse(args.edits).success) args.edits = [args.edits];
  if (typeof args.oldText === 'string' && typeof args.newText === 'string') {
    const { oldText, newText, ...rest } = args;
    return {
      ...rest,
      edits: [...(Array.isArray(args.edits) ? args.edits : []), { oldText, newText }],
    };
  }
  return args;
}

export const executeEdit: AgentTool['execute'] = async (id, args, { cwd, signal }) => {
  try {
    const parsed = argumentsSchema.safeParse(prepareEditArguments(args));
    if (!parsed.success) throw new Error(`Invalid edit arguments: ${parsed.error.message}`);
    const { path, edits } = parsed.data;
    const absolutePath = resolveToCwd(path, cwd);
    return await withFileMutationQueue(absolutePath, async () => {
      throwIfAborted(signal);
      await access(absolutePath, constants.R_OK | constants.W_OK);
      throwIfAborted(signal);
      const raw = await readFile(absolutePath, 'utf8');
      throwIfAborted(signal);
      const bom = raw.startsWith('\uFEFF') ? '\uFEFF' : '';
      const original = raw.slice(bom.length);
      const ending = detectLineEnding(original);
      const base = normalizeToLF(original);
      const updated = applyEditsToNormalizedContent(base, edits, path);
      throwIfAborted(signal);
      await writeFile(
        absolutePath,
        bom + (ending === '\r\n' ? updated.replace(/\n/g, '\r\n') : updated),
        'utf8',
      );
      throwIfAborted(signal);
      const details = {
        ...generateDiffString(base, updated),
        patch: createTwoFilesPatch(path, path, base, updated, undefined, undefined, {
          context: 4,
          headerOptions: FILE_HEADERS_ONLY,
        }),
      };
      return toolResult(
        'edit',
        id,
        `Successfully replaced ${edits.length} block(s) in ${path}.`,
        false,
        details,
      );
    });
  } catch (error) {
    return toolResult('edit', id, errorText(error), true);
  }
};
