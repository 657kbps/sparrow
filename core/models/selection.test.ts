import assert from 'node:assert/strict';
import { it } from 'node:test';
import {
  exampleConfig,
  exampleDeepseekConfig,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { nextModel, nextThinking } from './selection';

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
