import assert from 'node:assert/strict';
import { readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { temporaryDirectory } from '../testing/support';
import { FileLogger, registerSecret } from './logger';

describe('structured file logger', () => {
  it('writes private JSONL using the shared core/TUI record schema and level filter', async (t) => {
    const root = await temporaryDirectory(t);
    const logger = new FileLogger(path.join(root, 'logs'), 'test-run');
    logger.log('debug', 'hidden');
    logger.log('info', 'started', { sessionId: 'session', durationMs: 12 });
    logger.log('warn', 'warning');
    logger.close();
    const records = (await readFile(logger.file, 'utf8'))
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    assert.equal(records.length, 2);
    assert.deepEqual(records[0], {
      version: 1,
      component: 'core',
      pid: process.pid,
      runId: 'test-run',
      level: 'info',
      timestampMs: records[0].timestampMs,
      message: 'started',
      fields: { sessionId: 'session', durationMs: 12 },
    });
    assert.ok(Number.isSafeInteger(records[0].timestampMs));
    assert.equal((await stat(logger.file)).mode & 0o777, 0o600);
  });
  it('redacts nested credentials, registered secrets and conversation/tool payloads', async (t) => {
    const root = await temporaryDirectory(t);
    const logger = new FileLogger(root, 'redaction-test', 'debug');
    registerSecret('known-private-key');
    logger.log('error', 'Failure known-private-key', {
      apiKey: 'another-private-key',
      nested: { token: 'another-secret', Authorization: 'Bearer secret' },
      config: { apiKey: 'private configuration' },
      models: { private: true },
      prompt: 'private user request',
      command: 'private shell command',
      output: 'private output',
      error: new Error('remote rejected known-private-key'),
    });
    logger.close();
    const text = await readFile(logger.file, 'utf8');
    assert.doesNotMatch(
      text,
      /known-private-key|another-private-key|another-secret|Bearer secret|private user|private shell|private output/,
    );
    const record = JSON.parse(text);
    assert.equal(record.fields.nested.token, '[REDACTED]');
    assert.equal(record.fields.error.name, 'Error');
    assert.match(record.fields.error.stack, /remote rejected \[REDACTED\]/);
  });
  it('does not throw on circular metadata and does not write after closing', async (t) => {
    const root = await temporaryDirectory(t);
    const logger = new FileLogger(root, 'circular-test');
    const fields: Record<string, unknown> = {};
    fields.self = fields;
    assert.doesNotThrow(() => logger.log('info', 'circular', fields));
    logger.close();
    logger.log('error', 'after close');
    assert.equal((await readFile(logger.file, 'utf8')).trim().split('\n').length, 1);
  });
  it('fails visibly when the log path is not a writable directory', async (t) => {
    const root = await temporaryDirectory(t);
    const logger = new FileLogger(root, 'existing-file');
    logger.close();
    assert.throws(() => new FileLogger(logger.file), /EEXIST|ENOTDIR/);
  });
});
