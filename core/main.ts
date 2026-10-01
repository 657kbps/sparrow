import process from 'node:process';
import { parseServerOptions } from './cli-options';
import type { RPCServerOptions } from './rpc-server';
import { createRPCServer } from './rpc-server';
import { RPCServerLifecycle } from './rpc-server-lifecycle';

const main = async (): Promise<void> => {
  let options: RPCServerOptions;
  try {
    options = await parseServerOptions();
  } catch (error) {
    console.error('Invalid CLI options:', error instanceof Error ? error.message : error);
    process.exitCode = 2;
    return;
  }

  const rpc = createRPCServer(options);
  const lifecycle = new RPCServerLifecycle(rpc);
  await lifecycle.start();
};

void main().catch((error) => {
  console.error('Unexpected CLI error:', error);
  process.exitCode = 1;
});
