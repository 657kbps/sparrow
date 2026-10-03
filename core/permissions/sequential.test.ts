import assert from 'node:assert/strict';
import { symlink, unlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { it } from 'node:test';
import { setTimeout } from 'node:timers/promises';
import { temporaryDirectory } from '../testing/support';
import { PermissionManager } from './manager';
import type { PermissionRequest } from './schema';

async function request(manager: PermissionManager, previous?: PermissionRequest) {
  for (let attempt = 0; attempt < 500; attempt++) {
    const pending = manager.request();
    if (pending !== null && pending.id !== previous?.id) return pending;
    await setTimeout(1);
  }
  assert.fail('Expected a new permission request');
}

it('confirms path, external access and Bash separately before allowing execution', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager(
    { '*': 'allow', path_read: 'ask', external_directory_read: 'ask', bash: 'ask' },
    () => {},
  );
  const context = { cwd, signal: t.signal };
  const args = { command: `cat '${path.join(outside, 'file')}'` };
  let executed = false;
  const operation = manager.authorize('bash', args, context).then(() => {
    executed = true;
  });
  let pending: PermissionRequest | undefined;
  for (const surface of ['path_read', 'external_directory_read', 'bash']) {
    pending = await request(manager, pending);
    assert.equal(pending.surface, surface);
    assert.deepEqual(pending.rules, [surface]);
    assert.equal(pending.fullCommand, args.command);
    assert.equal(executed, false);
    manager.respond(pending.id, 'allow_once');
  }
  await operation;
  assert.equal(executed, true);
  assert.equal(manager.request(), null);
  // One-time answers do not become session grants, even after all gates pass.
  const repeated = manager.authorize('bash', args, context);
  const first = await request(manager);
  assert.equal(first.surface, 'path_read');
  manager.respond(first.id, 'deny');
  await assert.rejects(repeated, /denied by user/);
});

it('retains only approved session rules when a later surface is denied with a reason', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager(
    { '*': 'allow', path_read: 'ask', external_directory_read: 'ask', read: 'ask' },
    () => {},
  );
  const context = { cwd, signal: t.signal };
  const args = { path: path.join(outside, 'file') };
  const operation = manager.authorize('read', args, context);
  const first = await request(manager);
  manager.respond(first.id, 'allow_session');
  const second = await request(manager, first);
  assert.equal(second.surface, 'external_directory_read');
  manager.respond(second.id, 'deny', 'Keep access inside the project');
  await assert.rejects(operation, /Permission denied by user: Keep access inside the project/);
  assert.equal(manager.request(), null);
  assert.throws(() => manager.respond(first.id, 'allow_once'), /no longer pending/);

  const retry = manager.authorize('read', { path: path.join(outside, 'another') }, context);
  const external = await request(manager);
  assert.equal(external.surface, 'external_directory_read');
  manager.respond(external.id, 'allow_once');
  const tool = await request(manager, external);
  assert.equal(tool.surface, 'read');
  manager.respond(tool.id, 'allow_session');
  await retry;

  const third = manager.authorize('read', args, context);
  const stillExternal = await request(manager);
  assert.equal(stillExternal.surface, 'external_directory_read');
  manager.respond(stillExternal.id, 'allow_session');
  await third;
  await manager.authorize('read', { path: path.join(outside, 'third') }, context);
});

it('rejects any deny before prompting earlier ask surfaces', { timeout: 5000 }, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  for (const policy of [
    { '*': 'allow', path_read: 'ask', external_directory_read: 'ask', bash: 'deny' },
    { '*': 'allow', path_read: 'ask', external_directory_read: 'deny', bash: 'ask' },
  ] as const) {
    let changes = 0;
    const manager = new PermissionManager(policy, () => changes++);
    await assert.rejects(
      manager.authorize(
        'bash',
        { command: `cat '${path.join(outside, 'file')}'` },
        { cwd, signal: t.signal },
      ),
      /Permission denied/,
    );
    assert.equal(manager.request(), null);
    assert.equal(changes, 0);
  }
});

it('keeps read and write gates separate from grouped MCP rules', { timeout: 5000 }, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager(
    {
      '*': 'allow',
      external_directory_read: 'ask',
      external_directory_write: 'ask',
      mcp: { first: 'ask', second: 'ask' },
    },
    () => {},
  );
  const operation = manager.authorize(
    'mcp',
    { args: { path: path.join(outside, 'file') } },
    { cwd, signal: t.signal },
    [['first'], ['second']],
  );
  let previous: PermissionRequest | undefined;
  for (const surface of ['external_directory_read', 'external_directory_write', 'mcp']) {
    const pending = await request(manager, previous);
    assert.equal(pending.surface, surface);
    assert.deepEqual(pending.rules, surface === 'mcp' ? ['mcp: first', 'mcp: second'] : [surface]);
    manager.respond(pending.id, 'allow_once');
    previous = pending;
  }
  await operation;
});

it('cancels a later dialog without retaining previous one-time approval', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  const controller = new AbortController();
  const manager = new PermissionManager({ '*': 'allow', path_read: 'ask', read: 'ask' }, () => {});
  const args = { path: 'file' };
  const operation = manager.authorize('read', args, { cwd, signal: controller.signal });
  const first = await request(manager);
  manager.respond(first.id, 'allow_once');
  const second = await request(manager, first);
  assert.equal(second.surface, 'read');
  controller.abort();
  await assert.rejects(operation, /cancelled/);
  assert.equal(manager.request(), null);
  assert.throws(() => manager.respond(second.id, 'allow_once'), /no longer pending/);
  const retry = manager.authorize('read', args, { cwd, signal: t.signal });
  const next = await request(manager);
  assert.equal(next.surface, 'path_read');
  manager.respond(next.id, 'deny');
  await assert.rejects(retry, /denied by user/);
});

it('rechecks symlink changes during a later dialog and invalidates earlier one-time approval', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(path.join(cwd, 'first'), 'one');
  await writeFile(path.join(cwd, 'second'), 'two');
  const alias = path.join(cwd, 'alias');
  await symlink('first', alias);
  const manager = new PermissionManager({ '*': 'allow', path_read: 'ask', read: 'ask' }, () => {});
  const operation = manager.authorize('read', { path: 'alias' }, { cwd, signal: t.signal });
  const first = await request(manager);
  manager.respond(first.id, 'allow_once');
  const second = await request(manager, first);
  assert.equal(second.surface, 'read');
  await unlink(alias);
  await symlink('second', alias);
  manager.respond(second.id, 'allow_once');
  const changed = await request(manager, second);
  assert.equal(changed.surface, 'path_read');
  manager.respond(changed.id, 'deny');
  await assert.rejects(operation, /denied by user/);
});

it('rechecks path denies while the later tool confirmation is waiting', {
  timeout: 5000,
}, async (t) => {
  const cwd = await temporaryDirectory(t);
  await writeFile(path.join(cwd, 'safe'), 'safe');
  await writeFile(path.join(cwd, '.env'), 'secret');
  const alias = path.join(cwd, 'alias');
  await symlink('safe', alias);
  const manager = new PermissionManager(
    { '*': 'allow', path_read: { '*': 'ask', '*.env': 'deny' }, read: 'ask' },
    () => {},
  );
  const operation = manager.authorize('read', { path: 'alias' }, { cwd, signal: t.signal });
  const first = await request(manager);
  manager.respond(first.id, 'allow_session');
  const tool = await request(manager, first);
  assert.equal(tool.surface, 'read');
  await unlink(alias);
  await symlink('.env', alias);
  manager.respond(tool.id, 'allow_session');
  await assert.rejects(operation, /Permission denied \(path_read: \*\.env\)/);
  assert.equal(manager.request(), null);
});

it('keeps uncertain requests narrow across successive surfaces', { timeout: 5000 }, async (t) => {
  const cwd = await temporaryDirectory(t);
  const outside = await temporaryDirectory(t);
  const manager = new PermissionManager(
    { '*': 'allow', external_directory_write: 'ask', bash: 'ask' },
    () => {},
  );
  const context = { cwd, signal: t.signal };
  const args = { command: `echo $VALUE > '${path.join(outside, 'file')}'` };
  const operation = manager.authorize('bash', args, context);
  const first = await request(manager);
  assert.equal(first.surface, 'external_directory_write');
  assert.equal(first.sessionScope, 'request');
  manager.respond(first.id, 'allow_session');
  const tool = await request(manager, first);
  assert.equal(tool.surface, 'bash');
  assert.equal(tool.sessionScope, 'request');
  manager.respond(tool.id, 'allow_session');
  await operation;
  await manager.authorize('bash', args, context);
  const changed = manager.authorize(
    'bash',
    { command: args.command.replace('$VALUE', '$OTHER') },
    context,
  );
  const next = await request(manager);
  assert.equal(next.surface, 'external_directory_write');
  assert.equal(next.sessionScope, 'request');
  manager.respond(next.id, 'deny');
  await assert.rejects(changed, /denied by user/);
});
