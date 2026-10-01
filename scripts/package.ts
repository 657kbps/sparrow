import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmod, copyFile, mkdir, mkdtemp, readFile, rename, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const root = fileURLToPath(new URL('../', import.meta.url));

function run(command: string, args: string[], env = process.env): void {
  execFileSync(command, args, { cwd: root, env, stdio: 'inherit' });
}

export function assertMatchingVersions(nodeVersion: string, tuiVersion: string): void {
  if (nodeVersion !== tuiVersion) {
    throw new Error('package.json and Cargo.toml versions must match before packaging.');
  }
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
  });
}

async function main(): Promise<void> {
  if (process.platform !== 'linux' && process.platform !== 'darwin') {
    throw new Error('Single-file packaging currently supports Linux and macOS only.');
  }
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
  // A separate Cargo target directory keeps ordinary cargo run/test builds source-based.
  const work = await mkdtemp(path.join(os.homedir(), '.sparrow-package-'));
  try {
    const bundle = path.join(work, 'core.cjs');
    await bundleCore(bundle);
    const blob = path.join(work, 'core.blob');
    const configuration = path.join(work, 'sea.json');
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
    const core = path.join(work, 'sparrow-core');
    await copyFile(process.execPath, core);
    await chmod(core, 0o700);
    if (process.platform === 'darwin') run('codesign', ['--remove-signature', core]);
    run(process.execPath, [
      path.join(root, 'node_modules/postject/dist/cli.js'),
      core,
      'NODE_SEA_BLOB',
      blob,
      '--sentinel-fuse',
      'NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2',
      ...(process.platform === 'darwin' ? ['--macho-segment-name', 'NODE_SEA'] : []),
    ]);
    if (process.platform === 'darwin') run('codesign', ['--sign', '-', core]);
    const digest = createHash('sha256')
      .update(await readFile(core))
      .digest('hex');
    const target = path.join(metadata.target_directory, 'package');
    run('cargo', ['build', '--release', '--locked', '--features', 'bundled-core'], {
      ...process.env,
      CARGO_TARGET_DIR: target,
      SPARROW_CORE_BINARY: core,
      SPARROW_CORE_SHA256: digest,
    });
    const dist = path.join(root, 'dist');
    await mkdir(dist, { recursive: true });
    const output = path.join(dist, 'sparrow');
    // Publish atomically so a failed build does not replace the previous release.
    const staged = path.join(dist, `.sparrow-${path.basename(work)}`);
    try {
      await copyFile(path.join(target, 'release/sparrow'), staged);
      await chmod(staged, 0o755);
      await rename(staged, output);
    } catch (error) {
      // Keep a failed publication recoverable together with the other build files.
      await rename(staged, path.join(work, 'sparrow')).catch(() => {});
      throw error;
    }
    console.log(
      `Packaged Sparrow ${manifest.version} (${process.platform}-${process.arch}): ${output}`,
    );
  } finally {
    // Keep temporary build files recoverable, consistently with project cleanup policy.
    const trash = path.join(os.homedir(), '.local/share/Trash/files');
    await mkdir(trash, { recursive: true });
    await rename(work, path.join(trash, path.basename(work)));
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  void main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 1;
  });
}
