import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import type { Context, Message } from '@earendil-works/pi-ai';
import { AssistantMessageEventStream } from '@earendil-works/pi-ai/utils/event-stream';
import { agentOptions, waitIdle } from '../testing/agent';
import {
  assistant,
  exampleConfig,
  MemoryStore,
  responseStream,
  testModels,
} from '../testing/support';
import { Agent } from './agent';
import { findCut } from './compaction';
import { projectedMessages } from './context';

function setup() {
  const models = testModels();
  const model = models.providers.deepseek?.models[0];
  assert.ok(model);
  model.contextWindow = 6000;
  model.maxTokens = 1000;
  return {
    models,
    config: {
      ...exampleConfig,
      compaction: { enabled: true, reserveTokens: 1500, keepRecentTokens: 0 },
    },
  };
}
it('compacts projected context, preserves the complete transcript and resumes the summary', async () => {
  const store = new MemoryStore();
  const contexts: Context[] = [];
  let normal = 0;
  const settings = setup();
  const stream: NonNullable<ReturnType<typeof agentOptions>['stream']> = (
    _connection,
    context,
    request,
  ) => {
    contexts.push(structuredClone(context));
    if (context.systemPrompt?.startsWith('Summarize')) {
      assert.equal(request.cacheRetention, 'none');
      assert.equal(agent.state().contextTokens, 5020);
      assert.equal(agent.state().items.at(-1)?.status, 'compacting');
      assert.equal(agent.state().items.at(-1)?.text, 'Compacting context');
      assert.equal(store.session?.compactionNotices?.at(-1)?.status, 'compacting');
      return responseStream(
        assistant([
          {
            type: 'text',
            text: 'Goal: fix src/main.ts. Preserve the build command and previous decisions.',
          },
        ]),
      );
    }
    if (normal === 1) assert.equal(agent.state().contextTokens, 5020);
    const response = assistant([{ type: 'text', text: 'done' }]);
    response.usage.input = ++normal === 1 ? 5000 : 100;
    response.usage.totalTokens = response.usage.input + 20;
    return responseStream(response);
  };
  const agent = await Agent.create(
    agentOptions({ ...settings, store, stream, instructions: 'Keep files recoverable' }),
  );
  agent.prompt('Fix src/main.ts');
  await waitIdle(agent);
  agent.prompt('Run the tests');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.equal(store.session?.messages.length, 4);
  assert.equal(store.session?.compaction?.firstKeptIndex, 2);
  assert.match(JSON.stringify(contexts[1]), /src\/main.ts|Keep files recoverable/);
  assert.match(JSON.stringify(contexts[2]?.messages), /Previous conversation summary/);
  assert.deepEqual(
    agent.state().items.map((item) => [item.kind, item.text]),
    [
      ['user', 'Fix src/main.ts'],
      ['assistant', 'done'],
      ['user', 'Run the tests'],
      ['notice', 'Context compacted'],
      ['assistant', 'done'],
    ],
  );
  const notice = agent.state().items[3];
  assert.equal(notice?.status, 'compacted');
  assert.ok(notice?.startedAt);
  assert.ok((notice.finishedAt ?? 0) >= notice.startedAt);
  assert.equal(store.session?.compactionNotices?.[0]?.messageIndex, 3);
  assert.doesNotMatch(JSON.stringify(contexts), /Context compacted|Compacting context/);
  const resumed = await Agent.create(agentOptions({ ...settings, store, resume: true, stream }));
  assert.deepEqual(resumed.state().items, agent.state().items);
  resumed.prompt('Continue');
  await waitIdle(resumed);
  assert.match(JSON.stringify(contexts.at(-1)?.messages), /Previous conversation summary/);
  assert.doesNotMatch(contexts.at(-1)?.systemPrompt ?? '', /Keep files recoverable/);
});
it('leaves the previous projection untouched when summarization fails', async () => {
  const store = new MemoryStore();
  let count = 0;
  const settings = setup();
  const agent = await Agent.create(
    agentOptions({
      ...settings,
      store,
      stream: (_connection, context) => {
        if (context.systemPrompt?.startsWith('Summarize'))
          return responseStream({ ...assistant([], 'error'), errorMessage: 'summary failed' });
        const result = assistant([{ type: 'text', text: 'done' }]);
        result.usage.input = ++count === 1 ? 5000 : 100;
        result.usage.totalTokens = result.usage.input + 20;
        return responseStream(result);
      },
    }),
  );
  agent.prompt('First');
  await waitIdle(agent);
  agent.prompt('Second');
  await waitIdle(agent);
  assert.match(agent.state().error ?? '', /summary failed/);
  assert.equal(store.session?.compaction, undefined);
  assert.equal(store.session?.messages.length, 3);
  assert.equal(agent.state().items.at(-1)?.status, 'compactionError');
  assert.equal(agent.state().items.at(-1)?.text, 'Context compaction failed');
  assert.equal(store.session?.compactionNotices?.[0]?.status, 'compactionError');
});
it('retries one provider overflow after compaction and omits only the failed response from model input', async () => {
  const store = new MemoryStore();
  const contexts: Context[] = [];
  let normal = 0;
  const settings = setup();
  const agent = await Agent.create(
    agentOptions({
      ...settings,
      store,
      stream: (_connection, context) => {
        contexts.push(structuredClone(context));
        if (context.systemPrompt?.startsWith('Summarize'))
          return responseStream(assistant([{ type: 'text', text: 'Retain the task.' }]));
        normal++;
        return responseStream(
          normal === 2
            ? { ...assistant([], 'error'), errorMessage: 'maximum context length exceeded' }
            : assistant([{ type: 'text', text: 'done' }]),
        );
      },
    }),
  );
  agent.prompt('First');
  await waitIdle(agent);
  agent.prompt('Second');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.equal(normal, 3);
  assert.equal(store.session?.messages.length, 5);
  assert.equal(store.session?.omittedResponses?.length, 1);
  assert.ok(
    !contexts
      .at(-1)
      ?.messages.some((message) => message.role === 'assistant' && message.stopReason === 'error'),
  );
});
it('preserves the previous summary and retries after cancelling a partial summary, including on resume', {
  timeout: 5000,
}, async (t) => {
  const settings = setup();
  const store = new MemoryStore();
  const contexts: Context[] = [];
  let summaries = 0;
  let summarizing = false;
  const options = agentOptions({
    ...settings,
    store,
    stream: (_connection, context, request) => {
      contexts.push(structuredClone(context));
      if (context.systemPrompt?.startsWith('Summarize')) {
        if (++summaries !== 2)
          return responseStream(assistant([{ type: 'text', text: 'Complete summary' }]));
        summarizing = true;
        const stream = new AssistantMessageEventStream();
        const partial = assistant([
          { type: 'thinking', thinking: 'Unfinished summary reasoning' },
          { type: 'text', text: 'Unfinished summary' },
        ]);
        stream.push({ type: 'start', partial });
        request.signal?.addEventListener(
          'abort',
          () =>
            stream.push({
              type: 'error',
              reason: 'aborted',
              error: { ...partial, stopReason: 'aborted' },
            }),
          { once: true },
        );
        return stream;
      }
      const response = assistant([{ type: 'text', text: 'done' }]);
      response.usage.totalTokens = 5000;
      return responseStream(response);
    },
  });
  const agent = await Agent.create(options);
  t.after(() => agent.cancel());
  for (const prompt of ['First', 'Second']) {
    agent.prompt(prompt);
    await waitIdle(agent);
  }
  const previous = structuredClone(store.session?.compaction);
  assert.ok(previous);
  agent.prompt('Third');
  while (!summarizing) await setImmediate();
  const active = agent.state().items.at(-1);
  assert.equal(active?.kind, 'notice');
  assert.equal(active?.text, 'Compacting context');
  assert.equal(active?.status, 'compacting');
  assert.ok(active?.startedAt);
  assert.equal(active.finishedAt, undefined);
  await agent.cancel();
  assert.deepEqual(store.session?.compaction, previous);
  assert.equal(store.session?.messages.length, 5);
  assert.match(agent.state().error ?? '', /Compaction cancelled/);
  assert.deepEqual(
    agent
      .state()
      .items.filter((item) => item.kind === 'notice')
      .map((item) => item.text),
    ['Context compacted', 'Context compaction cancelled'],
  );
  assert.ok(!agent.state().items.some((item) => item.status === 'compacting'));
  assert.doesNotMatch(JSON.stringify(store.session), /Unfinished summary/);
  const interruptedHistory = structuredClone(store.session?.messages);

  const resumed = await Agent.create({ ...options, resume: true });
  assert.deepEqual(resumed.state().items, agent.state().items);
  t.after(() => resumed.cancel());
  for (const current of [agent, resumed]) {
    current.prompt('Continue');
    await waitIdle(current);
    assert.equal(current.state().error, null);
    assert.deepEqual(store.session?.messages.slice(0, 5), interruptedHistory);
    assert.equal(store.session?.compaction?.firstKeptIndex, 5);
    assert.equal(store.session?.compaction?.summary, 'Complete summary');
    assert.match(JSON.stringify(contexts.at(-1)?.messages), /Previous conversation summary/);
    assert.doesNotMatch(JSON.stringify(contexts), /Unfinished summary/);
  }
});
it('carries the previous summary forward and summarizes only the next raw span', async () => {
  const settings = setup();
  const store = new MemoryStore();
  const summaries: Context[] = [];
  const agent = await Agent.create(
    agentOptions({
      ...settings,
      store,
      stream: (_connection, context) => {
        if (context.systemPrompt?.startsWith('Summarize')) {
          summaries.push(structuredClone(context));
          return responseStream(assistant([{ type: 'text', text: `Summary ${summaries.length}` }]));
        }
        const response = assistant([{ type: 'text', text: 'done' }]);
        response.usage.totalTokens = 5000;
        return responseStream(response);
      },
    }),
  );
  for (const text of ['Unique first request', 'Unique second request', 'Third request']) {
    agent.prompt(text);
    await waitIdle(agent);
  }
  assert.equal(summaries.length, 2);
  assert.match(JSON.stringify(summaries[1]), /Summary 1/);
  assert.match(JSON.stringify(summaries[1]), /Unique second request/);
  assert.doesNotMatch(JSON.stringify(summaries[1]), /Unique first request/);
  assert.equal(store.session?.compaction?.firstKeptIndex, 4);
  assert.equal(store.session?.messages.length, 6);
  assert.deepEqual(
    store.session?.compactionNotices?.map((notice) => [notice.messageIndex, notice.status]),
    [
      [3, 'compacted'],
      [5, 'compacted'],
    ],
  );
  assert.deepEqual(
    agent.state().items.map((item) => item.text),
    [
      'Unique first request',
      'done',
      'Unique second request',
      'Context compacted',
      'done',
      'Third request',
      'Context compacted',
      'done',
    ],
  );
});
it('does not compact or retry when disabled', async () => {
  const settings = setup();
  const config = {
    ...settings.config,
    compaction: { ...settings.config.compaction, enabled: false },
  };
  let count = 0;
  const agent = await Agent.create(
    agentOptions({
      ...settings,
      config,
      stream: () => {
        count++;
        return responseStream({
          ...assistant([], 'error'),
          errorMessage: 'maximum context length exceeded',
        });
      },
    }),
  );
  agent.prompt('First');
  await waitIdle(agent);
  assert.equal(count, 1);
  assert.equal(agent.state().items.filter((item) => item.kind === 'notice').length, 0);
  assert.match(agent.state().error ?? '', /maximum context/);
});
it('keeps call/result pairs together and never uses a tool result as the boundary', () => {
  const messages: Message[] = [
    { role: 'user', content: 'old', timestamp: 1 },
    assistant([{ type: 'text', text: 'old' }]),
    { role: 'user', content: 'current', timestamp: 2 },
    assistant(
      [{ type: 'toolCall', id: 'a', name: 'bash', arguments: { command: 'pwd' } }],
      'toolUse',
    ),
    {
      role: 'toolResult',
      toolCallId: 'a',
      toolName: 'bash',
      content: [{ type: 'text', text: 'output' }],
      isError: false,
      timestamp: 3,
    },
  ];
  assert.equal(findCut(messages, 0, 0), 2);
  assert.equal(findCut(messages, 0, 1), 2);
  assert.equal(findCut(messages, 0, 100000), null);
  assert.equal(
    projectedMessages({
      version: 1,
      id: 'test',
      cwd: '.',
      provider: 'test',
      model: 'test',
      thinkingLevel: 'off',
      messages,
    }).length,
    5,
  );
});
