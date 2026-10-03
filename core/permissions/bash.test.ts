import assert from 'node:assert/strict';
import { mkdir, readFile, rename, symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { temporaryDirectory } from '../testing/support';
import { analyzeBash } from './bash';
import { PermissionManager } from './manager';
import { bashChecks, evaluateBash } from './policy';
import type { PermissionPolicy } from './schema';

const guarded: PermissionPolicy = {
  '*': 'allow',
  bash: { '*': 'allow', 'rm *': 'deny' },
  path: { '*': 'allow', '*.env': 'deny' },
};

it('uses Bash ASTs to allow static control flow, quoting, escapes and multiline programs', async (t) => {
  const cwd = await temporaryDirectory(t);
  for (const command of [
    'if true; then git status; else git diff; fi',
    'for item in a b; do git status; done',
    'while false; do git status; done',
    'case foo in foo) git status ;; *) git diff ;; esac',
    '(git status; git diff) | cat',
    'f() { git status; }; f',
    'FOO=bar git status\ngit diff # rm is only a comment',
    'echo "a;b" a\\ b \'$HOME\' "a\\$b"',
    'echo ok >out 2>&1',
    "cat <<'EOF'\n$(rm a) is literal data\nEOF",
    "cat <<<'literal data'",
    '>out git status',
  ]) {
    const checks = await bashChecks(guarded, command, cwd);
    assert.ok(
      checks.every((entry) => entry.action === 'allow'),
      `${command}: ${JSON.stringify(checks)}`,
    );
  }
});

it('checks every nested executable and literal delegated program against command denies', async (t) => {
  const cwd = await temporaryDirectory(t);
  for (const command of [
    'if false; then rm a; else echo ok; fi',
    'for item in a b; do rm a; done',
    'case foo in foo) rm a ;; esac',
    '(rm a)',
    'echo $(rm a)',
    'echo `rm a`',
    'cat <(rm a)',
    'VAR=$(rm a) git status',
    'echo ok >$(rm a)',
    'cat <<EOF\n$(rm a)\nEOF',
    'f() { rm a; }; f',
    'f() { g; }; g() { rm a; }; f',
    "bash -c 'rm a'",
    "env bash -lc 'rm a'",
    "eval 'rm a'",
    "trap 'rm a' EXIT",
    'sudo -u nobody rm a',
    'find . -exec rm a \\;',
    '/bin/rm a',
    '"rm" a',
    'r\\m a',
    '! rm a',
    'coproc rm a',
  ]) {
    const checks = await bashChecks(guarded, command, cwd);
    assert.ok(
      checks.some((entry) => entry.action === 'deny' && entry.rule === 'bash: rm *'),
      `${command}: ${JSON.stringify(checks)}`,
    );
  }
});

it('checks known file operands even before files exist, including names after --', async (t) => {
  const cwd = await temporaryDirectory(t);
  for (const source of [
    'touch secret.env',
    'mkdir private.env',
    'cp source secret.env',
    'tee secret.env',
    'cat -- -secret.env',
  ]) {
    assert.ok(
      (await bashChecks(guarded, source, cwd)).some((entry) => entry.action === 'deny'),
      source,
    );
  }
});

it('does not execute substitutions, interpreters, function definitions or callbacks during analysis', async (t) => {
  const cwd = await temporaryDirectory(t);
  for (const source of [
    'echo $(touch marker)',
    "bash -c 'touch marker'",
    'f() { touch marker; }; f',
    "trap 'touch marker' EXIT",
  ]) {
    await analyzeBash(source, cwd);
  }
  await assert.rejects(readFile(path.join(cwd, 'marker')), { code: 'ENOENT' });
});

it('separates read, write, descriptor duplication, here-doc data and file tests', async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const input = path.join(outside, 'input');
  await writeFile(input, 'data');
  const policy = {
    '*': 'allow',
    external_directory_read: 'allow',
    external_directory_write: 'deny',
  } as const;
  for (const command of [
    `cat <'${input}'`,
    `cat '${input}'`,
    `[[ -f '${input}' ]]`,
    `[[ '${input}' -nt '${input}' ]]`,
    `cat <<'EOF'\n${input}\nEOF`,
    'echo ok 2>&1',
    'echo ok >&-',
  ]) {
    const checks = await bashChecks(policy, command, cwd);
    assert.ok(
      checks.every((entry) => entry.action === 'allow'),
      `${command}: ${JSON.stringify(checks)}`,
    );
  }
  for (const command of [
    `echo x >'${input}'`,
    `echo x 2>>'${input}'`,
    `echo x &>'${input}'`,
    `cat '${input}' >'${input}'`,
  ]) {
    assert.ok(
      (await bashChecks(policy, command, cwd)).some((entry) => entry.action === 'deny'),
      command,
    );
  }
  assert.ok(
    (
      await bashChecks(
        { '*': 'allow', path_write: { '*': 'allow', '*/1': 'deny' } },
        'echo ok >1',
        cwd,
      )
    ).some((entry) => entry.action === 'deny'),
  );
});

it('resolves literal cd, functions and scopes without losing the project boundary', async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  await mkdir(path.join(cwd, 'sub'));
  await writeFile(path.join(outside, 'secret'), 'data');
  const policy = {
    '*': 'allow',
    external_directory_read: 'allow',
    path_read: { '*': 'allow', [path.join(outside, 'secret')]: 'deny' },
  } as const;
  for (const source of [
    `cd '${outside}'; cat secret`,
    `if true; then cd '${outside}'; fi; cat secret`,
    `f() { cd '${outside}'; }; f; cat secret`,
    `cd '${outside}' && cat secret`,
  ]) {
    assert.ok(
      (await bashChecks(policy, source, cwd)).some((entry) => entry.action === 'deny'),
      source,
    );
  }
  for (const source of [
    `(cd '${outside}'); cat local`,
    `echo $(cd '${outside}'); cat local`,
    `cd '${outside}' & cat local`,
  ]) {
    const facts = await analyzeBash(source, cwd);
    assert.ok(
      facts.paths
        .filter((file) => file.input === 'local')
        .every((file) => file.resolved?.every((resolved) => resolved === `${cwd}/local`)),
      source,
    );
  }
  assert.ok(
    (await bashChecks(guarded, 'cd sub; git status', cwd)).every(
      (entry) => entry.action === 'allow',
    ),
  );
});

it('preserves symlink parent traversal and Bash logical versus physical cd behavior', async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  await mkdir(path.join(outside, 'sub'));
  await symlink(path.join(outside, 'sub'), path.join(cwd, 'link'));
  await writeFile(path.join(outside, 'secret'), 'data');
  const policy = {
    '*': 'allow',
    external_directory_read: 'allow',
    path: { '*': 'allow', [path.join(outside, 'secret')]: 'deny' },
  } as const;
  for (const source of [
    'cat link/../secret',
    'cd link; cat ../secret',
    'cd -P link/..; cat secret',
  ]) {
    assert.ok(
      (await bashChecks(policy, source, cwd)).some((entry) => entry.action === 'deny'),
      source,
    );
  }
  const checks = await bashChecks(policy, 'cd link; cd ..; cat secret', cwd);
  // cd -L uses the logical parent; it must not invent a visit to the physical parent.
  assert.ok(checks.every((entry) => entry.action === 'allow'));
});

it('keeps shell paths literal instead of applying file-tool tilde, @ or Unicode aliases', async (t) => {
  const cwd = await temporaryDirectory(t);
  await mkdir(path.join(cwd, '~'));
  await writeFile(path.join(cwd, '@secret'), 'data');
  await writeFile(path.join(cwd, 'a\u00a0b'), 'data');
  const evaluated = await evaluateBash(
    { '*': 'allow' },
    "cat '~/file' @secret 'a\u00a0b' --file=./other",
    cwd,
  );
  for (const file of [`${cwd}/~/file`, `${cwd}/@secret`, `${cwd}/a\u00a0b`, `${cwd}/other`])
    assert.ok(evaluated.values.includes(file), file);
});

it('requires confirmation or denies unresolved expansions, recursion, loops and indirect execution', async (t) => {
  const cwd = await temporaryDirectory(t);
  await mkdir(path.join(cwd, 'sub'));
  for (const source of [
    'echo "$HOME"',
    'cat *.txt',
    'echo {a,b}',
    "echo $'ansi\\nquote'",
    'sudo git status',
    'env git status',
    'source ./script',
    'f() { f; }; f',
    'for item in a b; do cd sub; done',
    'f() { cd sub; }; for item in a b; do f; done',
    'set -P; git status',
    'shopt -s lastpipe',
    'PATH=/tmp git status',
    '((unknown))',
    'for ((i=0; i<3; i++)); do git status; done',
    'let value',
    '[[ unknown -eq 1 ]]',
    "[[ -v 'array[index]' ]]",
    "declare -i value=0; value='array[index]'",
    "declare -n ref='array[index]'",
    "unset 'array[index]'",
    "printf -v 'array[index]' %s value",
    "read 'array[index]'",
    'mapfile -C handler',
    'file --compile ./magic',
    'fd . --exec=unknown',
    'cd -; cat file',
    'echo "unterminated',
  ]) {
    assert.ok(
      (await bashChecks({ '*': 'allow' }, source, cwd)).some((entry) => entry.action === 'ask'),
      source,
    );
    assert.ok(
      (await bashChecks(guarded, source, cwd)).some((entry) => entry.action === 'deny'),
      source,
    );
  }
});

it('fails closed on excessive input and nesting, and remains usable afterwards', async (t) => {
  const cwd = await temporaryDirectory(t);
  await assert.rejects(analyzeBash(`echo ${'x'.repeat(1_048_577)}`, cwd), /too complex/);
  await assert.rejects(
    analyzeBash(`${'('.repeat(140)}true${')'.repeat(140)}`, cwd),
    /too complex|deeply nested/,
  );
  const facts = await analyzeBash('git status', cwd);
  assert.deepEqual(facts.commands[0]?.values, ['git status']);
});

it('rechecks physical cd destinations when an identical command follows a symlink change', async (t) => {
  const cwd = await temporaryDirectory(t);
  const allowed = path.join(cwd, 'allowed');
  const protectedDirectory = path.join(cwd, 'protected');
  await mkdir(allowed);
  await mkdir(protectedDirectory);
  const link = path.join(cwd, 'link');
  await symlink(allowed, link);
  const policy: PermissionPolicy = {
    '*': 'allow',
    path_write: { '*': 'allow', [`${protectedDirectory}/*`]: 'deny' },
  };
  const command = 'cd ./link && touch ./secret.txt';
  assert.ok((await bashChecks(policy, command, cwd)).every((check) => check.action === 'allow'));

  await rename(link, path.join(cwd, 'previous-link'));
  await symlink(protectedDirectory, link);
  const checks = await bashChecks(policy, command, cwd);
  assert.ok(checks.some((check) => check.action === 'deny' && check.surface === 'path_write'));
  await assert.rejects(readFile(path.join(protectedDirectory, 'secret.txt')), { code: 'ENOENT' });
});

it('asks even for a comment-only request under the default policy', async (t) => {
  const cwd = await temporaryDirectory(t);
  assert.ok(
    (await bashChecks({ '*': 'ask' }, '# comment', cwd)).some((entry) => entry.action === 'ask'),
  );
});

it('rechecks Bash path targets after approval and asks for new matching symlink rules', async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(path.join(cwd, 'one'), 'one');
  await writeFile(path.join(cwd, 'two'), 'two');
  await writeFile(path.join(cwd, 'three'), 'three');
  const alias = path.join(cwd, 'alias');
  await symlink('one', alias);
  const manager = new PermissionManager(
    { '*': 'allow', path_read: { '*/one': 'ask', '*/two': 'ask', '*/three': 'ask' } },
    () => {},
  );
  const context = { cwd, signal: new AbortController().signal };
  async function request() {
    for (let attempt = 0; manager.request() === null && attempt < 500; attempt++)
      await setTimeout(1);
    const pending = manager.request();
    assert.ok(pending);
    return pending;
  }
  const first = manager.authorize('bash', { command: 'cat alias' }, context);
  manager.respond((await request()).id, 'allow_session');
  await first;
  await manager.authorize('bash', { command: 'cat alias' }, context);
  await rename(alias, path.join(cwd, 'previous-alias'));
  await symlink('two', alias);
  const second = manager.authorize('bash', { command: 'cat alias' }, context);
  const pending = await request();
  await rename(alias, path.join(cwd, 'second-alias'));
  await symlink('three', alias);
  manager.respond(pending.id, 'allow_once');
  const changed = await request();
  assert.notEqual(changed.id, pending.id);
  manager.respond(changed.id, 'deny');
  await assert.rejects(second, /denied by user/);
});
