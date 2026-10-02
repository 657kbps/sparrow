// Adapted from pi-coding-agent; see PI-LICENSE.
import { realpath } from 'node:fs/promises';
import { resolve } from 'node:path';

const queues = new Map<string, Promise<void>>();
let registrationQueue = Promise.resolve();

async function queueKey(filePath: string): Promise<string> {
  const resolved = resolve(filePath);
  try {
    return await realpath(resolved);
  } catch (error) {
    if (
      error instanceof Error &&
      'code' in error &&
      (error.code === 'ENOENT' || error.code === 'ENOTDIR')
    )
      return resolved;
    throw error;
  }
}

/** Serialize write/edit for one file (including existing symlink aliases). */
export async function withFileMutationQueue<T>(filePath: string, fn: () => Promise<T>): Promise<T> {
  // Register in invocation order, even when realpath takes different amounts of time.
  const registration = registrationQueue.then(async () => {
    const key = await queueKey(filePath);
    const previous = queues.get(key) ?? Promise.resolve();
    const { promise, resolve: release } = Promise.withResolvers<void>();
    const current = previous.then(() => promise);
    queues.set(key, current);
    return { key, previous, current, release };
  });
  registrationQueue = registration.then(
    () => {},
    () => {},
  );
  const { key, previous, current, release } = await registration;
  await previous;
  try {
    return await fn();
  } finally {
    release();
    if (queues.get(key) === current) queues.delete(key);
  }
}

/** Check between awaits; never release the queue while a filesystem write is in flight. */
export function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error('Operation aborted');
}
