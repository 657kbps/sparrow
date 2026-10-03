import assert from 'node:assert/strict';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { sessionSchema } from '../sessions/schema';
import { agentOptions, waitIdle } from '../testing/agent';
import { imageBytes } from '../testing/images';
import { assistant, MemoryStore, responseStream, temporaryDirectory } from '../testing/support';
import { Agent } from './agent';

it('declares and executes default write/edit/bash/read tools through the agent loop', async (t) => {
  const cwd = await temporaryDirectory(t);
  const store = new MemoryStore();
  let rounds = 0;
  const agent = await Agent.create(
    agentOptions({
      cwd,
      store,
      stream: (_connection, context) => {
        assert.deepEqual(
          context.tools?.map((tool) => tool.name),
          ['bash', 'write', 'edit', 'read'],
        );
        if (++rounds === 1) {
          return responseStream(
            assistant(
              [
                {
                  type: 'toolCall',
                  id: 'w',
                  name: 'write',
                  arguments: { path: 'nested/file', content: 'before' },
                },
                {
                  type: 'toolCall',
                  id: 'e',
                  name: 'edit',
                  arguments: {
                    path: 'nested/file',
                    edits: [{ oldText: 'before', newText: 'after' }],
                  },
                },
                {
                  type: 'toolCall',
                  id: 'b',
                  name: 'bash',
                  arguments: { command: 'head -c 5 nested/file', timeout: 1 },
                },
                { type: 'toolCall', id: 'r', name: 'read', arguments: { path: 'nested/file' } },
              ],
              'toolUse',
            ),
          );
        }
        const results = context.messages.filter((message) => message.role === 'toolResult');
        assert.deepEqual(
          results.map((result) => result.toolName),
          ['write', 'edit', 'bash', 'read'],
        );
        for (const result of results) assert.equal(result.isError, false);
        assert.deepEqual(results.at(-1)?.content, [{ type: 'text', text: 'after' }]);
        return responseStream(assistant([{ type: 'text', text: 'done' }]));
      },
    }),
  );
  agent.prompt('create and edit a file');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.equal(rounds, 2);
  assert.equal(await readFile(path.join(cwd, 'nested/file'), 'utf8'), 'after');
  const session = sessionSchema.parse(store.session);
  const edit = session.messages.find(
    (message) => message.role === 'toolResult' && message.toolName === 'edit',
  );
  assert.ok(edit?.role === 'toolResult');
  assert.match(JSON.stringify(edit.details), /firstChangedLine/);
  assert.deepEqual(
    agent
      .state()
      .items.filter((item) => item.kind === 'toolCall')
      .map((item) => item.status),
    ['success', 'success', 'success', 'success'],
  );
});

it('passes image results to the next model round, resumes them, and keeps base64 out of RPC state', async (t) => {
  const cwd = await temporaryDirectory(t);
  const bytes = imageBytes();
  await writeFile(path.join(cwd, 'image.png'), bytes);
  const store = new MemoryStore();
  let rounds = 0;
  const stream = () => responseStream(assistant([{ type: 'text', text: 'done' }]));
  const options = agentOptions({ cwd, store });
  assert.ok(options.models.providers.deepseek);
  for (const model of options.models.providers.deepseek.models) model.input = ['text', 'image'];
  const agent = await Agent.create({
    ...options,
    stream: (_connection, context) => {
      if (++rounds === 1) {
        return responseStream(
          assistant(
            [
              {
                type: 'toolCall',
                id: 'image-read',
                name: 'read',
                arguments: { path: 'image.png' },
              },
            ],
            'toolUse',
          ),
        );
      }
      const result = context.messages.find((message) => message.role === 'toolResult');
      assert.ok(result?.role === 'toolResult');
      assert.equal(result.isError, false);
      assert.deepEqual(result.content, [
        { type: 'text', text: 'Read image file [image/png]' },
        { type: 'image', data: bytes.toString('base64'), mimeType: 'image/png' },
      ]);
      return stream();
    },
  });
  agent.prompt('read the image');
  await waitIdle(agent);
  assert.equal(agent.state().error, null);
  assert.equal(rounds, 2);
  sessionSchema.parse(store.session);
  assert.ok(!JSON.stringify(agent.state()).includes(bytes.toString('base64')));
  const resumed = await Agent.create(
    agentOptions({
      cwd,
      store,
      resume: true,
      stream: (_connection, context) => {
        assert.ok(
          context.messages.some(
            (message) =>
              message.role === 'toolResult' &&
              message.content.some(
                (part) => part.type === 'image' && part.data === bytes.toString('base64'),
              ),
          ),
        );
        return stream();
      },
    }),
  );
  resumed.prompt('continue');
  await waitIdle(resumed);
  assert.equal(resumed.state().error, null);
});
