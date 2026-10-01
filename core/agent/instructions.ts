import { readFile } from 'node:fs/promises';
import path from 'node:path';

/** Load only the global file and this project's root file, in that order. */
export async function loadInstructions(home: string, cwd: string): Promise<string> {
  const files = [
    ...new Set([path.join(home, '.config/sparrow/AGENTS.md'), path.join(cwd, 'AGENTS.md')]),
  ];
  const sections: string[] = [];
  for (const file of files) {
    let text: string;
    try {
      text = await readFile(file, 'utf8');
    } catch (error) {
      if (error instanceof Error && 'code' in error && error.code === 'ENOENT') continue;
      throw new Error(`Cannot read instructions: ${file}`, { cause: error });
    }
    if (text.trim()) sections.push(`Instructions from ${file}:\n${text}`);
  }
  return sections.join('\n\n');
}

export function systemPrompt(cwd: string, instructions: string): string {
  const base = `You are Sparrow, a coding assistant. Work in ${cwd}. Use bash to inspect and modify code and run checks. Keep changes focused and readable. Never claim checks passed unless you ran them. Commands run without a sandbox; avoid destructive operations and never delete files with rm, move them to trash instead.`;
  return instructions ? `${base}\n\n${instructions}` : base;
}
