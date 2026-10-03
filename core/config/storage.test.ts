import assert from 'node:assert/strict';
import { readdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, it } from 'node:test';
import { defaultModels } from '../models/defaults';
import {
  exampleConfig,
  exampleModels,
  temporaryDirectory,
  testModels,
  writeSettings,
} from '../testing/support';
import { configSchema } from './schema';
import { loadSettings, migrate } from './storage';

describe('core-owned configuration files', () => {
  it('creates private templates and returns defaults and core-owned session paths', async (t) => {
    const home = await temporaryDirectory(t);
    const settings = await loadSettings(home);
    assert.deepEqual(settings.config, configSchema.parse({}));
    assert.deepEqual(settings.models, exampleModels);
    assert.deepEqual(defaultModels, exampleModels);
    assert.deepEqual(configSchema.parse({}).permission, { '*': 'ask' });
    assert.equal(settings.sessionDir, path.join(home, '.local/share/sparrow/sessions'));
    for (const file of ['config.json', 'models.json']) {
      assert.equal((await stat(path.join(home, '.config/sparrow', file))).mode & 0o777, 0o600);
    }
  });
  it('migrates unversioned documents without losing unknown fields and retains private backups', async (t) => {
    const home = await temporaryDirectory(t);
    await loadSettings(home);
    const directory = path.join(home, '.config/sparrow');
    const file = path.join(directory, 'config.json');
    const original = JSON.stringify({
      defaultProvider: 'deepseek',
      futureSetting: 42,
      agent: { requestTimeoutMs: 7500 },
    });
    await writeFile(file, original);
    const settings = await loadSettings(home);
    assert.equal(settings.config.agent.requestTimeoutMs, 7500);
    assert.equal(settings.config.compaction.keepRecentTokens, 20000);
    const migrated = JSON.parse(await readFile(file, 'utf8'));
    assert.equal(migrated.version, 1);
    assert.equal(migrated.futureSetting, 42);
    const backups = (await readdir(directory)).filter((name) =>
      name.startsWith('config.json.backup-'),
    );
    assert.equal(backups.length, 1);
    assert.equal(await readFile(path.join(directory, backups[0] ?? ''), 'utf8'), original);
    assert.equal((await stat(path.join(directory, backups[0] ?? ''))).mode & 0o777, 0o600);
    await loadSettings(home);
    assert.equal((await readdir(directory)).filter((name) => name.includes('backup-')).length, 1);
  });
  it('rejects malformed, invalid and future files without rewriting them or echoing secret JSON', async (t) => {
    const home = await temporaryDirectory(t);
    await loadSettings(home);
    const file = path.join(home, '.config/sparrow/config.json');
    for (const raw of [
      '{"version":999}',
      '{"version":-1}',
      '{"version":"1"}',
      '[]',
      '{"version":1,"agent":{"requestTimeoutMs":0}}',
      '{"apiKey":"never-log-this-key", broken}',
    ]) {
      await writeFile(file, raw);
      await assert.rejects(loadSettings(home), (error: unknown) => {
        assert.ok(error instanceof Error);
        assert.doesNotMatch(error.message, /never-log-this-key/);
        return true;
      });
      assert.equal(await readFile(file, 'utf8'), raw);
    }
  });
  it('validates both documents and their model relationship before migrating either file', async (t) => {
    const home = await temporaryDirectory(t);
    await loadSettings(home);
    const directory = path.join(home, '.config/sparrow');
    const file = path.join(directory, 'config.json');
    const original = '{"defaultModel":"missing-model","custom":true}';
    await writeFile(file, original);
    await assert.rejects(loadSettings(home), /provider\/model/);
    assert.equal(await readFile(file, 'utf8'), original);
    assert.ok(!(await readdir(directory)).some((name) => name.includes('backup-')));
  });
  it('does not resolve credentials until model creation and silently falls back to an available thinking level', async (t) => {
    const home = await temporaryDirectory(t);
    const models = structuredClone(exampleModels);
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.apiKey = '$MISSING_CONFIG_TEST_KEY';
    await writeSettings(home, exampleConfig, models);
    assert.equal(
      (await loadSettings(home)).models.providers.deepseek?.apiKey,
      '$MISSING_CONFIG_TEST_KEY',
    );

    // A non-reasoning model only offers off.
    const provider = models.providers.deepseek;
    assert.ok(provider);
    const model = provider.models[0];
    assert.ok(model);
    model.reasoning = false;
    const file = path.join(home, '.config/sparrow/config.json');
    await writeSettings(
      home,
      { ...exampleConfig, defaultThinkingLevel: 'high', modelThinkingLevels: {} },
      models,
    );
    const raw = await readFile(file, 'utf8');
    assert.equal((await loadSettings(home)).config.defaultThinkingLevel, 'off');
    assert.equal(
      await readFile(file, 'utf8'),
      raw,
      'the fallback only affects the loaded settings',
    );

    // A custom map exposes only its own names; the first one is used.
    model.reasoning = true;
    model.thinkingLevelMap = { Deep: 'high', Extreme: 'max' };
    await writeSettings(home, { ...exampleConfig, defaultThinkingLevel: 'high' }, models);
    assert.equal((await loadSettings(home)).config.defaultThinkingLevel, 'Deep');
  });
  it('applies per-model thinking defaults and silently falls back to an available name', async (t) => {
    const home = await temporaryDirectory(t);
    const models = testModels();
    assert.ok(models.providers.deepseek?.models[0]);
    models.providers.deepseek.models[0].thinkingLevelMap = { Deep: 'high', Extreme: 'max' };

    // The default for the configured model overrides the global thinking name.
    await writeSettings(
      home,
      {
        ...exampleConfig,
        defaultThinkingLevel: 'Deep',
        modelThinkingLevels: { 'deepseek/deepseek-flash': 'Extreme' },
      },
      models,
    );
    assert.equal((await loadSettings(home)).config.defaultThinkingLevel, 'Extreme');

    // An unavailable default keeps the current name when the model still offers it.
    await writeSettings(
      home,
      {
        ...exampleConfig,
        defaultThinkingLevel: 'Extreme',
        modelThinkingLevels: { 'deepseek/deepseek-flash': 'max' },
      },
      models,
    );
    assert.equal((await loadSettings(home)).config.defaultThinkingLevel, 'Extreme');

    // Neither is available: the first name the model exposes is used.
    await writeSettings(
      home,
      {
        ...exampleConfig,
        defaultThinkingLevel: 'missing',
        modelThinkingLevels: { 'deepseek/deepseek-flash': 'max' },
      },
      models,
    );
    assert.equal((await loadSettings(home)).config.defaultThinkingLevel, 'Deep');
  });
  it('loads an empty credential without blocking configuration or rewriting it', async (t) => {
    const home = await temporaryDirectory(t);
    const models = structuredClone(exampleModels);
    assert.ok(models.providers.deepseek);
    models.providers.deepseek.apiKey = '';
    await writeSettings(home, exampleConfig, models);
    const file = path.join(home, '.config/sparrow/models.json');
    const original = await readFile(file, 'utf8');

    const settings = await loadSettings(home);
    assert.equal(settings.models.providers.deepseek?.apiKey, '');
    assert.equal(await readFile(file, 'utf8'), original);
  });
  it('handles simultaneous template creation without overwriting existing configuration', async (t) => {
    const home = await temporaryDirectory(t);
    const settings = await Promise.all([loadSettings(home), loadSettings(home)]);
    assert.deepEqual(settings[0], settings[1]);
  });
  it('performs pure version transitions and rejects unsupported values', () => {
    const original = { future: true };
    assert.deepEqual(migrate(original), { value: { future: true, version: 1 }, changed: true });
    assert.deepEqual(original, { future: true });
    assert.equal(migrate({ version: 1 }).changed, false);
    for (const input of [
      [],
      null,
      { version: null },
      { version: -1 },
      { version: '1' },
      { version: 2 },
    ]) {
      assert.throws(() => migrate(input));
    }
  });
});
