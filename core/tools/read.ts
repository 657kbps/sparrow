// Text reading and continuation notices adapted from pi-coding-agent 0.87.1; see PI-LICENSE.
import { constants } from 'node:fs';
import { access, readFile } from 'node:fs/promises';
import type { Tool } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { z } from 'zod';
import { throwIfAborted } from './file-mutation-queue';
import { resolveReadPath } from './path-utils';
import { detectImage, processImage } from './read/image';
import type { AgentTool } from './registry';
import { errorText, toolResult } from './result';
import { DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, formatSize, truncateHead } from './truncate';

export const readDeclaration = {
  name: 'read',
  description: `Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments, converted/resized when necessary. For text files, output is truncated to ${DEFAULT_MAX_LINES} lines or ${DEFAULT_MAX_BYTES / 1024}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.`,
  parameters: Type.Object(
    {
      path: Type.String({
        minLength: 1,
        description: 'Path to the file to read (relative or absolute)',
      }),
      offset: Type.Optional(
        Type.Integer({ minimum: 1, description: 'Line number to start reading from (1-indexed)' }),
      ),
      limit: Type.Optional(
        Type.Integer({ minimum: 1, description: 'Maximum number of lines to read' }),
      ),
    },
    { additionalProperties: false },
  ),
  constrainedSampling: { type: 'json_schema', strict: 'prefer' },
} satisfies Tool;

// Strict provider schemas represent omitted optional arguments as null.
const optionalLine = z.preprocess(
  (value) => (value === null ? undefined : value),
  z.number().int().positive().optional(),
);
const argumentsSchema = z.strictObject({
  path: z.string().min(1),
  offset: optionalLine,
  limit: optionalLine,
});

export const executeRead: AgentTool['execute'] = async (id, args, { cwd, signal, model }) => {
  try {
    throwIfAborted(signal);
    const parsed = argumentsSchema.safeParse(args);
    if (!parsed.success) throw new Error(`Invalid read arguments: ${parsed.error.message}`);
    const { path, offset, limit } = parsed.data;
    const absolutePath = await resolveReadPath(path, cwd);
    throwIfAborted(signal);
    await access(absolutePath, constants.R_OK);
    throwIfAborted(signal);
    const buffer = await readFile(absolutePath, { signal });
    throwIfAborted(signal);
    const image = detectImage(buffer);
    if (image !== null) {
      const processed = await processImage(
        buffer,
        image,
        signal,
        model?.inputLimits?.images?.resize,
      );
      throwIfAborted(signal);
      const note =
        `Read image file [${processed.image.mimeType}]\n${processed.hints.join('\n')}`.trimEnd();
      const result = toolResult(
        'read',
        id,
        model && !model.input.includes('image')
          ? `${note}\n[Current model does not support images. The image will be omitted from this request.]`
          : note,
      );
      result.content.push(processed.image);
      return result;
    }
    const text = buffer.toString('utf8');
    const allLines = text.split('\n');
    const startLine = (offset ?? 1) - 1;
    const startLineDisplay = startLine + 1;
    if (startLine >= allLines.length)
      throw new Error(`Offset ${offset} is beyond end of file (${allLines.length} lines total)`);
    const endLine =
      limit === undefined ? allLines.length : Math.min(startLine + limit, allLines.length);
    const selected = allLines.slice(startLine, endLine).join('\n');
    const truncation = truncateHead(selected);
    let output = truncation.content;
    if (truncation.firstLineExceedsLimit) {
      const firstLineSize = formatSize(Buffer.byteLength(allLines[startLine] ?? '', 'utf8'));
      // Unlike the upstream unquoted example, quote filenames to avoid accidental shell expansion.
      const quotedPath = `'${absolutePath.replace(/'/g, "'\\''")}'`;
      output = `[Line ${startLineDisplay} is ${firstLineSize}, exceeds ${formatSize(DEFAULT_MAX_BYTES)} limit. Use bash: sed -n '${startLineDisplay}p' ${quotedPath} | head -c ${DEFAULT_MAX_BYTES}]`;
    } else if (truncation.truncated) {
      const endLineDisplay = startLineDisplay + truncation.outputLines - 1;
      const size =
        truncation.truncatedBy === 'bytes' ? ` (${formatSize(DEFAULT_MAX_BYTES)} limit)` : '';
      output += `\n\n[Showing lines ${startLineDisplay}-${endLineDisplay} of ${allLines.length}${size}. Use offset=${endLineDisplay + 1} to continue.]`;
    } else if (limit !== undefined && endLine < allLines.length) {
      output += `\n\n[${allLines.length - endLine} more lines in file. Use offset=${endLine + 1} to continue.]`;
    }
    throwIfAborted(signal);
    return toolResult(
      'read',
      id,
      output,
      false,
      truncation.truncated ? { truncation: { ...truncation } } : undefined,
    );
  } catch (error) {
    return toolResult('read', id, errorText(error), true);
  }
};
