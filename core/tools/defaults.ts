import type { Config } from '../config/schema';
import { bashDeclaration, executeBash } from './bash';
import { ToolRegistry } from './registry';

export function createDefaultTools(config: Config): ToolRegistry {
  return new ToolRegistry([
    {
      declaration: bashDeclaration,
      execute: (id, args, context) => executeBash(id, args, { ...context, limits: config.bash }),
    },
  ]);
}
