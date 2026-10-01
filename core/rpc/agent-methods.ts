import { JSONRPCErrorCode, JSONRPCErrorException } from 'json-rpc-2.0';
import { z } from 'zod';
import type { AgentService } from '../agent/service';
import { log, redactText } from '../logging/logger';
import { PROTOCOL_VERSION } from '../protocol/state';
import type { RPCServer } from './server';

const initializationSchema = z.strictObject({
  protocolVersion: z.literal(PROTOCOL_VERSION),
  resume: z.boolean().default(false),
});
const promptSchema = z.object({ text: z.string().min(1).max(1_000_000) });

/** Validate the wire boundary and translate application errors into JSON-RPC errors. */
export function registerAgentRPC(rpc: RPCServer, service: AgentService): void {
  const addMethod = (name: string, method: (input: unknown) => unknown) => {
    rpc.addMethod(name, async (input: unknown) => {
      try {
        return await method(input);
      } catch (error) {
        log('warn', 'Agent RPC operation rejected', { method: name, error });
        if (error instanceof z.ZodError) {
          const details = error.issues
            .map((issue) => `${issue.path.join('.')}: ${issue.message}`)
            .join('; ');
          throw new JSONRPCErrorException(
            `Invalid params: ${details}`,
            JSONRPCErrorCode.InvalidParams,
          );
        }
        throw new JSONRPCErrorException(
          error instanceof Error ? redactText(error.message) : 'Operation failed',
          -32000,
        );
      }
    });
  };
  addMethod('agent.initialize', (input) =>
    service.initialize(initializationSchema.parse(input).resume),
  );
  addMethod('agent.state', () => service.state());
  addMethod('agent.prompt', (input) => service.prompt(promptSchema.parse(input).text));
  addMethod('agent.cancel', () => service.cancel());
  addMethod('session.new', () => service.newSession());
  addMethod('session.list', () => service.listSessions());
  addMethod('session.resume', (input) =>
    service.resumeSession(z.strictObject({ id: z.uuid() }).parse(input).id),
  );
  addMethod('model.cycle', () => service.cycleModel());
  addMethod('thinking.cycle', () => service.cycleThinking());
}
