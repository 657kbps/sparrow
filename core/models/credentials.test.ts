import assert from 'node:assert/strict';
import { it } from 'node:test';
import { resolveApiKey } from './credentials';

it('resolves literal and complete environment references without altering the environment', () => {
  const environment = { EXAMPLE_KEY: 'private-test-key' };
  // biome-ignore lint/suspicious/noTemplateCurlyInString: Literal environment-reference syntax.
  for (const reference of ['$EXAMPLE_KEY', '${EXAMPLE_KEY}']) {
    assert.equal(resolveApiKey(reference, environment), 'private-test-key');
  }
  assert.equal(resolveApiKey('literal-key', environment), 'literal-key');
  assert.deepEqual(environment, { EXAMPLE_KEY: 'private-test-key' });
});

it('rejects empty credentials, missing variables, commands and partial references', () => {
  // biome-ignore lint/suspicious/noTemplateCurlyInString: Literal environment-reference syntax.
  for (const reference of ['', '$MISSING', '${MISSING}', '!echo key', '$KEY/suffix', '${KEY']) {
    assert.throws(() => resolveApiKey(reference, {}));
  }
  assert.throws(() => resolveApiKey('$EMPTY', { EMPTY: '' }), /Missing API key/);
});
