import { randomUUID } from 'node:crypto';
import process from 'node:process';
import { AgentService } from './agent/service';
import {
  closeLogging,
  initializeLogging,
  log,
  registerSecret,
  reportError,
} from './logging/logger';
import { PROTOCOL_VERSION } from './protocol/state';
import { registerAgentRPC } from './rpc/agent-methods';
import type { RPCServerOptions } from './rpc/server';
import { createRPCServer } from './rpc/server';
import { createAgent, initializationLoader } from './runtime/agent-factory';
import { RPCServerLifecycle } from './runtime/lifecycle';
import { parseServerOptions } from './runtime/options';

const main = async (): Promise<void> => {
  const logFile = initializeLogging();
  process.once('exit', () => {
    try {
      closeLogging();
    } catch {
      process.stderr.write(
        'Cannot write Sparrow log file. Check log directory permissions and free space.\n',
      );
      process.exitCode = 1;
    }
  });
  process.on('uncaughtExceptionMonitor', (error, origin) => {
    log('error', 'Unhandled core exception', { error, origin });
  });
  log('info', 'Core starting');
  let options: RPCServerOptions;
  try {
    options = await parseServerOptions();
  } catch (error) {
    reportError('Invalid CLI options', error);
    process.exitCode = 2;
    return;
  }

  const token = process.env.SPARROW_RPC_TOKEN ?? randomUUID();
  registerSecret(token);
  const rpc = createRPCServer({ ...options, authToken: token });
  const agent = new AgentService(createAgent, initializationLoader());
  registerAgentRPC(rpc, agent);
  const lifecycle = new RPCServerLifecycle(rpc, () => agent.close());
  const http = await lifecycle.start();
  if (http === null) return;
  const address = http.address();
  if (address !== null && typeof address !== 'string') {
    log('info', 'Core ready', { port: address.port, protocolVersion: PROTOCOL_VERSION });
    // A transport handshake, not a log record. Never write the token to the file logger.
    process.stdout.write(
      `${JSON.stringify({ type: 'ready', protocolVersion: PROTOCOL_VERSION, port: address.port, token, logFile })}\n`,
    );
  }
  if (process.env.SPARROW_MANAGED === '1') {
    process.stdin.on('end', () => {
      void lifecycle.shutdown('parent disconnected');
    });
    process.stdin.resume();
  }
};

void main().catch((error) => {
  reportError('Unexpected CLI error', error);
  process.exitCode = 1;
});
