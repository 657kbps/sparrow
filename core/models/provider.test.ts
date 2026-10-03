import assert from 'node:assert/strict';
import { it } from 'node:test';
import { exampleConfig, testModels } from '../testing/support';
import { requestApiKey } from './provider';
import { resolveModel } from './resolver';
import { modelsSchema } from './schema';

it('uses the configured credential only when a request needs it', () => {
  assert.equal(requestApiKey(resolveModel(exampleConfig, testModels())), 'test-key');
});
it('treats an omitted credential as a keyless provider', () => {
  const models = testModels();
  assert.ok(models.providers.deepseek);
  delete models.providers.deepseek.apiKey;

  assert.equal(requestApiKey(resolveModel(exampleConfig, models)), 'unused');
});
it('reports an empty credential at request time instead of treating it as keyless', () => {
  const models = testModels();
  assert.ok(models.providers.deepseek);
  models.providers.deepseek.apiKey = '';

  const parsed = modelsSchema.parse(models);
  assert.equal(parsed.providers.deepseek?.apiKey, '');
  const connection = resolveModel(exampleConfig, parsed);
  assert.equal(connection.apiKey, undefined);
  assert.equal(connection.apiKeyError, 'API key cannot be empty');
  assert.throws(() => requestApiKey(connection), /API key cannot be empty/);
});
it('reports a missing credential at request time with its original message', () => {
  const models = testModels();
  const provider = models.providers.deepseek;
  assert.ok(provider);
  provider.apiKey = '$SPARROW_MISSING_PROVIDER_KEY';

  assert.throws(
    () => requestApiKey(resolveModel(exampleConfig, models)),
    /Missing API key environment variable/,
  );
});
