import assert from 'node:assert/strict';
import { it } from 'node:test';
import {
  exampleConfig,
  exampleDeepseekConfig,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { nextModel, nextThinking, resumedConfig } from './selection';

it('cycles configured thinking names without sending aliases as native levels', () => {
  const models = testDeepseekModels();
  const next = nextThinking(exampleDeepseekConfig, models);
  assert.equal(next.thinkingLevel, 'Extreme');
  assert.equal(nextThinking(next, models).thinkingLevel, 'Deep');
  assert.equal(nextThinking(exampleConfig, testModels()).thinkingLevel, 'off');
});
it('cycles across providers, wraps, and chooses a valid thinking name for the target', () => {
  const models = testModels();
  models.providers.custom = testDeepseekModels().providers.custom as NonNullable<
    typeof models.providers.custom
  >;
  const next = nextModel(exampleConfig, models);
  assert.equal(next.defaultProvider, 'custom');
  assert.equal(next.thinkingLevel, 'Deep');
  assert.equal(nextModel(next, models).defaultProvider, 'openai');
  assert.equal(nextModel(next, models).thinkingLevel, 'off');
  assert.deepEqual(nextModel(exampleConfig, testModels()), exampleConfig);
});

it('keeps a resumed selection that configuration still offers', () => {
  const resumed = resumedConfig(
    { provider: 'custom', model: 'deepseek-flash', thinkingLevel: 'Extreme' },
    exampleConfig,
    testDeepseekModels(),
  );

  assert.equal(resumed.defaultProvider, 'custom');
  assert.equal(resumed.defaultModel, 'deepseek-flash');
  assert.equal(resumed.thinkingLevel, 'Extreme');
});
it('falls back to the first level a resumed model still accepts', () => {
  const models = testDeepseekModels();
  const provider = models.providers.custom;
  assert.ok(provider);
  const model = provider.models[0];
  assert.ok(model);
  model.thinkingLevelMap = { Quick: 'low', Deepest: 'max' };

  const resumed = resumedConfig(
    { provider: 'custom', model: 'deepseek-flash', thinkingLevel: 'Deep' },
    exampleConfig,
    models,
  );

  assert.equal(resumed.defaultModel, 'deepseek-flash');
  assert.equal(resumed.thinkingLevel, 'Quick');
});
it('hides thinking when a resumed model has no configured name to offer', () => {
  const resumed = resumedConfig(
    { provider: 'openai', model: 'gpt-4.1', thinkingLevel: 'Deep' },
    exampleDeepseekConfig,
    testModels(),
  );

  assert.equal(resumed.thinkingLevel, 'off');
});
it('falls back to the current configuration when the provider or model is gone', () => {
  const missingModel = resumedConfig(
    { provider: 'custom', model: 'removed', thinkingLevel: 'Deep' },
    exampleConfig,
    testDeepseekModels(),
  );
  assert.deepEqual(missingModel, exampleConfig);

  const missingProvider = resumedConfig(
    { provider: 'removed', model: 'deepseek-flash', thinkingLevel: 'Deep' },
    exampleConfig,
    testDeepseekModels(),
  );
  assert.deepEqual(missingProvider, exampleConfig);
});
