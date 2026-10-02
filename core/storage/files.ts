import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, open, rename } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

export function isMissingFile(error: unknown): boolean {
  return error instanceof Error && 'code' in error && error.code === 'ENOENT';
}

/** A unique trash directory prevents rename from silently overwriting recoverable files. */
export async function moveToTrash(file: string): Promise<void> {
  const trash = path.join(os.homedir(), '.local/share/Trash/files');
  await mkdir(trash, { recursive: true });
  const directory = await mkdtemp(path.join(trash, 'sparrow-'));
  const destination = path.join(directory, path.basename(file));
  try {
    await rename(file, destination);
  } catch (error) {
    if (!(error instanceof Error && 'code' in error && error.code === 'EXDEV')) throw error;
    // The checkout/cache may live on another filesystem. mv preserves move semantics without rm.
    await promisify(execFile)('mv', ['--', file, destination]);
  }
}

/** Publish a private file atomically; preserve failed staging files in trash, not beside live data. */
export async function writeAtomic(file: string, contents: string): Promise<void> {
  const temporary = path.join(path.dirname(file), `.${path.basename(file)}.${randomUUID()}.tmp`);
  const handle = await open(temporary, 'wx', 0o600);

  try {
    try {
      await handle.writeFile(contents);
    } finally {
      await handle.close();
    }
    await rename(temporary, file);
  } catch (error) {
    try {
      await moveToTrash(temporary);
    } catch (cleanupError) {
      throw new AggregateError(
        [error, cleanupError],
        'Atomic write failed; staging file could not be moved to trash',
        { cause: error },
      );
    }
    throw error;
  }
}
