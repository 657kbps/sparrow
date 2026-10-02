// Adapted from pi-coding-agent 0.99.2, core/tools/bash.ts; see ../PI-LICENSE.
import type { Tool, ToolResultMessage } from '@earendil-works/pi-ai';
import { Type } from '@earendil-works/pi-ai';
import { DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, formatSize } from '../truncate';
import { createLocalBashOperations } from './operations';
import type { OutputSnapshot } from './output-accumulator';
import { OutputAccumulator } from './output-accumulator';
import { getShellEnv } from './shell';

const STRUCTURED_OUTPUT_MAX_BYTES = 1024 * 1024;
const bashSchema = Type.Object({
  command: Type.String({ description: 'Shell command to execute' }),
  timeout: Type.Optional(
    Type.Number({ description: 'Timeout in seconds (optional, no default timeout)' }),
  ),
});

type BashToolOutput = {
  output: string;
  truncated: boolean;
  full_output_path?: string;
  exit_code: number;
  wall_time_seconds: number;
};
type BashToolResult = {
  content: ToolResultMessage['content'];
  details?: ToolResultMessage['details'];
  structuredContent?: BashToolOutput;
  isError?: boolean;
};

/** The upstream execution/output logic, excluding pi session, renderer and live-update interfaces. */
export function createBashTool(cwd: string) {
  const ops = createLocalBashOperations();
  return {
    name: 'bash',
    description: `Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last ${DEFAULT_MAX_LINES} lines or ${DEFAULT_MAX_BYTES / 1024}KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.`,
    parameters: bashSchema,
    constrainedSampling: {
      type: 'json_schema',
      strict: 'prefer',
    } satisfies Tool['constrainedSampling'],
    async execute(
      _toolCallId: string,
      { command, timeout }: { command: string; timeout?: number },
      signal: AbortSignal,
    ): Promise<BashToolResult> {
      const output = new OutputAccumulator({ tempFilePrefix: 'pi-bash' });
      let acceptingOutput = true;
      const handleData = (data: Buffer) => {
        if (acceptingOutput) output.append(data);
      };
      const finishOutput = async () => {
        acceptingOutput = false;
        output.finish();
        const snapshot = output.snapshot({ persistIfTruncated: true });
        await output.closeTempFile();
        return snapshot;
      };
      const formatOutput = (snapshot: OutputSnapshot, emptyText = '(no output)') => {
        const truncation = snapshot.truncation;
        let text = snapshot.content || emptyText;
        let details: ToolResultMessage['details'] | null = null;
        if (truncation.truncated) {
          details = {
            truncation: { ...truncation },
            ...(snapshot.fullOutputPath === undefined
              ? {}
              : { fullOutputPath: snapshot.fullOutputPath }),
          };
          const startLine = truncation.totalLines - truncation.outputLines + 1;
          const endLine = truncation.totalLines;
          if (truncation.lastLinePartial) {
            const lastLineSize = formatSize(output.getLastLineBytes());
            text += `\n\n[Showing last ${formatSize(truncation.outputBytes)} of line ${endLine} (line is ${lastLineSize}). Full output: ${snapshot.fullOutputPath}]`;
          } else if (truncation.truncatedBy === 'lines') {
            text += `\n\n[Showing lines ${startLine}-${endLine} of ${truncation.totalLines}. Full output: ${snapshot.fullOutputPath}]`;
          } else {
            text += `\n\n[Showing lines ${startLine}-${endLine} of ${truncation.totalLines} (${formatSize(DEFAULT_MAX_BYTES)} limit). Full output: ${snapshot.fullOutputPath}]`;
          }
        }
        return { text, details };
      };
      const appendStatus = (text: string, status: string) =>
        `${text ? `${text}\n\n` : ''}${status}`;
      const startedAt = performance.now();
      let exitCode: number | null;
      try {
        const result = await ops.exec(command, cwd, {
          onData: handleData,
          signal,
          ...(timeout === undefined ? {} : { timeout }),
          env: getShellEnv(),
        });
        exitCode = result.exitCode;
      } catch (error) {
        const snapshot = await finishOutput();
        const { text } = formatOutput(snapshot, '');
        if (error instanceof Error && error.message === 'aborted')
          throw new Error(appendStatus(text, 'Command aborted'));
        if (error instanceof Error && error.message.startsWith('timeout:')) {
          throw new Error(
            appendStatus(text, `Command timed out after ${error.message.split(':')[1]} seconds`),
          );
        }
        throw error;
      }
      const snapshot = await finishOutput();
      const { text: outputText, details } = formatOutput(snapshot);
      if (exitCode === null)
        throw new Error(appendStatus(outputText, 'Command terminated without an exit code'));
      const wallTimeSeconds = Math.round((performance.now() - startedAt) / 100) / 10;
      const fullOutput = await output.readFullOutput(STRUCTURED_OUTPUT_MAX_BYTES);
      const structuredContent: BashToolOutput = {
        output: fullOutput.content,
        truncated: fullOutput.truncated,
        ...(fullOutput.truncated && snapshot.fullOutputPath
          ? { full_output_path: snapshot.fullOutputPath }
          : {}),
        exit_code: exitCode,
        wall_time_seconds: wallTimeSeconds,
      };
      return {
        content: [
          {
            type: 'text',
            text:
              exitCode !== 0
                ? appendStatus(outputText, `Command exited with code ${exitCode}`)
                : outputText,
          },
        ],
        ...(details === null ? {} : { details }),
        structuredContent,
        ...(exitCode !== 0 ? { isError: true } : {}),
      };
    },
  };
}
