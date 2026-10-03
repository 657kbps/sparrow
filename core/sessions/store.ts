import { createHash } from 'node:crypto';
import { mkdir, readdir, readFile, stat } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { log } from '../logging/logger';
import type { SessionSummary } from '../protocol/state';
import { isMissingFile, writeAtomic } from '../storage/files';
import type { Session, SessionRepository } from './schema';
import { sessionSchema, validateProjection } from './schema';

const INDEX_FILE = 'index.json';
const indexSchema = z.strictObject({
  version: z.literal(1),
  titles: z.record(z.uuid(), z.string()),
});

/** Session names come from the first user message; the rest of the transcript is irrelevant. */
function sessionTitle(session: Session): string {
  const first = session.messages.find((message) => message.role === 'user');
  if (first?.role !== 'user') return 'New session';
  const text =
    typeof first.content === 'string'
      ? first.content
      : first.content
          .filter((part) => part.type === 'text')
          .map((part) => part.text)
          .join('\n');
  return text.trim() || 'New session';
}

/** One atomic snapshot per session; a small pointer selects the latest for this directory. */
export class SessionStore implements SessionRepository {
  private readonly directory: string;
  private writes: Promise<void> = Promise.resolve();
  /** Persisted titles are hints, not proof that a snapshot is still valid. */
  private titles: Map<string, string> | null = null;
  /** Only reuse validation performed by this process for an unchanged file. */
  private readonly validated = new Map<string, string>();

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
      if (isMissingFile(error)) return [];
      throw error;
    }
    const titles = await this.readTitles();
    const sessions: SessionSummary[] = [];
    const present = new Set<string>();
    let changed = false;
    for (const file of files) {
      const id = file.endsWith('.json') ? file.slice(0, -5) : '';
      if (!z.uuid().safeParse(id).success) continue;
      present.add(id);
      try {
        const metadata = await stat(path.join(this.directory, file), { bigint: true });
        // Inode and ctime also detect atomic replacements and edits with restored mtime.
        const fingerprint = [
          metadata.dev,
          metadata.ino,
          metadata.size,
          metadata.mtimeNs,
          metadata.ctimeNs,
        ].join(':');
        let title = titles.get(id);
        if (title === undefined || this.validated.get(id) !== fingerprint) {
          const session = await this.load(id);
          if (session === null) continue;
          title = sessionTitle(session);
          if (titles.get(id) !== title) {
            titles.set(id, title);
            changed = true;
          }
          this.validated.set(id, fingerprint);
        }
        sessions.push({ id, title, updatedAt: Number(metadata.mtimeNs) / 1_000_000 });
      } catch (error) {
        this.validated.delete(id);
        log('warn', 'Skipping unreadable session in catalog', { sessionId: id, error });
      }
    }
    for (const id of titles.keys()) {
      if (!present.has(id)) {
        titles.delete(id);
        changed = true;
      }
    }
    for (const id of this.validated.keys()) {
      if (!present.has(id)) this.validated.delete(id);
    }
    if (changed) await this.writeTitles(titles);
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
      if (requestedId === undefined && isMissingFile(error)) return null;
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
    // Capture at submission, before any await: callers may continue mutating the live session.
    const snapshot = sessionSchema.parse(structuredClone(session));
    validateProjection(snapshot);
    if (snapshot.cwd !== this.cwd) throw new Error('Session working directory does not match');

    const pending = this.writes.then(() => this.persist(snapshot));
    // A failed save must not poison later writes; each caller still receives its own failure.
    this.writes = pending.catch(() => {});
    await pending;
  }

  private async persist(session: Session): Promise<void> {
    await mkdir(this.directory, { recursive: true, mode: 0o700 });
    await writeAtomic(
      path.join(this.directory, `${session.id}.json`),
      `${JSON.stringify(session)}\n`,
    );
    await writeAtomic(path.join(this.directory, 'latest.json'), `${JSON.stringify(session.id)}\n`);
    await this.rememberTitle(session);
  }

  /** The title only changes when the first user message appears, so later saves skip the write. */
  private async rememberTitle(session: Session): Promise<void> {
    const titles = await this.readTitles();
    const title = sessionTitle(session);
    if (titles.get(session.id) === title) return;
    titles.set(session.id, title);
    await this.writeTitles(titles);
  }

  private async readTitles(): Promise<Map<string, string>> {
    if (this.titles !== null) return this.titles;
    try {
      const parsed = indexSchema.parse(
        JSON.parse(await readFile(path.join(this.directory, INDEX_FILE), 'utf8')),
      );
      this.titles = new Map(Object.entries(parsed.titles));
    } catch (error) {
      if (!isMissingFile(error)) log('warn', 'Rebuilding unreadable session index', { error });
      this.titles = new Map();
    }
    return this.titles;
  }

  private async writeTitles(titles: Map<string, string>): Promise<void> {
    try {
      await writeAtomic(
        path.join(this.directory, INDEX_FILE),
        `${JSON.stringify({ version: 1, titles: Object.fromEntries(titles) })}\n`,
      );
    } catch (error) {
      // The index is optional; listing can validate snapshots and derive their titles.
      log('warn', 'Cannot write session index', { error });
    }
  }
}
