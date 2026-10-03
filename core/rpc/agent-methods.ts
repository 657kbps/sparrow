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
const promptSchema = z.strictObject({ text: z.string().min(1).max(1_000_000) });
const resumeSchema = z.strictObject({ id: z.uuid() });
const mcpServerSchema = z.strictObject({ server: z.string().min(1) });
const mcpEnabledSchema = mcpServerSchema.extend({ enabled: z.boolean() });
const emptySchema = z.strictObject({}).default({});
const permissionResponseSchema = z
  .strictObject({
    id: z.uuid(),
    decision: z.enum(['allow_once', 'allow_session', 'deny']),
    reason: z.string().trim().min(1).max(4000).optional(),
  })
  .superRefine((response, ctx) => {
    if (response.reason !== undefined && response.decision !== 'deny')
      ctx.addIssue({
        code: 'custom',
        path: ['reason'],
        message: 'Reasons require a deny decision',
      });
  });

function parseParams<T>(schema: z.ZodType<T>, input: unknown): T {
  const parsed = schema.safeParse(input);
  if (parsed.success) return parsed.data;

  const details = parsed.error.issues
    .map((issue) => `${issue.path.join('.')}: ${issue.message}`)
    .join('; ');
  throw new JSONRPCErrorException(`Invalid params: ${details}`, JSONRPCErrorCode.InvalidParams);
}

/** Parameter errors belong to the wire boundary; internal validation failures are operation errors. */
export function registerAgentRPC(rpc: RPCServer, service: AgentService): void {
  const addMethod = <T>(name: string, schema: z.ZodType<T>, method: (params: T) => unknown) => {
    rpc.addMethod(name, async (input: unknown) => {
      const params = parseParams(schema, input);
      try {
        return await method(params);
      } catch (error) {
        log('warn', 'Agent RPC operation rejected', { method: name, error });
        throw new JSONRPCErrorException(
          error instanceof Error ? redactText(error.message) : 'Operation failed',
          -32000,
        );
      }
    });
  };

  addMethod('agent.initialize', initializationSchema, (params) =>
    service.initialize(params.resume),
  );
  addMethod('agent.state', emptySchema, () => service.state());
  addMethod('agent.prompt', promptSchema, (params) => service.prompt(params.text));
  addMethod('agent.cancel', emptySchema, () => service.cancel());
  addMethod('permission.respond', permissionResponseSchema, (params) =>
    service.respondPermission(params.id, params.decision, params.reason),
  );
  addMethod('mcp.setEnabled', mcpEnabledSchema, (params) =>
    service.setMcpEnabled(params.server, params.enabled),
  );
  addMethod('mcp.discover', mcpServerSchema, (params) => service.discoverMcp(params.server));
  addMethod('session.new', emptySchema, () => service.newSession());
  addMethod('session.list', emptySchema, () => service.listSessions());
  addMethod('session.resume', resumeSchema, (params) => service.resumeSession(params.id));
  addMethod('model.cycle', emptySchema, () => service.cycleModel());
  addMethod('thinking.cycle', emptySchema, () => service.cycleThinking());
}
