import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { resolveModel } from '../models/resolver';
import { modelsSchema } from '../models/schema';
import {
  exampleConfig,
  exampleDeepseekConfig,
  exampleModels,
  testDeepseekModels,
  testModels,
} from '../testing/support';
import { configSchema } from './schema';

describe('configuration contract', () => {
  it('loads the documented examples and resolves a compatible model', () => {
    assert.deepEqual(exampleConfig.agent, { requestTimeoutMs: 120000 });
    assert.deepEqual(configSchema.parse({}).agent, { requestTimeoutMs: 120000 });
    const connection = resolveModel(exampleConfig, testModels());
    assert.equal(connection.model.api, 'openai-completions');
    assert.equal(connection.model.contextWindow, 1_047_576);
    assert.equal(connection.apiKey, 'test-key');
  });
  it('rejects future versions, invalid limits, duplicate models and non-HTTP endpoints', () => {
    assert.throws(() => configSchema.parse({ ...exampleConfig, version: 2 }));
    assert.throws(() => configSchema.parse({ ...exampleConfig, agent: { requestTimeoutMs: 0 } }));
    const models = structuredClone(exampleModels);
    const provider = models.providers.openai;
    assert.ok(provider);
    provider.baseUrl = 'file:///tmp/model';
    assert.throws(() => modelsSchema.parse(models));
    provider.baseUrl = 'http://localhost:8080/v1';
    assert.ok(provider.models[0]);
    provider.models.push(provider.models[0]);
    assert.throws(() => modelsSchema.parse(models));
  });
  it('omits bash limits from defaults and ignores the removed legacy configuration', () => {
    assert.equal('bash' in exampleConfig, false);
    assert.equal('bash' in configSchema.parse({}), false);
    const parsed = configSchema.parse({
      ...exampleConfig,
      bash: { timeoutMs: 1, maxOutputBytes: 1 },
    });
    assert.deepEqual(parsed, exampleConfig);
  });
  it('defers missing or malformed credentials to the request without exposing them', () => {
    // biome-ignore lint/suspicious/noTemplateCurlyInString: Literal environment-reference syntax.
    for (const apiKey of ['$SPARROW_MISSING_TEST_KEY', '${SPARROW_MISSING_TEST_KEY}']) {
      const models = testModels();
      assert.ok(models.providers.openai);
      models.providers.openai.apiKey = apiKey;
      const connection = resolveModel(exampleConfig, models);
      assert.equal(connection.apiKey, undefined);
      assert.match(connection.apiKeyError ?? '', /Missing API key environment variable/);
    }
    for (const apiKey of ['!echo secret', '$INVALID-REFERENCE']) {
      const models = testModels();
      assert.ok(models.providers.openai);
      models.providers.openai.apiKey = apiKey;
      const connection = resolveModel(exampleConfig, models);
      assert.match(connection.apiKeyError ?? '', /not supported|Invalid API key/);
    }
    const keyless = testModels();
    assert.ok(keyless.providers.openai);
    delete keyless.providers.openai.apiKey;
    const connection = resolveModel(exampleConfig, keyless);
    assert.equal(connection.apiKey, undefined);
    assert.equal(connection.apiKeyError, null);

    assert.throws(
      () => resolveModel({ ...exampleConfig, defaultModel: 'missing' }, testModels()),
      /not found/,
    );
    assert.throws(
      () => resolveModel({ ...exampleConfig, thinkingLevel: 'high' }, testModels()),
      /without reasoning/,
    );
  });
  it('supports custom thinking names, input metadata and model-level compatibility overrides', () => {
    const models = testDeepseekModels();
    const provider = models.providers.custom;
    assert.ok(provider);
    provider.compat = { supportsStore: true, supportsUsageInStreaming: false };
    const connection = resolveModel(exampleDeepseekConfig, models);
    assert.equal(connection.model.maxTokens, 384000);
    assert.deepEqual(connection.model.input, ['text', 'image']);
    assert.equal(connection.thinkingLevel, 'high');
    assert.deepEqual(
      connection.model.thinkingLevelMap,
      { max: 'max' },
      'only extended standard capabilities are forwarded, not display names',
    );
    assert.equal(
      connection.model.compat?.supportsStore,
      false,
      'model overrides provider defaults',
    );
    assert.equal(
      connection.model.compat?.supportsUsageInStreaming,
      false,
      'provider defaults are retained',
    );
    assert.equal(connection.model.compat?.requiresReasoningContentOnAssistantMessages, true);
    assert.equal(connection.model.compat?.thinkingFormat, 'deepseek');
    assert.equal(
      resolveModel({ ...exampleDeepseekConfig, thinkingLevel: 'Extreme' }, models).thinkingLevel,
      'max',
    );
    assert.throws(
      () => resolveModel({ ...exampleDeepseekConfig, thinkingLevel: 'missing' }, models),
      /Unknown thinking level/,
    );
    assert.throws(
      () => resolveModel({ ...exampleDeepseekConfig, thinkingLevel: 'high' }, models),
      /Unknown thinking level/,
    );
  });
  it('rejects null, invalid thinking values, empty names and unsupported compat options', () => {
    for (const thinkingLevelMap of [{ Deep: null }, { Deep: 'ultra' }, { '': 'high' }]) {
      const models = testDeepseekModels();
      const model = models.providers.custom?.models[0];
      assert.ok(model);
      assert.throws(() =>
        modelsSchema.parse({
          ...models,
          providers: {
            custom: { ...models.providers.custom, models: [{ ...model, thinkingLevelMap }] },
          },
        }),
      );
    }
    const models = testDeepseekModels();
    const provider = models.providers.custom;
    assert.ok(provider?.models[0]);
    assert.throws(() =>
      modelsSchema.parse({
        ...models,
        providers: {
          custom: {
            ...provider,
            models: [{ ...provider.models[0], compat: { supportsStroe: false } }],
          },
        },
      }),
    );
  });
  it('allows custom names resolving to off on non-reasoning models', () => {
    const models = testModels();
    const model = models.providers.openai?.models[0];
    assert.ok(model);
    model.thinkingLevelMap = { Disabled: 'off' };
    assert.equal(
      resolveModel({ ...exampleConfig, thinkingLevel: 'Disabled' }, models).thinkingLevel,
      'off',
    );
  });
  it('does not replace provider defaults with omitted model compatibility values', () => {
    const models = testModels();
    const provider = models.providers.openai;
    assert.ok(provider?.models[0]);
    provider.compat = { supportsStore: false, maxTokensField: 'max_tokens' };
    provider.models[0].compat = { supportsStore: undefined, supportsDeveloperRole: true };
    assert.deepEqual(resolveModel(exampleConfig, models).model.compat, {
      supportsStore: false,
      maxTokensField: 'max_tokens',
      supportsDeveloperRole: true,
    });
  });
  it('retains supported compatibility overrides', () => {
    const models = testModels();
    assert.ok(models.providers.openai);
    models.providers.openai.compat = { supportsStore: false, maxTokensField: 'max_tokens' };
    assert.deepEqual(resolveModel(exampleConfig, models).model.compat, {
      supportsStore: false,
      maxTokensField: 'max_tokens',
    });
  });
});
