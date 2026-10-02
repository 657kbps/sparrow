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
