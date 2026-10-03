import { bashDeclaration, executeBash } from './bash';
import { editDeclaration, executeEdit } from './edit';
import { executeRead, readDeclaration } from './read';
import type { AgentTool } from './registry';
import { ToolRegistry } from './registry';
import { executeWrite, writeDeclaration } from './write';

export function createDefaultTools(extra: AgentTool[] = []): ToolRegistry {
  return new ToolRegistry([
    { declaration: bashDeclaration, execute: executeBash },
    { declaration: writeDeclaration, execute: executeWrite },
    { declaration: editDeclaration, execute: executeEdit },
    { declaration: readDeclaration, execute: executeRead },
    ...extra,
  ]);
}
