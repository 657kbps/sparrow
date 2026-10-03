import assert from 'node:assert/strict';
import { it } from 'node:test';
import { toolCommand } from './tool-command';

it('shows only paths for read/write/edit, including partial and invalid arguments', () => {
  for (const name of ['read', 'write', 'edit']) {
    const input = {
      path: 'config/中文 settings.json',
      content: 'PRIVATE',
      offset: 20,
      limit: 3,
      edits: [{ oldText: 'PRIVATE OLD', newText: 'PRIVATE NEW' }],
    };
    const original = structuredClone(input);
    assert.equal(toolCommand(name, input), input.path);
    assert.deepEqual(input, original);
    for (const path of [undefined, null, 12]) {
      assert.equal(toolCommand(name, { path, content: 'PRIVATE' }), '');
    }
  }
});

it('abbreviates every MCP operation without exposing detailed arguments', () => {
  for (const [input, expected] of [
    [{ search: 'read file', server: 'filesystem', limit: 10 }, 'search::read file'],
    [{ describe: 'filesystem:read_file' }, 'describe::filesystem:read_file'],
    [{ tool: 'filesystem:read_file', args: { path: '/PRIVATE' } }, 'tool::filesystem:read_file'],
    [{ connect: 'filesystem' }, 'connect::filesystem'],
    [{ server: 'filesystem' }, 'list::filesystem'],
    [{}, 'status::all'],
    [{ tool: '' }, 'tool::'],
    [{ tool: null, args: { token: 'PRIVATE' } }, 'tool::'],
    [{ describe: 12 }, 'describe::'],
  ] as [Record<string, unknown>, string][]) {
    const original = structuredClone(input);
    assert.equal(toolCommand('mcp', input), expected);
    assert.deepEqual(input, original);
  }
});

it('keeps bash commands and other tools unchanged', () => {
  assert.equal(
    toolCommand('bash', { command: "printf 'a  b'\npwd", timeout: 10 }),
    "printf 'a  b'\npwd",
  );
  assert.equal(toolCommand('custom', { value: true }), JSON.stringify({ value: true }, null, 2));
});
