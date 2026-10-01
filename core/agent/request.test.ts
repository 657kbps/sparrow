import assert from 'node:assert/strict';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { withInitialTimeout } from './request';

it('keeps user cancellation effective after response headers and disposes the initial timer', async () => {
  const controller = new AbortController();
  const request = await withInitialTimeout(controller.signal, 10, async (request) => {
    request.responded();
    return request;
  });
  await setTimeout(30);
  assert.equal(request.signal.aborted, false);
  controller.abort();
  assert.equal(request.signal.aborted, true);
  assert.equal(request.timedOut, false);
});
it('disposes the initial deadline when an adapter fails synchronously', async () => {
  const state: { signal: AbortSignal | null } = { signal: null };
  await assert.rejects(
    withInitialTimeout(new AbortController().signal, 10, async (request) => {
      state.signal = request.signal;
      throw new Error('adapter failed');
    }),
    /adapter failed/,
  );
  await setTimeout(30);
  assert.equal(state.signal?.aborted, false);
});
