import { randomUUID } from 'node:crypto';
import { closeSync, mkdirSync, openSync, writeSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { Logger } from 'pino';
import pino from 'pino';

export type LogLevel = 'debug' | 'info' | 'warn' | 'error';
export type LogFields = Record<string, unknown>;
export type Log = (level: LogLevel, message: string, fields?: LogFields) => void;

const secrets = new Set<string>();
const sensitiveKeys = new Set([
  'apikey',
  'token',
  'authorization',
  'password',
  'secret',
  'credentials',
  'cookie',
  'setcookie',
  'config',
  'models',
  'headers',
  'prompt',
  'command',
  'output',
  'content',
  'arguments',
  'body',
  'messages',
  'items',
  'state',
  'params',
  'payload',
]);

function isSensitiveKey(key: string): boolean {
  const normalized = key.replace(/[_-]/g, '').toLowerCase();
  return sensitiveKeys.has(normalized) || /(?:apikey|token|password|secret)$/.test(normalized);
}

let active: FileLogger | null = null;

export function registerSecret(value: string): void {
  if (value) secrets.add(value);
}

export function redactText(text: string): string {
  for (const secret of [...secrets].sort((left, right) => right.length - left.length)) {
    text = text.split(secret).join('[REDACTED]');
  }
  return text.toWellFormed();
}

function sanitize(value: unknown, depth = 0): unknown {
  if (depth > 8) return '[depth limit]';
  if (typeof value === 'string') return redactText(value).slice(0, 4096).toWellFormed();
  if (typeof value === 'bigint') return String(value);
  if (value instanceof Error) {
    return sanitize(
      {
        name: value.name,
        message: value.message,
        stack: value.stack,
        ...('code' in value ? { code: value.code } : {}),
        ...(value.cause instanceof Error
          ? {
              cause: {
                name: value.cause.name,
                ...('code' in value.cause ? { code: value.cause.code } : {}),
              },
            }
          : {}),
      },
      depth + 1,
    );
  }
  if (Array.isArray(value)) return value.slice(0, 64).map((entry) => sanitize(entry, depth + 1));
  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value)
        .slice(0, 64)
        .map(([key, entry]) => [
          key,
          isSensitiveKey(key) ? '[REDACTED]' : sanitize(entry, depth + 1),
        ]),
    );
  }
  return value;
}

/** Pino formats records; a synchronous file sink also preserves forced-exit diagnostics. */
export class FileLogger {
  readonly file: string;
  private readonly fd: number;
  private readonly logger: Logger;
  private failure: Error | null = null;
  private closed = false;

  constructor(directory: string, runId: string = randomUUID(), level: LogLevel = 'info') {
    mkdirSync(directory, { recursive: true, mode: 0o700 });
    this.file = path.join(directory, `core-${runId}-${process.pid}.jsonl`);
    this.fd = openSync(this.file, 'ax', 0o600);
    this.logger = pino(
      {
        level,
        base: { version: 1, component: 'core', pid: process.pid, runId },
        messageKey: 'message',
        timestamp: () => `,"timestampMs":${Date.now()}`,
        formatters: { level: (label) => ({ level: label }) },
      },
      {
        write: (line: string) => {
          try {
            const bytes = Buffer.from(line);
            let offset = 0;
            while (offset < bytes.length) {
              const written = writeSync(this.fd, bytes, offset, bytes.length - offset);
              if (written === 0) throw new Error('Log write made no progress');
              offset += written;
            }
          } catch (error) {
            this.failure ??= error instanceof Error ? error : new Error('Log write failed');
          }
        },
      },
    );
  }

  log: Log = (level, message, fields = {}) => {
    if (this.closed) return;
    try {
      this.logger[level]({ fields: sanitize(fields) }, redactText(message));
    } catch (error) {
      this.failure ??= error instanceof Error ? error : new Error('Log serialization failed');
    }
  };

  close(): void {
    if (this.closed) return;
    this.closed = true;
    closeSync(this.fd);
    if (this.failure !== null)
      throw new Error('Cannot write Sparrow log file', { cause: this.failure });
  }
}

export function initializeLogging(): string {
  const stateHome = process.env.XDG_STATE_HOME;
  const directory =
    process.env.SPARROW_LOG_DIR ??
    path.join(
      stateHome !== undefined && path.isAbsolute(stateHome)
        ? stateHome
        : path.join(os.homedir(), '.local/state'),
      'sparrow/logs',
    );
  if (!path.isAbsolute(directory)) throw new Error('SPARROW_LOG_DIR must be an absolute path');
  const level = process.env.SPARROW_LOG_LEVEL ?? 'info';
  if (!['debug', 'info', 'warn', 'error'].includes(level))
    throw new Error('Invalid SPARROW_LOG_LEVEL');
  const runId = process.env.SPARROW_RUN_ID ?? randomUUID();
  if (!/^[A-Za-z0-9-]{1,80}$/.test(runId)) throw new Error('Invalid SPARROW_RUN_ID');
  active = new FileLogger(directory, runId, level as LogLevel);
  return active.file;
}

/** Shared application entry point. Unit tests do not create global log files. */
export const log: Log = (level, message, fields) => active?.log(level, message, fields);

export function closeLogging(): void {
  active?.close();
  active = null;
}

/** CLI diagnostics are not routine logs; stdout remains reserved for the handshake. */
export function reportError(message: string, error?: unknown): void {
  log('error', message, error === undefined ? {} : { error });
  const detail = error instanceof Error ? `: ${redactText(error.message)}` : '';
  process.stderr.write(`${message}${detail}\n`);
}
