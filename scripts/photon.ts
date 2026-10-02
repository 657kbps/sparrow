import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import type { Plugin } from 'esbuild';

/** Embed Photon's WASM so the CJS/SEA core does not need node_modules or a sidecar file. */
export function embeddedPhoton(): Plugin {
  const entry = createRequire(import.meta.url).resolve('@silvia-odwyer/photon-node');
  return {
    name: 'embedded-photon-wasm',
    setup(build) {
      build.onLoad({ filter: /[\\/]photon_rs\.js$/ }, async ({ path }) => {
        if (path !== entry) return null;
        const source = await readFile(path, 'utf8');
        const marker =
          "const path = require('path').join(__dirname, 'photon_rs_bg.wasm');\nconst bytes = require('fs').readFileSync(path);";
        if (source.split(marker).length !== 2)
          throw new Error(
            'Photon WASM loader changed; update the bundle adapter before packaging.',
          );
        const wasm = await readFile(join(dirname(path), 'photon_rs_bg.wasm'));
        return {
          contents: source.replace(
            marker,
            `const bytes = Buffer.from(${JSON.stringify(wasm.toString('base64'))}, 'base64');`,
          ),
          loader: 'js',
          resolveDir: dirname(path),
        };
      });
    },
  };
}

export async function imageLibraryLicenses(): Promise<string> {
  const require = createRequire(import.meta.url);
  const photon = dirname(require.resolve('@silvia-odwyer/photon-node'));
  const imageSize = dirname(dirname(require.resolve('image-size')));
  const [photonLicense, imageSizeLicense] = await Promise.all([
    readFile(join(photon, 'LICENSE.md'), 'utf8'),
    readFile(join(imageSize, 'LICENSE'), 'utf8'),
  ]);
  return `/*!\n@silvia-odwyer/photon-node 0.3.4\nModified by Sparrow: its WASM loader embeds the binary instead of reading a sidecar file.\n${photonLicense}\nimage-size 2.0.2\n${imageSizeLicense}\n*/`;
}
