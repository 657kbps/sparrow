// Adapted from pi-coding-agent's edit-diff utilities; see PI-LICENSE.
import { diffLines } from 'diff';

export interface Replacement {
  oldText: string;
  newText: string;
}
interface MatchedReplacement {
  editIndex: number;
  matchIndex: number;
  matchLength: number;
  newText: string;
}

export function normalizeToLF(text: string): string {
  return text.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
}

export function detectLineEnding(content: string): '\n' | '\r\n' {
  const lf = content.indexOf('\n');
  return lf > 0 && content[lf - 1] === '\r' ? '\r\n' : '\n';
}

export function normalizeForFuzzyMatch(text: string): string {
  return text
    .normalize('NFKC')
    .split('\n')
    .map((line) => line.trimEnd())
    .join('\n')
    .replace(/[\u2018\u2019\u201A\u201B]/g, "'")
    .replace(/[\u201C\u201D\u201E\u201F]/g, '"')
    .replace(/[\u2010\u2011\u2012\u2013\u2014\u2015\u2212]/g, '-')
    .replace(/[\u00A0\u2002-\u200A\u202F\u205F\u3000]/g, ' ');
}

function findText(content: string, oldText: string) {
  const index = content.indexOf(oldText);
  if (index !== -1) return { found: true, index, length: oldText.length, fuzzy: false };
  const normalized = normalizeForFuzzyMatch(oldText);
  const fuzzyIndex =
    normalized.length === 0 ? -1 : normalizeForFuzzyMatch(content).indexOf(normalized);
  return {
    found: fuzzyIndex !== -1,
    index: fuzzyIndex,
    length: normalized.length,
    fuzzy: fuzzyIndex !== -1,
  };
}

function countOccurrences(content: string, oldText: string): number {
  const base = normalizeForFuzzyMatch(content);
  const target = normalizeForFuzzyMatch(oldText);
  // Whitespace-only exact matches still need uniqueness checking.
  const haystack = target.length === 0 ? content : base;
  const needle = target.length === 0 ? oldText : target;
  let count = 0;
  for (
    let index = haystack.indexOf(needle);
    index !== -1;
    index = haystack.indexOf(needle, index + 1)
  )
    count++;
  return count;
}

function applyReplacements(
  content: string,
  replacements: MatchedReplacement[],
  offset = 0,
): string {
  let result = content;
  for (const replacement of [...replacements].reverse()) {
    const start = replacement.matchIndex - offset;
    result =
      result.slice(0, start) + replacement.newText + result.slice(start + replacement.matchLength);
  }
  return result;
}

/** Fuzzy offsets refer to normalized text; rewrite touched lines only, not the whole file. */
function preserveUnchangedLines(
  original: string,
  base: string,
  replacements: MatchedReplacement[],
): string {
  const originalLines = original.match(/[^\n]*\n|[^\n]+/g) ?? [];
  let offset = 0;
  const baseLines = (base.match(/[^\n]*\n|[^\n]+/g) ?? []).map((line) => {
    const span = { start: offset, end: offset + line.length };
    offset = span.end;
    return span;
  });
  if (originalLines.length !== baseLines.length)
    throw new Error('Cannot preserve unchanged lines: line counts differ.');
  const groups: { startLine: number; endLine: number; replacements: MatchedReplacement[] }[] = [];
  for (const replacement of replacements) {
    const startLine = baseLines.findIndex(
      (line) => replacement.matchIndex >= line.start && replacement.matchIndex < line.end,
    );
    if (startLine === -1) throw new Error('Replacement range is outside the base content.');
    let endLine = startLine;
    while (
      endLine < baseLines.length &&
      (baseLines[endLine]?.end ?? 0) < replacement.matchIndex + replacement.matchLength
    )
      endLine++;
    if (endLine >= baseLines.length)
      throw new Error('Replacement range is outside the base content.');
    endLine++;
    const current = groups.at(-1);
    if (current && startLine < current.endLine) {
      current.endLine = Math.max(current.endLine, endLine);
      current.replacements.push(replacement);
    } else {
      groups.push({ startLine, endLine, replacements: [replacement] });
    }
  }
  let result = '';
  let lineIndex = 0;
  for (const group of groups) {
    const start = baseLines[group.startLine]?.start;
    const end = baseLines[group.endLine - 1]?.end;
    if (start === undefined || end === undefined)
      throw new Error('Invalid replacement line range.');
    result += originalLines.slice(lineIndex, group.startLine).join('');
    result += applyReplacements(base.slice(start, end), group.replacements, start);
    lineIndex = group.endLine;
  }
  return result + originalLines.slice(lineIndex).join('');
}

/** All replacements match the original file; any invalid edit prevents the entire write. */
export function applyEditsToNormalizedContent(
  content: string,
  edits: Replacement[],
  path: string,
): string {
  const normalizedEdits = edits.map(({ oldText, newText }) => ({
    oldText: normalizeToLF(oldText),
    newText: normalizeToLF(newText),
  }));
  for (const [index, edit] of normalizedEdits.entries()) {
    if (edit.oldText.length === 0)
      throw new Error(`edits[${index}].oldText must not be empty in ${path}.`);
  }
  const fuzzy = normalizedEdits.some((edit) => findText(content, edit.oldText).fuzzy);
  const base = fuzzy ? normalizeForFuzzyMatch(content) : content;
  const matches = normalizedEdits
    .map((edit, editIndex): MatchedReplacement => {
      const match = findText(base, edit.oldText);
      if (!match.found)
        throw new Error(
          `Could not find edits[${editIndex}] in ${path}. The oldText must match exactly including all whitespace and newlines.`,
        );
      const count = countOccurrences(base, edit.oldText);
      if (count > 1)
        throw new Error(
          `Found ${count} occurrences of edits[${editIndex}] in ${path}. Each oldText must be unique. Please provide more context to make it unique.`,
        );
      return {
        editIndex,
        matchIndex: match.index,
        matchLength: match.length,
        newText: edit.newText,
      };
    })
    .sort((a, b) => a.matchIndex - b.matchIndex);
  for (let index = 1; index < matches.length; index++) {
    const previous = matches[index - 1];
    const current = matches[index];
    if (previous && current && previous.matchIndex + previous.matchLength > current.matchIndex) {
      throw new Error(
        `edits[${previous.editIndex}] and edits[${current.editIndex}] overlap in ${path}. Merge them into one edit or target disjoint regions.`,
      );
    }
  }
  const result = fuzzy
    ? preserveUnchangedLines(content, base, matches)
    : applyReplacements(base, matches);
  if (result === content)
    throw new Error(`No changes made to ${path}. The replacements produced identical content.`);
  return result;
}

/** Line-numbered display diff; omitted unchanged blocks are represented by an ellipsis. */
export function generateDiffString(
  oldContent: string,
  newContent: string,
  contextLines = 4,
): { diff: string; firstChangedLine: number | null } {
  const parts = diffLines(oldContent, newContent);
  const width = String(
    Math.max(oldContent.split('\n').length, newContent.split('\n').length),
  ).length;
  const output: string[] = [];
  let oldLine = 1;
  let newLine = 1;
  let firstChangedLine: number | null = null;
  for (const [index, part] of parts.entries()) {
    const lines = part.value.split('\n');
    if (lines.at(-1) === '') lines.pop();
    if (part.added || part.removed) {
      firstChangedLine ??= newLine;
      for (const line of lines) {
        output.push(
          `${part.added ? '+' : '-'}${String(part.added ? newLine++ : oldLine++).padStart(width)} ${line}`,
        );
      }
      continue;
    }
    const previous = parts[index - 1];
    const next = parts[index + 1];
    const leading = previous?.added || previous?.removed;
    const trailing = next?.added || next?.removed;
    let skipping = false;
    for (const [lineIndex, line] of lines.entries()) {
      const show =
        (leading && lineIndex < contextLines) ||
        (trailing && lineIndex >= lines.length - contextLines);
      if (show) {
        output.push(` ${String(oldLine).padStart(width)} ${line}`);
        skipping = false;
      } else if (!skipping && (leading || trailing)) {
        output.push(` ${''.padStart(width)} ...`);
        skipping = true;
      }
      oldLine++;
      newLine++;
    }
  }
  return { diff: output.join('\n'), firstChangedLine };
}
