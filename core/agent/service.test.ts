import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import type { AgentState } from '../protocol/state';
import { exampleConfig, testModels } from '../testing/support';
import type { ActiveAgent, AgentFactory, AgentInitialization } from './service';
import { AgentService } from './service';

class StubAgent implements ActiveAgent {
  busy = false;
  cancellations = 0;
  prompts: string[] = [];
  config = structuredClone(exampleConfig);
  modelCycles = 0;
  thinkingCycles = 0;
  constructor(private readonly id = 'session') {}
  state(): AgentState {
    return {
      sessionId: this.id,
      cwd: process.cwd(),
      revision: 0,
      busy: this.busy,
      items: [],
      modelName: 'Test',
      thinkingLevel: 'off',
      contextWindow: 1000,
      contextTokens: 0,
      error: null,
    };
  }
  configuration() {
    return structuredClone(this.config);
  }
  cycleModel() {
    this.modelCycles++;
    this.config.defaultModel = 'next';
  }
  cycleThinking() {
    this.thinkingCycles++;
  }
  async listSessions() {
    return [];
  }
  prompt(text: string) {
    this.prompts.push(text);
    this.busy = true;
  }
  async cancel() {
    this.cancellations++;
    this.busy = false;
  }
}
function options(resume = true): AgentInitialization {
  return {
    config: structuredClone(exampleConfig),
    models: testModels(),
    cwd: process.cwd(),
    sessionDir: '/test/sessions',
    resume,
  };
}
function service(factory: AgentFactory): AgentService {
  return new AgentService(factory, async (resume) => options(resume));
}

describe('single-session application service', () => {
  it('delegates live selection, inherits it in new sessions and resumes only the requested ID', async () => {
    const calls: AgentInitialization[] = [];
    const old = new StubAgent('original');
    let next: StubAgent = old;
    const app = service(async (params) => {
      calls.push(params);
      return next;
    });
    await app.initialize(false);
    app.prompt('running');
    app.cycleModel();
    app.cycleThinking();
    assert.equal(old.modelCycles, 1);
    assert.equal(old.thinkingCycles, 1);
    await assert.rejects(app.resumeSession('requested'), /active operation/);
    await app.cancel();
    assert.deepEqual(await app.listSessions(), []);
    next = new StubAgent('fresh');
    const cancellations = old.cancellations;
    await app.newSession();
    assert.equal(old.cancellations, cancellations + 1, 'flush the old session before replacing it');
    assert.equal(calls[1]?.config.defaultModel, 'next');
    assert.equal(calls[1]?.inheritSelection, true);
    next = new StubAgent('restored');
    assert.equal((await app.resumeSession('requested')).sessionId, 'restored');
    assert.equal(calls[2]?.sessionId, 'requested');
    assert.equal(calls[2]?.resume, true);
    assert.equal(calls[2]?.inheritSelection, undefined);
    await app.close();
  });
  it('requires initialization and forwards prompt/cancel without transport dependencies', async () => {
    const agent = new StubAgent();
    const app = service(async () => agent);
    assert.throws(() => app.state(), /Initialize/);
    assert.throws(() => app.prompt('hello'), /Initialize/);
    await assert.rejects(app.cancel(), /Initialize/);
    await assert.rejects(app.newSession(), /Initialize/);
    await app.initialize(true);
    assert.equal(app.prompt('hello').busy, true);
    assert.deepEqual(agent.prompts, ['hello']);
    assert.equal((await app.cancel()).busy, false);
    assert.equal(agent.cancellations, 1);
    await assert.rejects(app.initialize(true), /already initialized/);
    await app.close();
  });
  it('uses core-owned configuration for new sessions but always disables resume', async () => {
    const calls: AgentInitialization[] = [];
    const app = service(async (params) => {
      calls.push(params);
      return new StubAgent(String(calls.length));
    });
    assert.equal((await app.initialize(true)).sessionId, '1');
    assert.equal((await app.newSession()).sessionId, '2');
    assert.deepEqual(calls, [options(), { ...options(false), inheritSelection: true }]);
    await app.close();
  });
  it('rejects overlapping initialization and prompts while the factory is pending', async () => {
    const pending = Promise.withResolvers<ActiveAgent>();
    const app = service(() => pending.promise);
    const initialization = app.initialize(true);
    await assert.rejects(app.initialize(true), /already initialized/);
    await assert.rejects(app.newSession(), /active operation/);
    assert.throws(() => app.prompt('hello'), /initialization/);
    pending.resolve(new StubAgent());
    await initialization;
    app.prompt('working');
    await assert.rejects(app.newSession(), /active operation/);
    await app.close();
  });
  it('also guards configuration loading against overlapping operations and shutdown', async () => {
    const settings = Promise.withResolvers<AgentInitialization>();
    const agent = new StubAgent();
    let loads = 0;
    const app = new AgentService(
      async () => agent,
      () => {
        loads++;
        return settings.promise;
      },
    );
    const initialization = assert.rejects(app.initialize(false), /shutting down/);
    await assert.rejects(app.initialize(false), /already initialized/);
    assert.throws(() => app.prompt('hello'), /initialization/);
    const closing = app.close();
    settings.resolve(options(false));
    await initialization;
    await closing;
    assert.equal(loads, 1);
    assert.equal(agent.cancellations, 1);
  });
  it('allows retry after loader/factory failure and preserves the old session after reset failure', async () => {
    let fail = true;
    const agent = new StubAgent('original');
    const app = service(async () => {
      if (fail) throw new Error('factory failed');
      return agent;
    });
    await assert.rejects(app.initialize(true), /factory failed/);
    fail = false;
    await app.initialize(true);
    fail = true;
    await assert.rejects(app.newSession(), /factory failed/);
    assert.equal(app.state().sessionId, 'original');
    assert.equal(app.prompt('still works').busy, true);
    await app.close();
    let loadingFails = true;
    const other = new AgentService(
      async () => new StubAgent(),
      async (resume) => {
        if (loadingFails) throw new Error('invalid config');
        return options(resume);
      },
    );
    await assert.rejects(other.initialize(false), /invalid config/);
    loadingFails = false;
    await other.initialize(false);
    await other.close();
  });
  it('waits for initialization during shutdown and cancels the agent created in flight', async () => {
    const pending = Promise.withResolvers<ActiveAgent>();
    const agent = new StubAgent();
    const app = service(() => pending.promise);
    const initialization = assert.rejects(app.initialize(true), /shutting down/);
    let stopped = false;
    const closing = app.close();
    assert.equal(app.close(), closing);
    void closing.then(() => {
      stopped = true;
    });
    await Promise.resolve();
    assert.equal(stopped, false);
    pending.resolve(agent);
    await initialization;
    await closing;
    assert.equal(agent.cancellations, 1);
    assert.throws(() => app.state(), /shutting down/);
    await assert.rejects(app.initialize(true), /shutting down/);
    await assert.rejects(app.newSession(), /shutting down/);
  });
  it('also cancels replacement sessions created during shutdown', async () => {
    const pending = Promise.withResolvers<ActiveAgent>();
    const old = new StubAgent('old');
    const next = new StubAgent('next');
    let calls = 0;
    const app = service(async () => (++calls === 1 ? old : pending.promise));
    await app.initialize(true);
    const replacing = assert.rejects(app.newSession(), /shutting down/);
    const closing = app.close();
    pending.resolve(next);
    await replacing;
    await closing;
    assert.equal(next.cancellations, 1);
  });
  it('keeps the current session when flushing it fails before replacement', async () => {
    const agent = new StubAgent('original');
    let calls = 0;
    const app = service(async () => {
      calls++;
      return agent;
    });
    await app.initialize(false);
    agent.cancel = async () => {
      throw new Error('snapshot write failed');
    };
    await assert.rejects(app.newSession(), /snapshot write failed/);
    assert.equal(app.state().sessionId, 'original');
    assert.equal(calls, 1);
    agent.cancel = async () => {};
    await app.close();
  });

  it('finishes shutdown even if a pending factory fails', async () => {
    const pending = Promise.withResolvers<ActiveAgent>();
    const app = service(() => pending.promise);
    const initialization = assert.rejects(app.initialize(true), /factory failed/);
    const closing = app.close();
    pending.reject(new Error('factory failed'));
    await initialization;
    await closing;
  });
});
