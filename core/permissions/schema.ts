import { z } from 'zod';

export const permissionActionSchema = z.enum(['allow', 'ask', 'deny']);
const ruleSchema = z.union([
  permissionActionSchema,
  z.strictObject({ action: z.literal('deny'), reason: z.string().optional() }),
]);
export const permissionSchema = z
  .record(
    z.string().min(1),
    z.union([permissionActionSchema, z.record(z.string().min(1), ruleSchema)]),
  )
  .default({ '*': 'ask' })
  .superRefine((policy, ctx) => {
    if (typeof policy['*'] === 'object') {
      ctx.addIssue({ code: 'custom', path: ['*'], message: 'Fallback must be allow, ask or deny' });
    }
  });
export type PermissionPolicy = z.infer<typeof permissionSchema>;
export type PermissionAction = z.infer<typeof permissionActionSchema>;
export type PermissionDecision = 'allow_once' | 'allow_session' | 'deny';

export interface PermissionResponse {
  decision: PermissionDecision;
  reason?: string;
}

export interface PermissionRequest {
  id: string;
  tool: string;
  surface?: string;
  input: string;
  rules: string[];
  command?: string;
  fullCommand?: string;
  sessionScope?: 'rules' | 'request';
}
