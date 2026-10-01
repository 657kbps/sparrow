import { createHash, randomUUID } from 'node:crypto';
import { mkdir, readdir, readFile, rename, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { log } from '../logging/logger';
import type { SessionSummary } from '../protocol/state';
import type { Session, SessionRepository } from './schema';
import { sessionSchema, validateProjection } from './schema';

/** One atomic snapshot per session; a small pointer selects the latest for this directory. */
export class SessionStore implements SessionRepository {
  private readonly directory: string;

  constructor(
    root: string,
    private readonly cwd: string,
  ) {
    this.directory = path.join(root, createHash('sha256').update(cwd).digest('hex').slice(0, 24));
  }

  async list(): Promise<SessionSummary[]> {
    let files: string[];
    try {
      files = await readdir(this.directory);
    } catch (error) {
      if (isMissing(error)) return [];
      throw error;
    }
    const sessions: SessionSummary[] = [];
    for (const file of files) {
      const id = file.endsWith('.json') ? file.slice(0, -5) : '';
      if (!z.uuid().safeParse(id).success) continue;
      try {
        const session = await this.load(id);
        if (session === null) continue;
        const first = session.messages.find((message) => message.role === 'user');
        const text =
          first?.role === 'user'
            ? typeof first.content === 'string'
              ? first.content
              : first.content
                  .filter((part) => part.type === 'text')
                  .map((part) => part.text)
                  .join('\n')
            : '';
        sessions.push({
          id,
          title: text.trim() || 'New session',
          updatedAt: (await stat(path.join(this.directory, file))).mtimeMs,
        });
      } catch (error) {
        log('warn', 'Skipping unreadable session in catalog', { sessionId: id, error });
      }
    }
    return sessions.sort(
      (left, right) => right.updatedAt - left.updatedAt || left.id.localeCompare(right.id),
    );
  }

  async load(requestedId?: string): Promise<Session | null> {
    let id: string;
    try {
      if (requestedId !== undefined) id = z.uuid().parse(requestedId);
      else
        id = z
          .uuid()
          .parse(JSON.parse(await readFile(path.join(this.directory, 'latest.json'), 'utf8')));
    } catch (error) {
      if (requestedId === undefined && isMissing(error)) return null;
      throw new Error('Cannot read latest session pointer; fix it or start without --resume', {
        cause: error,
      });
    }
    try {
      const session = sessionSchema.parse(
        JSON.parse(await readFile(path.join(this.directory, `${id}.json`), 'utf8')),
      );
      if (session.id !== id) throw new Error('Session ID does not match its filename');
      if (session.cwd !== this.cwd) throw new Error('Session working directory does not match');
      validateProjection(session);
      return session;
    } catch (error) {
      throw new Error('Cannot read saved session; fix it or start without --resume', {
        cause: error,
      });
    }
  }

  async save(session: Session): Promise<void> {
    sessionSchema.parse(session);
    validateProjection(session);
    if (session.cwd !== this.cwd) throw new Error('Session working directory does not match');
    await mkdir(this.directory, { recursive: true, mode: 0o700 });
    await this.atomicWrite(`${session.id}.json`, session);
    await this.atomicWrite('latest.json', session.id);
  }

  private async atomicWrite(name: string, value: unknown): Promise<void> {
    const temporary = path.join(this.directory, `.${name}.${randomUUID()}.tmp`);
    await writeFile(temporary, `${JSON.stringify(value)}\n`, { mode: 0o600, flag: 'wx' });
    await rename(temporary, path.join(this.directory, name));
  }
}

function isMissing(error: unknown): boolean {
  return error instanceof Error && 'code' in error && error.code === 'ENOENT';
}
