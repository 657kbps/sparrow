import assert from 'node:assert/strict';
import { mkdir, symlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { configSchema } from '../config/schema';
import { temporaryDirectory } from '../testing/support';
import { PermissionManager } from './manager';
import { bashChecks, check, isToolFullyDenied, matches, pathChecks } from './policy';

it('validates policy strictly and defaults to ask', () => {
  assert.deepEqual(configSchema.parse({}).permission, { '*': 'ask' });
  for (const permission of [
    null,
    'allow',
    { '*': {} },
    { read: 'alow' },
    { bash: { '*': { action: 'allow' } } },
  ]) {
    assert.throws(() => configSchema.parse({ permission }));
  }
  assert.equal(matches('src/*', 'src/a/b.ts'), true);
  assert.equal(matches('git *', 'git'), true);
  assert.equal(matches('a.?.ts', 'a.x.ts'), true);
  assert.equal(matches('a.?.ts', 'ab.x.ts'), false);
});

it('uses the last matching rule across all aliases and retains deny reasons', () => {
  const policy = {
    '*': 'ask',
    mcp: { '*': 'allow', github: { action: 'deny', reason: 'private' }, 'github:read': 'allow' },
  } as const;
  assert.equal(check(policy, 'mcp', ['github', 'github:wipe']).action, 'deny');
  assert.equal(check(policy, 'mcp', ['github', 'github:read']).action, 'allow');
  assert.equal(check(policy, 'mcp', ['github']).reason, 'private');
  assert.equal(
    isToolFullyDenied({ '*': 'ask', bash: { '*': 'deny', 'git *': 'ask' } }, 'bash'),
    false,
  );
  assert.equal(
    isToolFullyDenied({ '*': 'ask', bash: { 'git *': 'ask', '*': 'deny' } }, 'bash'),
    true,
  );
});

it('evaluates separate MCP targets independently while preserving alias exceptions', async () => {
  const manager = new PermissionManager(
    {
      '*': 'ask',
      mcp: {
        '*': 'ask',
        blocked: 'deny',
        allowed: 'allow',
        'blocked:read': 'allow',
      },
    },
    () => {},
  );
  const context = { cwd: process.cwd(), signal: new AbortController().signal };
  for (const targets of [
    [
      ['mcp_search', 'blocked'],
      ['mcp_search', 'allowed'],
    ],
    [
      ['mcp_search', 'allowed'],
      ['mcp_search', 'blocked'],
    ],
  ]) {
    await assert.rejects(
      manager.authorize('mcp', { search: 'read' }, context, targets),
      /Permission denied \(mcp: blocked\)/,
    );
    assert.equal(manager.request(), null);
  }
  await manager.authorize('mcp', {}, context, [['mcp_search', 'allowed']]);
  await manager.authorize('mcp', {}, context, [['mcp_call', 'blocked', 'blocked:read']]);
});

it('combines MCP confirmations once and asks only for newly matched rules', async () => {
  const manager = new PermissionManager(
    { '*': 'allow', mcp: { '*': 'allow', first: 'ask', second: 'ask', allowed: 'allow' } },
    () => {},
  );
  const context = { cwd: process.cwd(), signal: new AbortController().signal };
  const args = { search: 'read' };
  const targets = [
    ['mcp_search', 'first'],
    ['mcp_search', 'allowed'],
  ];
  const first = manager.authorize('mcp', args, context, targets);
  await Promise.resolve();
  const request = manager.request();
  assert.ok(request);
  assert.deepEqual(request.rules, ['mcp: first']);
  manager.respond(request.id, 'allow_session');
  await first;
  await manager.authorize('mcp', args, context, targets);
  assert.equal(manager.request(), null);

  const extended = manager.authorize('mcp', args, context, [...targets, ['mcp_search', 'second']]);
  await Promise.resolve();
  const next = manager.request();
  assert.ok(next);
  assert.notEqual(next.id, request.id);
  assert.deepEqual(next.rules, ['mcp: second']);
  manager.respond(next.id, 'deny');
  await assert.rejects(extended, /denied by user/);
  assert.equal(manager.request(), null);
});

it('checks symlink targets, non-existing write ancestors and directional external access', async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  await writeFile(path.join(outside, '.env'), 'secret');
  await symlink(outside, path.join(cwd, 'alias'));
  const policy = {
    '*': 'allow',
    path: { '*': 'allow', '*.env': 'deny' },
    external_directory: 'ask',
    external_directory_read: 'allow',
  } as const;
  const read = await pathChecks(policy, 'alias/.env', cwd, 'read');
  assert.ok(read.checks.some((entry) => entry.action === 'deny'));
  const write = await pathChecks(policy, 'alias/new/deep.txt', cwd, 'write');
  assert.ok(write.checks.some((entry) => entry.action === 'ask'));
  assert.ok(write.values.includes(path.join(outside, 'new/deep.txt')));
  assert.equal(
    (await pathChecks(policy, 'alias/other', cwd, 'read')).checks.some(
      (entry) => entry.action === 'ask',
    ),
    false,
  );
  await mkdir(path.join(cwd, 'sub'));
  assert.equal(
    (await pathChecks(policy, 'sub/new.txt', cwd, 'write')).checks.some(
      (entry) => entry.action === 'ask',
    ),
    false,
  );
});

it('gates command chains, assignments, redirects and secret paths; refuses uncertain syntax under denies', async (t) => {
  const cwd = await temporaryDirectory(t);
  const policy = {
    '*': 'allow',
    bash: { '*': 'allow', 'rm *': 'deny' },
    path: { '*': 'allow', '*.env': 'deny' },
  } as const;
  for (const command of [
    'echo ok && rm a',
    'FOO=bar rm a',
    'echo secret > .env',
    'cat .env',
    'echo $(rm a)',
    'bash -c "rm a"',
    'cd sub; cat .env',
    '! rm a',
    'coproc rm a',
    'builtin eval rm a',
    '>out rm a',
  ]) {
    assert.ok(
      (await bashChecks(policy, command, cwd)).some((entry) => entry.action === 'deny'),
      command,
    );
  }
  assert.equal(
    (await bashChecks(policy, 'git status && echo "a;b"', cwd)).some(
      (entry) => entry.action !== 'allow',
    ),
    false,
  );
  assert.ok(
    (
      await bashChecks(
        { '*': 'ask', bash: { 'git status': 'allow', 'git diff': 'allow' } },
        'git status && git diff',
        cwd,
      )
    ).every((entry) => entry.action === 'allow'),
  );
  for (const command of ['sudo git status', 'echo $HOME', 'echo *.ts']) {
    assert.ok(
      (await bashChecks({ '*': 'allow' }, command, cwd)).some((entry) => entry.action === 'ask'),
    );
  }
});

it('supports rule grants across arguments while isolating tools and cancelling stale requests', async () => {
  let changes = 0;
  const manager = new PermissionManager({ '*': 'ask' }, () => {
    changes++;
  });
  const controller = new AbortController();
  const context = { cwd: process.cwd(), signal: controller.signal };
  const first = manager.authorize('custom', { value: 1 }, context);
  await Promise.resolve();
  const request = manager.request();
  assert.ok(request);
  manager.respond(request.id, 'allow_session');
  await first;
  assert.equal(manager.request(), null);
  await manager.authorize('custom', { value: 1 }, context);
  await manager.authorize('custom', { value: 2 }, context);
  assert.equal(manager.request(), null);
  const other = manager.authorize('other_tool', { value: 2 }, context);
  await Promise.resolve();
  assert.ok(manager.request());
  controller.abort();
  await assert.rejects(other, /cancelled/);
  assert.equal(manager.request(), null);
  assert.throws(() => manager.respond(request.id, 'allow_once'), /no longer pending/);
  assert.ok(changes >= 4);
  const single = new PermissionManager({ '*': 'ask' }, () => {});
  const denied = single.authorize(
    'custom',
    {},
    { cwd: process.cwd(), signal: new AbortController().signal },
  );
  await Promise.resolve();
  single.respond(single.request()?.id ?? '', 'deny');
  await assert.rejects(denied, /denied by user/);
});

it('asks again for an identical request after allow_once and clears a denied retry', async () => {
  const manager = new PermissionManager({ '*': 'ask' }, () => {});
  const context = { cwd: process.cwd(), signal: new AbortController().signal };
  const args = { value: 1 };
  const first = manager.authorize('custom', args, context);
  await Promise.resolve();
  const request = manager.request();
  assert.ok(request);
  manager.respond(request.id, 'allow_once');
  await first;
  assert.equal(manager.request(), null);
  const second = manager.authorize('custom', args, context);
  await Promise.resolve();
  const repeated = manager.request();
  assert.ok(repeated);
  assert.notEqual(repeated.id, request.id);
  manager.respond(repeated.id, 'deny');
  await assert.rejects(second, /denied by user/);
  assert.equal(manager.request(), null);
  assert.throws(() => manager.respond(repeated.id, 'allow_once'), /no longer pending/);
});

it('never prompts or permits a deny, including MCP args.path under a tool allow', async (t) => {
  const cwd = await temporaryDirectory(t);
  const manager = new PermissionManager(
    { '*': 'allow', path: { '*.env': 'deny' }, read: 'allow', mcp: 'allow' },
    () => {},
  );
  const context = { cwd, signal: new AbortController().signal };
  await assert.rejects(manager.authorize('read', { path: '.env' }, context), /Permission denied/);
  await assert.rejects(
    manager.authorize('mcp', { tool: 'read', server: 'files', args: { path: '.env' } }, context, [
      ['files:read'],
    ]),
    /Permission denied/,
  );
  assert.equal(manager.request(), null);
});
