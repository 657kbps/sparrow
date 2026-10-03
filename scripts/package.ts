import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream, createWriteStream } from 'node:fs';
import { chmod, copyFile, mkdir, mkdtemp, readFile, rename, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';
import { createGzip } from 'node:zlib';
import { build } from 'esbuild';
import { moveToTrash } from '../core/storage/files';
import { embeddedBash } from './bash';
import { embeddedPhoton, imageLibraryLicenses } from './photon';

const root = fileURLToPath(new URL('../', import.meta.url));

function run(command: string, args: string[], env = process.env): void {
  execFileSync(command, args, { cwd: root, env, stdio: 'inherit' });
}

export function assertMatchingVersions(nodeVersion: string, tuiVersion: string): void {
  if (nodeVersion !== tuiVersion) {
    throw new Error('package.json and Cargo.toml versions must match before packaging.');
  }
}

async function integrationLicenses(): Promise<string> {
  const require = createRequire(import.meta.url);
  const libraries = [
    [
      '@modelcontextprotocol/sdk',
      path.resolve(
        path.dirname(require.resolve('@modelcontextprotocol/sdk/client/index.js')),
        '../../..',
      ),
    ],
    ['web-tree-sitter', path.dirname(require.resolve('web-tree-sitter'))],
    ['tree-sitter-bash', path.dirname(require.resolve('tree-sitter-bash/package.json'))],
  ] as const;
  const notices = await Promise.all(
    libraries.map(async ([name, directory]) => {
      return `${name}\n${await readFile(path.join(directory, 'LICENSE'), 'utf8')}`;
    }),
  );
  return `/*!\n${notices.join('\n')}\n*/`;
}

export async function bundleCore(outfile: string): Promise<void> {
  await build({
    absWorkingDir: root,
    entryPoints: ['core/main.ts'],
    outfile,
    bundle: true,
    platform: 'node',
    target: 'node22',
    format: 'cjs',
    minify: true,
    plugins: [embeddedPhoton(), embeddedBash()],
    banner: { js: `${await imageLibraryLicenses()}\n${await integrationLicenses()}` },
  });
}

async function packageMetadata(): Promise<{ version: string; target: string }> {
  const manifest = JSON.parse(await readFile(path.join(root, 'package.json'), 'utf8'));
  const metadata = JSON.parse(
    execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], {
      cwd: root,
      encoding: 'utf8',
    }),
  );
  const tui = metadata.packages.find((item: { name: string }) => item.name === manifest.name);
  if (!tui) throw new Error('Cannot find the Sparrow Cargo package.');
  assertMatchingVersions(manifest.version, tui.version);
  return { version: manifest.version, target: path.join(metadata.target_directory, 'package') };
}

export async function buildCoreExecutable(
  work: string,
): Promise<{ binary: string; digest: string }> {
  const bundle = path.join(work, 'core.cjs');
  const blob = path.join(work, 'core.blob');
  const configuration = path.join(work, 'sea.json');
  await bundleCore(bundle);
  await writeFile(
    configuration,
    JSON.stringify({
      main: bundle,
      output: blob,
      disableExperimentalSEAWarning: true,
      useSnapshot: false,
      useCodeCache: false,
      execArgvExtension: 'none',
    }),
  );
  run(process.execPath, ['--experimental-sea-config', configuration]);

  const binary = path.join(work, 'sparrow-core');
  await copyFile(process.execPath, binary);
  await chmod(binary, 0o700);
  if (process.platform === 'darwin') run('codesign', ['--remove-signature', binary]);
  run(process.execPath, [
    path.join(root, 'node_modules/postject/dist/cli.js'),
    binary,
    'NODE_SEA_BLOB',
    blob,
    '--sentinel-fuse',
    'NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2',
    ...(process.platform === 'darwin' ? ['--macho-segment-name', 'NODE_SEA'] : []),
  ]);
  if (process.platform === 'darwin') run('codesign', ['--sign', '-', binary]);

  const digest = createHash('sha256')
    .update(await readFile(binary))
    .digest('hex');
  return { binary, digest };
}

/** The TUI embeds the gzip stream, so its address space never holds the raw 129 MB core. */
export async function archiveCore(source: string, destination: string): Promise<void> {
  await pipeline(
    createReadStream(source),
    createGzip({ level: 9 }),
    createWriteStream(destination, { mode: 0o600 }),
  );
}

export async function publishBinary(source: string, dist: string): Promise<string> {
  await mkdir(dist, { recursive: true });
  const output = path.join(dist, 'sparrow');
  // An exclusively-created directory prevents staging collisions and keeps failed publication recoverable.
  const staging = await mkdtemp(path.join(dist, '.sparrow-'));
  const binary = path.join(staging, 'sparrow');
  try {
    await copyFile(source, binary);
    await chmod(binary, 0o755);
    await rename(binary, output);
    return output;
  } finally {
    await moveToTrash(staging);
  }
}

async function main(): Promise<void> {
  if (process.platform !== 'linux' && process.platform !== 'darwin') {
    throw new Error('Single-file packaging currently supports Linux and macOS only.');
  }
  const metadata = await packageMetadata();
  // Independent build output keeps ordinary cargo run/test source-based.
  const work = await mkdtemp(path.join(os.homedir(), '.sparrow-package-'));
  try {
    const core = await buildCoreExecutable(work);
    const archive = path.join(work, 'core.gz');
    await archiveCore(core.binary, archive);
    run('cargo', ['build', '--release', '--locked', '--features', 'bundled-core'], {
      ...process.env,
      CARGO_TARGET_DIR: metadata.target,
      SPARROW_CORE_ARCHIVE: archive,
      SPARROW_CORE_SHA256: core.digest,
    });
    const output = await publishBinary(
      path.join(metadata.target, 'release/sparrow'),
      path.join(root, 'dist'),
    );
    console.log(
      `Packaged Sparrow ${metadata.version} (${process.platform}-${process.arch}): ${output}`,
    );
  } finally {
    await moveToTrash(work);
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  void main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
  });
}
