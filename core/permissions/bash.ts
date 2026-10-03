import { realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';
import v8 from 'node:v8';
import type { Node, Tree } from 'web-tree-sitter';
import { Language, Parser } from 'web-tree-sitter';
import { bashAssets } from './bash-assets';

// V8's Liftoff baseline compiler leaks native memory (~0.4 MB) for every
// web-tree-sitter parse under Node 24, so a long bash-heavy session grows
// hundreds of megabytes. NODE_OPTIONS cannot carry this V8 flag, so it must be
// set in-process before the first wasm module is compiled.
try {
  v8.setFlagsFromString('--no-liftoff');
} catch {
  // Unexpected flag rejection: parsing stays correct, only the workaround is lost.
}

export type PathDirection = 'read' | 'write' | null;
export interface BashPath {
  input: string;
  resolved: string[] | null;
  direction: PathDirection;
  required: boolean;
}
export interface BashCommand {
  values: string[];
  /** Possible delegated commands: only their explicit denies are authoritative. */
  delegated: string[][];
}
export interface BashAnalysis {
  commands: BashCommand[];
  paths: BashPath[];
  uncertain: string[];
}
interface Directory {
  logical: string;
  physical: string;
}
interface Scope {
  directories: Directory[] | null;
  functions: Map<string, Node[]>;
}

const shells = new Set(['bash', 'sh', 'dash', 'zsh', 'ksh']);
const wrappers = new Set([
  ...shells,
  'eval',
  'sudo',
  'env',
  'xargs',
  'time',
  'nohup',
  'timeout',
  'nice',
  'parallel',
  'doas',
  'setsid',
  'stdbuf',
  'watch',
  'flock',
  'source',
  '.',
  'exec',
  'command',
  'builtin',
  'coproc',
  'trap',
  'fc',
]);
const readers = new Set([
  'cat',
  'grep',
  'rg',
  'ls',
  'head',
  'tail',
  'wc',
  'stat',
  'file',
  'pwd',
  'readlink',
  'test',
  '[',
]);
const fileOperands = new Set([
  'cat',
  'head',
  'tail',
  'wc',
  'ls',
  'stat',
  'readlink',
  'file',
  'rm',
  'touch',
  'mkdir',
  'rmdir',
  'unlink',
  'cp',
  'mv',
  'install',
  'tee',
  'chmod',
  'chown',
  'chgrp',
  'ln',
  'truncate',
]);
const fileTests = new Set([
  '-a',
  '-b',
  '-c',
  '-d',
  '-e',
  '-f',
  '-g',
  '-h',
  '-k',
  '-L',
  '-N',
  '-O',
  '-G',
  '-p',
  '-r',
  '-s',
  '-S',
  '-t',
  '-u',
  '-w',
  '-x',
]);
const loops = new Set(['for_statement', 'c_style_for_statement', 'while_statement']);
let language: Promise<Language> | null = null;

function bashLanguage(): Promise<Language> {
  language ??= (async () => {
    const assets = await bashAssets();
    await Parser.init({ wasmBinary: assets.runtime });
    return Language.load(assets.grammar);
  })();
  return language;
}

/** Decode only AST-proven literals, never evaluating substitutions or variables. */
function literal(node: Node, depth = 0): string | null {
  if (depth > 128) throw new Error('Bash syntax is too deeply nested');
  switch (node.type) {
    case 'command_name': {
      const child = node.firstNamedChild;
      return child === null ? null : literal(child, depth + 1);
    }
    case 'raw_string':
      return node.text.slice(1, -1);
    case 'string':
      return node.namedChildren.every((child) => child.type === 'string_content')
        ? node.text
            .slice(1, -1)
            .replace(/\\([\\$`"\n])/g, (_, char: string) => (char === '\n' ? '' : char))
        : null;
    case 'concatenation': {
      const parts = node.namedChildren.map((child) => literal(child, depth + 1));
      return parts.some((part) => part === null) ? null : parts.join('');
    }
    case 'number':
      return node.text;
    case 'word': {
      const text = node.text;
      let value = '';
      for (let index = 0; index < text.length; index++) {
        const char = text[index];
        if (char === '\\') {
          const next = text[++index];
          if (next === undefined) return null;
          if (next !== '\n') value += next;
        } else {
          if (char !== undefined && '*?[]{}'.includes(char)) return null;
          value += char;
        }
      }
      if (text.startsWith('~')) {
        if (value === '~') return homedir();
        if (value.startsWith('~/')) return `${homedir()}${value.slice(1)}`;
        return null;
      }
      return value;
    }
    default:
      return null;
  }
}

/** Keep '..' intact: the kernel follows symlinks before processing parent segments. */
function absolute(base: string, input: string): string {
  return path.isAbsolute(input) ? input : `${base}${path.sep}${input}`;
}

function merge(left: Scope, right: Scope): Scope {
  const directories =
    left.directories === null || right.directories === null
      ? null
      : [
          ...new Map(
            [...left.directories, ...right.directories].map((entry) => [
              JSON.stringify(entry),
              entry,
            ]),
          ).values(),
        ];
  const functions = new Map(left.functions);
  for (const [name, bodies] of right.functions) {
    functions.set(name, [
      ...new Map(
        [...(functions.get(name) ?? []), ...bodies].map((body) => [body.id, body]),
      ).values(),
    ]);
  }
  return {
    directories: directories !== null && directories.length > 16 ? null : directories,
    functions,
  };
}

class Analyzer {
  readonly result: BashAnalysis = { commands: [], paths: [], uncertain: [] };
  private readonly uncertainties = new Set<string>();
  private readonly trees: Tree[] = [];
  private readonly activeFunctions = new Set<number>();
  private readonly started = performance.now();
  private nodes = 0;
  private scripts = 0;

  constructor(private readonly parser: Parser) {}

  private uncertain(reason: string): void {
    this.uncertainties.add(reason);
  }

  private addPath(node: Node, scope: Scope, direction: PathDirection, required = false): void {
    const value = literal(node);
    if (value === null) {
      this.uncertain('dynamic shell word');
      return;
    }
    this.addLiteralPath(value, scope, direction, required);
  }

  private addLiteralPath(
    input: string,
    scope: Scope,
    direction: PathDirection,
    required: boolean,
  ): void {
    if (!required) input = input.replace(/^--?[^=]+=/, '');
    this.result.paths.push({
      input,
      resolved: path.isAbsolute(input)
        ? [input]
        : (scope.directories?.map((directory) => absolute(directory.physical, input)) ?? null),
      direction,
      required,
    });
  }

  private children(node: Node, scope: Scope, depth: number): Scope {
    let current = scope;
    for (const child of node.namedChildren) {
      const next = this.visit(child, current, depth + 1);
      // Background commands cannot change the parent shell's working directory.
      if (child.nextSibling?.type !== '&') current = next;
    }
    return current;
  }

  private script(source: string, scope: Scope, depth: number): Scope {
    if (++this.scripts > 32 || source.length > 1_048_576 || depth > 128) {
      throw new Error('Bash command is too complex to analyze safely');
    }
    const tree = this.parser.parse(source, null, {
      progressCallback: () => performance.now() - this.started > 1_000,
    });
    if (tree === null) throw new Error('Bash analysis exceeded its time limit');
    this.trees.push(tree);
    if (tree.rootNode.hasError) this.uncertain('invalid Bash syntax');
    return this.visit(tree.rootNode, scope, depth + 1);
  }

  private command(node: Node, scope: Scope, depth: number): Scope {
    const name = node.childForFieldName('name');
    const arguments_ = node.childrenForFieldName('argument');
    if (name === null) {
      this.uncertain('unknown command');
      return this.children(node, scope, depth);
    }
    if (scope.directories === null) this.uncertain('unknown working directory');
    const executable = literal(name);
    const words = [name, ...arguments_];
    const decoded = words.map((word) => literal(word));
    const base = executable === null ? null : path.basename(executable);
    const raw = words.map((word) => word.text);
    const values = [raw.join(' ')];
    if (decoded.every((word) => word !== null)) values.push(decoded.join(' '));
    if (base !== null) {
      values.push([base, ...raw.slice(1)].join(' '));
      if (decoded.every((word) => word !== null))
        values.push([base, ...decoded.slice(1)].join(' '));
    }
    const entry: BashCommand = { values: [...new Set(values)], delegated: [] };
    this.result.commands.push(entry);
    if (decoded.some((word) => word === null)) this.uncertain('dynamic shell word');
    if (executable?.includes('/')) this.addLiteralPath(executable, scope, 'read', true);
    const definitions = executable === null ? undefined : scope.functions.get(executable);
    if (base !== 'cd') {
      let optionsEnded = false;
      for (const argument of arguments_) {
        const value = literal(argument);
        if (value === '--' && !optionsEnded) {
          optionsEnded = true;
          continue;
        }
        const fileOperand =
          definitions === undefined &&
          base !== null &&
          fileOperands.has(base) &&
          (optionsEnded || (value !== null && !value.startsWith('-')));
        this.addPath(
          argument,
          scope,
          definitions === undefined && base !== null && readers.has(base) ? 'read' : null,
          fileOperand,
        );
      }
    }
    // Substitutions, assignment values and leading redirects contain their own ASTs.
    this.children(node, scope, depth);

    if (definitions !== undefined) {
      let result = scope;
      for (const definition of definitions) {
        if (this.activeFunctions.has(definition.id)) {
          this.uncertain('recursive function');
          continue;
        }
        this.activeFunctions.add(definition.id);
        try {
          result = merge(result, this.children(definition, scope, depth + 1));
        } finally {
          this.activeFunctions.delete(definition.id);
        }
      }
      return result;
    }
    if (base === 'cd') return this.changeDirectory(decoded.slice(1), scope);
    if (base === 'let') this.uncertain('dynamic shell arithmetic');
    if (
      (['read', 'mapfile', 'readarray', 'getopts', 'wait'].includes(base ?? '') ||
        (base === 'printf' && decoded.includes('-v'))) &&
      decoded.some((word) => word?.includes('['))
    )
      this.uncertain('dynamic shell arithmetic');
    if (base !== null && ['set', 'shopt', 'enable'].includes(base))
      this.uncertain('shell environment mutation');
    if (
      (base === 'mapfile' || base === 'readarray') &&
      decoded.some((word) => typeof word === 'string' && /^-C/.test(word))
    )
      this.uncertain('indirect command execution');
    if (base !== null && wrappers.has(base)) {
      this.uncertain('indirect command execution');
      this.delegated(entry, raw, decoded);
      // Analyze literal shell programs too; a wrapper cannot conceal a known deny.
      let result = scope;
      if (base === 'eval' && decoded.slice(1).every((word) => word !== null)) {
        result = this.script(decoded.slice(1).join(' '), scope, depth + 1);
      } else if (base === 'trap') {
        const source = decoded[decoded[1] === '--' ? 2 : 1];
        if (typeof source === 'string' && !source.startsWith('-'))
          this.script(source, scope, depth + 1);
      } else {
        for (let index = 0; index < decoded.length; index++) {
          const interpreter = decoded[index];
          if (
            interpreter === null ||
            interpreter === undefined ||
            !shells.has(path.basename(interpreter))
          )
            continue;
          const flag = decoded.findIndex(
            (word, position) => position > index && word !== null && /^-[^-]*c/.test(word),
          );
          const source = flag < 0 ? null : decoded[flag + 1];
          if (typeof source === 'string') this.script(source, scope, depth + 1);
        }
      }
      return base === 'eval' ? merge(scope, result) : scope;
    }
    if (
      (base === 'find' || base === 'fd') &&
      decoded.some(
        (word) =>
          word !== null &&
          (['-exec', '-execdir', '-ok', '-okdir'].includes(word) ||
            /^(?:--exec(?:-batch)?(?:=|$)|-[xX])/.test(word)),
      )
    ) {
      this.uncertain('indirect command execution');
      this.delegated(entry, raw, decoded);
    }
    if (
      (base === 'rg' && decoded.some((word) => word === '--pre' || word?.startsWith('--pre='))) ||
      (base === 'file' &&
        decoded.some(
          (word) => word === '--compile' || (typeof word === 'string' && /^-[^-]*C/.test(word)),
        ))
    ) {
      this.uncertain('indirect command execution');
    }
    return scope;
  }

  private delegated(entry: BashCommand, raw: string[], decoded: Array<string | null>): void {
    for (let index = 1; index < raw.length; index++) {
      const suffix = [raw.slice(index).join(' ')];
      if (decoded.slice(index).every((word) => word !== null))
        suffix.push(decoded.slice(index).join(' '));
      entry.delegated.push(suffix);
    }
  }

  private changeDirectory(words: Array<string | null>, scope: Scope): Scope {
    let physical = false;
    let optionsEnded = false;
    let targetProvided = false;
    let input: string | null = homedir();
    for (const word of words) {
      if (word === null || word === '-' || targetProvided) {
        input = null;
        break;
      }
      if (!optionsEnded && word === '--') optionsEnded = true;
      else if (!optionsEnded && /^-[LPe]+$/.test(word)) {
        for (const flag of word.slice(1)) {
          if (flag === 'P') physical = true;
          if (flag === 'L') physical = false;
        }
      } else if (!optionsEnded && word.startsWith('-')) {
        input = null;
        break;
      } else {
        input = word;
        targetProvided = true;
      }
    }
    if (
      input === null ||
      scope.directories === null ||
      (process.env.CDPATH &&
        !path.isAbsolute(input) &&
        input !== '.' &&
        input !== '..' &&
        !input.startsWith('./') &&
        !input.startsWith('../'))
    ) {
      this.uncertain('unknown working directory');
      return { ...scope, directories: null };
    }
    const destinations = scope.directories.map((directory) =>
      physical ? absolute(directory.physical, input) : path.resolve(directory.logical, input),
    );
    this.result.paths.push({ input, resolved: destinations, direction: 'read', required: true });
    const directories: Directory[] = [];
    for (const destination of destinations) {
      try {
        const real = realpathSync.native(destination);
        directories.push({ logical: physical ? real : destination, physical: real });
      } catch {
        this.uncertain('unknown working directory');
        return { ...scope, directories: null };
      }
    }
    // A failed cd leaves the old directory in place, including in conditional chains.
    return merge(scope, { ...scope, directories });
  }

  private visit(node: Node, scope: Scope, depth: number): Scope {
    if (++this.nodes > 100_000 || depth > 128 || performance.now() - this.started > 2_000) {
      throw new Error('Bash command is too complex to analyze safely');
    }
    if (node.type === 'comment') return scope;
    if (['simple_expansion', 'expansion', 'arithmetic_expansion'].includes(node.type))
      this.uncertain('dynamic shell expansion');
    switch (node.type) {
      case 'command':
        return this.command(node, scope, depth);
      case 'function_definition': {
        const name = node.childForFieldName('name');
        const value = name === null ? null : literal(name);
        if (value === null) this.uncertain('unknown function name');
        else {
          const functions = new Map(scope.functions);
          functions.set(value, [node]);
          return { ...scope, functions };
        }
        return scope;
      }
      case 'subshell':
      case 'command_substitution':
      case 'process_substitution':
        this.children(node, scope, depth);
        return scope;
      case 'pipeline': {
        let result = scope;
        for (const child of node.namedChildren)
          result = merge(result, this.visit(child, scope, depth + 1));
        return result;
      }
      case 'file_redirect': {
        const operator = node.children.find((child) => !child.isNamed)?.text;
        if (operator === '<&-' || operator === '>&-') return this.children(node, scope, depth);
        for (const destination of node.childrenForFieldName('destination')) {
          const value = literal(destination);
          if (
            (operator === '<&' || operator === '>&') &&
            value !== null &&
            /^(?:\d+-?|-)$/.test(value)
          )
            continue;
          this.addPath(
            destination,
            scope,
            operator === '<' || operator === '<&' ? 'read' : 'write',
            true,
          );
        }
        return this.children(node, scope, depth);
      }
      case 'redirected_statement': {
        const body = node.childForFieldName('body');
        const next = body === null ? scope : this.visit(body, scope, depth + 1);
        for (const redirect of node.namedChildren.filter((child) => child.id !== body?.id))
          this.visit(redirect, merge(scope, next), depth + 1);
        return next;
      }
      case 'compound_statement':
        if (node.firstChild?.type === '((') this.uncertain('dynamic shell arithmetic');
        return this.children(node, scope, depth);
      case 'subscript':
        if (!/^\d+$/.test(node.childForFieldName('index')?.text ?? ''))
          this.uncertain('dynamic shell arithmetic');
        return this.children(node, scope, depth);
      case 'declaration_command':
        if (/\s-[a-zA-Z]*[aAinI]/.test(node.text)) this.uncertain('shell type conversion');
        this.result.commands.push({ values: [node.text], delegated: [] });
        return this.children(node, scope, depth);
      case 'unset_command':
        if (node.text.includes('[')) this.uncertain('dynamic shell arithmetic');
        this.result.commands.push({ values: [node.text], delegated: [] });
        return this.children(node, scope, depth);
      case 'test_command':
        this.result.commands.push({ values: [node.text], delegated: [] });
        return this.children(node, scope, depth);
      case 'unary_expression': {
        const operator = node.childForFieldName('operator');
        if (
          operator !== null &&
          ['-v', '-R'].includes(operator.text) &&
          node.namedChildren
            .filter((child) => child.id !== operator.id)
            .some((child) => !/^[A-Za-z_][A-Za-z0-9_]*$/.test(literal(child) ?? ''))
        )
          this.uncertain('dynamic shell arithmetic');
        if (operator !== null && fileTests.has(operator.text) && operator.text !== '-t') {
          for (const child of node.namedChildren.filter((child) => child.id !== operator.id))
            this.addPath(child, scope, 'read', true);
        }
        return this.children(node, scope, depth);
      }
      case 'binary_expression':
        if (
          ['-eq', '-ne', '-lt', '-le', '-gt', '-ge'].includes(
            node.childForFieldName('operator')?.text ?? '',
          ) &&
          ['left', 'right'].some((field) => {
            const operand = node.childForFieldName(field);
            return operand === null || !/^[+-]?\d+$/.test(literal(operand) ?? '');
          })
        )
          this.uncertain('dynamic shell arithmetic');
        if (['-nt', '-ot', '-ef'].includes(node.childForFieldName('operator')?.text ?? '')) {
          const operator = node.childForFieldName('operator');
          for (const child of node.namedChildren.filter((child) => child.id !== operator?.id))
            this.addPath(child, scope, 'read', true);
        }
        return this.children(node, scope, depth);
      case 'variable_assignment': {
        const name = node.childForFieldName('name')?.text;
        if (
          name !== undefined &&
          ['PATH', 'CDPATH', 'PWD', 'OLDPWD', 'BASH_ENV', 'ENV', 'SHELLOPTS', 'BASHOPTS'].includes(
            name,
          )
        )
          this.uncertain('shell environment mutation');
        return this.children(node, scope, depth);
      }
      default: {
        if (loops.has(node.type)) {
          if (node.type === 'c_style_for_statement') this.uncertain('dynamic shell arithmetic');
          const next = this.children(node, scope, depth);
          if (JSON.stringify(next.directories) !== JSON.stringify(scope.directories)) {
            this.uncertain('loop changes working directory');
            const unknown = this.children(node, { ...scope, directories: null }, depth);
            return merge(scope, { ...unknown, directories: null });
          }
          return merge(scope, next);
        }
        const next = this.children(node, scope, depth);
        return [
          'if_statement',
          'case_statement',
          'elif_clause',
          'else_clause',
          'case_item',
        ].includes(node.type)
          ? merge(scope, next)
          : next;
      }
    }
  }

  analyze(source: string, cwd: string): BashAnalysis {
    try {
      this.script(
        source,
        {
          directories: [{ logical: path.resolve(cwd), physical: realpathSync.native(cwd) }],
          functions: new Map(),
        },
        0,
      );
      this.result.uncertain = [...this.uncertainties];
      return this.result;
    } finally {
      for (const tree of this.trees) tree.delete();
    }
  }
}

/** Resolve physical directories afresh on every check; symlink targets may have changed. */
export async function analyzeBash(source: string, cwd: string): Promise<BashAnalysis> {
  const grammar = await bashLanguage();
  const parser = new Parser();
  try {
    parser.setLanguage(grammar);
    return new Analyzer(parser).analyze(source, cwd);
  } finally {
    parser.delete();
  }
}
