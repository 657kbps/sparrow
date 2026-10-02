// Adapted from pi-coding-agent; see PI-LICENSE.
import { constants } from 'node:fs';
import { access } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** Paths follow pi's tool conventions: @ prefix, Unicode spaces, ~ and file URLs. */
export function resolveToCwd(input: string, cwd: string): string {
  let path = input.replace(/[\u00A0\u2000-\u200A\u202F\u205F\u3000]/g, ' ');
  if (path.startsWith('@')) path = path.slice(1);
  if (path === '~') path = homedir();
  else if (path.startsWith('~/')) path = join(homedir(), path.slice(2));
  if (path.startsWith('file://')) path = fileURLToPath(path);
  return resolve(cwd, path);
}

/** Read-only fallbacks for macOS screenshot spaces, Unicode composition and apostrophes. */
export async function resolveReadPath(input: string, cwd: string): Promise<string> {
  const resolved = resolveToCwd(input, cwd);
  const nfd = resolved.normalize('NFD');
  const candidates = [
    resolved,
    resolved.replace(/ (AM|PM)\./gi, '\u202F$1.'),
    nfd,
    resolved.replace(/'/g, '\u2019'),
    nfd.replace(/'/g, '\u2019'),
  ];
  for (const candidate of new Set(candidates)) {
    try {
      await access(candidate, constants.F_OK);
      return candidate;
    } catch {
      // Report the original path's filesystem error if no spelling exists.
    }
  }
  return resolved;
}
