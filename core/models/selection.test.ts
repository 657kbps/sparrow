import assert from 'node:assert/strict';
import { it } from 'node:test';
import {
  exampleConfig,
  exampleDeepseekConfig,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { nextModel, nextThinking, resolvedThinking, resumedConfig } from './selection';

it('keeps an available configured thinking name and silently falls back otherwise', () => {
  assert.equal(resolvedThinking(exampleConfig, testModels()), exampleConfig);
  assert.equal(
    resolvedThinking({ ...exampleConfig, defaultThinkingLevel: 'high' }, testModels())
      .defaultThinkingLevel,
    'off',
  );
  const models = testDeepseekModels();
  assert.equal(
    resolvedThinking({ ...exampleDeepseekConfig, defaultThinkingLevel: 'missing' }, models)
      .defaultThinkingLevel,
    'Deep',
  );
});

it('applies a per-model default and silently falls back when the model does not offer it', () => {
  const models = testDeepseekModels();
  const configured = {
    ...exampleConfig,
    defaultProvider: 'custom',
    defaultModel: 'deepseek-flash',
    defaultThinkingLevel: 'Deep',
    modelThinkingLevels: { 'custom/deepseek-flash': 'Extreme' },
  };
  assert.equal(resolvedThinking(configured, models).defaultThinkingLevel, 'Extreme');

  const unavailable = {
    ...configured,
    defaultThinkingLevel: 'missing',
    modelThinkingLevels: { 'custom/deepseek-flash': 'max' },
  };
  assert.equal(resolvedThinking(unavailable, models).defaultThinkingLevel, 'Deep');
});

it('uses the target model default when cycling and falls back when it is unavailable', () => {
  const models = testModels();
  models.providers.custom = testDeepseekModels().providers.custom as NonNullable<
    typeof models.providers.custom
  >;
  const withDefault = {
    ...exampleConfig,
    modelThinkingLevels: { 'custom/deepseek-flash': 'Extreme' },
  };
  assert.equal(nextModel(withDefault, models).defaultThinkingLevel, 'Extreme');

  const unavailable = {
    ...exampleConfig,
    modelThinkingLevels: { 'custom/deepseek-flash': 'max' },
  };
  assert.equal(nextModel(unavailable, models).defaultThinkingLevel, 'Deep');
});

it('uses the model default when a resumed thinking name is gone', () => {
  const resumed = resumedConfig(
    { provider: 'custom', model: 'deepseek-flash', thinkingLevel: 'gone' },
    { ...exampleConfig, modelThinkingLevels: { 'custom/deepseek-flash': 'Extreme' } },
    testDeepseekModels(),
  );
  assert.equal(resumed.defaultThinkingLevel, 'Extreme');
});

it('cycles configured thinking names without sending aliases as native levels', () => {
  const models = testDeepseekModels();
  const next = nextThinking(exampleDeepseekConfig, models);
  assert.equal(next.defaultThinkingLevel, 'Extreme');
  assert.equal(nextThinking(next, models).defaultThinkingLevel, 'Deep');
  assert.equal(nextThinking(exampleConfig, testModels()).defaultThinkingLevel, 'off');
});
it('cycles across providers, wraps, and chooses a valid thinking name for the target', () => {
  const models = testModels();
  models.providers.custom = testDeepseekModels().providers.custom as NonNullable<
    typeof models.providers.custom
  >;
  const next = nextModel(exampleConfig, models);
  assert.equal(next.defaultProvider, 'custom');
  assert.equal(next.defaultThinkingLevel, 'Deep');
  assert.equal(nextModel(next, models).defaultProvider, 'openai');
  assert.equal(nextModel(next, models).defaultThinkingLevel, 'off');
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
  assert.equal(resumed.defaultThinkingLevel, 'Extreme');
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
  assert.equal(resumed.defaultThinkingLevel, 'Quick');
});
it('hides thinking when a resumed model has no configured name to offer', () => {
  const resumed = resumedConfig(
    { provider: 'openai', model: 'gpt-4.1', thinkingLevel: 'Deep' },
    exampleDeepseekConfig,
    testModels(),
  );

  assert.equal(resumed.defaultThinkingLevel, 'off');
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
