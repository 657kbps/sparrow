import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import type { TestContext } from 'node:test';
import { describe, it } from 'node:test';
import { waitForChildProcess } from './child-process';
import { killProcessTree } from './shell';

function run(t: TestContext, command: string) {
  const child = spawn('bash', ['-c', command], {
    detached: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  t.after(() => {
    if (child.pid) killProcessTree(child.pid);
  });
  let output = '';
  child.stdout.on('data', (data) => {
    output += data;
  });
  return { child, output: () => output };
}

describe('pi child-process wait', { timeout: 5000 }, () => {
  it('drains normal output and retains the actual exit code', async (t) => {
    const process = run(t, 'printf done; exit 7');
    assert.equal(await waitForChildProcess(process.child), 7);
    assert.equal(process.output(), 'done');
  });

  it('does not hang on quiet inherited pipes after shell exit', async (t) => {
    const process = run(t, 'sleep 30 & printf done');
    assert.equal(await waitForChildProcess(process.child), 0);
    assert.equal(process.output(), 'done');
  });

  it('extends the idle wait while a descendant is still writing after shell exit', async (t) => {
    const process = run(t, '(for i in 1 2 3 4; do printf "$i"; sleep 0.06; done) & exit 0');
    assert.equal(await waitForChildProcess(process.child), 0);
    assert.equal(process.output(), '1234');
  });

  it('rejects spawn errors rather than waiting for an exit event', async () => {
    const child = spawn('/sparrow/nonexistent-test-shell', [], {
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    await assert.rejects(waitForChildProcess(child), { code: 'ENOENT' });
  });
});
