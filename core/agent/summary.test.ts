import assert from 'node:assert/strict';
import { it } from 'node:test';
import { resolveModel } from '../models/resolver';
import { assistant, exampleConfig, responseStream, testModels } from '../testing/support';
import { SUMMARY_SYSTEM } from './prompts';
import { serializeTranscript, summarize, summaryContext } from './summary';

it('serializes tool intent and bounded results without including redacted thinking', () => {
  const transcript = serializeTranscript([
    { role: 'user', content: 'Task', timestamp: 1 },
    assistant([
      { type: 'thinking', thinking: 'hidden reasoning', redacted: true },
      { type: 'toolCall', id: 'one', name: 'bash', arguments: { command: 'pwd' } },
    ]),
    {
      role: 'toolResult',
      toolCallId: 'one',
      toolName: 'bash',
      content: [{ type: 'text', text: 'x'.repeat(2100) }],
      isError: false,
      timestamp: 2,
    },
  ]);
  assert.match(transcript, /\[user\] Task/);
  assert.match(transcript, /\[Tool call one\] bash {"command":"pwd"}/);
  assert.match(transcript, /100 characters omitted/);
  assert.doesNotMatch(transcript, /hidden reasoning/);
});

it('summarizes image attachments as placeholders without leaking base64', () => {
  const data = Buffer.from('private image pixels').toString('base64');
  const transcript = serializeTranscript([
    {
      role: 'toolResult',
      toolCallId: 'read-image',
      toolName: 'read',
      isError: false,
      timestamp: 1,
      content: [
        { type: 'text', text: 'Read image file [image/png]' },
        { type: 'image', data, mimeType: 'image/png' },
      ],
    },
  ]);
  assert.match(transcript, /Read image file \[image\/png\]\n\[Image\]/);
  assert.ok(!transcript.includes(data));
});

it('builds summary context without mutating messages and rejects incomplete or empty summaries', async () => {
  const messages = [{ role: 'user' as const, content: 'quoted task', timestamp: 1 }];
  const context = summaryContext('Policy', 'Previous work', messages);
  assert.equal(context.systemPrompt, SUMMARY_SYSTEM);
  assert.match(JSON.stringify(context), /Policy.*Previous work.*quoted task/);
  assert.deepEqual(messages, [{ role: 'user', content: 'quoted task', timestamp: 1 }]);
  const connection = resolveModel(exampleConfig, testModels());
  for (const response of [assistant([], 'length'), assistant([{ type: 'text', text: '  ' }])]) {
    await assert.rejects(
      summarize(
        context,
        exampleConfig,
        connection,
        () => responseStream(response),
        new AbortController().signal,
      ),
    );
  }
});
