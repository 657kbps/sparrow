import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import type { Plugin } from 'esbuild';
import { bashAssets } from '../core/permissions/bash-assets';

/** Embed both WASM binaries and select the Node/CJS binding for SEA builds. */
export function embeddedBash(): Plugin {
  const require = createRequire(import.meta.url);
  const assetsModule = fileURLToPath(
    new URL('../core/permissions/bash-assets.ts', import.meta.url),
  );
  return {
    name: 'embedded-bash-wasm',
    setup(build) {
      build.onResolve({ filter: /^web-tree-sitter$/ }, () => ({
        path: require.resolve('web-tree-sitter'),
      }));
      build.onLoad({ filter: /[\\/]bash-assets\.ts$/ }, async ({ path }) => {
        if (path !== assetsModule) return null;
        const { runtime, grammar } = await bashAssets();
        return {
          contents: `export async function bashAssets() {
            return {
              runtime: Buffer.from(${JSON.stringify(Buffer.from(runtime).toString('base64'))}, 'base64'),
              grammar: Buffer.from(${JSON.stringify(Buffer.from(grammar).toString('base64'))}, 'base64')
            };
          }`,
          loader: 'js',
        };
      });
    },
  };
}
