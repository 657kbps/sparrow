import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { Type } from '@earendil-works/pi-ai';
import type { AgentTool, ToolContext } from './registry';
import { ToolRegistry } from './registry';

const context: ToolContext = { cwd: process.cwd(), signal: new AbortController().signal };
function echoTool(): AgentTool {
  return {
    declaration: { name: 'echo', description: 'Test extension', parameters: Type.Object({}) },
    async execute(id, args) {
      return {
        role: 'toolResult',
        toolCallId: id,
        toolName: 'echo',
        content: [{ type: 'text', text: JSON.stringify(args) }],
        isError: false,
        timestamp: 1,
      };
    },
  };
}

describe('tool registry extension boundary', () => {
  it('registers an independent tool and forwards arguments and call identity', async () => {
    const tool = echoTool();
    const registry = new ToolRegistry([tool]);
    assert.deepEqual(registry.declarations(), [tool.declaration]);
    const result = await registry.execute('echo', 'call-1', { nested: [1, true] }, context);
    assert.equal(result.toolCallId, 'call-1');
    assert.equal(result.toolName, 'echo');
    assert.equal(result.isError, false);
    assert.deepEqual(result.content, [{ type: 'text', text: '{"nested":[1,true]}' }]);
  });
  it('rejects duplicate tools and converts unknown tools and executor failures to results', async () => {
    assert.throws(() => new ToolRegistry([echoTool(), echoTool()]), /Duplicate tool/);
    const tool = echoTool();
    tool.execute = async () => {
      throw new Error('executor failed');
    };
    const registry = new ToolRegistry([tool]);
    for (const [name, error] of [
      ['missing', 'Unknown tool'],
      ['echo', 'executor failed'],
    ]) {
      assert.ok(name && error);
      const result = await registry.execute(name, 'failed-call', {}, context);
      assert.equal(result.isError, true);
      assert.equal(result.toolName, name);
      assert.match(JSON.stringify(result.content), new RegExp(error));
    }
  });
  it('turns mismatched executor identities into a result for the original call', async () => {
    for (const changed of [{ toolCallId: 'wrong-call' }, { toolName: 'wrong-tool' }]) {
      const tool = echoTool();
      const execute = tool.execute;
      tool.execute = async (id, args, context) => ({
        ...(await execute(id, args, context)),
        ...changed,
      });
      const result = await new ToolRegistry([tool]).execute('echo', 'original', {}, context);
      assert.equal(result.isError, true);
      assert.equal(result.toolCallId, 'original');
      assert.equal(result.toolName, 'echo');
      assert.match(JSON.stringify(result.content), /mismatched call identity/);
    }
  });

  it('never invokes an executor when already cancelled', async () => {
    const tool = echoTool();
    let executed = false;
    tool.execute = async () => {
      executed = true;
      throw new Error('must not run');
    };
    const registry = new ToolRegistry([tool]);
    const result = await registry.execute(
      'echo',
      'cancelled',
      {},
      {
        ...context,
        signal: AbortSignal.abort(),
      },
    );
    assert.equal(result.isError, true);
    assert.match(JSON.stringify(result.content), /cancelled/);
    assert.equal(executed, false);
  });
});
