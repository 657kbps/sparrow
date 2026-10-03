import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import path from 'node:path';

/** Replaced with embedded bytes when bundling the standalone core. */
export async function bashAssets(): Promise<{ runtime: Uint8Array; grammar: Uint8Array }> {
  const require = createRequire(import.meta.url);
  const [runtime, grammar] = await Promise.all([
    readFile(require.resolve('web-tree-sitter/web-tree-sitter.wasm')),
    readFile(
      path.join(
        path.dirname(require.resolve('tree-sitter-bash/package.json')),
        'tree-sitter-bash.wasm',
      ),
    ),
  ]);
  return { runtime, grammar };
}
