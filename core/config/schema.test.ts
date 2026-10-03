import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { resolveModel } from '../models/resolver';
import { modelsSchema } from '../models/schema';
import { exampleConfig, exampleModels, testModels } from '../testing/support';
import { configSchema } from './schema';

describe('configuration contract', () => {
  it('loads the documented examples and resolves a compatible model', () => {
    assert.deepEqual(exampleConfig.agent, { requestTimeoutMs: 120000 });
    assert.deepEqual(configSchema.parse({}).agent, { requestTimeoutMs: 120000 });
    const connection = resolveModel(exampleConfig, testModels());
    assert.equal(connection.model.api, 'openai-completions');
    assert.equal(connection.model.contextWindow, 384000);
    assert.equal(connection.apiKey, 'test-key');
  });
  it('rejects future versions, invalid limits, duplicate models and non-HTTP endpoints', () => {
    assert.throws(() => configSchema.parse({ ...exampleConfig, version: 2 }));
    assert.throws(() => configSchema.parse({ ...exampleConfig, agent: { requestTimeoutMs: 0 } }));
    const models = structuredClone(exampleModels);
    const provider = models.providers.deepseek;
    assert.ok(provider);
    provider.baseUrl = 'file:///tmp/model';
    assert.throws(() => modelsSchema.parse(models));
    provider.baseUrl = 'http://localhost:8080/v1';
    assert.ok(provider.models[0]);
    provider.models.push(provider.models[0]);
    assert.throws(() => modelsSchema.parse(models));
  });
  it('omits removed limits from defaults and ignores their legacy configuration', () => {
    assert.equal('bash' in exampleConfig, false);
    assert.equal('bash' in configSchema.parse({}), false);
    assert.equal('ui' in exampleConfig, false);
    assert.equal('ui' in configSchema.parse({}), false);
    const parsed = configSchema.parse({
      ...exampleConfig,
      bash: { timeoutMs: 1, maxOutputBytes: 1 },
      ui: { thinkingMaxLines: 1, toolMaxLines: 1 },
    });
    assert.deepEqual(parsed, exampleConfig);
  });
  it('defers missing or malformed credentials to the request without exposing them', () => {
    // biome-ignore lint/suspicious/noTemplateCurlyInString: Literal environment-reference syntax.
    for (const apiKey of ['$SPARROW_MISSING_TEST_KEY', '${SPARROW_MISSING_TEST_KEY}']) {
      const models = testModels();
      assert.ok(models.providers.deepseek);
      models.providers.deepseek.apiKey = apiKey;
      const connection = resolveModel(exampleConfig, models);
      assert.equal(connection.apiKey, undefined);
      assert.match(connection.apiKeyError ?? '', /Missing API key environment variable/);
    }
    for (const apiKey of ['!echo secret', '$INVALID-REFERENCE']) {
      const models = testModels();
      assert.ok(models.providers.deepseek);
      models.providers.deepseek.apiKey = apiKey;
      const connection = resolveModel(exampleConfig, models);
      assert.match(connection.apiKeyError ?? '', /not supported|Invalid API key/);
    }
    const keyless = testModels();
    assert.ok(keyless.providers.deepseek);
    delete keyless.providers.deepseek.apiKey;
    const connection = resolveModel(exampleConfig, keyless);
    assert.equal(connection.apiKey, undefined);
    assert.equal(connection.apiKeyError, null);

    assert.throws(
      () => resolveModel({ ...exampleConfig, defaultModel: 'missing' }, testModels()),
      /not found/,
    );
    assert.equal(
      resolveModel({ ...exampleConfig, defaultThinkingLevel: 'high' }, testModels()).thinkingLevel,
      'high',
    );
  });
  it('supports custom thinking names, input metadata and model-level compatibility overrides', () => {
    const models = testModels();
    const provider = models.providers.deepseek;
    assert.ok(provider);
    const model = provider.models[0];
    assert.ok(model);
    model.thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    provider.compat = { supportsStore: true, supportsUsageInStreaming: false };
    const config = { ...exampleConfig, defaultThinkingLevel: 'Deep', modelThinkingLevels: {} };
    const connection = resolveModel(config, models);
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
      resolveModel({ ...config, defaultThinkingLevel: 'Extreme' }, models).thinkingLevel,
      'max',
    );
    assert.equal(
      resolveModel({ ...config, defaultThinkingLevel: 'missing' }, models).thinkingLevel,
      'high',
      'an unavailable display name falls back to the first configured name',
    );
    assert.equal(
      resolveModel({ ...config, defaultThinkingLevel: 'high' }, models).thinkingLevel,
      'high',
      'a standard level is not a display name when a map is configured',
    );
  });
  it('falls back instead of failing when configuration names an unavailable thinking level', () => {
    assert.equal(
      resolveModel({ ...exampleConfig, defaultThinkingLevel: 'bogus' }, testModels()).thinkingLevel,
      'off',
    );
    const models = testModels();
    const model = models.providers.deepseek?.models[0];
    assert.ok(model);
    model.thinkingLevelMap = { Quick: 'low', Deepest: 'max' };
    assert.equal(
      resolveModel({ ...exampleConfig, defaultThinkingLevel: 'Deep' }, models).thinkingLevel,
      'low',
    );
  });
  it('rejects null, invalid thinking values, empty names and unsupported compat options', () => {
    for (const thinkingLevelMap of [{ Deep: null }, { Deep: 'ultra' }, { '': 'high' }]) {
      const models = testModels();
      const model = models.providers.deepseek?.models[0];
      assert.ok(model);
      assert.throws(() =>
        modelsSchema.parse({
          ...models,
          providers: {
            deepseek: { ...models.providers.deepseek, models: [{ ...model, thinkingLevelMap }] },
          },
        }),
      );
    }
    const models = testModels();
    const provider = models.providers.deepseek;
    assert.ok(provider?.models[0]);
    assert.throws(() =>
      modelsSchema.parse({
        ...models,
        providers: {
          deepseek: {
            ...provider,
            models: [{ ...provider.models[0], compat: { supportsStroe: false } }],
          },
        },
      }),
    );
  });
  it('allows custom names resolving to off on non-reasoning models', () => {
    const models = testModels();
    const model = models.providers.deepseek?.models[0];
    assert.ok(model);
    model.reasoning = false;
    model.thinkingLevelMap = { Disabled: 'off' };
    assert.equal(
      resolveModel({ ...exampleConfig, defaultThinkingLevel: 'Disabled' }, models).thinkingLevel,
      'off',
    );
  });
  it('does not replace provider defaults with omitted model compatibility values', () => {
    const models = testModels();
    const provider = models.providers.deepseek;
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
    const provider = models.providers.deepseek;
    assert.ok(provider?.models[0]);
    delete provider.models[0].compat;
    provider.compat = { supportsStore: false, maxTokensField: 'max_tokens' };
    assert.deepEqual(resolveModel(exampleConfig, models).model.compat, {
      supportsStore: false,
      maxTokensField: 'max_tokens',
    });
  });
});
