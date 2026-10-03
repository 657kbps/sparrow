import assert from 'node:assert/strict';
import { it } from 'node:test';
import { exampleConfig, testModels } from '../testing/support';
import { nextModel, nextThinking, resolvedThinking, resumedConfig } from './selection';

it('keeps an available configured thinking name and silently falls back otherwise', () => {
  assert.equal(resolvedThinking(exampleConfig, testModels()).defaultThinkingLevel, 'max');
  assert.equal(
    resolvedThinking({ ...exampleConfig, defaultThinkingLevel: 'high' }, testModels())
      .defaultThinkingLevel,
    'max',
  );
  assert.equal(
    resolvedThinking(
      { ...exampleConfig, defaultThinkingLevel: 'missing', modelThinkingLevels: {} },
      testModels(),
    ).defaultThinkingLevel,
    'off',
  );
  const models = testModels();
  assert.ok(models.providers.deepseek?.models[0]);
  const model = models.providers.deepseek.models[0];
  model.thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
  assert.equal(
    resolvedThinking(
      { ...exampleConfig, defaultThinkingLevel: 'missing', modelThinkingLevels: {} },
      models,
    ).defaultThinkingLevel,
    'Deep',
  );
});

it('applies a per-model default and silently falls back when the model does not offer it', () => {
  const models = testModels();
  assert.ok(models.providers.deepseek?.models[0]);
  const model = models.providers.deepseek.models[0];
  model.thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
  const configured = {
    ...exampleConfig,
    defaultThinkingLevel: 'Deep',
    modelThinkingLevels: { 'deepseek/deepseek-flash': 'Extreme' },
  };
  assert.equal(resolvedThinking(configured, models).defaultThinkingLevel, 'Extreme');

  const unavailable = {
    ...configured,
    defaultThinkingLevel: 'missing',
    modelThinkingLevels: { 'deepseek/deepseek-flash': 'max' },
  };
  assert.equal(resolvedThinking(unavailable, models).defaultThinkingLevel, 'Deep');
});

it('uses the target model default when cycling and falls back when it is unavailable', () => {
  const models = testModels();
  const xiaomi = models.providers.xiaomi?.models[0];
  assert.ok(xiaomi);
  assert.equal(nextModel(exampleConfig, models).defaultProvider, 'xiaomi');
  assert.equal(nextModel(exampleConfig, models).defaultThinkingLevel, 'high');

  xiaomi.reasoning = false;
  const unavailable = nextModel(exampleConfig, models);
  assert.equal(unavailable.defaultProvider, 'xiaomi');
  assert.equal(unavailable.defaultThinkingLevel, 'off');
});

it('uses the model default when a resumed thinking name is gone', () => {
  const resumed = resumedConfig(
    { provider: 'deepseek', model: 'deepseek-flash', thinkingLevel: 'gone' },
    { ...exampleConfig, modelThinkingLevels: { 'deepseek/deepseek-flash': 'high' } },
    testModels(),
  );
  assert.equal(resumed.defaultThinkingLevel, 'high');
});

it('cycles configured thinking names without sending aliases as native levels', () => {
  const models = testModels();
  assert.ok(models.providers.deepseek?.models[0]);
  const model = models.providers.deepseek.models[0];
  model.thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
  const config = { ...exampleConfig, defaultThinkingLevel: 'Deep', modelThinkingLevels: {} };
  const next = nextThinking(config, models);
  assert.equal(next.defaultThinkingLevel, 'Extreme');
  assert.equal(nextThinking(next, models).defaultThinkingLevel, 'Deep');
  assert.equal(
    nextThinking({ ...exampleConfig, defaultThinkingLevel: 'off' }, testModels())
      .defaultThinkingLevel,
    'minimal',
  );
});
it('cycles across providers, wraps, and chooses a valid thinking name for the target', () => {
  const models = testModels();
  const next = nextModel(exampleConfig, models);
  assert.equal(next.defaultProvider, 'xiaomi');
  assert.equal(next.defaultThinkingLevel, 'high');
  const wrapped = nextModel(next, models);
  assert.equal(wrapped.defaultProvider, 'deepseek');
  assert.equal(wrapped.defaultThinkingLevel, 'max');
});

it('keeps a resumed selection that configuration still offers', () => {
  const resumed = resumedConfig(
    { provider: 'xiaomi', model: 'mimo-v2.6-pro', thinkingLevel: 'high' },
    exampleConfig,
    testModels(),
  );

  assert.equal(resumed.defaultProvider, 'xiaomi');
  assert.equal(resumed.defaultModel, 'mimo-v2.6-pro');
  assert.equal(resumed.defaultThinkingLevel, 'high');
});
it('falls back to the first level a resumed model still accepts', () => {
  const models = testModels();
  const provider = models.providers.deepseek;
  assert.ok(provider);
  const model = provider.models[0];
  assert.ok(model);
  model.thinkingLevelMap = { Quick: 'low', Deepest: 'max' };

  const resumed = resumedConfig(
    { provider: 'deepseek', model: 'deepseek-flash', thinkingLevel: 'Deep' },
    exampleConfig,
    models,
  );

  assert.equal(resumed.defaultModel, 'deepseek-flash');
  assert.equal(resumed.defaultThinkingLevel, 'Quick');
});
it('hides thinking when a resumed model has no configured name to offer', () => {
  const models = testModels();
  assert.ok(models.providers.deepseek?.models[0]);
  models.providers.deepseek.models[0].reasoning = false;
  const resumed = resumedConfig(
    { provider: 'deepseek', model: 'deepseek-flash', thinkingLevel: 'high' },
    exampleConfig,
    models,
  );

  assert.equal(resumed.defaultThinkingLevel, 'off');
});
it('falls back to the current configuration when the provider or model is gone', () => {
  const missingModel = resumedConfig(
    { provider: 'deepseek', model: 'removed', thinkingLevel: 'max' },
    exampleConfig,
    testModels(),
  );
  assert.deepEqual(missingModel, exampleConfig);

  const missingProvider = resumedConfig(
    { provider: 'removed', model: 'deepseek-flash', thinkingLevel: 'max' },
    exampleConfig,
    testModels(),
  );
  assert.deepEqual(missingProvider, exampleConfig);
});
