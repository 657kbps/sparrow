import assert from 'node:assert/strict';
import { it } from 'node:test';
import { systemPrompt } from './prompts';

it('includes the working directory and appends instructions only when provided', () => {
  const base = systemPrompt('/workspace/project', '');
  assert.match(base, /^You are Sparrow, a coding assistant\./);
  assert.match(base, /Work in \/workspace\/project\./);
  assert.match(base, /Use read to examine file contents instead of cat or sed/);
  assert.equal(systemPrompt('/workspace/project', 'Project policy'), `${base}\n\nProject policy`);
});
