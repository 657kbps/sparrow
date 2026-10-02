import assert from 'node:assert/strict';
import { it } from 'node:test';
import { getShellConfig, getShellEnv } from './shell';

it('inherits PATH and startup variables without depending on pi package directories', () => {
  const previous = process.env.PI_SESSION_ID;
  process.env.PI_SESSION_ID = 'parent-pi-session';
  try {
    const env = getShellEnv();
    assert.equal(env.PATH, process.env.PATH);
    assert.equal(env.BASH_ENV, process.env.BASH_ENV);
    for (const key of [
      'PI_SESSION_ID',
      'PI_SESSION_FILE',
      'PI_PROVIDER',
      'PI_MODEL',
      'PI_REASONING_LEVEL',
    ])
      assert.equal(env[key], undefined);
    assert.equal(process.env.PI_SESSION_ID, 'parent-pi-session');
    assert.notEqual(env, process.env);
  } finally {
    if (previous === undefined) delete process.env.PI_SESSION_ID;
    else process.env.PI_SESSION_ID = previous;
  }
});

it('discovers a local shell and reports an invalid explicit shell path', () => {
  const config = getShellConfig();
  assert.ok(config.shell);
  assert.ok(config.args.length > 0);
  assert.throws(
    () => getShellConfig('/sparrow/nonexistent-test-shell'),
    /Custom shell path not found/,
  );
});
